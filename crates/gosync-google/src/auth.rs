//! Signing in with Google in the user's own browser (OAuth for desktop apps,
//! with PKCE). GoSync never sees the password.

use crate::text::{decode, query};
use crate::Endpoints;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fmt;
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// What GoSync asks for: to see, change and add files on the Drive.
const SCOPE: &str = "https://www.googleapis.com/auth/drive";

/// The app's registration with Google.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientKey {
    pub id: String,
    /// Google calls it a secret, but says that desktop apps cannot keep one.
    #[serde(default)]
    pub secret: Option<String>,
}

impl ClientKey {
    /// The registration built into this copy of GoSync, if there is one.
    pub fn builtin() -> Option<ClientKey> {
        let id = option_env!("GOSYNC_CLIENT_ID").filter(|s| !s.is_empty())?;
        Some(ClientKey {
            id: id.into(),
            secret: option_env!("GOSYNC_CLIENT_SECRET").map(Into::into),
        })
    }

    /// From the file Google offers for download, or just the client ID.
    pub fn parse(text: &str) -> Result<ClientKey, String> {
        #[derive(Deserialize)]
        struct Part {
            client_id: String,
            client_secret: Option<String>,
        }

        #[derive(Deserialize)]
        struct KeyFile {
            installed: Option<Part>,
            web: Option<Part>,
        }
        let text = text.trim();
        let id = if text.starts_with('{') {
            let f: KeyFile = serde_json::from_str(text)
                .map_err(|_| "This is not a key file from Google")?;
            match (f.installed, f.web) {
                (Some(p), _) => {
                    return Ok(ClientKey {
                        id: p.client_id,
                        secret: p.client_secret,
                    })
                }
                (_, Some(_)) => {
                    return Err(
                        "This key is for a web app. Please make one of the \
                            type \"Desktop app\""
                            .into(),
                    )
                }
                _ => return Err("This is not a key file from Google".into()),
            }
        } else {
            text
        };
        if id.ends_with(".apps.googleusercontent.com")
            && !id.contains(char::is_whitespace)
        {
            Ok(ClientKey {
                id: id.into(),
                secret: None,
            })
        } else {
            Err("A client ID ends with .apps.googleusercontent.com".into())
        }
    }
}

/// What is kept between runs. The refresh token gives access to the Drive.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub key: ClientKey,
    pub refresh_token: String,
}

// Keeps the token out of logs and error messages.
impl fmt::Debug for Account {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Account(..)")
    }
}

impl fmt::Debug for ClientKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ClientKey(..)")
    }
}

/// Why a sign-in did not work out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SignInError {
    /// The user closed or stopped it in GoSync.
    Cancelled,
    /// Nobody came back from the browser.
    TimedOut,
    /// The user said no in the browser.
    Declined,
    /// Signed in, but without ticking the box for Drive.
    NoDriveAccess,
    /// Google cannot be reached.
    Offline,
    Other(String),
}

impl fmt::Display for SignInError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            SignInError::Cancelled => "Sign-in was cancelled",
            SignInError::TimedOut => {
                "Nobody signed in for ten minutes. Please try again"
            }
            SignInError::Declined => "Access was declined in the browser",
            SignInError::NoDriveAccess => {
                "Google did not give access to Drive. Please sign in again and \
                    tick the box for Google Drive"
            }
            SignInError::Offline => {
                "Google cannot be reached. Please check the internet connection"
            }
            SignInError::Other(s) => s,
        })
    }
}

impl std::error::Error for SignInError {}

/// What Google sends when it grants a token.
#[derive(Deserialize)]
pub(crate) struct TokenAnswer {
    pub access_token: String,
    #[serde(default)]
    pub expires_in: u64,
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub scope: String,
}

/// What Google sends when it does not.
#[derive(Deserialize, Default)]
struct Refusal {
    #[serde(default)]
    error: String,
    #[serde(default)]
    error_description: String,
}

/// Why there is no token, sorted by what to do about it.
pub(crate) enum TokenError {
    Offline,
    SignedOut,
    Other(String),
}

/// Asks for a token, either for a new sign-in or to renew an old one.
pub(crate) fn ask_token(
    agent: &ureq::Agent,
    ep: &Endpoints,
    form: &[(&str, &str)],
) -> Result<TokenAnswer, TokenError> {
    let mut r = agent
        .post(&ep.token)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .send(query(form))
        .map_err(|_| TokenError::Offline)?;
    let status = r.status().as_u16();
    let body = r
        .body_mut()
        .read_to_vec()
        .map_err(|_| TokenError::Offline)?;
    if status == 200 {
        return serde_json::from_slice(&body).map_err(|_| {
            TokenError::Other(
                "Google sent an answer that GoSync does not understand".into(),
            )
        });
    }
    // Google's trouble, not ours: worth another try later.
    if status >= 500 || status == 429 {
        return Err(TokenError::Offline);
    }
    let e: Refusal = serde_json::from_slice(&body).unwrap_or_default();
    match e.error.as_str() {
        "invalid_grant" => Err(TokenError::SignedOut),
        "deleted_client" | "invalid_client" => Err(TokenError::Other(
            "Google does not know this app key any more".into(),
        )),
        _ => Err(TokenError::Other(format!(
            "Google refused the sign-in ({status} {} {})",
            e.error, e.error_description
        ))),
    }
}

/// A long random text that nobody can guess.
fn random() -> Result<String, SignInError> {
    let mut b = [0u8; 48];
    getrandom::fill(&mut b).map_err(|e| SignInError::Other(e.to_string()))?;
    Ok(URL_SAFE_NO_PAD.encode(b))
}

/// Opens the browser and waits until the user has signed in there.
pub fn sign_in(
    key: &ClientKey,
    ep: &Endpoints,
    open: impl FnOnce(&str),
    cancel: &AtomicBool,
) -> Result<Account, SignInError> {
    let other = |e: std::io::Error| SignInError::Other(e.to_string());
    let listener = TcpListener::bind("127.0.0.1:0").map_err(other)?;
    listener.set_nonblocking(true).map_err(other)?;
    let back = format!(
        "http://127.0.0.1:{}",
        listener.local_addr().map_err(other)?.port()
    );
    // `state` proves that an answer belongs to this sign-in. Only its hash goes
    // along for `verifier`, so whoever sees the address cannot use the code.
    let (verifier, state) = (random()?, random()?);
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(&verifier));
    open(&format!(
        "{}?{}",
        ep.consent,
        query(&[
            ("client_id", &key.id),
            ("redirect_uri", &back),
            ("response_type", "code"),
            ("scope", SCOPE),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
            ("state", &state),
            ("access_type", "offline"),
            ("prompt", "consent"),
        ])
    ));

    // Wait for the browser, or for an address typed in by the user.
    let start = Instant::now();
    let code = loop {
        if cancel.load(Relaxed) {
            return Err(SignInError::Cancelled);
        }
        if start.elapsed() > Duration::from_secs(600) {
            return Err(SignInError::TimedOut);
        }
        match listener.accept() {
            Ok((s, _)) => {
                if let Some(r) = visitor(s, &state) {
                    break r?;
                }
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(100))
            }
            Err(e) => return Err(other(e)),
        }
    };

    // Trade the code from the browser for a token that lasts.
    let mut form = vec![
        ("client_id", key.id.as_str()),
        ("code", &code),
        ("code_verifier", &verifier),
        ("grant_type", "authorization_code"),
        ("redirect_uri", &back),
    ];
    if let Some(s) = &key.secret {
        form.push(("client_secret", s))
    }
    let t = ask_token(&crate::agent(), ep, &form).map_err(|e| match e {
        TokenError::Offline => SignInError::Offline,
        TokenError::SignedOut => SignInError::Other(
            "Google did not accept the sign-in. Please try again".into(),
        ),
        TokenError::Other(s) => SignInError::Other(s),
    })?;
    // The user can untick Drive on Google's page.
    if !t.scope.split(' ').any(|s| s == SCOPE) {
        return Err(SignInError::NoDriveAccess);
    }
    let refresh_token = t.refresh_token.ok_or_else(|| {
        SignInError::Other(
            "Google did not allow GoSync to stay signed in".into(),
        )
    })?;
    Ok(Account {
        key: key.clone(),
        refresh_token,
    })
}

/// One browser request. None if it is not the answer we wait for.
fn visitor(
    mut s: TcpStream,
    state: &str,
) -> Option<Result<String, SignInError>> {
    let _ = s.set_nonblocking(false);
    let _ = s.set_read_timeout(Some(Duration::from_secs(3)));
    let (mut buf, mut chunk) = (vec![], [0u8; 2048]);
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") && buf.len() < 32_768 {
        match s.read(&mut chunk) {
            Ok(n) if n > 0 => buf.extend(&chunk[..n]),
            _ => break,
        }
    }
    let text = String::from_utf8_lossy(&buf);
    let path = text
        .strip_prefix("GET ")
        .and_then(|t| t.split(' ').next())
        .unwrap_or("");
    let args: Vec<(String, String)> = path
        .split_once('?')
        .map_or("", |p| p.1)
        .split('&')
        .filter_map(|p| p.split_once('='))
        .map(|(k, v)| (k.into(), decode(v)))
        .collect();
    let arg = |k: &str| args.iter().find(|a| a.0 == k).map(|a| a.1.clone());
    // Anyone on this computer can connect here. Only Google's answer knows the
    // state.
    if arg("state").as_deref() != Some(state) {
        let _ = s.write_all(
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: \
                close\r\n\r\n",
        );
        return None;
    }
    let result = match (arg("code"), arg("error")) {
        (Some(c), _) => Ok(c),
        (_, Some(e)) if e == "access_denied" => Err(SignInError::Declined),
        (_, e) => Err(SignInError::Other(format!(
            "Google reported a problem: {}",
            e.unwrap_or_default()
        ))),
    };
    let (head, line) = match &result {
        Ok(_) => (
            "Almost done",
            "You can close this page and go back to GoSync.",
        ),
        Err(_) => (
            "Not signed in",
            "You can close this page. GoSync tells you more.",
        ),
    };
    let page = format!(
        "<!doctype html><meta charset=utf-8><meta name=viewport \
            content='width=device-width'><title>GoSync</title><body \
            style='margin:0; min-height:100vh; display:grid; \
            place-items:center; font:17px system-ui, sans-serif; \
            background:#fbf8f6; color:#26201c'><main \
            style='text-align:center; padding:48px 56px; \
            border-radius:20px; color:#fff; \
            background:linear-gradient(110deg, #b83a08, #e86a22)'><h1 \
            style='margin:0 0 8px;font-size:30px'>{head}</h1><p \
            style='margin:0'>{line}</p></main>"
    );
    let _ = write!(
        s,
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; \
            charset=utf-8\r\nContent-Length: {}\r\nReferrer-Policy: \
            no-referrer\r\nCache-Control: no-store\r\nConnection: \
            close\r\n\r\n{page}",
        page.len()
    );
    Some(result)
}

/// Tells Google to forget the sign-in. True if it did.
pub fn sign_out(account: &Account, ep: &Endpoints) -> bool {
    crate::agent()
        .post(&ep.revoke)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .send(query(&[("token", &account.refresh_token)]))
        .is_ok_and(|r| r.status() == 200)
}
