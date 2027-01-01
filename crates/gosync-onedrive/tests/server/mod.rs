// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A stand-in for Microsoft on this computer: sign-in and the OneDrive part of
//! Graph, on top of the pretend drive, with trouble on request.

use base64::{
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    Engine as _,
};
use gosync_core::pretend::Fake;
use gosync_core::{Kind, Remote, RemoteFile};
use gosync_google::text::{decode, format_time, parse_time};
use gosync_onedrive::Endpoints;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

pub const SCOPES: &str = "Files.ReadWrite offline_access User.Read";

/// An upload session.
struct Upload {
    /// The folder and the name of something new, or the ID of what is there.
    to: Result<(String, String), String>,
    modified_ms: i64,
    size: Option<u64>,
    got: Vec<u8>,
}

#[derive(Default)]
pub struct State {
    /// One in this many requests goes wrong; 0 is never.
    pub trouble: u64,
    pub scope: String,
    pub revoked: bool,
    pub full: bool,
    /// Refuse everything: the status, and how many seconds to wait.
    pub limit: Option<(u16, u32)>,
    /// Accept an access token for this many requests, then ask for a new one.
    pub token_uses: u32,
    pub hits: Vec<String>,
    /// The next answers with content come cut in half, and after that the file
    /// gets this new content.
    pub surprise: Vec<(bool, Option<Vec<u8>>)>,
    /// The checksum is missing in all lists.
    pub no_sums: bool,
    /// The token for changes is too old.
    pub resync: bool,
    /// The newest one: only this is good.
    pub refresh: String,
    /// The older ones are good too, as with the real Microsoft.
    pub old_tokens: bool,
    /// Items on one page of a list. 0: very few, so that there are many pages.
    pub page: usize,
    /// What is uploaded into the first session, before it ends: another file
    /// with that name.
    pub rival: Option<(String, String)>,
    tokens: HashMap<String, u32>,
    codes: HashMap<String, (String, String)>,
    uploads: HashMap<String, Upload>,
    /// Where contents are: good for one request.
    links: HashMap<String, String>,
    pages: HashMap<String, (Vec<Value>, String)>,
    n: u64,
}

impl State {
    /// As if some days had passed.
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
    Cut(u16, Vec<u8>),
    Nothing,
}

/// The names and values of a query or a form.
pub fn pairs(s: &str) -> HashMap<String, String> {
    s.split('&')
        .filter_map(|p| p.split_once('='))
        .map(|(k, v)| (k.into(), decode(v)))
        .collect()
}

/// A refusal, in the form of Graph.
fn refuse(status: u16, code: &str) -> Reply {
    Reply::Json(
        status,
        json!({"error": {"code": code, "message": format!("about {code}")}}),
    )
}

fn base64(hex: &str) -> String {
    let b: Vec<u8> = (0..hex.len() / 2)
        .map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap())
        .collect();
    STANDARD.encode(b)
}

/// Changes with the content.
fn tag(f: &RemoteFile) -> String {
    format!("\"c:{}:{:?},{}\"", f.id, f.md5, f.modified_ms)
}

/// An item as Microsoft describes it.
fn item(f: &RemoteFile) -> Value {
    let mut v = json!({
        "id": f.id,
        "name": f.name,
        "size": f.size,
        "cTag": tag(f),
        "fileSystemInfo": {"lastModifiedDateTime": format_time(f.modified_ms)},
    });
    if let Some(p) = &f.parent {
        v["parentReference"] = json!({"id": p, "driveId": "d", "path": "/x"})
    }
    match f.kind {
        Kind::Folder => v["folder"] = json!({"childCount": 1}),
        Kind::Other => v["package"] = json!({"type": "oneNote"}),
        Kind::File => {
            let sum = base64(f.md5.as_ref().unwrap());
            v["file"] = json!({"hashes": {"quickXorHash": sum}})
        }
    }
    v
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
        s.drive.d().like_onedrive = true;
        {
            let mut st = s.state.lock().unwrap();
            st.scope = SCOPES.into();
            st.refresh = "refresh-0".into();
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
            api: format!("{a}/v1.0"),
        }
    }

    pub fn code(&self, name: &str, challenge: &str, redirect: &str) {
        let mut st = self.state.lock().unwrap();
        st.codes
            .insert(name.into(), (challenge.into(), redirect.into()));
    }

    /// Reads a request, and sends or loses the answer.
    fn serve(&self, mut c: TcpStream) {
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
        let length = head.get("content-length");
        let mut body = vec![0; length.map_or(0, |n| n.parse().unwrap())];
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
        let (status, body, extra, claim) = match reply {
            Reply::Nothing => return,
            Reply::Json(s, v) => {
                let b = v.to_string().into_bytes();
                let n = b.len();
                (s, b, vec![], n)
            }
            Reply::Bytes(s, b, h) => {
                let n = b.len();
                (s, b, h, n)
            }
            Reply::Cut(s, b) => {
                let n = b.len();
                (s, b[..n / 2].to_vec(), vec![], n)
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
        st.hits.push(format!("{} {}", r.method, r.path));
        if r.path == "/token" {
            return self.token(&mut st, &r);
        }
        st.n += 1;
        let bad = st.trouble > 0 && st.n % st.trouble == 0;
        let kind = if bad { st.n / st.trouble % 7 } else { 99 };
        match kind {
            0 => return refuse(503, "serviceNotAvailable"),
            1 => return refuse(429, "activityLimitReached"),
            2 => return Reply::Nothing,
            3 => st.tokens.clear(),
            _ => {}
        }
        if let Some((status, secs)) = st.limit {
            return Reply::Bytes(
                status,
                b"{}".to_vec(),
                vec![("Retry-After".into(), secs.to_string())],
            );
        }
        let has_token = r.head.contains_key("authorization");
        let reply = if let Some(api) = r.path.strip_prefix("/v1.0") {
            let token = r
                .head
                .get("authorization")
                .and_then(|a| a.strip_prefix("Bearer "))
                .unwrap_or("");
            match st.tokens.get_mut(token) {
                Some(n) if *n > 0 => *n -= 1,
                _ => return refuse(401, "InvalidAuthenticationToken"),
            }
            self.graph(&mut st, &r, api)
        } else if let Some(id) = r.path.strip_prefix("/up/") {
            assert!(!has_token, "the token is for Graph only");
            self.piece(&mut st, &r, id, kind == 5)
        } else if let Some(link) = r.path.strip_prefix("/dl/") {
            assert!(!has_token, "the token is for Graph only");
            self.content(&mut st, &r, link, kind == 6)
        } else {
            refuse(404, "nobody")
        };
        // Done, but the answer gets lost.
        if kind == 4 {
            Reply::Nothing
        } else {
            reply
        }
    }

    /// Signing in, and new access tokens. Each time there is a new refresh
    /// token, and the old one is worth nothing any more.
    fn token(&self, st: &mut State, r: &Req) -> Reply {
        let f = pairs(std::str::from_utf8(&r.body).unwrap());
        let ok = match f["grant_type"].as_str() {
            "authorization_code" => {
                st.codes.remove(&f["code"]).is_some_and(|(c, back)| {
                    c == URL_SAFE_NO_PAD
                        .encode(Sha256::digest(&f["code_verifier"]))
                        && back == f["redirect_uri"]
                })
            }
            _ => {
                (f["refresh_token"] == st.refresh || st.old_tokens)
                    && !st.revoked
            }
        };
        if !ok {
            return Reply::Json(400, json!({"error": "invalid_grant"}));
        }
        st.n += 1;
        let t = format!("access-{}", st.n);
        st.refresh = format!("refresh-{}", st.n);
        st.tokens.insert(t.clone(), st.token_uses);
        Reply::Json(
            200,
            json!({
                "token_type": "Bearer",
                "expires_in": 3599,
                "scope": st.scope,
                "access_token": t,
                "refresh_token": st.refresh,
            }),
        )
    }

    /// An item that is not in the recycle bin.
    fn live(&self, id: &str) -> Option<RemoteFile> {
        let d = self.drive.d();
        if id == "root" || !d.items.contains_key(id) || d.in_trash(id) {
            return None;
        }
        Some(d.items[id].0.clone())
    }

    fn named(&self, parent: &str, name: &str) -> Option<RemoteFile> {
        let name = name.to_lowercase();
        let all = self.drive.d().live();
        all.into_iter().find(|f| {
            f.parent.as_deref() == Some(parent) && f.name.to_lowercase() == name
        })
    }

    /// Some items of a list, and where the next ones are.
    fn page(&self, st: &mut State, all: Vec<Value>, end: String) -> Reply {
        let mut all = all;
        let most = if st.page > 0 { st.page } else { 4 };
        let rest = if all.len() > most {
            all.split_off(most)
        } else {
            vec![]
        };
        let mut v = json!({"value": all});
        if rest.is_empty() {
            if !end.is_empty() {
                v["@odata.deltaLink"] = json!(end)
            }
        } else {
            st.n += 1;
            let name = format!("page-{}", st.n);
            v["@odata.nextLink"] =
                json!(format!("{}/v1.0/more?page={name}", self.at));
            st.pages.insert(name, (rest, end));
        }
        Reply::Json(200, v)
    }

    fn graph(&self, st: &mut State, r: &Req, path: &str) -> Reply {
        let mut d = self.drive.clone();
        let body: Value = serde_json::from_slice(&r.body).unwrap_or_default();
        if r.method != "GET" {
            d.d().writes += 1
        }
        match path {
            "/me" => {
                return Reply::Json(
                    200,
                    json!({
                        "displayName": "John Doe",
                        "mail": null,
                        "userPrincipalName": "john@example.org",
                    }),
                )
            }
            "/me/photo/$value" => {
                return Reply::Bytes(200, b"picture".to_vec(), vec![])
            }
            "/me/drive" => {
                return Reply::Json(
                    200,
                    json!({"quota": {"used": 123, "total": 5_000_000_000u64}}),
                )
            }
            "/me/drive/root" => return Reply::Json(200, json!({"id": "root"})),
            "/more" => {
                // Asked for again after a lost answer, so it stays.
                let (all, end) = st.pages[&r.q["page"]].clone();
                return self.page(st, all, end);
            }
            "/me/drive/root/delta" => return self.delta(st, r),
            _ => {}
        }
        let rest = path.strip_prefix("/me/drive/items/").unwrap();
        // "ID", "ID/what", "ID:/NAME:" or "ID:/NAME:/what"
        let (place, what) = match rest.split_once(":/") {
            Some((parent, rest)) => {
                let (name, what) = rest.split_once(':').unwrap();
                (Ok((decode(parent), decode(name))), what)
            }
            None => {
                let (id, what) = rest
                    .find('/')
                    .map_or((rest, ""), |i| (&rest[..i], &rest[i..]));
                (Err(decode(id)), what)
            }
        };
        let found = match &place {
            Ok((parent, name)) => self.named(parent, name),
            Err(id) => self.live(id),
        };
        if let (Some(f), Some(want)) = (&found, r.head.get("if-match")) {
            if *want != tag(f) {
                return refuse(412, "resourceModified");
            }
        }
        let home = match &place {
            Ok((parent, _)) => parent.clone(),
            Err(id) => id.clone(),
        };
        let home_is_there = home == "root" || self.live(&home).is_some();
        match (r.method.as_str(), what) {
            ("GET", "") => match found {
                Some(f) => Reply::Json(200, item(&f)),
                None => refuse(404, "itemNotFound"),
            },
            ("GET", "/children") => {
                let all = d.d().live();
                let all = all
                    .iter()
                    .filter(|f| f.parent.as_ref() == Some(&home))
                    .map(item)
                    .collect();
                self.page(st, all, String::new())
            }
            ("GET", "/content") => {
                let Some(f) = found else {
                    return refuse(404, "itemNotFound");
                };
                st.n += 1;
                let link = format!("{}", st.n);
                st.links.insert(link.clone(), f.id);
                let to = format!("{}/dl/{link}", self.at);
                Reply::Bytes(302, vec![], vec![("Location".into(), to)])
            }
            ("DELETE", "") => match found {
                Some(f) => {
                    d.d().trash_it(&f.id);
                    Reply::Bytes(204, vec![], vec![])
                }
                None => refuse(404, "itemNotFound"),
            },
            ("PATCH", "") => {
                let Some(f) = found else {
                    return refuse(404, "itemNotFound");
                };
                let to = body["parentReference"]["id"].as_str().unwrap();
                let name = body["name"].as_str().unwrap();
                if self.named(to, name).is_some_and(|o| o.id != f.id) {
                    return refuse(409, "nameAlreadyExists");
                }
                let f = d.d().mv(&f.id, to, name);
                Reply::Json(200, item(&f))
            }
            _ if !home_is_there => refuse(404, "itemNotFound"),
            ("POST", "/children") => {
                assert_eq!(body["@microsoft.graph.conflictBehavior"], "fail");
                let name = body["name"].as_str().unwrap();
                match d.create_folder("", &home, name) {
                    Ok(f) => Reply::Json(201, item(&f)),
                    Err(_) => refuse(409, "nameAlreadyExists"),
                }
            }
            ("PUT", "/content") => {
                assert!(r.body.is_empty(), "only empty files come like this");
                let how = r.q["@microsoft.graph.conflictBehavior"].as_str();
                match (&place, found) {
                    (Ok(_), Some(_)) if how == "fail" => {
                        refuse(409, "nameAlreadyExists")
                    }
                    (Ok((parent, name)), _) => {
                        let id = d.d().add(parent, name, "");
                        Reply::Json(201, item(&self.live(&id).unwrap()))
                    }
                    (Err(id), _) => {
                        Reply::Json(200, item(&d.d().edit(id, b"")))
                    }
                }
            }
            ("POST", "/createUploadSession") => {
                let i = &body["item"];
                if st.full {
                    return refuse(507, "quotaLimitReached");
                }
                let how = i["@microsoft.graph.conflictBehavior"].as_str();
                if place.is_ok() && found.is_some() && how == Some("fail") {
                    return refuse(409, "nameAlreadyExists");
                }
                let date = i["fileSystemInfo"]["lastModifiedDateTime"].as_str();
                st.n += 1;
                let id = format!("{}", st.n);
                st.uploads.insert(
                    id.clone(),
                    Upload {
                        to: place,
                        modified_ms: parse_time(date.unwrap()).unwrap(),
                        size: None,
                        got: vec![],
                    },
                );
                let to = format!("{}/up/{id}", self.at);
                Reply::Json(200, json!({"uploadUrl": to}))
            }
            _ => panic!("{} {path}", r.method),
        }
    }

    /// All items, or what changed after a token.
    fn delta(&self, st: &mut State, r: &Req) -> Reply {
        let mut d = self.drive.clone();
        let end = format!(
            "{}/v1.0/me/drive/root/delta?token={}",
            self.at,
            d.start_token().unwrap()
        );
        let root = json!({"id": "root", "name": "root", "root": {},
            "folder": {}});
        let mut all = vec![root];
        let mut add = |f: &RemoteFile| {
            let mut v = item(f);
            if f.trashed {
                // No more than that.
                v = json!({"id": f.id, "deleted": {"state": "deleted"}})
            } else if st.no_sums && f.kind == Kind::File {
                v["file"] = json!({"mimeType": "text/plain"})
            }
            // Some come twice, and the first one is out of date.
            if all.len() % 3 == 0 {
                let mut old = v.clone();
                old["name"] = json!("an old name");
                old["deleted"] = json!({});
                all.push(old)
            }
            all.push(v)
        };
        match r.q.get("token").map(String::as_str) {
            Some("latest") => {}
            None => {
                st.resync = false;
                d.d().live().iter().for_each(&mut add)
            }
            Some(_) if st.resync => return refuse(410, "resyncRequired"),
            Some(t) => {
                let c = d.changes(t).unwrap();
                c.updated.iter().for_each(&mut add);
                for id in c.removed {
                    all.push(json!({"id": id, "deleted": {}}))
                }
            }
        }
        self.page(st, all, end)
    }

    /// A piece of an upload, or the question how much is there.
    fn piece(&self, st: &mut State, r: &Req, id: &str, half: bool) -> Reply {
        let go_on = |u: &Upload, status| {
            let next = json!([format!("{}-", u.got.len())]);
            Reply::Json(status, json!({"nextExpectedRanges": next}))
        };
        let rival = st.rival.take();
        let Some(u) = st.uploads.get_mut(id) else {
            return refuse(404, "itemNotFound");
        };
        if r.method == "GET" {
            return go_on(u, 200);
        }
        let range = r.head["content-range"].strip_prefix("bytes ").unwrap();
        let (range, size) = range.split_once('/').unwrap();
        let (from, to) = range.split_once('-').unwrap();
        let (from, to): (usize, usize) =
            (from.parse().unwrap(), to.parse().unwrap());
        let size: usize = size.parse().unwrap();
        assert_eq!(u.size.replace(size as u64).unwrap_or(size as u64), {
            size as u64
        });
        assert_eq!(to + 1 - from, r.body.len());
        assert!(to + 1 == size || r.body.len() % (320 * 1024) == 0);
        if from != u.got.len() {
            return refuse(416, "invalidRange");
        }
        let n = if half { r.body.len() / 2 } else { r.body.len() };
        u.got.extend(&r.body[..n]);
        if u.got.len() < size {
            return go_on(u, 202);
        }
        let u = st.uploads.remove(id).unwrap();
        let mut d = self.drive.d();
        d.writes += 1;
        if let Some((name, text)) = rival {
            d.add("root", &name, &text);
        }
        let id = match u.to {
            Ok((parent, name)) => {
                drop(d);
                if self.named(&parent, &name).is_some() {
                    return refuse(409, "nameAlreadyExists");
                }
                d = self.drive.d();
                let id = d.fresh_id();
                d.put(&id, &parent, &name, Kind::File, &u.got);
                id
            }
            Err(id) => {
                d.edit(&id, &u.got);
                id
            }
        };
        let f = &mut d.items.get_mut(&id).unwrap().0;
        f.modified_ms = u.modified_ms;
        Reply::Json(201, item(f))
    }

    /// What is in a file.
    fn content(&self, st: &mut State, r: &Req, link: &str, cut: bool) -> Reply {
        let Some(id) = st.links.remove(link) else {
            return refuse(403, "the address is too old");
        };
        let mut d = self.drive.d();
        let all = d.items[&id].1.clone();
        let (mut cut, mut new) = (cut, None);
        if !st.surprise.is_empty() {
            let s = st.surprise.remove(0);
            (cut, new) = (cut || s.0, s.1)
        }
        if let Some(text) = new {
            d.edit(&id, &text);
        }
        let (status, part) = match r.head.get("range") {
            None => (200, all),
            Some(range) => {
                let (a, b) = range
                    .strip_prefix("bytes=")
                    .and_then(|t| t.split_once('-'))
                    .unwrap();
                let a: usize = a.parse().unwrap();
                if a >= all.len() {
                    return refuse(416, "invalidRange");
                }
                let b = b.parse().map_or(all.len(), |b: usize| b + 1);
                (206, all[a..b.min(all.len())].to_vec())
            }
        };
        d.sent += part.len();
        if cut && part.len() > 1 {
            Reply::Cut(status, part)
        } else {
            Reply::Bytes(status, part, vec![])
        }
    }
}
