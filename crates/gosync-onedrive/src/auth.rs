// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Signing in with Microsoft in the user's own browser (OAuth for desktop apps,
//! with PKCE). GoSync never sees the password.

use crate::Endpoints;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use gosync_google::door::Wait;
use gosync_google::text::query;
use gosync_google::SignInError;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

/// To see, change and add files, and to stay signed in. The last one is for the
/// name and the address that the window shows.
const SCOPES: &str = "Files.ReadWrite offline_access User.Read";

/// The app's registration with Microsoft. It is no secret: desktop apps have
/// none.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppId(pub String);

impl AppId {
    /// The registration built into this copy of GoSync, if there is one.
    pub fn builtin() -> Option<AppId> {
        option_env!("GOSYNC_ONEDRIVE_ID").and_then(|t| AppId::parse(t).ok())
    }

    /// As Microsoft shows it, like 01234567-89ab-cdef-0123-456789abcdef.
    pub fn parse(text: &str) -> Result<AppId, String> {
        let t = text.trim().to_lowercase();
        let parts: Vec<_> = t.split('-').collect();
        let lengths: Vec<_> = parts.iter().map(|p| p.len()).collect();
        let hex = |p: &&str| p.bytes().all(|b| b.is_ascii_hexdigit());
        if lengths == [8, 4, 4, 4, 12] && parts.iter().all(hex) {
            Ok(AppId(t))
        } else {
            Err("The application ID of Microsoft looks like \
                01234567-89ab-cdef-0123-456789abcdef"
                .into())
        }
    }
}

/// What is kept between runs. The refresh token gives access to the files.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub app: AppId,
    pub refresh_token: String,
}

// Keeps the token out of logs and error messages.
impl fmt::Debug for Account {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Account(..)")
    }
}

/// What Microsoft sends when it grants a token.
#[derive(Deserialize)]
pub(crate) struct TokenAnswer {
    pub access_token: String,
    #[serde(default)]
    pub expires_in: u64,
    /// A new one each time. The old one ends some day.
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub scope: String,
}

/// What Microsoft sends when it does not.
#[derive(Deserialize, Default)]
#[serde(default)]
struct Refusal {
    error: String,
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
                "Microsoft sent an answer that GoSync does not understand"
                    .into(),
            )
        });
    }
    // Microsoft's trouble, not ours: worth another try later.
    if status >= 500 || status == 429 {
        return Err(TokenError::Offline);
    }
    let e: Refusal = serde_json::from_slice(&body).unwrap_or_default();
    match e.error.as_str() {
        "invalid_grant" | "interaction_required" => Err(TokenError::SignedOut),
        "temporarily_unavailable" => Err(TokenError::Offline),
        "unauthorized_client" | "invalid_client" => Err(TokenError::Other(
            "Microsoft does not know this application ID, or it is not for \
                personal accounts"
                .into(),
        )),
        // The first line. The rest are numbers for Microsoft's support.
        _ => Err(TokenError::Other(format!(
            "Microsoft refused the sign-in ({status} {} {})",
            e.error,
            e.error_description.lines().next().unwrap_or_default()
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
    app: &AppId,
    ep: &Endpoints,
    open: impl FnOnce(&str),
    cancel: &AtomicBool,
) -> Result<Account, SignInError> {
    sign_in_with(app, ep, open, cancel, &channel().1, |_| {})
}

/// The same for a browser on another computer: it ends on a page that cannot
/// load there, and the user types in its address. `refused` hears why something
/// typed is not the right address.
pub fn sign_in_with(
    app: &AppId,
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
    // Microsoft accepts any port, but only with this name.
    let back = wait.address().replace("127.0.0.1", "localhost");
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(&verifier));
    open(&format!(
        "{}?{}",
        ep.consent,
        query(&[
            ("client_id", &app.0),
            ("redirect_uri", &back),
            ("response_type", "code"),
            ("response_mode", "query"),
            ("scope", SCOPES),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
            ("state", &state),
            // The browser may know several accounts: always ask which one.
            ("prompt", "select_account"),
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
    let form = [
        ("client_id", app.0.as_str()),
        ("code", &code),
        ("code_verifier", &verifier),
        ("grant_type", "authorization_code"),
        ("redirect_uri", &back),
        ("scope", SCOPES),
    ];
    let t =
        ask_token(&gosync_google::agent(), ep, &form).map_err(|e| match e {
            TokenError::Offline => SignInError::Other(
                "Microsoft cannot be reached. Please check the internet \
                    connection"
                    .into(),
            ),
            TokenError::SignedOut => SignInError::Other(
                "Microsoft did not accept the sign-in. Please try again".into(),
            ),
            TokenError::Other(s) => SignInError::Other(s),
        })?;
    // Some answers name the scopes with the address of Graph before them.
    let may_write = t.scope.split(' ').any(|s| {
        s.rsplit('/')
            .next()
            .is_some_and(|s| s.eq_ignore_ascii_case("Files.ReadWrite"))
    });
    if !may_write {
        return Err(SignInError::Other(
            "Microsoft did not give access to the files. Please sign in again"
                .into(),
        ));
    }
    let refresh_token = t.refresh_token.ok_or_else(|| {
        SignInError::Other(
            "Microsoft did not allow GoSync to stay signed in".into(),
        )
    })?;
    Ok(Account {
        app: app.clone(),
        refresh_token,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn application_ids() {
        let good = "01234567-89AB-cdef-0123-456789abcdef";
        assert_eq!(
            AppId::parse(&format!(" {good}\n")).unwrap().0,
            good.to_lowercase()
        );
        for bad in ["", "0123", "x1234567-89ab-cdef-0123-456789abcdef"] {
            assert!(AppId::parse(bad).is_err(), "{bad}")
        }
    }
}
