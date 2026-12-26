// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Signing in with Google in the user's own browser (OAuth for desktop apps,
//! with PKCE). GoSync never sees the password.

use crate::door::Wait;
use crate::text::query;
use crate::Endpoints;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{channel, Receiver};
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

    /// Google's page for switching on Drive for this key. The key's ID starts
    /// with the project's number.
    pub fn drive_page(&self) -> String {
        let number =
            self.id.split('-').next().filter(|n| {
                !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())
            });
        let page = "https://console.cloud.google.com/apis/library/\
            drive.googleapis.com";
        number.map_or(page.into(), |n| format!("{page}?project={n}"))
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
    sign_in_with(key, ep, open, cancel, &channel().1, |_| {})
}

/// The same for a browser on another computer: it ends on a page that cannot
/// load there, and the user types in its address. `refused` hears why something
/// typed is not the right address.
pub fn sign_in_with(
    key: &ClientKey,
    ep: &Endpoints,
    open: impl FnOnce(&str),
    cancel: &AtomicBool,
    typed: &Receiver<String>,
    refused: impl Fn(&str),
) -> Result<Account, SignInError> {
    // `state` proves that an answer belongs to this sign-in. Only its hash goes
    // along for `verifier`, so whoever sees the address cannot use the code.
    let (verifier, state) = (random()?, random()?);
    let wait =
        Wait::new(&state).map_err(|e| SignInError::Other(e.to_string()))?;
    let back = wait.address();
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
            // The browser may know several accounts: always ask which one.
            ("prompt", "select_account consent"),
        ])
    ));

    // Wait for the browser, or for an address typed in by the user.
    let start = Instant::now();
    let code = loop {
        if cancel.load(Relaxed) {
            return Err(SignInError::Cancelled);
        }
        for text in typed.try_iter().filter(|t| !t.trim().is_empty()) {
            if let Err(why) = wait.typed(&text) {
                refused(why)
            }
        }
        if start.elapsed() > Duration::from_secs(600) {
            return Err(SignInError::TimedOut);
        }
        if let Ok(answer) = wait.answer.recv_timeout(Duration::from_millis(100))
        {
            break answer?;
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

/// Tells Google to forget the sign-in. True if it did.
pub fn sign_out(account: &Account, ep: &Endpoints) -> bool {
    crate::agent()
        .post(&ep.revoke)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .send(query(&[("token", &account.refresh_token)]))
        .is_ok_and(|r| r.status() == 200)
}
