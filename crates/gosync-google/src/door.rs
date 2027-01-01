// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The address on this computer that Google sends the browser back to.
//!
//! It keeps answering for as long as GoSync runs. A page that is loaded again,
//! or an old tab, then gets an explanation instead of the browser's "Unable to
//! connect".

use crate::auth::SignInError;
use crate::text::decode;
use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The code from Google, or why there is none.
pub type Answer = Result<String, SignInError>;

/// Who is expected, and who has been here.
#[derive(Default)]
struct Guests {
    /// Sign-ins that wait for the browser, by their state.
    waiting: HashMap<String, Sender<Answer>>,
    /// Those that got their answer, and whether it was a yes.
    done: HashMap<String, bool>,
}

/// The local web server.
struct Door {
    port: u16,
    guests: Mutex<Guests>,
}

/// There is one for the whole program. The first sign-in opens it.
static DOOR: Mutex<Option<Arc<Door>>> = Mutex::new(None);

/// One sign-in waiting for its answer.
pub struct Wait {
    door: Arc<Door>,
    /// The random text that belongs to this sign-in.
    state: String,
    pub answer: Receiver<Answer>,
}

impl Wait {
    /// Opens the door if needed, and expects a visitor with this state.
    pub fn new(state: &str) -> io::Result<Wait> {
        let mut slot = DOOR.lock().unwrap();
        let door = match &*slot {
            Some(d) => d.clone(),
            None => {
                let listener = TcpListener::bind("127.0.0.1:0")?;
                let door = Arc::new(Door {
                    port: listener.local_addr()?.port(),
                    guests: Default::default(),
                });
                let d = door.clone();
                std::thread::Builder::new().name("browser".into()).spawn(
                    move || {
                        for s in listener.incoming() {
                            match s {
                                // Browsers open spare connections, so one must
                                // not hold up the next.
                                Ok(s) => {
                                    let d = d.clone();
                                    std::thread::spawn(move || d.visitor(s));
                                }
                                Err(_) => std::thread::sleep(
                                    Duration::from_millis(100),
                                ),
                            }
                        }
                    },
                )?;
                slot.insert(door).clone()
            }
        };
        let (send, answer) = channel();
        door.guests
            .lock()
            .unwrap()
            .waiting
            .insert(state.into(), send);
        Ok(Wait {
            door,
            state: state.into(),
            answer,
        })
    }

    /// Where Google should send the browser.
    pub fn address(&self) -> String {
        format!("http://127.0.0.1:{}", self.door.port)
    }

    /// The address the browser ended on, as typed in by the user.
    pub fn typed(&self, text: &str) -> Result<(), &'static str> {
        // Long lines get broken up when they are copied from some terminals.
        let text: String = text.split_whitespace().collect();
        let args = args(&text);
        let has = |k: &str| args.iter().any(|a| a.0 == k);
        if !has("state") || !(has("code") || has("error")) {
            return Err("This is not the whole address. It starts with \
                http:// and contains \"code=\".");
        }
        if !args.iter().any(|a| a.0 == "state" && a.1 == self.state) {
            return Err("This address belongs to an earlier sign-in. Please \
                open the link above and use the new address.");
        }
        if let Some((_, Some((send, answer)))) = self.door.answered(&args) {
            let _ = send.send(answer);
        }
        Ok(())
    }
}

impl Drop for Wait {
    fn drop(&mut self) {
        self.door.guests.lock().unwrap().waiting.remove(&self.state);
    }
}

/// The names and values in an address.
type Args = Vec<(String, String)>;

/// Takes an address apart, from the question mark on.
fn args(address: &str) -> Args {
    address
        .split_once('?')
        .map_or("", |p| p.1)
        .split('#')
        .next()
        .unwrap_or("")
        .split('&')
        .filter_map(|p| p.split_once('='))
        .map(|(k, v)| (k.into(), decode(v)))
        .collect()
}

impl Door {
    /// None: not a sign-in we know. Otherwise whether it was a yes, and the
    /// news, if it is new.
    #[allow(clippy::type_complexity)]
    fn answered(
        &self,
        args: &Args,
    ) -> Option<(bool, Option<(Sender<Answer>, Answer)>)> {
        let arg = |k: &str| args.iter().find(|a| a.0 == k).map(|a| a.1.clone());
        let state = arg("state").unwrap_or_default();
        let mut g = self.guests.lock().unwrap();
        match g.waiting.remove(&state) {
            Some(send) => {
                let answer = match (arg("code"), arg("error")) {
                    (Some(c), _) => Ok(c),
                    (_, Some(e)) if e == "access_denied" => {
                        Err(SignInError::Declined)
                    }
                    (_, e) => Err(SignInError::Other(format!(
                        "The browser came back with a problem: {}",
                        e.unwrap_or_default()
                    ))),
                };
                let yes = answer.is_ok();
                g.done.insert(state, yes);
                Some((yes, Some((send, answer))))
            }
            None => g.done.get(&state).map(|yes| (*yes, None)),
        }
    }

    /// Answers one request of the browser with a small page.
    fn visitor(&self, mut s: TcpStream) {
        let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
        let _ = s.set_write_timeout(Some(Duration::from_secs(5)));
        let (mut buf, mut chunk) = (vec![], [0u8; 2048]);
        // The end of the header is all we need. Large requests are cut off.
        while !buf.windows(4).any(|w| w == b"\r\n\r\n") && buf.len() < 32_768 {
            match s.read(&mut chunk) {
                Ok(n) if n > 0 => buf.extend(&chunk[..n]),
                _ => return,
            }
        }
        let text = String::from_utf8_lossy(&buf);
        let path = text
            .strip_prefix("GET ")
            .and_then(|t| t.split(' ').next())
            .unwrap_or("");
        let args = args(path);

        // Anyone on this computer can connect here. Only Google's answer knows
        // the state.
        let known = self.answered(&args);
        let (status, head, line) = match &known {
            Some((true, _)) => (
                "200 OK",
                "Now go back to GoSync",
                "You can close this page.",
            ),
            Some((false, _)) => (
                "200 OK",
                "Not signed in",
                "You can close this page. GoSync tells you more.",
            ),
            None => (
                "404 Not Found",
                "This page is out of date",
                "It belongs to an earlier sign-in. Please close it and go back \
                    to GoSync.",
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
            "HTTP/1.1 {status}\r\nContent-Type: text/html; \
                charset=utf-8\r\nContent-Length: {}\r\nReferrer-Policy: \
                no-referrer\r\nCache-Control: no-store\r\nConnection: \
                close\r\n\r\n{page}",
            page.len()
        );
        // Only now, so that the page is out before GoSync goes on.
        if let Some((_, Some((send, answer)))) = known {
            let _ = send.send(answer);
        }
    }
}
