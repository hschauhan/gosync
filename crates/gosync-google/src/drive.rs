// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! `Remote` for Google Drive.

use crate::auth::{ask_token, Account, TokenError};
use crate::brake::{Limits, PIECE};
use crate::text::{encode, format_time, parse_time, query};
use crate::unfinished::Unfinished;
use crate::Endpoints;
use gosync_core::remote::{
    Changes, Kind, Remote, RemoteError, RemoteFile, Result, Transfer,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};
use ureq::http::{self, Method};
use ureq::{AsSendBody, SendBody};

/// Drive's type for folders.
const FOLDER: &str = "application/vnd.google-apps.folder";
/// What we want to know about each file. Google sends nothing else.
const FIELDS: &str =
    "id,name,parents,mimeType,md5Checksum,size,modifiedTime,trashed";
/// Google wants multiples of 256 KiB.
const CHUNK: u64 = 8 * 1024 * 1024;
/// After so many failures in a row a request is given up.
const TRIES: u32 = 6;
/// The same while a program waits for the first byte.
const SOON: u32 = 2;

/// A file as Google describes it.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Item {
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    parents: Vec<String>,
    #[serde(default)]
    mime_type: String,
    md5_checksum: Option<String>,
    size: Option<String>,
    modified_time: Option<String>,
    #[serde(default)]
    trashed: bool,
}

impl From<Item> for RemoteFile {
    fn from(i: Item) -> RemoteFile {
        let kind = match i.mime_type.as_str() {
            FOLDER => Kind::Folder,
            m if m.starts_with("application/vnd.google-apps.") => Kind::Other,
            _ => Kind::File,
        };
        RemoteFile {
            id: i.id,
            name: i.name,
            parent: i.parents.into_iter().next(),
            kind,
            md5: i.md5_checksum,
            size: i.size.and_then(|s| s.parse().ok()).unwrap_or(0),
            modified_ms: i
                .modified_time
                .as_deref()
                .and_then(parse_time)
                .unwrap_or(0),
            trashed: i.trashed,
        }
    }
}

/// Who is signed in, and how full the Drive is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct About {
    /// The profile picture, as an image file; empty if there is none.
    pub picture: Arc<Vec<u8>>,
    pub name: String,
    pub email: String,
    pub used: u64,
    /// None if the account has no limit.
    pub limit: Option<u64>,
}

/// What came back from a request.
struct Answer {
    status: u16,
    body: Vec<u8>,
    /// Where to send the pieces of an upload.
    location: Option<String>,
}

/// A connection to Google Drive.
pub struct Google {
    account: Account,
    ep: Endpoints,
    agent: ureq::Agent,
    /// The current token and when it ends. It lasts about an hour.
    access: Option<(String, Instant)>,
    /// Set by the app to break off a transfer.
    pub stop: Arc<AtomicBool>,
    /// Bytes of the current file that have been sent or received.
    pub moved: Arc<AtomicU64>,
    /// Bytes of all files that went through since the start. Shows the speed.
    pub traffic: Arc<AtomicU64>,
    /// How fast all transfers together may be.
    pub limits: Arc<Limits>,
    /// First wait after a refusal; it doubles each time.
    pub patience: Duration,
    /// The last answer was "too many requests", and how long Google wants us to
    /// wait.
    limited: bool,
    /// For new files, fetched in advance.
    ids: Vec<String>,
    /// Breaks off this connection only.
    cancel: Arc<AtomicBool>,
    /// The profile picture and the address it came from, to load it only once.
    picture: (String, Arc<Vec<u8>>),
    /// How long Google wants us to wait.
    hint: Option<Duration>,
    /// See `Transfer::md5`.
    md5: String,
    unfinished: Arc<Unfinished>,
}

/// A piece of an upload, on its way no faster than the limit allows. Counts
/// what is sent, so that the window can show it.
struct Piece<'a> {
    left: &'a [u8],
    limits: Arc<Limits>,
    moved: Arc<AtomicU64>,
    traffic: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    cancel: Arc<AtomicBool>,
}

impl Read for Piece<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.left.len().min(buf.len()).min(self.limits.up.piece());
        if n == 0 {
            return Ok(0);
        }
        let stopped = || self.stop.load(Relaxed) || self.cancel.load(Relaxed);
        if !self.limits.up.hold(n, stopped) {
            return Err(std::io::Error::other("stopped"));
        }
        buf[..n].copy_from_slice(&self.left[..n]);
        self.left = &self.left[n..];
        self.moved.fetch_add(n as u64, Relaxed);
        self.traffic.fetch_add(n as u64, Relaxed);
        Ok(n)
    }
}

/// The error text when the key may not use Drive yet.
pub const DRIVE_OFF: &str = "Google Drive is not switched on for this key";

/// For answers that are not what Google promises.
fn odd(_: impl std::fmt::Debug) -> RemoteError {
    RemoteError::Other(
        "Google sent an answer that GoSync does not understand".into(),
    )
}

/// Trouble with a file on this computer.
fn local(e: std::io::Error) -> RemoteError {
    RemoteError::Other(e.to_string())
}

/// Google's own word for what went wrong, and its explanation.
fn reason(body: &[u8]) -> (String, String) {
    let v: Value = serde_json::from_slice(body).unwrap_or_default();
    let s = |v: &Value| v.as_str().unwrap_or("").to_string();
    (
        s(&v["error"]["errors"][0]["reason"]),
        s(&v["error"]["message"]),
    )
}

/// Whether the same request can work in a moment. That includes 401: whether
/// the sign-in has ended is only known from asking for a new token.
fn worth_retrying(status: u16, body: &[u8]) -> bool {
    matches!(status, 401 | 429)
        || status >= 500
        || status == 403
            && matches!(
                reason(body).0.as_str(),
                "rateLimitExceeded" | "userRateLimitExceeded"
            )
}

/// Turns a refusal into words for the user.
fn problem(status: u16, body: &[u8]) -> RemoteError {
    let (why, message) = reason(body);
    match (status, why.as_str()) {
        (404, _) => RemoteError::NotFound,
        (409, _) => RemoteError::AlreadyExists,
        (401, _) => RemoteError::SignedOut,
        (403, "storageQuotaExceeded") => RemoteError::Other(
            "your Google Drive is full"
                .into(),
        ),
        // For the whole day, so there is no point in asking for the next file.
        (
            403,
            "dailyLimitExceeded" | "dailyLimitExceededUnreg" | "quotaExceeded",
        ) => RemoteError::Busy,
        (403, "downloadQuotaExceeded") => RemoteError::Other(
            "this file was downloaded too often, so Google holds it back for a \
                while"
                .into(),
        ),
        (403, "accessNotConfigured") => RemoteError::Other(DRIVE_OFF.into()),
        (403, "insufficientFilePermissions") => RemoteError::Other(
            "you may not change this file on Drive"
                .into(),
        ),
        (403, "cannotDownloadAbusiveFile") => RemoteError::Other(
            "Google marked this file as harmful and does not hand it out"
                .into(),
        ),
        _ if message.is_empty() => RemoteError::Other(format!(
            "Google answered with error {status}"
        )),
        _ => RemoteError::Other(format!("Google says: {message}")),
    }
}

impl Google {
    /// Does not connect yet. The first request does.
    pub fn new(account: Account, ep: Endpoints) -> Google {
        Google {
            account,
            ep,
            agent: crate::agent(),
            access: None,
            stop: Default::default(),
            moved: Default::default(),
            traffic: Default::default(),
            limits: Default::default(),
            patience: Duration::from_secs(1),
            limited: false,
            ids: vec![],
            cancel: Default::default(),
            picture: Default::default(),
            hint: None,
            md5: String::new(),
            unfinished: Default::default(),
        }
    }

    /// Notes in this file which uploads are on their way, so that they can go
    /// on after a restart.
    pub fn remember(&mut self, at: &Path) {
        self.unfinished = Arc::new(Unfinished::load(at))
    }

    /// An error if the user, or the engine, wants to break this off.
    fn check_stop(&self) -> Result<()> {
        if self.stop.load(Relaxed) || self.cancel.load(Relaxed) {
            Err(RemoteError::Stopped)
        } else {
            Ok(())
        }
    }

    /// Waits before try number `n`, longer each time and not in step with
    /// others.
    fn wait(&mut self, n: u32) -> Result<()> {
        // A random part keeps several transfers from all trying again at once.
        let mut r = [0u8; 1];
        let _ = getrandom::fill(&mut r);
        let full = self.patience * 2u32.pow(n.min(5));
        let until = Instant::now()
            + full
                .mul_f32(0.75 + r[0] as f32 / 512.0)
                .max(self.hint.take().unwrap_or_default());
        while let Some(left) = until.checked_duration_since(Instant::now()) {
            self.check_stop()?;
            std::thread::sleep(left.min(Duration::from_millis(100)));
        }
        Ok(())
    }

    /// The access token, renewed if it has run out.
    fn token(&mut self) -> Result<String> {
        if let Some((t, until)) = &self.access {
            if Instant::now() < *until {
                return Ok(t.clone());
            }
        }
        let k = &self.account.key;
        let mut form = vec![
            ("client_id", k.id.as_str()),
            ("grant_type", "refresh_token"),
            ("refresh_token", &self.account.refresh_token),
        ];
        if let Some(s) = &k.secret {
            form.push(("client_secret", s))
        }
        let t =
            ask_token(&self.agent, &self.ep, &form).map_err(|e| match e {
                TokenError::Offline => RemoteError::Offline,
                TokenError::SignedOut => RemoteError::SignedOut,
                TokenError::Other(s) => RemoteError::Other(s),
            })?;
        // A minute early, so that it does not run out on the way.
        let life = Duration::from_secs(t.expires_in.saturating_sub(60));
        self.access = Some((t.access_token.clone(), Instant::now() + life));
        Ok(t.access_token)
    }

    /// One request, without retries. A lost connection is `Offline`.
    fn once(
        &mut self,
        method: &Method,
        url: &str,
        headers: &[(&str, String)],
        body: impl AsSendBody,
    ) -> Result<http::Response<ureq::Body>> {
        let token = self.token()?;
        let mut r = http::Request::builder()
            .method(method.clone())
            .uri(url)
            .header("Authorization", format!("Bearer {token}"));
        for (k, v) in headers {
            r = r.header(*k, v)
        }
        let bodyless = matches!(*method, Method::GET);
        let sent = if bodyless {
            self.agent.run(r.body(()).map_err(odd)?)
        } else {
            self.agent.run(r.body(body).map_err(odd)?)
        };
        let answer = sent.map_err(|_| RemoteError::Offline);
        let status = answer.as_ref().map_or(0, |a| a.status().as_u16());
        self.limited = matches!(status, 403 | 429);
        if status == 401 {
            // The next try asks for a new token.
            self.access = None
        }
        self.hint = answer
            .as_ref()
            .ok()
            .filter(|_| self.limited || status == 503)
            .and_then(|a| {
                a.headers()
                    .get("retry-after")?
                    .to_str()
                    .ok()?
                    .trim()
                    .parse()
                    .ok()
            })
            .map(|s: u64| Duration::from_secs(s.min(300)));
        answer
    }

    /// After the last try.
    fn give_up(&self) -> RemoteError {
        if self.limited {
            RemoteError::Busy
        } else {
            RemoteError::Offline
        }
    }

    /// A request that is safe to repeat, with retries.
    fn ask(
        &mut self,
        method: Method,
        url: &str,
        headers: &[(&str, String)],
        body: &[u8],
    ) -> Result<Answer> {
        let mut renewed = false;
        for n in 0.. {
            self.check_stop()?;
            let got =
                self.once(&method, url, headers, body).and_then(|mut r| {
                    let text = |h: &str| {
                        r.headers()
                            .get(h)
                            .and_then(|v| v.to_str().ok())
                            .map(String::from)
                    };
                    let (status, location) =
                        (r.status().as_u16(), text("location"));
                    let body = r
                        .body_mut()
                        .with_config()
                        .limit(64 << 20)
                        .read_to_vec()
                        .map_err(|_| RemoteError::Offline)?;
                    Ok(Answer {
                        status,
                        body,
                        location,
                    })
                });
            match got {
                Ok(a) if a.status == 401 && !renewed => renewed = true,
                Ok(a) if !worth_retrying(a.status, &a.body) => return Ok(a),
                Err(e) if e != RemoteError::Offline => return Err(e),
                Ok(_) | Err(_) if n + 1 >= TRIES => return Err(self.give_up()),
                _ => self.wait(n)?,
            }
        }
        unreachable!()
    }

    /// A request with JSON in both directions.
    fn json<T: for<'d> Deserialize<'d>>(
        &mut self,
        method: Method,
        url: &str,
        body: Option<Value>,
    ) -> Result<T> {
        let (headers, body) = match body {
            Some(v) => (
                vec![(
                    "Content-Type",
                    "application/json; charset=UTF-8".to_string(),
                )],
                v.to_string(),
            ),
            None => (vec![], String::new()),
        };
        let a = self.ask(method, url, &headers, body.as_bytes())?;
        if a.status / 100 != 2 {
            return Err(problem(a.status, &a.body));
        }
        serde_json::from_slice(&a.body).map_err(odd)
    }

    /// A request that is answered with one file.
    fn file(
        &mut self,
        method: Method,
        url: &str,
        body: Option<Value>,
    ) -> Result<RemoteFile> {
        self.json::<Item>(method, url, body).map(Into::into)
    }

    /// All files that match a search, page by page.
    fn list(&mut self, what: &str) -> Result<Vec<RemoteFile>> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Page {
            next_page_token: Option<String>,
            #[serde(default)]
            files: Vec<Item>,
            #[serde(default)]
            incomplete_search: bool,
        }
        let (mut out, mut next) = (vec![], None::<String>);
        loop {
            let fields =
                format!("nextPageToken,incompleteSearch,files({FIELDS})");
            let mut q = vec![
                ("q", what),
                ("pageSize", "1000"),
                ("spaces", "drive"),
                ("fields", &fields),
            ];
            if let Some(t) = &next {
                q.push(("pageToken", t))
            }
            let url = format!("{}/files?{}", self.ep.api, query(&q));
            let p: Page = self.json(Method::GET, &url, None)?;
            // Missing files would look deleted.
            if p.incomplete_search {
                return Err(RemoteError::Other(
                    "Google sent an incomplete list of files".into(),
                ));
            }
            out.extend(p.files.into_iter().map(RemoteFile::from));
            next = p.next_page_token;
            if next.is_none() {
                return Ok(out);
            }
        }
    }

    /// The profile picture, in a size that looks good in the window.
    fn fetch_picture(&self, link: &str) -> Option<Vec<u8>> {
        // The token is for Drive only, so it is not sent along.
        if !link.starts_with("https://") && !link.starts_with(&self.ep.api) {
            return None;
        }
        let larger = link
            .strip_suffix("=s64")
            .map_or(link.to_string(), |l| format!("{l}=s192"));
        let mut r = self
            .agent
            .get(&larger)
            .call()
            .ok()
            .filter(|r| r.status() == 200)?;
        r.body_mut().with_config().limit(2 << 20).read_to_vec().ok()
    }

    /// Asks whose Drive this is and how full it is.
    pub fn about(&mut self) -> Result<About> {
        let fields = "user(displayName,emailAddress,photoLink),\
            storageQuota(limit,usage)";
        let url =
            format!("{}/about?{}", self.ep.api, query(&[("fields", fields)]));
        let v: Value = self.json(Method::GET, &url, None)?;
        let text = |v: &Value| v.as_str().unwrap_or("").to_string();
        let link = text(&v["user"]["photoLink"]);
        if link != self.picture.0 {
            // Only decoration: without it, the first letter of the name is
            // shown.
            self.picture = self
                .fetch_picture(&link)
                .map_or_else(Default::default, |p| (link, Arc::new(p)));
        }
        Ok(About {
            picture: self.picture.1.clone(),
            name: text(&v["user"]["displayName"]),
            email: text(&v["user"]["emailAddress"]),
            used: text(&v["storageQuota"]["usage"]).parse().unwrap_or(0),
            limit: text(&v["storageQuota"]["limit"]).parse().ok(),
        })
    }

    /// Whether the token may be sent there: only to where uploads go anyway.
    fn is_ours(&self, address: &str) -> bool {
        let host = |s: &str| {
            let (kind, rest) = s.split_once("://")?;
            Some((kind.to_string(), rest.split('/').next()?.to_string()))
        };
        host(address).is_some() && host(address) == host(&self.ep.upload)
    }

    /// Sends a file in pieces, and picks up where it stopped if the connection
    /// breaks, or if it was broken off some time ago.
    fn upload(
        &mut self,
        method: Method,
        url: &str,
        mut meta: Value,
        from: &Path,
    ) -> Result<RemoteFile> {
        let mut file = File::open(from).map_err(local)?;
        let info = file.metadata().map_err(local)?;
        let size = info.len();
        let ms = info
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_millis() as i64);
        meta["modifiedTime"] = json!(format_time(ms));
        let headers = [
            (
                "Content-Type",
                "application/json; charset=UTF-8".to_string(),
            ),
            ("X-Upload-Content-Length", size.to_string()),
        ];
        // The same content for the same place, or it is another upload. A small
        // file is quickly sent again.
        let what = (size > CHUNK && !self.md5.is_empty())
            .then(|| format!("{method} {url} {meta} {size} {}", self.md5));
        let unfinished = self.unfinished.clone();
        let forget = || {
            if let Some(w) = &what {
                unfinished.forget(w)
            }
        };
        let mut old = what.as_ref().and_then(|w| unfinished.find(w));
        old = old.filter(|to| self.is_ours(to));
        // Google opens a session for the file and tells us its address. The
        // pieces go there one by one.
        let mut restarts = 0;
        'session: loop {
            // An old one: nobody knows yet what became of it.
            let mut unsure = old.is_some();
            let session = if let Some(to) = old.take() {
                to
            } else {
                let a = self.ask(
                    method.clone(),
                    url,
                    &headers,
                    meta.to_string().as_bytes(),
                )?;
                if a.status != 200 {
                    return Err(problem(a.status, &a.body));
                }
                let to = a.location.ok_or_else(|| odd(()))?;
                if let Some(w) = what.as_ref().filter(|_| self.is_ours(&to)) {
                    unfinished.note(w, &to)
                }
                to
            };
            let (mut at, mut failed, mut lost) = (0u64, 0, unsure);
            loop {
                self.moved.store(at, Relaxed);
                self.check_stop()?;
                let len = (size - at).min(CHUNK);
                let mut piece = vec![0; if lost { 0 } else { len as usize }];
                file.seek(SeekFrom::Start(at)).map_err(local)?;
                file.read_exact(&mut piece).map_err(|_| {
                    RemoteError::Other(
                        "the file changed while it was being uploaded".into(),
                    )
                })?;
                // An empty piece asks how much has arrived.
                let range = if piece.is_empty() {
                    format!("bytes */{size}")
                } else {
                    format!("bytes {at}-{}/{size}", at + len - 1)
                };
                let length = piece.len().to_string();
                let mut piece = Piece {
                    left: &piece,
                    limits: self.limits.clone(),
                    moved: self.moved.clone(),
                    traffic: self.traffic.clone(),
                    stop: self.stop.clone(),
                    cancel: self.cancel.clone(),
                };
                let got = self
                    .once(
                        &Method::PUT,
                        &session,
                        &[("Content-Range", range), ("Content-Length", length)],
                        SendBody::from_reader(&mut piece),
                    )
                    .and_then(|mut r| {
                        let range = r
                            .headers()
                            .get("range")
                            .and_then(|v| v.to_str().ok())
                            .map(String::from);
                        let status = r.status().as_u16();
                        r.body_mut()
                            .read_to_vec()
                            .map(|b| (status, range, b))
                            .map_err(|_| RemoteError::Offline)
                    });
                match got {
                    Ok((200 | 201, _, body)) => {
                        forget();
                        let i: Item =
                            serde_json::from_slice(&body).map_err(odd)?;
                        // It was complete already. This is how the file was
                        // then, and it may have changed since.
                        return if unsure {
                            self.get(&i.id)
                        } else {
                            Ok(i.into())
                        };
                    }
                    // "Go on": Google says how much it has. That can be less
                    // than we sent.
                    Ok((308, range, _)) => {
                        unsure = false;
                        let have = range
                            .and_then(|r| {
                                r.rsplit('-').next()?.parse::<u64>().ok()
                            })
                            .map_or(0, |e| e + 1);
                        if have > size {
                            return Err(odd(have));
                        }
                        if have > at {
                            failed = 0
                        } else {
                            failed += 1
                        }
                        (at, lost) = (have, false);
                        if failed >= TRIES {
                            return Err(self.give_up());
                        }
                    }
                    // The session is gone. Open a new one and start over.
                    Ok((404 | 410, ..)) if restarts < 3 => {
                        forget();
                        restarts += 1;
                        continue 'session;
                    }
                    // The token ran out on the way.
                    Ok((401, ..)) if failed < 2 => failed += 1,
                    Ok((s, _, body)) if !worth_retrying(s, &body) => {
                        forget();
                        if unsure {
                            continue 'session;
                        }
                        return Err(problem(s, &body));
                    }
                    Err(e) if e != RemoteError::Offline => return Err(e),
                    _ => {
                        self.check_stop()?;
                        failed += 1;
                        if failed >= TRIES {
                            return Err(self.give_up());
                        }
                        self.wait(failed)?;
                        lost = true;
                    }
                }
            }
        }
    }
}

impl Google {
    /// Another connection to the same Drive.
    pub fn another(&self, t: &Transfer) -> Google {
        Google {
            account: self.account.clone(),
            ep: self.ep.clone(),
            agent: self.agent.clone(),
            access: self.access.clone(),
            stop: self.stop.clone(),
            moved: t.moved.clone(),
            traffic: self.traffic.clone(),
            limits: self.limits.clone(),
            patience: self.patience,
            limited: false,
            ids: vec![],
            cancel: t.cancel.clone(),
            picture: Default::default(),
            hint: None,
            md5: t.md5.clone(),
            unfinished: self.unfinished.clone(),
        }
    }

    /// Fails if Drive has another version of the file by now. Asked after an
    /// answer has begun: then that answer is still from this version.
    fn still(&mut self, id: &str, md5: &str) -> Result<()> {
        match self.get(id)?.md5.as_deref() {
            Some(m) if m == md5 => Ok(()),
            _ => Err(RemoteError::NotFound),
        }
    }

    /// The file in exactly this version, or `NotFound`. Goes on after what is
    /// in `to`, and tells how much is there each time that changes.
    pub fn version(
        &mut self,
        id: &str,
        md5: &str,
        to: &mut File,
        tell: &mut dyn FnMut(u64),
    ) -> Result<()> {
        self.receive(id, Some(md5), to, tell)
    }

    /// A part of the file in exactly this version, or `NotFound`.
    pub fn piece(
        &mut self,
        id: &str,
        md5: &str,
        from: u64,
        len: u64,
    ) -> Result<Vec<u8>> {
        if len == 0 {
            return Ok(vec![]);
        }
        let url = format!("{}/files/{}?alt=media", self.ep.api, encode(id));
        let range = vec![("Range", format!("bytes={from}-{}", from + len - 1))];
        let mut failed = 0;
        loop {
            self.check_stop()?;
            match self.once(&Method::GET, &url, &range, ()) {
                Err(RemoteError::Offline) => {}
                Err(e) => return Err(e),
                Ok(mut r) => {
                    let status = r.status().as_u16();
                    // One more, to notice an answer that is too long.
                    let body = r
                        .body_mut()
                        .with_config()
                        .limit(len + 1)
                        .read_to_vec()
                        .unwrap_or_default();
                    match status {
                        206 if body.len() as u64 == len => {
                            self.traffic.fetch_add(len, Relaxed);
                            self.still(id, md5)?;
                            return Ok(body);
                        }
                        // Shorter than this version, or the whole file.
                        416 | 200 => return Err(RemoteError::NotFound),
                        // 206: the connection was lost. 401: a new token.
                        206 | 401 => {}
                        s if !worth_retrying(s, &body) => {
                            return Err(problem(s, &body))
                        }
                        _ => {}
                    }
                }
            }
            failed += 1;
            let soon = !self.limited;
            if failed >= if soon { SOON } else { TRIES } {
                return Err(self.give_up());
            }
            self.wait(if soon { 0 } else { failed })?
        }
    }

    /// Gets a file. With a checksum: only this version of it, nothing that was
    /// written is taken back, and without a connection it fails soon.
    fn receive(
        &mut self,
        id: &str,
        md5: Option<&str>,
        to: &mut File,
        tell: &mut dyn FnMut(u64),
    ) -> Result<()> {
        let url = format!("{}/files/{}?alt=media", self.ep.api, encode(id));
        let (mut at, mut failed, mut renewed) =
            (to.metadata().map_err(local)?.len(), 0, false);
        let mut buf = vec![0u8; PIECE];
        self.moved.store(at, Relaxed);
        let begin = at;
        loop {
            self.check_stop()?;
            let headers = if at > 0 {
                vec![("Range", format!("bytes={at}-"))]
            } else {
                vec![]
            };
            let before = at;
            match self.once(&Method::GET, &url, &headers, ()) {
                Err(RemoteError::Offline) => {}
                Err(e) => return Err(e),
                Ok(mut r) => match r.status().as_u16() {
                    s @ (200 | 206) => {
                        if let Some(md5) = md5 {
                            self.still(id, md5)?
                        }
                        // Google ignored the range and sends the file from the
                        // start. Somebody may be reading what is there.
                        let mut skip = 0;
                        if s == 200 {
                            match md5 {
                                Some(_) => skip = at,
                                None => at = 0,
                            }
                        }
                        to.set_len(at).map_err(local)?;
                        to.seek(SeekFrom::Start(at)).map_err(local)?;
                        let want = r
                            .headers()
                            .get("content-length")
                            .and_then(|v| v.to_str().ok()?.parse::<u64>().ok())
                            .map(|n| at - skip + n);
                        let mut body = r.body_mut().as_reader();
                        // Complete only if the promised number of bytes came
                        // in.
                        let whole = loop {
                            self.check_stop()?;
                            let part = self.limits.down.piece();
                            match body.read(&mut buf[..part]) {
                                Ok(0) => break want.is_none_or(|w| w == at),
                                Ok(n) => {
                                    let old = skip.min(n as u64);
                                    skip -= old;
                                    to.write_all(&buf[old as usize..n])
                                        .map_err(local)?;
                                    at += n as u64 - old;
                                    self.moved.store(at, Relaxed);
                                    tell(at);
                                    self.traffic.fetch_add(n as u64, Relaxed);
                                    // What we do not read, Google cannot send:
                                    // this slows down the connection itself.
                                    self.limits
                                        .down
                                        .hold(n, || self.check_stop().is_err());
                                }
                                Err(_) => break false,
                            }
                        };
                        if whole {
                            return Ok(());
                        }
                    }
                    401 if !renewed => {
                        renewed = true;
                        continue;
                    }
                    // There is nothing after the part we have. Start over.
                    416 if md5.is_some() => return Ok(()),
                    416 => at = 0,
                    s => {
                        let body =
                            r.body_mut().read_to_vec().unwrap_or_default();
                        if !worth_retrying(s, &body) {
                            return Err(problem(s, &body));
                        }
                    }
                },
            }
            // As long as something arrives, the tries start counting anew.
            failed = if at > before { 1 } else { failed + 1 };
            let soon = md5.is_some() && at == begin && !self.limited;
            if failed >= if soon { SOON } else { TRIES } {
                return Err(self.give_up());
            }
            self.wait(if soon { 0 } else { failed })?;
        }
    }
}

impl Remote for Google {
    fn helper(&self, t: &Transfer) -> Box<dyn Remote + Send> {
        Box::new(self.another(t))
    }

    fn root_id(&mut self) -> Result<String> {
        #[derive(Deserialize)]
        struct Id {
            id: String,
        }
        let url = format!("{}/files/root?fields=id", self.ep.api);
        self.json::<Id>(Method::GET, &url, None).map(|i| i.id)
    }

    fn start_token(&mut self) -> Result<String> {
        let url = format!("{}/changes/startPageToken", self.ep.api);
        let v: Value = self.json(Method::GET, &url, None)?;
        v["startPageToken"]
            .as_str()
            .map(String::from)
            .ok_or_else(|| odd(()))
    }

    fn list_all(&mut self) -> Result<Vec<RemoteFile>> {
        self.list("trashed = false")
    }

    fn changes(&mut self, token: &str) -> Result<Changes> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Change {
            file_id: Option<String>,
            #[serde(default)]
            removed: bool,
            file: Option<Item>,
        }

        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Page {
            next_page_token: Option<String>,
            new_start_page_token: Option<String>,
            #[serde(default)]
            changes: Vec<Change>,
        }
        let mut out = Changes::default();
        let mut at = token.to_string();
        loop {
            let fields = format!(
                "nextPageToken,newStartPageToken,changes(fileId,removed,\
                    file({FIELDS}))"
            );
            let url = format!(
                "{}/changes?{}",
                self.ep.api,
                query(&[
                    ("pageToken", &at),
                    ("pageSize", "1000"),
                    ("spaces", "drive"),
                    ("includeRemoved", "true"),
                    ("fields", &fields),
                ])
            );
            let a = self.ask(Method::GET, &url, &[], b"")?;
            match a.status {
                200 => {}
                // Not documented for bad tokens. A full listing is always a
                // safe answer.
                400 | 404 | 410 => return Err(RemoteError::TokenExpired),
                s => return Err(problem(s, &a.body)),
            }
            let p: Page = serde_json::from_slice(&a.body).map_err(odd)?;
            for c in p.changes {
                match (c.file, c.file_id) {
                    (Some(f), _) if !c.removed => {
                        // Oldest first: the last word on a file counts.
                        out.removed.retain(|id| *id != f.id);
                        out.updated.retain(|u: &RemoteFile| u.id != f.id);
                        out.updated.push(f.into());
                    }
                    (_, Some(id)) if c.removed => {
                        out.updated.retain(|u| u.id != id);
                        out.removed.push(id);
                    }
                    _ => {}
                }
            }
            match (p.next_page_token, p.new_start_page_token) {
                (Some(n), _) => at = n,
                (None, Some(t)) => {
                    out.token = t;
                    return Ok(out);
                }
                _ => return Err(odd(())),
            }
        }
    }

    fn get(&mut self, id: &str) -> Result<RemoteFile> {
        let url =
            format!("{}/files/{}?fields={FIELDS}", self.ep.api, encode(id));
        self.file(Method::GET, &url, None)
    }

    fn has_children(&mut self, id: &str) -> Result<bool> {
        // The whole list: the first item may be a system file.
        self.list(&format!("'{id}' in parents and trashed = false"))
            .map(|l| l.iter().any(|f| !f.is_system_file()))
    }

    fn download(&mut self, id: &str, to: &mut File) -> Result<()> {
        self.receive(id, None, to, &mut |_| {})
    }

    fn new_id(&mut self) -> Result<String> {
        // Many at a time, or every new file would wait for a request of its
        // own.
        if self.ids.is_empty() {
            let url = format!(
                "{}/files/generateIds?count=100&space=drive",
                self.ep.api
            );
            let v: Value = self.json(Method::GET, &url, None)?;
            self.ids = v["ids"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|i| i.as_str())
                .map(String::from)
                .collect();
        }
        self.ids.pop().ok_or_else(|| odd(()))
    }

    fn create_folder(
        &mut self,
        id: &str,
        parent: &str,
        name: &str,
    ) -> Result<RemoteFile> {
        let url = format!("{}/files?fields={FIELDS}", self.ep.api);
        let folder = json!({
            "id": id,
            "name": name,
            "parents": [parent],
            "mimeType": FOLDER,
        });
        self.file(Method::POST, &url, Some(folder))
    }

    fn create_file(
        &mut self,
        id: &str,
        parent: &str,
        name: &str,
        from: &Path,
    ) -> Result<RemoteFile> {
        let url = format!(
            "{}/files?uploadType=resumable&fields={FIELDS}",
            self.ep.upload
        );
        self.upload(
            Method::POST,
            &url,
            json!({"id": id, "name": name, "parents": [parent]}),
            from,
        )
    }

    fn update_file(&mut self, id: &str, from: &Path) -> Result<RemoteFile> {
        let url = format!(
            "{}/files/{}?uploadType=resumable&fields={FIELDS}",
            self.ep.upload,
            encode(id)
        );
        self.upload(Method::PATCH, &url, json!({}), from)
    }

    fn move_to(
        &mut self,
        id: &str,
        parent: &str,
        name: &str,
    ) -> Result<RemoteFile> {
        let now = self.get(id)?;
        let mut q = vec![("fields", FIELDS)];
        // Drive wants to know the old folder too, or the file would be in both.
        if let Some(old) = now.parent.as_deref().filter(|p| *p != parent) {
            q.extend([("addParents", parent), ("removeParents", old)]);
        }
        let url = format!("{}/files/{}?{}", self.ep.api, encode(id), query(&q));
        self.file(Method::PATCH, &url, Some(json!({"name": name})))
    }

    fn trash(&mut self, id: &str) -> Result<RemoteFile> {
        let url =
            format!("{}/files/{}?fields={FIELDS}", self.ep.api, encode(id));
        self.file(Method::PATCH, &url, Some(json!({"trashed": true})))
    }
}
