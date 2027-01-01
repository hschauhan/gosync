// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The way to the running GoSync: a private socket, with one JSON value in each
//! line.
//!
//! GoSync greets first: `{"gosync": "1.0.0", "protocol": 1}`. Then a front end
//! asks: `{"do": ["limit", "down", "2M"], "with": null}`. News may come before
//! the answer, for example `{"link": "https://..."}`. The answer is
//! `{"done": value}` or `{"error": "text for the user"}`, and after it the next
//! question can follow. `watch` has no answer: its news go on until the front
//! end closes the socket.

use crate::settings::Env;
use serde_json::{json, Value};
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

/// Goes up when an older front end could misunderstand the answers.
pub const PROTOCOL: u64 = 1;

/// Where the socket is. The folder can only be opened by the user. Each drive
/// has its own socket, and behind both is the same gosyncd.
pub fn socket(env: &Env) -> PathBuf {
    env.data.join("control")
}

/// One line. None at the end.
pub fn read(from: &mut impl BufRead) -> io::Result<Option<Value>> {
    let mut line = String::new();
    if from.read_line(&mut line)? == 0 {
        return Ok(None);
    }
    Ok(Some(serde_json::from_str(&line)?))
}

/// A front end's end of the socket.
pub struct Link {
    from: BufReader<UnixStream>,
    to: UnixStream,
    /// Of the GoSync at the other end.
    pub version: String,
}

impl Link {
    /// An error of the kind NotFound or ConnectionRefused: GoSync is not
    /// running. Unsupported: it is one from before gosyncd, see `stop_old`.
    pub fn open(env: &Env) -> io::Result<Link> {
        let to = UnixStream::connect(socket(env))?;
        to.set_read_timeout(Some(Duration::from_secs(10)))?;
        to.set_write_timeout(Some(Duration::from_secs(10)))?;
        let mut l = Link {
            from: BufReader::new(to.try_clone()?),
            to,
            version: String::new(),
        };
        // Up to 1.0.0-alpha.2, GoSync did not greet. It waited five seconds for
        // a question, and hung up.
        let hello = l.next().map_err(|e| match e.kind() {
            io::ErrorKind::UnexpectedEof => io::Error::new(
                io::ErrorKind::Unsupported,
                "an older version is still running",
            ),
            _ => e,
        })?;
        if hello["protocol"] != PROTOCOL {
            return Err(io::Error::other(
                "it is another version. Please stop it and start it again",
            ));
        }
        l.version = hello["gosync"].as_str().unwrap_or_default().into();
        Ok(l)
    }

    /// Sends a line.
    pub fn send(&mut self, v: &Value) -> io::Result<()> {
        writeln!(self.to, "{v}")
    }

    /// Asks for something. `with` is what does not fit into words.
    pub fn ask(&mut self, words: &[&str], with: Value) -> io::Result<()> {
        self.send(&json!({"do": words, "with": with}))
    }

    /// Waits for the next line.
    pub fn next(&mut self) -> io::Result<Value> {
        read(&mut self.from)?.ok_or_else(|| io::ErrorKind::UnexpectedEof.into())
    }

    /// Lets something else send while this waits, and waits as long as it
    /// takes.
    pub fn patient(&self) -> io::Result<UnixStream> {
        self.to.set_read_timeout(None)?;
        self.to.try_clone()
    }
}

/// Ends a GoSync from before gosyncd, in the way it understands. It finishes
/// cleanly, which can take a moment longer than this.
pub fn stop_old(env: &Env) -> io::Result<()> {
    let mut to = UnixStream::connect(socket(env))?;
    to.set_read_timeout(Some(Duration::from_secs(10)))?;
    writeln!(to, "{}", json!(["stop"]))?;
    let answer = read(&mut BufReader::new(to))?.unwrap_or_default();
    match answer["error"].as_str() {
        Some(e) => Err(io::Error::other(e.to_string())),
        None => Ok(()),
    }
}

/// Asks the running GoSync one thing. What it refuses comes back as
/// `{"error": text}`.
pub fn call_with(env: &Env, words: &[&str], with: Value) -> io::Result<Value> {
    let mut l = Link::open(env)?;
    l.ask(words, with)?;
    loop {
        let mut v = l.next()?;
        if v.get("error").is_some() {
            return Ok(v);
        }
        if let Some(d) = v.get_mut("done") {
            return Ok(d.take());
        }
    }
}

/// The same for what is said in words alone.
pub fn call(env: &Env, words: &[&str]) -> io::Result<Value> {
    call_with(env, words, Value::Null)
}
