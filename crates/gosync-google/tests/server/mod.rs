// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A stand-in for Google on this computer: sign-in and Drive v3, on top of the
//! pretend Drive, with trouble on request.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use gosync_core::pretend::{Fake, Sum};
use gosync_core::{Kind, Remote, RemoteFile};
use gosync_google::Endpoints;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

pub const SCOPE: &str = "https://www.googleapis.com/auth/drive";

/// An upload session.
struct Upload {
    id: String,
    meta: Value,
    new: bool,
    size: u64,
    got: Vec<u8>,
    /// Of a huge one, only the checksum is kept, and how much has come.
    sum: Sum,
    come: u64,
    done: Option<RemoteFile>,
}

#[derive(Default)]
pub struct State {
    /// One in this many requests goes wrong; 0 is never.
    pub trouble: u64,
    pub scope: String,
    pub revoked: bool,
    pub full: bool,
    /// The Drive API is not enabled for the app key.
    pub drive_off: bool,
    /// Refuse everything for this reason, and say how many seconds to wait.
    pub limit: Option<(u16, &'static str, u32)>,
    /// Refuse the tokens of so many requests, even new ones.
    pub deny: u32,
    /// Accept a sign-in token for this many requests, then ask for a new one.
    pub token_uses: u32,
    pub hits: Vec<String>,
    /// Files that nobody has room for, and their size. What is in them comes
    /// from `stuff`.
    pub huge: HashMap<String, u64>,
    /// For the next answers with content: cut it in half, and after that the
    /// file gets this new content.
    pub surprise: Vec<(bool, Option<Vec<u8>>)>,
    /// Send the whole file, whatever part is asked for.
    pub no_parts: bool,
    /// Items on one page of a list. 0: very few, so that there are many pages.
    pub page: usize,
    tokens: HashMap<String, u32>,
    codes: HashMap<String, (String, String)>,
    uploads: HashMap<String, Upload>,
    n: u64,
}

impl State {
    /// As if a week had passed.
    #[allow(dead_code)] // not every test needs it
    pub fn end_uploads(&mut self) {
        self.uploads.clear()
    }
}

#[derive(Clone)]
pub struct Server {
    pub drive: Fake,
    pub state: Arc<Mutex<State>>,
    pub at: String,
}

/// A request, taken apart.
struct Req {
    method: String,
    path: String,
    q: HashMap<String, String>,
    head: HashMap<String, String>,
    body: Vec<u8>,
}

enum Reply {
    Json(u16, Value),
    Bytes(u16, Vec<u8>, Vec<(String, String)>),
    Cut(Vec<u8>),
    /// A huge file, from here on.
    Huge(u64, u64),
    Nothing,
}

/// From this size on, an upload is not kept.
const HUGE: u64 = 1 << 30;

/// What is in a huge file at this place, a multiple of 8. It is different
/// everywhere, so that nothing can be missing or stand at a wrong place.
pub fn stuff(at: u64, buf: &mut [u8]) {
    for (i, b) in buf.chunks_mut(8).enumerate() {
        let n = at / 8 + i as u64;
        let x = (n ^ (n >> 7)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        b.copy_from_slice(&x.to_le_bytes()[..b.len()])
    }
}

/// Calls this with everything in a huge file, from a place on, piece by piece.
/// False: enough.
pub fn all_stuff(from: u64, size: u64, mut f: impl FnMut(&[u8]) -> bool) {
    let mut buf = vec![0; 1 << 20];
    let mut at = from / 8 * 8;
    while at < size {
        stuff(at, &mut buf);
        let end = (size - at).min(buf.len() as u64) as usize;
        let skip = from.saturating_sub(at) as usize;
        if !f(&buf[skip..end]) {
            return;
        }
        at += buf.len() as u64
    }
}

/// Undoes the encoding of URLs.
fn unescape(s: &str) -> String {
    let (b, mut out, mut i) = (s.as_bytes(), vec![], 0);
    while i < b.len() {
        if b[i] == b'%' {
            out.push(u8::from_str_radix(&s[i + 1..i + 3], 16).unwrap());
            i += 3
        } else {
            out.push(b[i]);
            i += 1
        }
    }
    String::from_utf8(out).unwrap()
}

/// The names and values of a query or a form.
pub fn pairs(s: &str) -> HashMap<String, String> {
    s.split('&')
        .filter_map(|p| p.split_once('='))
        .map(|(k, v)| (k.into(), unescape(v)))
        .collect()
}

/// A file as Google describes it.
fn item(f: &RemoteFile) -> Value {
    let mime = match f.kind {
        Kind::Folder => "application/vnd.google-apps.folder",
        Kind::File => "text/plain",
        Kind::Other => "application/vnd.google-apps.document",
    };
    let mut v = json!({
        "id": f.id,
        "name": f.name,
        "mimeType": mime,
        "trashed": f.trashed,
        "modifiedTime": "2026-01-02T03:04:05.678Z",
    });
    if let Some(p) = &f.parent {
        v["parents"] = json!([p])
    }
    if f.kind == Kind::File {
        v["md5Checksum"] = json!(f.md5);
        v["size"] = json!(f.size.to_string())
    }
    v
}

/// A refusal, in Google's form.
fn refuse(status: u16, reason: &str) -> Reply {
    let error = json!({
        "code": status,
        "message": reason,
        "errors": [{"reason": reason}],
    });
    Reply::Json(status, json!({"error": error}))
}

impl Server {
    pub fn start() -> Server {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = format!("http://{}", l.local_addr().unwrap());
        let s = Server {
            drive: Fake::default(),
            state: Default::default(),
            at,
        };
        {
            let mut st = s.state.lock().unwrap();
            st.scope = SCOPE.into();
            st.token_uses = u32::MAX
        }
        let me = s.clone();
        std::thread::spawn(move || {
            for c in l.incoming() {
                let me = me.clone();
                std::thread::spawn(move || me.serve(c.unwrap()));
            }
        });
        s
    }

    pub fn endpoints(&self) -> Endpoints {
        let a = &self.at;
        Endpoints {
            consent: format!("{a}/consent"),
            token: format!("{a}/token"),
            revoke: format!("{a}/revoke"),
            api: format!("{a}/drive/v3"),
            upload: format!("{a}/upload/drive/v3"),
        }
    }

    pub fn code(&self, name: &str, challenge: &str, redirect: &str) {
        self.state
            .lock()
            .unwrap()
            .codes
            .insert(name.into(), (challenge.into(), redirect.into()));
    }

    /// Reads a request, and sends or loses the answer.
    fn serve(&self, c: TcpStream) {
        let mut r = BufReader::new(c.try_clone().unwrap());
        let mut line = String::new();
        if r.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        let mut w = line.split(' ');
        let (method, url) =
            (w.next().unwrap().to_string(), w.next().unwrap().to_string());
        let mut head = HashMap::new();
        loop {
            let mut h = String::new();
            r.read_line(&mut h).unwrap();
            let Some((k, v)) = h.trim_end().split_once(": ") else {
                break;
            };
            head.insert(k.to_lowercase(), v.to_string());
        }
        let mut body = vec![
            0;
            head.get("content-length")
                .map_or(0, |n| n.parse().unwrap())
        ];
        if r.read_exact(&mut body).is_err() {
            return;
        }
        let (path, q) = url.split_once('?').unwrap_or((&url, ""));
        let reply = self.answer(Req {
            method,
            path: path.into(),
            q: pairs(q),
            head,
            body,
        });
        let mut c = c;
        let (status, body, extra, claim) = match reply {
            Reply::Nothing => return,
            Reply::Huge(from, size) => {
                let status = if from == 0 { 200 } else { 206 };
                let head = format!(
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\n\
                        Connection: close\r\n\r\n",
                    size - from
                );
                let mut fine = c.write_all(head.as_bytes()).is_ok();
                all_stuff(from, size, |b| {
                    fine = fine && c.write_all(b).is_ok();
                    if fine {
                        self.drive.d().sent += b.len()
                    }
                    fine
                });
                return;
            }
            Reply::Json(s, v) => {
                let b = v.to_string().into_bytes();
                let n = b.len();
                (s, b, vec![], n)
            }
            Reply::Bytes(s, b, h) => {
                let n = b.len();
                (s, b, h, n)
            }
            Reply::Cut(b) => {
                let n = b.len();
                (200, b[..n / 2].to_vec(), vec![], n)
            }
        };
        let mut h = format!(
            "HTTP/1.1 {status} X\r\nContent-Length: {claim}\r\nConnection: \
                close\r\n"
        );
        for (k, v) in extra {
            h += &format!("{k}: {v}\r\n")
        }
        let _ = c
            .write_all((h + "\r\n").as_bytes())
            .and_then(|()| c.write_all(&body));
    }

    /// Finds the service that a request is for.
    fn answer(&self, r: Req) -> Reply {
        let mut st = self.state.lock().unwrap();
        if r.path.ends_with("/photo") {
            assert!(
                !r.head.contains_key("authorization"),
                "the picture needs no token"
            );
            return Reply::Bytes(200, b"picture".to_vec(), vec![]);
        }
        st.hits.push(format!("{} {}", r.method, r.path));
        if r.path == "/revoke" {
            st.revoked = true;
            return Reply::Json(200, json!({}));
        }
        if r.path == "/token" {
            return self.token(&mut st, &r);
        }
        st.n += 1;
        let bad = st.trouble > 0 && st.n % st.trouble == 0;
        let kind = if bad { st.n / st.trouble % 6 } else { 99 };
        match kind {
            0 => return refuse(503, "backendError"),
            1 => return refuse(403, "userRateLimitExceeded"),
            2 => return Reply::Nothing,
            3 => st.tokens.clear(),
            _ => {}
        }
        let token = r
            .head
            .get("authorization")
            .and_then(|a| a.strip_prefix("Bearer "))
            .unwrap_or("")
            .to_string();
        if st.deny > 0 {
            st.deny -= 1;
            return refuse(401, "authError");
        }
        match st.tokens.get_mut(&token) {
            Some(n) if *n > 0 => *n -= 1,
            _ => return refuse(401, "authError"),
        }
        if let Some((status, why, secs)) = st.limit {
            let Reply::Json(_, v) = refuse(status, why) else {
                unreachable!()
            };
            return Reply::Bytes(
                status,
                v.to_string().into_bytes(),
                vec![("Retry-After".into(), secs.to_string())],
            );
        }
        if st.drive_off {
            return refuse(403, "accessNotConfigured");
        }
        let reply = self.drive(&mut st, &r, kind == 5);
        match (kind, reply) {
            (4, _) => Reply::Nothing, // done, but the answer gets lost
            (5, Reply::Bytes(200, b, _))
                if r.q.get("alt").is_some() && b.len() > 1 =>
            {
                Reply::Cut(b)
            }
            (_, r) => r,
        }
    }

    /// Signing in, and new access tokens.
    fn token(&self, st: &mut State, r: &Req) -> Reply {
        let f = pairs(std::str::from_utf8(&r.body).unwrap());
        let mut v = json!({
            "token_type": "Bearer",
            "expires_in": 3599,
            "scope": st.scope,
        });
        let ok = match f["grant_type"].as_str() {
            "authorization_code" => {
                v["refresh_token"] = json!("refresh-1");
                st.codes.remove(&f["code"]).is_some_and(|(c, back)| {
                    c == URL_SAFE_NO_PAD
                        .encode(Sha256::digest(&f["code_verifier"]))
                        && back == f["redirect_uri"]
                })
            }
            _ => f["refresh_token"] == "refresh-1" && !st.revoked,
        };
        if !ok {
            return Reply::Json(400, json!({"error": "invalid_grant"}));
        }
        st.n += 1;
        let t = format!("access-{}", st.n);
        st.tokens.insert(t.clone(), st.token_uses);
        v["access_token"] = json!(t);
        Reply::Json(200, v)
    }

    /// The Drive API.
    fn drive(&self, st: &mut State, r: &Req, partial: bool) -> Reply {
        let mut d = self.drive.clone();
        if let Some(id) = r.path.strip_prefix("/session/") {
            return self.piece(st, r, id, partial);
        }
        if r.method != "GET" {
            self.drive.d().writes += 1
        }
        let known = |id: &str| self.drive.d().items.contains_key(id);
        if let Some(rest) = r.path.strip_prefix("/upload/drive/v3/files") {
            let meta: Value = serde_json::from_slice(&r.body).unwrap();
            assert!(meta["modifiedTime"].as_str().unwrap().ends_with('Z'));
            if st.full {
                return refuse(403, "storageQuotaExceeded");
            }
            let new = r.method == "POST";
            let id = if new {
                meta["id"].as_str().unwrap().to_string()
            } else {
                rest[1..].to_string()
            };
            if new && known(&id) {
                return refuse(409, "fileIdInUse");
            }
            let s = format!("s{}", st.n);
            let size = r.head["x-upload-content-length"].parse().unwrap();
            st.uploads.insert(
                s.clone(),
                Upload {
                    id,
                    meta,
                    new,
                    size,
                    got: vec![],
                    sum: Sum::default(),
                    come: 0,
                    done: None,
                },
            );
            return Reply::Bytes(
                200,
                vec![],
                vec![("Location".into(), format!("{}/session/{s}", self.at))],
            );
        }
        let path = r.path.strip_prefix("/drive/v3").unwrap();
        let most = |few: usize| if st.page > 0 { st.page } else { few };
        let page = |all: Vec<RemoteFile>| {
            let at: usize =
                r.q.get("pageToken").map_or(0, |t| t.parse().unwrap());
            let end = (at + most(7)).min(all.len());
            let files: Vec<Value> = all[at..end].iter().map(item).collect();
            let mut v = json!({"files": files});
            if end < all.len() {
                v["nextPageToken"] = json!(end.to_string())
            }
            Reply::Json(200, v)
        };
        match (r.method.as_str(), path) {
            ("GET", "/about") => Reply::Json(
                200,
                json!({
                    "user": {
                        "displayName": "Test Person",
                        "emailAddress": "test@example.com",
                        "photoLink": self.endpoints().api + "/photo",
                    },
                    "storageQuota": {"limit": "15000000000", "usage": "123"},
                }),
            ),
            ("GET", "/files/root") => Reply::Json(200, json!({"id": "root"})),
            ("GET", "/files/generateIds") => {
                let n: usize = r.q["count"].parse().unwrap();
                let ids: Vec<String> =
                    (0..n).map(|_| self.drive.d().fresh_id()).collect();
                Reply::Json(200, json!({"ids": ids}))
            }
            ("GET", "/changes/startPageToken") => Reply::Json(
                200,
                json!({"startPageToken": d.start_token().unwrap()}),
            ),
            ("GET", "/files") => {
                let q = &r.q["q"];
                let live = self.drive.d().live();
                if q == "trashed = false" {
                    return page(live);
                }
                let id =
                    q.strip_prefix('\'').unwrap().split('\'').next().unwrap();
                page(
                    live.into_iter()
                        .filter(|f| f.parent.as_deref() == Some(id))
                        .collect(),
                )
            }
            ("GET", "/changes") => {
                let Some((a, b)) =
                    r.q["pageToken"].split_once(',').and_then(|(a, b)| {
                        Some((
                            a.parse::<usize>().ok()?,
                            b.parse::<usize>().ok()?,
                        ))
                    })
                else {
                    return refuse(400, "invalid");
                };
                let d = self.drive.d();
                let end = (a + most(5)).min(d.log.len());
                let change = |id: &String| {
                    let f = d.items.get(id)?.0.clone();
                    let file = item(&RemoteFile {
                        trashed: d.in_trash(id),
                        ..f
                    });
                    Some(json!({"fileId": id, "removed": false, "file": file}))
                };
                let mut list: Vec<Value> =
                    d.log[a..end].iter().filter_map(change).collect();
                let last = end == d.log.len();
                if last {
                    list.extend(
                        d.removed[b..]
                            .iter()
                            .map(|id| json!({"fileId": id, "removed": true})),
                    )
                }
                let key = if last {
                    "newStartPageToken"
                } else {
                    "nextPageToken"
                };
                let b = if last { d.removed.len() } else { b };
                Reply::Json(
                    200,
                    json!({"changes": list, key: format!("{end},{b}")}),
                )
            }
            ("POST", "/files") => {
                let m: Value = serde_json::from_slice(&r.body).unwrap();
                let id = m["id"].as_str().unwrap();
                if known(id) {
                    return refuse(409, "fileIdInUse");
                }
                Reply::Json(
                    200,
                    item(&self.drive.d().put(
                        id,
                        m["parents"][0].as_str().unwrap(),
                        m["name"].as_str().unwrap(),
                        Kind::Folder,
                        b"",
                    )),
                )
            }
            (m, p) => {
                let id = p.strip_prefix("/files/").unwrap();
                if !known(id) {
                    return refuse(404, "notFound");
                }
                if m == "PATCH" {
                    let b: Value = serde_json::from_slice(&r.body).unwrap();
                    if b["trashed"] == true {
                        return Reply::Json(
                            200,
                            item(&self.drive.d().trash_it(id)),
                        );
                    }
                    let mut d = self.drive.d();
                    let old = d.items[id].0.parent.clone().unwrap();
                    if let Some(x) = r.q.get("removeParents") {
                        assert_eq!(*x, old)
                    }
                    let to = r.q.get("addParents").cloned().unwrap_or(old);
                    return Reply::Json(
                        200,
                        item(&d.mv(id, &to, b["name"].as_str().unwrap())),
                    );
                }
                if r.q.get("alt").is_none() {
                    return Reply::Json(200, item(&d.get(id).unwrap()));
                }
                let part = r.head.get("range").filter(|_| !st.no_parts);
                let part = part.map(|x| {
                    let x = x.strip_prefix("bytes=").unwrap();
                    let (a, b) = x.split_once('-').unwrap();
                    (a.parse::<usize>().unwrap(), b.parse::<usize>().ok())
                });
                let from = part.map(|p| p.0);
                if let Some(size) = st.huge.get(id) {
                    return Reply::Huge(from.unwrap_or(0) as u64, *size);
                }
                let data = self.drive.d().items[id].1.clone();
                self.drive.d().sent +=
                    data.len().saturating_sub(from.unwrap_or(0));
                if !st.surprise.is_empty() {
                    let (cut, new) = st.surprise.remove(0);
                    if let Some(new) = new {
                        self.drive.d().edit(id, &new);
                    }
                    if cut {
                        return Reply::Cut(data);
                    }
                }
                match part {
                    Some((a, _)) if a >= data.len() => {
                        refuse(416, "requestedRangeNotSatisfiable")
                    }
                    Some((a, b)) => {
                        let end = b.map_or(data.len(), |b| b + 1);
                        let end = end.min(data.len());
                        Reply::Bytes(206, data[a..end].to_vec(), vec![])
                    }
                    None => Reply::Bytes(200, data, vec![]),
                }
            }
        }
    }

    /// One piece of an upload.
    fn piece(&self, st: &mut State, r: &Req, s: &str, partial: bool) -> Reply {
        let Some(u) = st.uploads.get_mut(s) else {
            return refuse(404, "notFound");
        };
        let range = r.head["content-range"].strip_prefix("bytes ").unwrap();
        let (span, total) = range.split_once('/').unwrap();
        assert_eq!(total.parse::<u64>().unwrap(), u.size);
        if let Some(f) = &u.done {
            return Reply::Json(200, item(f));
        }
        if span != "*" {
            let (a, b) = span
                .split_once('-')
                .map(|(a, b)| {
                    (a.parse::<u64>().unwrap(), b.parse::<u64>().unwrap())
                })
                .unwrap();
            assert_eq!(
                (a, b + 1 - a),
                (u.come, r.body.len() as u64),
                "pieces must follow each other"
            );
            assert!(b + 1 == u.size || r.body.len() % 262_144 == 0);
            let take = if partial {
                r.body.len() / 2 / 262_144 * 262_144
            } else {
                r.body.len()
            };
            u.come += take as u64;
            if u.size < HUGE {
                u.got.extend(&r.body[..take]);
            } else {
                u.sum.add(&r.body[..take])
            }
        }
        if u.come == u.size {
            let mut d = self.drive.d();
            let mut f = if u.new {
                d.put(
                    &u.id,
                    u.meta["parents"][0].as_str().unwrap(),
                    u.meta["name"].as_str().unwrap(),
                    Kind::File,
                    &u.got,
                )
            } else {
                d.edit(&u.id, &u.got)
            };
            if u.size >= HUGE {
                let sum = u.sum.text();
                let own = &mut d.items.get_mut(&u.id).unwrap().0;
                (own.size, own.md5) = (u.size, Some(sum));
                f = own.clone()
            }
            u.done = Some(f.clone());
            return Reply::Json(200, item(&f));
        }
        let h = if u.come == 0 {
            vec![]
        } else {
            vec![("Range".into(), format!("bytes=0-{}", u.come - 1))]
        };
        Reply::Bytes(308, vec![], h)
    }
}
