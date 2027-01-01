// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! `Remote` for OneDrive.

use crate::auth::{ask_token, Account, TokenError};
use crate::Endpoints;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use gosync_core::remote::{
    Changes, Kind, Remote, RemoteError, RemoteFile, Result, Transfer,
};
use gosync_core::sum::{self, SumKind};
use gosync_google::brake::{Limits, PIECE};
use gosync_google::text::{encode, format_time, parse_time};
use gosync_google::unfinished::Unfinished;
use gosync_google::About;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, UNIX_EPOCH};
use ureq::http::{self, Method};
use ureq::{AsSendBody, SendBody};

/// What we want to know about each item. Microsoft sends nothing else.
const FIELDS: &str = "id,name,parentReference,folder,file,package,remoteItem,\
    size,fileSystemInfo,deleted,root,cTag";
/// Microsoft wants multiples of 320 KiB, and recommends 5 to 10 MiB.
const CHUNK: u64 = 10 * 1024 * 1024;
/// After so many failures in a row a request is given up.
const TRIES: u32 = 6;
/// The same while a program waits for the first byte.
const SOON: u32 = 2;
/// For so long after looking at an item, it must still be as it was then.
const FRESH: Duration = Duration::from_secs(60);

/// An item as Microsoft describes it.
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Item {
    id: String,
    name: String,
    parent_reference: Parent,
    folder: Option<Value>,
    file: Option<Content>,
    /// OneNote: looks like a folder, but is none.
    package: Option<Value>,
    /// Something that belongs to somebody else.
    remote_item: Option<Value>,
    size: u64,
    file_system_info: Dates,
    deleted: Option<Value>,
    root: Option<Value>,
    c_tag: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Parent {
    id: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Content {
    hashes: Hashes,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Hashes {
    quick_xor_hash: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Dates {
    last_modified_date_time: Option<String>,
}

impl Item {
    /// A plain file whose checksum is missing. Sometimes a list does not have
    /// it, but the item itself does.
    fn lacks_sum(&self) -> bool {
        self.kind() == Kind::File && self.size > 0 && self.sum().is_none()
    }

    fn kind(&self) -> Kind {
        if self.package.is_some() || self.remote_item.is_some() {
            Kind::Other
        } else if self.folder.is_some() {
            Kind::Folder
        } else if self.file.is_some() {
            Kind::File
        } else {
            Kind::Other
        }
    }

    fn sum(&self) -> Option<String> {
        let text = self.file.as_ref()?.hashes.quick_xor_hash.as_ref();
        match text {
            Some(t) => {
                let b = STANDARD.decode(t).ok().filter(|b| b.len() == 20)?;
                Some(sum::hex(&b))
            }
            // There is nothing to be wrong about.
            None if self.size == 0 => {
                Some(sum::of_data(b"", SumKind::QuickXor).sum)
            }
            None => None,
        }
    }
}

impl From<Item> for RemoteFile {
    fn from(i: Item) -> RemoteFile {
        let kind = i.kind();
        RemoteFile {
            md5: i.sum().filter(|_| kind == Kind::File),
            kind,
            size: if kind == Kind::File { i.size } else { 0 },
            modified_ms: i
                .file_system_info
                .last_modified_date_time
                .as_deref()
                .and_then(parse_time)
                .unwrap_or(0),
            trashed: i.deleted.is_some(),
            parent: i.parent_reference.id,
            id: i.id,
            name: i.name,
        }
    }
}

/// What came back from a request.
struct Answer {
    status: u16,
    body: Vec<u8>,
    /// Where the content of a file is.
    location: Option<String>,
}

/// How an item was when it was looked at, and when that was. With it, a request
/// is refused if the item is another one by now.
type Seen = HashMap<String, (RemoteFile, Option<String>, Instant)>;

/// Tells whoever keeps the sign-in that there is a new token for it.
pub type Renewed = Arc<dyn Fn(&Account) + Send + Sync>;

/// The sign-in, shared by all connections.
struct Login {
    account: Account,
    /// The current token and when it ends. It lasts about an hour.
    access: Option<(String, Instant)>,
}

/// A connection to OneDrive.
pub struct OneDrive {
    login: Arc<Mutex<Login>>,
    /// Microsoft gives a new refresh token each time. Without the newest one,
    /// the user would have to sign in again some day.
    pub renewed: Option<Renewed>,
    ep: Endpoints,
    agent: ureq::Agent,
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
    /// The last answer was "too many requests".
    limited: bool,
    /// How long Microsoft wants us to wait.
    hint: Option<Duration>,
    /// Breaks off this connection only.
    cancel: Arc<AtomicBool>,
    /// The profile picture. None: not asked for yet.
    picture: Option<Arc<Vec<u8>>>,
    /// See `Transfer::md5`.
    sum: String,
    seen: Arc<Mutex<Seen>>,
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

/// For answers that are not what Microsoft promises.
fn odd(_: impl std::fmt::Debug) -> RemoteError {
    RemoteError::Other(
        "Microsoft sent an answer that GoSync does not understand".into(),
    )
}

/// Trouble with a file on this computer.
fn local(e: std::io::Error) -> RemoteError {
    RemoteError::Other(e.to_string())
}

/// Microsoft's own word for what went wrong, and its explanation.
fn reason(body: &[u8]) -> (String, String) {
    let v: Value = serde_json::from_slice(body).unwrap_or_default();
    let s = |v: &Value| v.as_str().unwrap_or("").to_string();
    (s(&v["error"]["code"]), s(&v["error"]["message"]))
}

/// Whether the same request can work in a moment. That includes 401: whether
/// the sign-in has ended is only known from asking for a new token.
fn worth_retrying(status: u16) -> bool {
    matches!(status, 401 | 408 | 423 | 429)
        || status >= 500 && !matches!(status, 501 | 507)
}

/// Turns a refusal into words for the user.
fn problem(status: u16, body: &[u8]) -> RemoteError {
    let (why, message) = reason(body);
    match (status, why.as_str()) {
        (507, _) | (_, "quotaLimitReached") => {
            RemoteError::Other("your OneDrive is full".into())
        }
        (404, _) => RemoteError::NotFound,
        (409, _) => RemoteError::AlreadyExists,
        (412, _) => RemoteError::Changed,
        (401, _) => RemoteError::SignedOut,
        (403, _) => RemoteError::Other(
            "OneDrive does not allow this. Maybe the account is locked, or the \
                file is"
                .into(),
        ),
        _ if message.is_empty() => RemoteError::Other(format!(
            "Microsoft answered with error {status}"
        )),
        _ => RemoteError::Other(format!("Microsoft says: {message}")),
    }
}

/// Why OneDrive does not take this name, if it does not.
fn bad_name(name: &str) -> Option<String> {
    const FORBIDDEN: &[char] = &['"', '*', ':', '<', '>', '?', '/', '\\', '|'];
    const TAKEN: &[&str] = &["con", "prn", "aux", "nul", ".lock"];
    let low = name.to_lowercase();
    let numbered = |p: &str| {
        low.strip_prefix(p)
            .is_some_and(|r| r.len() == 1 && r.as_bytes()[0].is_ascii_digit())
    };
    let why = if let Some(c) = name.chars().find(|c| FORBIDDEN.contains(c)) {
        format!("with \"{c}\"")
    } else if name.chars().any(char::is_control) {
        "with a line break or a similar character".into()
    } else if name.starts_with(' ') || name.ends_with([' ', '.']) {
        "with a space at one end, or a dot at the last place".into()
    } else if TAKEN.contains(&low.as_str())
        || numbered("com")
        || numbered("lpt")
        || low.starts_with("~$")
        || low.contains("_vti_")
    {
        "like this, which Windows uses itself".into()
    } else if name.encode_utf16().count() > 255 {
        "with more than 255 characters".into()
    } else {
        return None;
    };
    Some(format!(
        "OneDrive allows no name {why}. Please rename it to sync it"
    ))
}

/// The same as a result.
fn check_name(name: &str) -> Result<()> {
    bad_name(name).map_or(Ok(()), |why| Err(RemoteError::Other(why)))
}

/// An address, up to the first "/" of its path.
fn host(address: &str) -> Option<(&str, &str)> {
    let (kind, rest) = address.split_once("://")?;
    Some((kind, rest.split(['/', '?']).next()?))
}

/// The checksum that was noted, and the date behind it if there is one: then
/// only that tells the versions apart.
fn is_version(f: &RemoteFile, noted: &str) -> bool {
    !f.trashed
        && f.md5.as_deref().is_some_and(|m| sum::same(m, noted))
        && noted
            .split_once('~')
            .is_none_or(|(_, at)| format!("{:x}", f.modified_ms) == at)
}

impl OneDrive {
    /// Does not connect yet. The first request does.
    pub fn new(account: Account, ep: Endpoints) -> OneDrive {
        OneDrive {
            login: Arc::new(Mutex::new(Login {
                account,
                access: None,
            })),
            renewed: None,
            ep,
            agent: gosync_google::agent(),
            stop: Default::default(),
            moved: Default::default(),
            traffic: Default::default(),
            limits: Default::default(),
            patience: Duration::from_secs(1),
            limited: false,
            hint: None,
            cancel: Default::default(),
            picture: None,
            sum: String::new(),
            seen: Default::default(),
            unfinished: Default::default(),
        }
    }

    /// Another connection to the same drive.
    pub fn another(&self, t: &Transfer) -> OneDrive {
        OneDrive {
            login: self.login.clone(),
            renewed: self.renewed.clone(),
            ep: self.ep.clone(),
            agent: self.agent.clone(),
            stop: self.stop.clone(),
            moved: t.moved.clone(),
            traffic: self.traffic.clone(),
            limits: self.limits.clone(),
            patience: self.patience,
            limited: false,
            hint: None,
            cancel: t.cancel.clone(),
            picture: None,
            sum: t.md5.clone(),
            seen: self.seen.clone(),
            unfinished: self.unfinished.clone(),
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

    /// The access token, renewed if it has run out. All connections share it,
    /// and only one of them asks for a new one.
    fn token(&mut self) -> Result<String> {
        let mut l = self.login.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((t, until)) = &l.access {
            if Instant::now() < *until {
                return Ok(t.clone());
            }
        }
        let t = ask_token(
            &self.agent,
            &self.ep,
            &[
                ("client_id", l.account.app.0.as_str()),
                ("grant_type", "refresh_token"),
                ("refresh_token", &l.account.refresh_token),
            ],
        )
        .map_err(|e| match e {
            TokenError::Offline => RemoteError::Offline,
            TokenError::SignedOut => RemoteError::SignedOut,
            TokenError::Other(s) => RemoteError::Other(s),
        })?;
        if let Some(new) =
            t.refresh_token.filter(|n| *n != l.account.refresh_token)
        {
            l.account.refresh_token = new;
            if let Some(tell) = &self.renewed {
                tell(&l.account)
            }
        }
        // A minute early, so that it does not run out on the way.
        let life = Duration::from_secs(t.expires_in.saturating_sub(60));
        l.access = Some((t.access_token.clone(), Instant::now() + life));
        Ok(t.access_token)
    }

    /// One request, without retries. A lost connection is `Offline`. Only
    /// Graph itself gets the token: the addresses for contents work without
    /// it, and nobody else has to know it.
    fn once(
        &mut self,
        method: &Method,
        url: &str,
        headers: &[(&str, String)],
        body: impl AsSendBody,
    ) -> Result<http::Response<ureq::Body>> {
        let ours = host(url).is_some()
            && host(url) == host(&self.ep.api)
            && url.starts_with(&self.ep.api);
        let mut r = http::Request::builder().method(method.clone()).uri(url);
        let mut used = None;
        if ours {
            let token = self.token()?;
            r = r.header("Authorization", format!("Bearer {token}"));
            used = Some(token)
        }
        for (k, v) in headers {
            r = r.header(*k, v)
        }
        let bodyless = matches!(*method, Method::GET | Method::DELETE);
        let sent = if bodyless {
            self.agent.run(r.body(()).map_err(odd)?)
        } else {
            self.agent.run(r.body(body).map_err(odd)?)
        };
        let answer = sent.map_err(|_| RemoteError::Offline);
        let status = answer.as_ref().map_or(0, |a| a.status().as_u16());
        self.limited = status == 429;
        if let Some(used) = used.filter(|_| status == 401) {
            // The next try asks for a new token, if nobody else has done so.
            let mut l = self.login.lock().unwrap_or_else(|e| e.into_inner());
            if l.access.as_ref().is_some_and(|a| a.0 == used) {
                l.access = None
            }
        }
        self.hint = answer
            .as_ref()
            .ok()
            .filter(|_| matches!(status, 429 | 503))
            .and_then(|a| {
                let text = a.headers().get("retry-after")?.to_str().ok()?;
                text.trim().parse().ok()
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
                    let location = r
                        .headers()
                        .get("location")
                        .and_then(|v| v.to_str().ok())
                        .map(String::from);
                    let status = r.status().as_u16();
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
                Ok(a) if !worth_retrying(a.status) => return Ok(a),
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
        headers: &[(&str, String)],
        body: Option<Value>,
    ) -> Result<T> {
        let mut headers = headers.to_vec();
        if body.is_some() {
            headers.push(("Content-Type", "application/json".into()))
        }
        let body = body.map_or(String::new(), |b| b.to_string());
        let a = self.ask(method, url, &headers, body.as_bytes())?;
        if a.status / 100 != 2 {
            return Err(problem(a.status, &a.body));
        }
        serde_json::from_slice(&a.body).map_err(odd)
    }

    fn get_json<T: for<'d> Deserialize<'d>>(&mut self, url: &str) -> Result<T> {
        self.json(Method::GET, url, &[], None)
    }

    /// The address of an item, or of the top folder.
    fn item(&self, id: &str) -> String {
        format!("{}/me/drive/items/{}", self.ep.api, encode(id))
    }

    /// The address of something by its name.
    fn child(&self, parent: &str, name: &str) -> String {
        format!("{}:/{}:", self.item(parent), encode(name))
    }

    /// Takes note of how an item is right now.
    fn saw(&self, i: Item) -> RemoteFile {
        let tag = i.c_tag.clone();
        let f = RemoteFile::from(i);
        let mut seen = self.seen.lock().unwrap();
        if seen.len() > 1000 {
            seen.retain(|_, s| s.2.elapsed() < FRESH)
        }
        seen.insert(f.id.clone(), (f.clone(), tag, Instant::now()));
        f
    }

    /// The header that makes a request fail if the item changed since it was
    /// looked at, and how it was then.
    #[allow(clippy::type_complexity)]
    fn as_seen(
        &self,
        id: &str,
    ) -> (Vec<(&'static str, String)>, Option<RemoteFile>) {
        let seen = self.seen.lock().unwrap().remove(id);
        match seen.filter(|s| s.2.elapsed() < FRESH) {
            Some((f, tag, _)) => {
                (tag.map(|t| ("If-Match", t)).into_iter().collect(), Some(f))
            }
            None => (vec![], None),
        }
    }

    /// An answer with an item. If it has no checksum, the item is asked for
    /// once more: that usually helps.
    fn whole(&mut self, i: Item) -> Result<RemoteFile> {
        if i.lacks_sum() {
            self.get(&i.id)
        } else {
            Ok(i.into())
        }
    }

    /// Follows the list of changes from this address to its end. Calls `f` with
    /// every item, and returns the address for the next time.
    fn follow(
        &mut self,
        from: &str,
        mut f: impl FnMut(Item),
    ) -> Result<String> {
        #[derive(Deserialize)]
        struct Page {
            #[serde(rename = "@odata.nextLink")]
            next: Option<String>,
            #[serde(rename = "@odata.deltaLink")]
            end: Option<String>,
            #[serde(default)]
            value: Vec<Item>,
        }
        let mut at = from.to_string();
        loop {
            // An address from the record or from an answer. The token goes
            // along, so it must lead to nobody else.
            if !at.starts_with(&format!("{}/", self.ep.api)) {
                return Err(RemoteError::TokenExpired);
            }
            let a = self.ask(Method::GET, &at, &[], b"")?;
            match a.status {
                200 => {}
                // Too old, or damaged. A full listing is always a safe answer.
                400 | 404 | 410 => return Err(RemoteError::TokenExpired),
                s => return Err(problem(s, &a.body)),
            }
            let p: Page = serde_json::from_slice(&a.body).map_err(odd)?;
            p.value.into_iter().for_each(&mut f);
            match (p.next, p.end) {
                (Some(n), _) => at = n,
                (None, Some(end)) => return Ok(end),
                _ => return Err(odd(())),
            }
        }
    }

    fn delta(&self, more: &str) -> String {
        format!("{}/me/drive/root/delta?$select={FIELDS}{more}", self.ep.api)
    }

    /// Everything that the list of changes has from there on.
    fn news(&mut self, from: &str) -> Result<Changes> {
        // The same item can come several times: the last word counts.
        let mut last: HashMap<String, Item> = HashMap::new();
        let token = self.follow(from, |i| {
            last.insert(i.id.clone(), i);
        })?;
        let mut out = Changes {
            token,
            ..Default::default()
        };
        for (id, i) in last {
            // The top folder is no item in it.
            if i.root.is_some() {
            } else if i.deleted.is_some() {
                out.removed.push(id)
            } else if i.lacks_sum() {
                match self.get(&id) {
                    Ok(f) => out.updated.push(f),
                    Err(RemoteError::NotFound) => out.removed.push(id),
                    Err(e) => return Err(e),
                }
            } else {
                out.updated.push(i.into())
            }
        }
        out.updated.sort_by(|a, b| a.id.cmp(&b.id));
        out.removed.sort();
        Ok(out)
    }

    /// Asks whose drive this is and how full it is.
    pub fn about(&mut self) -> Result<About> {
        let url = format!("{}/me/drive?$select=quota,owner", self.ep.api);
        let d: Value = self.get_json(&url)?;
        let url = format!(
            "{}/me?$select=displayName,mail,userPrincipalName",
            self.ep.api
        );
        let me: Value = self.get_json(&url)?;
        let text = |v: &Value| v.as_str().unwrap_or("").to_string();
        let email = [&me["mail"], &me["userPrincipalName"]]
            .into_iter()
            .map(text)
            .find(|t| !t.is_empty());
        if self.picture.is_none() {
            // Only decoration: without it, the first letter of the name is
            // shown.
            let url = format!("{}/me/photo/$value", self.ep.api);
            let got = self.ask(Method::GET, &url, &[], b"").ok();
            let got = got.filter(|a| a.status == 200 && a.body.len() < 2 << 20);
            self.picture = Some(Arc::new(got.map_or(vec![], |a| a.body)))
        }
        Ok(About {
            picture: self.picture.clone().unwrap_or_default(),
            name: text(&me["displayName"]),
            email: email.unwrap_or_default(),
            used: d["quota"]["used"].as_u64().unwrap_or(0),
            limit: d["quota"]["total"].as_u64().filter(|t| *t > 0),
        })
    }

    /// Whether an address for contents may be used.
    fn is_safe(&self, address: &str) -> bool {
        address.starts_with("https://")
            || host(address).is_some() && host(address) == host(&self.ep.api)
    }

    /// Where the content of a file is, for some minutes.
    fn content(&mut self, id: &str) -> Result<String> {
        let url = format!("{}/content", self.item(id));
        let a = self.ask(Method::GET, &url, &[], b"")?;
        match (a.status, a.location) {
            (302, Some(to)) if self.is_safe(&to) => Ok(to),
            (200..=399, _) => Err(odd(())),
            (s, _) => Err(problem(s, &a.body)),
        }
    }

    /// How much of an upload has arrived. None: it is not there any more.
    fn arrived(&mut self, session: &str) -> Result<Option<u64>> {
        let a = self.ask(Method::GET, session, &[], b"")?;
        match a.status {
            200 => next_byte(&a.body).map(Some).ok_or_else(|| odd(())),
            400..=499 => Ok(None),
            s => Err(problem(s, &a.body)),
        }
    }

    /// Sends a file in pieces, and picks up where it stopped if the connection
    /// breaks, or if it was broken off some time ago. `place` is the address
    /// without "/createUploadSession".
    fn upload(
        &mut self,
        place: &str,
        headers: &[(&'static str, String)],
        mut meta: Value,
        from: &Path,
    ) -> Result<RemoteFile> {
        let mut file = File::open(from).map_err(local)?;
        let info = file.metadata().map_err(local)?;
        let size = info.len();
        if size == 0 {
            return self.upload_nothing(place, headers, &meta);
        }
        let ms = info
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_millis() as i64);
        meta["fileSystemInfo"] =
            json!({"lastModifiedDateTime": format_time(ms)});
        // The same content for the same place, or it is another upload. A small
        // file is quickly sent again.
        let what = (size > CHUNK && !self.sum.is_empty()).then(|| {
            format!("onedrive {place} {headers:?} {meta} {size} {}", self.sum)
        });
        let unfinished = self.unfinished.clone();
        let forget = || {
            if let Some(w) = &what {
                unfinished.forget(w)
            }
        };
        let mut old = what.as_ref().and_then(|w| unfinished.find(w));
        old = old.filter(|to| self.is_safe(to));
        let mut restarts = 0;
        'session: loop {
            let mut at = 0;
            let session = match old.take() {
                Some(to) => match self.arrived(&to)? {
                    Some(n) if n < size => {
                        at = n;
                        to
                    }
                    _ => {
                        forget();
                        continue 'session;
                    }
                },
                None => {
                    let v: Value = self.json(
                        Method::POST,
                        &format!("{place}/createUploadSession"),
                        headers,
                        Some(json!({"item": meta})),
                    )?;
                    let to = v["uploadUrl"].as_str().ok_or_else(|| odd(()))?;
                    if !self.is_safe(to) {
                        return Err(odd(()));
                    }
                    if let Some(w) = &what {
                        unfinished.note(w, to)
                    }
                    to.to_string()
                }
            };
            let mut failed = 0;
            loop {
                self.moved.store(at, Relaxed);
                self.check_stop()?;
                let len = (size - at).min(CHUNK);
                let mut piece = vec![0; len as usize];
                file.seek(SeekFrom::Start(at)).map_err(local)?;
                file.read_exact(&mut piece).map_err(|_| {
                    RemoteError::Other(
                        "the file changed while it was being uploaded".into(),
                    )
                })?;
                let range = format!("bytes {at}-{}/{size}", at + len - 1);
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
                        &[
                            ("Content-Range", range),
                            ("Content-Length", len.to_string()),
                        ],
                        SendBody::from_reader(&mut piece),
                    )
                    .and_then(|mut r| {
                        let status = r.status().as_u16();
                        r.body_mut()
                            .read_to_vec()
                            .map(|b| (status, b))
                            .map_err(|_| RemoteError::Offline)
                    });
                let lost = match got {
                    Ok((200 | 201, body)) => {
                        forget();
                        let i: Item =
                            serde_json::from_slice(&body).map_err(odd)?;
                        return self.whole(i);
                    }
                    // "Go on": Microsoft says what comes next. That can be less
                    // than we sent.
                    Ok((202, body)) => {
                        let have = next_byte(&body)
                            .filter(|n| *n <= size)
                            .ok_or_else(|| odd(()))?;
                        if have > at {
                            failed = 0
                        } else {
                            failed += 1
                        }
                        at = have;
                        false
                    }
                    // It has this piece already, or the session is gone.
                    Ok((404 | 410 | 416, _)) => {
                        failed += 1;
                        true
                    }
                    Ok((s, body)) if !worth_retrying(s) => {
                        forget();
                        return Err(problem(s, &body));
                    }
                    Err(e) if e != RemoteError::Offline => return Err(e),
                    _ => {
                        self.check_stop()?;
                        failed += 1;
                        true
                    }
                };
                if failed >= TRIES {
                    return Err(self.give_up());
                }
                if lost {
                    self.wait(failed)?;
                    match self.arrived(&session)? {
                        Some(n) if n < size => at = n,
                        // Complete, and only the answer got lost, or it was
                        // thrown away. A new session says which: it is refused
                        // if the file is there.
                        _ if restarts < 3 => {
                            forget();
                            restarts += 1;
                            continue 'session;
                        }
                        _ => return Err(self.give_up()),
                    }
                }
            }
        }
    }

    /// An upload in pieces needs at least one byte.
    fn upload_nothing(
        &mut self,
        place: &str,
        headers: &[(&'static str, String)],
        meta: &Value,
    ) -> Result<RemoteFile> {
        let how = meta["@microsoft.graph.conflictBehavior"]
            .as_str()
            .unwrap_or("fail");
        let url =
            format!("{place}/content?@microsoft.graph.conflictBehavior={how}");
        let mut headers = headers.to_vec();
        headers.push(("Content-Type", "application/octet-stream".into()));
        let a = self.ask(Method::PUT, &url, &headers, b"")?;
        if a.status / 100 != 2 {
            return Err(problem(a.status, &a.body));
        }
        let i: Item = serde_json::from_slice(&a.body).map_err(odd)?;
        self.whole(i)
    }

    /// What is in the way of this name: the same one in other letters would be
    /// refused each time.
    fn in_the_way(&mut self, parent: &str, name: &str) -> Result<RemoteFile> {
        let url = format!("{}?$select={FIELDS}", self.child(parent, name));
        let i: Item = self.get_json(&url)?;
        if i.name != name {
            return Err(RemoteError::Other(format!(
                "OneDrive has \"{}\" there already, and takes both names for \
                    the same. Please rename one of them",
                i.name
            )));
        }
        self.whole(i)
    }

    /// Fails if the drive has another version of the file by now.
    fn still(&mut self, id: &str, noted: &str) -> Result<()> {
        if is_version(&self.get(id)?, noted) {
            Ok(())
        } else {
            Err(RemoteError::NotFound)
        }
    }

    /// The file in exactly this version, or `NotFound`. Goes on after what is
    /// in `to`, and tells how much is there each time that changes.
    pub fn version(
        &mut self,
        id: &str,
        noted: &str,
        to: &mut File,
        tell: &mut dyn FnMut(u64),
    ) -> Result<()> {
        self.receive(id, Some(noted), to, tell)
    }

    /// A part of the file in exactly this version, or `NotFound`.
    pub fn piece(
        &mut self,
        id: &str,
        noted: &str,
        from: u64,
        len: u64,
    ) -> Result<Vec<u8>> {
        if len == 0 {
            return Ok(vec![]);
        }
        let range = vec![("Range", format!("bytes={from}-{}", from + len - 1))];
        let mut failed = 0;
        loop {
            self.check_stop()?;
            let got = self
                .content_once(id)
                .and_then(|url| self.once(&Method::GET, &url, &range, ()));
            match got {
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
                            self.still(id, noted)?;
                            return Ok(body);
                        }
                        // All of it was asked for.
                        200 if from == 0 && body.len() as u64 == len => {
                            self.traffic.fetch_add(len, Relaxed);
                            self.still(id, noted)?;
                            return Ok(body);
                        }
                        // Shorter than this version, or the whole file.
                        416 | 200 => return Err(RemoteError::NotFound),
                        // The address is only good for some minutes.
                        206 | 401 | 403 | 404 => {}
                        s if !worth_retrying(s) => {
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

    /// The same as `content`, but without a second try.
    fn content_once(&mut self, id: &str) -> Result<String> {
        let url = format!("{}/content", self.item(id));
        let mut r = self.once(&Method::GET, &url, &[], ())?;
        let status = r.status().as_u16();
        let to = r
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .map(String::from);
        match to {
            Some(to) if status == 302 && self.is_safe(&to) => Ok(to),
            _ if status < 400 => Err(odd(())),
            _ if worth_retrying(status) => Err(RemoteError::Offline),
            _ => {
                let body = r.body_mut().read_to_vec().unwrap_or_default();
                Err(problem(status, &body))
            }
        }
    }

    /// Gets a file. With a checksum: only this version of it, nothing that was
    /// written is taken back, and without a connection it fails soon.
    fn receive(
        &mut self,
        id: &str,
        noted: Option<&str>,
        to: &mut File,
        tell: &mut dyn FnMut(u64),
    ) -> Result<()> {
        let (mut at, mut failed) = (to.metadata().map_err(local)?.len(), 0);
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
            // A new address each time: the old one may have run out.
            let url = if noted.is_some() {
                self.content_once(id)
            } else {
                self.content(id)
            };
            let got =
                url.and_then(|url| self.once(&Method::GET, &url, &headers, ()));
            match got {
                Err(RemoteError::Offline) => {}
                Err(e) => return Err(e),
                Ok(mut r) => match r.status().as_u16() {
                    s @ (200 | 206) => {
                        if let Some(noted) = noted {
                            self.still(id, noted)?
                        }
                        // The range was ignored, and the file comes from the
                        // start. Somebody may be reading what is there.
                        let mut skip = 0;
                        if s == 200 {
                            match noted {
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
                            .map(|n| (at + n).saturating_sub(skip));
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
                                    // What we do not read, nobody can send:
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
                    // There is nothing after the part we have. Start over.
                    416 if noted.is_some() => return Ok(()),
                    416 => at = 0,
                    // The address ran out on the way.
                    401 | 403 | 404 => {}
                    s => {
                        let body =
                            r.body_mut().read_to_vec().unwrap_or_default();
                        if !worth_retrying(s) {
                            return Err(problem(s, &body));
                        }
                    }
                },
            }
            // As long as something arrives, the tries start counting anew.
            failed = if at > before { 1 } else { failed + 1 };
            let soon = noted.is_some() && at == begin && !self.limited;
            if failed >= if soon { SOON } else { TRIES } {
                return Err(self.give_up());
            }
            self.wait(if soon { 0 } else { failed })?;
        }
    }
}

/// The first byte that is still missing in an upload. They come in order, so
/// what is behind a gap does not count.
fn next_byte(body: &[u8]) -> Option<u64> {
    let v: Value = serde_json::from_slice(body).ok()?;
    let first = v["nextExpectedRanges"].as_array()?.first()?;
    first.as_str()?.split('-').next()?.parse().ok()
}

impl Remote for OneDrive {
    fn sums(&self) -> SumKind {
        SumKind::QuickXor
    }

    fn helper(&self, t: &Transfer) -> Box<dyn Remote + Send> {
        Box::new(self.another(t))
    }

    fn root_id(&mut self) -> Result<String> {
        #[derive(Deserialize)]
        struct Id {
            id: String,
        }
        let url = format!("{}/me/drive/root?$select=id", self.ep.api);
        self.get_json::<Id>(&url).map(|i| i.id)
    }

    fn start_token(&mut self) -> Result<String> {
        let url = self.delta("&token=latest");
        self.follow(&url, |_| {})
    }

    fn list_all(&mut self) -> Result<Vec<RemoteFile>> {
        let url = self.delta("");
        self.news(&url).map(|c| c.updated)
    }

    fn changes(&mut self, token: &str) -> Result<Changes> {
        self.news(token)
    }

    fn get(&mut self, id: &str) -> Result<RemoteFile> {
        if id.is_empty() {
            return Err(RemoteError::NotFound);
        }
        let url = format!("{}?$select={FIELDS}", self.item(id));
        let i: Item = self.get_json(&url)?;
        Ok(self.saw(i))
    }

    fn has_children(&mut self, id: &str) -> Result<bool> {
        #[derive(Deserialize)]
        struct Page {
            #[serde(rename = "@odata.nextLink")]
            next: Option<String>,
            #[serde(default)]
            value: Vec<Item>,
        }
        let mut at =
            format!("{}/children?$select={FIELDS}&$top=200", self.item(id));
        loop {
            if !at.starts_with(&format!("{}/", self.ep.api)) {
                return Err(odd(()));
            }
            let p: Page = self.get_json(&at)?;
            let mut all = p.value.into_iter().map(RemoteFile::from);
            // The first one may be a system file.
            if all.any(|f| !f.is_system_file()) {
                return Ok(true);
            }
            match p.next {
                Some(n) => at = n,
                None => return Ok(false),
            }
        }
    }

    fn download(&mut self, id: &str, to: &mut File) -> Result<()> {
        self.receive(id, None, to, &mut |_| {})
    }

    /// OneDrive chooses the ID itself.
    fn new_id(&mut self) -> Result<String> {
        Ok(String::new())
    }

    fn made(
        &mut self,
        _id: &str,
        parent: &str,
        name: &str,
    ) -> Result<RemoteFile> {
        self.in_the_way(parent, name)
    }

    fn create_folder(
        &mut self,
        _id: &str,
        parent: &str,
        name: &str,
    ) -> Result<RemoteFile> {
        check_name(name)?;
        let url = format!("{}/children", self.item(parent));
        let folder = json!({
            "name": name,
            "folder": {},
            "@microsoft.graph.conflictBehavior": "fail",
        });
        self.json::<Item>(Method::POST, &url, &[], Some(folder))
            .map(Into::into)
    }

    fn create_file(
        &mut self,
        _id: &str,
        parent: &str,
        name: &str,
        from: &Path,
    ) -> Result<RemoteFile> {
        check_name(name)?;
        let place = self.child(parent, name);
        let meta = json!({
            "@microsoft.graph.conflictBehavior": "fail",
            "name": name,
        });
        self.upload(&place, &[], meta, from)
    }

    fn update_file(&mut self, id: &str, from: &Path) -> Result<RemoteFile> {
        let (headers, _) = self.as_seen(id);
        let meta = json!({"@microsoft.graph.conflictBehavior": "replace"});
        self.upload(&self.item(id), &headers, meta, from)
    }

    fn move_to(
        &mut self,
        id: &str,
        parent: &str,
        name: &str,
    ) -> Result<RemoteFile> {
        check_name(name)?;
        let to = json!({"name": name, "parentReference": {"id": parent}});
        let url = self.item(id);
        match self.json::<Item>(Method::PATCH, &url, &[], Some(to)) {
            Ok(i) => self.whole(i),
            Err(RemoteError::AlreadyExists) => {
                self.in_the_way(parent, name)?;
                Err(RemoteError::AlreadyExists)
            }
            Err(e) => Err(e),
        }
    }

    /// To the recycle bin of OneDrive.
    fn trash(&mut self, id: &str) -> Result<RemoteFile> {
        let (headers, seen) = self.as_seen(id);
        let f = match seen {
            Some(f) => f,
            None => self.get(id)?,
        };
        let a = self.ask(Method::DELETE, &self.item(id), &headers, b"")?;
        match a.status {
            // 404: an earlier try did get through.
            200..=299 | 404 => Ok(RemoteFile { trashed: true, ..f }),
            s => Err(problem(s, &a.body)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_that_onedrive_refuses() {
        for bad in [
            "a:b", "a?", "x/y", " a", "a ", "a.", "CON", "com1", "~$a.docx",
            "a\nb",
        ] {
            assert!(bad_name(bad).is_some(), "{bad:?}")
        }
        for good in ["a", ".config", "a#b%c", "comma", "com10", "Ähm é", "a~b"]
        {
            assert!(bad_name(good).is_none(), "{good:?}")
        }
        assert!(bad_name(&"x".repeat(256)).is_some());
    }

    #[test]
    fn items_are_understood() {
        let read = |t: &str| {
            RemoteFile::from(serde_json::from_str::<Item>(t).unwrap())
        };
        let f = read(
            r#"{"id": "A!1", "name": "a", "size": 3, "parentReference":
                {"id": "A!0", "driveId": "a"}, "file": {"hashes":
                {"quickXorHash": "YRDDGAAAAAAAAAAAAwAAAAAAAAA="}},
                "fileSystemInfo":
                {"lastModifiedDateTime": "2026-12-23T10:11:12.345Z"}}"#,
        );
        assert_eq!(
            f.md5.as_deref(),
            Some("6110c31800000000000000000300000000000000")
        );
        assert_eq!((f.kind, f.size), (Kind::File, 3));
        assert_eq!(f.parent.as_deref(), Some("A!0"));
        assert_eq!(f.modified_ms % 1000, 345);
        // An empty file needs no checksum from there.
        let f = read(r#"{"id": "1", "name": "a", "file": {}}"#);
        assert_eq!(f.md5, Some("0".repeat(40)));
        let f = read(r#"{"id": "1", "name": "a", "file": {}, "size": 1}"#);
        assert_eq!(f.md5, None);
        // A notebook of OneNote.
        let f = read(r#"{"id": "1", "name": "a", "package": {}, "size": 9}"#);
        assert_eq!((f.kind, f.md5), (Kind::Other, None));
    }
}
