// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The Google part against a server on this computer that acts like Google,
//! including its faults.

mod server;

use gosync_core::{
    Action, Engine, Kind, Mode, Options, Remote, RemoteError, SyncError,
};
use gosync_google::{
    auth, sign_in, About, Account, ClientKey, Google, SignInError,
};
use server::{pairs, Server};
use std::fs;
use std::io::{Read, Seek, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};

fn key() -> ClientKey {
    ClientKey {
        id: "abc.apps.googleusercontent.com".into(),
        secret: Some("s".into()),
    }
}

fn drive(s: &Server) -> Google {
    let mut g = Google::new(
        Account {
            key: key(),
            refresh_token: "refresh-1".into(),
        },
        s.endpoints(),
    );
    g.patience = Duration::from_millis(1);
    g
}

fn visit(back: &str, args: &str) -> String {
    let mut c =
        TcpStream::connect(back.strip_prefix("http://").unwrap()).unwrap();
    write!(c, "GET /?{args} HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
    let mut t = String::new();
    c.read_to_string(&mut t).unwrap();
    t
}

/// Plays the browser: gets the address GoSync opens and answers as Google
/// would.
fn browser(
    s: &Server,
    answer: impl Fn(&str, &str) -> String + Send + 'static,
) -> Result<Account, SignInError> {
    let me = s.clone();
    sign_in(
        &key(),
        &s.endpoints(),
        move |url| {
            let q = pairs(url.split_once('?').unwrap().1);
            assert_eq!(
                (
                    q["scope"].as_str(),
                    q["code_challenge_method"].as_str(),
                    q["response_type"].as_str()
                ),
                (server::SCOPE, "S256", "code")
            );
            assert!(q["redirect_uri"].starts_with("http://127.0.0.1:"));
            std::thread::spawn(move || {
                me.code("good", &q["code_challenge"], &q["redirect_uri"]);
                assert!(visit(&q["redirect_uri"], "code=evil&state=wrong")
                    .contains("404"));
                let real = answer(&q["state"], "good");
                assert!(visit(&q["redirect_uri"], &real).contains("200"));
                // loading the page again, also after the sign-in is over
                std::thread::sleep(std::time::Duration::from_millis(300));
                assert!(visit(&q["redirect_uri"], &real).contains("200"));
            });
        },
        &AtomicBool::new(false),
    )
}

#[test]
fn signing_in() {
    let s = Server::start();
    let a = browser(&s, |state, code| {
        format!("state={state}&code={code}&scope=x")
    })
    .unwrap();
    assert!(
        !format!("{a:?}").contains("refresh-1"),
        "tokens must not get into logs"
    );
    let mut g = Google::new(a.clone(), s.endpoints());
    assert_eq!(
        g.about().unwrap(),
        About {
            picture: b"picture".to_vec().into(),
            name: "Test Person".into(),
            email: "test@example.com".into(),
            used: 123,
            limit: Some(15_000_000_000)
        }
    );
    assert!(auth::sign_out(&a, &s.endpoints()));
    assert_eq!(
        Google::new(a, s.endpoints()).root_id(),
        Err(RemoteError::SignedOut)
    );
}

#[test]
fn not_signing_in() {
    let s = Server::start();
    assert_eq!(
        browser(&s, |state, _| format!("error=access_denied&state={state}")),
        Err(SignInError::Declined)
    );
    assert!(matches!(
        browser(&s, |state, _| format!("code=stolen&state={state}")),
        Err(SignInError::Other(_))
    ));
    s.state.lock().unwrap().scope = "email".into();
    assert_eq!(
        browser(&s, |state, code| format!("code={code}&state={state}")),
        Err(SignInError::NoDriveAccess)
    );
    assert_eq!(
        sign_in(&key(), &s.endpoints(), |_| {}, &AtomicBool::new(true)),
        Err(SignInError::Cancelled)
    );
}

#[test]
fn an_old_tab_gets_an_explanation() {
    let s = Server::start();
    let (send, recv) = std::sync::mpsc::channel();
    let r = sign_in(
        &key(),
        &s.endpoints(),
        |url| send.send(pairs(url.split_once('?').unwrap().1)).unwrap(),
        &AtomicBool::new(true),
    );
    assert_eq!(r, Err(SignInError::Cancelled));
    let q = recv.recv().unwrap();
    assert!(
        visit(&q["redirect_uri"], &format!("state={}&code=x", q["state"]))
            .contains("out of date")
    );
}

#[test]
fn drive_not_switched_on() {
    let s = Server::start();
    let a = browser(&s, |state, code| format!("state={state}&code={code}"))
        .unwrap();
    s.state.lock().unwrap().drive_off = true;
    let mut g = Google::new(a, s.endpoints());
    assert_eq!(
        g.about(),
        Err(RemoteError::Other(gosync_google::DRIVE_OFF.into()))
    );
    s.state.lock().unwrap().drive_off = false;
    assert!(g.about().is_ok());
    let page = |id: &str| {
        ClientKey {
            id: id.into(),
            secret: None,
        }
        .drive_page()
    };
    let numbered = page("123-ab.apps.googleusercontent.com");
    assert!(numbered.ends_with("?project=123"));
    assert!(page("x&y-ab.apps.googleusercontent.com")
        .ends_with("drive.googleapis.com"));
}

#[test]
fn key_files() {
    let k = ClientKey::parse(
        r#"{"installed": {
            "client_id": "a.apps.googleusercontent.com",
            "project_id": "p",
            "client_secret": "x"
        }}"#,
    )
    .unwrap();
    assert_eq!(
        (k.id.as_str(), k.secret.as_deref()),
        ("a.apps.googleusercontent.com", Some("x"))
    );
    assert_eq!(
        ClientKey::parse(" a.apps.googleusercontent.com\n")
            .unwrap()
            .secret,
        None
    );
    assert!(ClientKey::parse(
        r#"{"web":{"client_id":"a","client_secret":"x"}}"#
    )
    .unwrap_err()
    .contains("Desktop app"));
    for bad in ["", "hello", "{}", "{", "a b.apps.googleusercontent.com"] {
        assert!(ClientKey::parse(bad).is_err(), "{bad}");
    }
}

/// Everything GoSync does with a Drive, over a connection that keeps failing.
/// Before a folder goes to the trash, only real files in it count.
#[test]
fn system_files_do_not_count_as_children() {
    let s = Server::start();
    let folder = {
        let mut d = s.drive.d();
        let f = d.mkdir("root", "photos");
        // More than one page of the server's answer.
        for _ in 0..9 {
            d.add(&f, "Thumbs.db", "small pictures");
        }
        f
    };
    let mut g = drive(&s);
    assert!(!g.has_children(&folder).unwrap());
    s.drive.d().add(&folder, "real.txt", "real");
    assert!(g.has_children(&folder).unwrap());
}

fn whole_sync(trouble: u64) {
    let s = Server::start();

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("sync");
    fs::create_dir_all(root.join("up/déjà vu")).unwrap();
    let big: String = (0..2_700_000)
        .map(|i| char::from(b'a' + (i * 7 % 26) as u8))
        .collect::<String>()
        .repeat(7); // 18.9 MB, three pieces
    fs::write(root.join("up/big.bin"), &big).unwrap();
    fs::write(root.join("up/empty"), "").unwrap();
    fs::write(root.join("up/déjà vu/it's 100% & more?.txt"), "names").unwrap();
    {
        let mut d = s.drive.d();
        let f = d.mkdir("root", "down");
        for i in 0..23 {
            d.add(&f, &format!("{i}.txt"), &format!("file {i}"));
        }
        d.add(&f, "large", &big[..900_000]);
        d.add(&f, "none", "");
    }
    s.state.lock().unwrap().trouble = trouble;
    s.state.lock().unwrap().token_uses = 40;
    let sync = || {
        for _ in 0..60 {
            let o = Options {
                mode: Mode::TwoWay,
                ..Default::default()
            };
            let mut e =
                Engine::new(drive(&s), &dir.path().join("record.db"), &root, o)
                    .unwrap();
            match e.sync() {
                Ok(r) if r.failed.is_empty() => return r,
                Ok(r) => println!("again: {:?}", r.failed),
                Err(SyncError::Remote(RemoteError::Offline)) => {}
                Err(e) => panic!("{e}"),
            }
        }
        panic!("never finished")
    };
    let same = || {
        let there = s.drive.d().tree();
        let n = there
            .iter()
            .filter(|(p, text)| {
                let p = root.join(p);
                match text {
                    Some(t) => fs::read_to_string(&p).unwrap() == **t,
                    None => p.is_dir(),
                }
            })
            .count();
        assert_eq!(n, there.len());
        there.len()
    };
    sync();
    assert_eq!(same(), 31);
    assert!(sync().done.is_empty());
    fs::write(root.join("down/3.txt"), "edited here").unwrap();
    fs::rename(root.join("down/4.txt"), root.join("up/four.txt")).unwrap();
    fs::remove_file(root.join("down/5.txt")).unwrap();
    let six = s.drive.d().id("down/6.txt");
    let up = s.drive.d().id("up");
    s.drive.d().edit(&six, b"edited there");
    s.drive.d().mv(&up, "root", "UP");
    let r = sync();
    assert_eq!(same(), 30);
    assert_eq!(
        fs::read_to_string(root.join("down/6.txt")).unwrap(),
        "edited there"
    );
    assert_eq!(s.drive.d().tree()["UP/four.txt"].as_deref(), Some("file 4"));
    assert!(
        trouble > 0
            || r.done
                .iter()
                .any(|a| matches!(a, Action::MoveRemote { .. })),
        "{r:?}"
    );
}

#[test]
fn a_good_connection() {
    whole_sync(0)
}

#[test]
fn trouble_every_eleventh_request() {
    whole_sync(11)
}

#[test]
fn trouble_every_fifth_request() {
    whole_sync(5)
}

#[test]
fn trouble_every_third_request() {
    whole_sync(3)
}

#[test]
fn problems_are_told_apart() {
    let s = Server::start();
    let mut g = drive(&s);
    assert_eq!(g.get("nothing"), Err(RemoteError::NotFound));
    assert_eq!(g.changes("rubbish").unwrap_err(), RemoteError::TokenExpired);
    let id = g.new_id().unwrap();
    g.create_folder(&id, "root", "a").unwrap();
    assert_eq!(
        g.create_folder(&id, "root", "a"),
        Err(RemoteError::AlreadyExists)
    );
    let f = tempfile::NamedTempFile::new().unwrap();
    assert_eq!(
        g.create_file(&id, "root", "a", f.path()),
        Err(RemoteError::AlreadyExists)
    );
    s.state.lock().unwrap().full = true;
    let before = s.state.lock().unwrap().hits.len();
    assert_eq!(
        g.update_file(&id, f.path()),
        Err(RemoteError::Other("your Google Drive is full".into()))
    );
    assert_eq!(
        s.state.lock().unwrap().hits.len(),
        before + 1,
        "no use in trying again"
    );
    s.state.lock().unwrap().revoked = true;
    s.state.lock().unwrap().token_uses = 0;
    let mut g = drive(&s);
    assert_eq!(g.root_id(), Err(RemoteError::SignedOut));
    let mut nowhere = s.endpoints();
    nowhere.token = "http://127.0.0.1:1/token".into();
    let mut g = Google::new(
        Account {
            key: key(),
            refresh_token: "r".into(),
        },
        nowhere,
    );
    g.patience = Duration::from_millis(1);
    assert_eq!(g.root_id(), Err(RemoteError::Offline));
}

#[test]
fn counts_what_it_moves() {
    let s = Server::start();
    let id = s.drive.d().add("root", "a.bin", &"x".repeat(300_000));
    let mut g = drive(&s);
    let mut to = tempfile::tempfile().unwrap();
    g.download(&id, &mut to).unwrap();
    assert_eq!(g.moved.load(Relaxed), 300_000);
    // goes on after what is there already
    to.set_len(100_000).unwrap();
    g.download(&id, &mut to).unwrap();
    assert_eq!(
        (
            g.moved.load(Relaxed),
            g.traffic.load(Relaxed),
            to.metadata().unwrap().len()
        ),
        (300_000, 500_000, 300_000)
    );
}

/// Two transfers share one limit, in both directions.
#[test]
fn speed_limits() {
    let s = Server::start();
    let text = "x".repeat(150_000);
    let ids = ["a", "b"].map(|n| s.drive.d().add("root", n, &text));
    let g = drive(&s);
    let time = |work: &(dyn Fn(usize) + Sync)| {
        let t = Instant::now();
        std::thread::scope(|scope| {
            for i in 0..2 {
                scope.spawn(move || work(i));
            }
        });
        t.elapsed().as_secs_f64()
    };
    let helper = || {
        let t = gosync_core::remote::Transfer::default();
        (g.helper(&t), t)
    };
    let helpers = [helper(), helper()].map(std::sync::Mutex::new);
    let down = |i: usize| {
        let mut to = tempfile::tempfile().unwrap();
        helpers[i]
            .lock()
            .unwrap()
            .0
            .download(&ids[i], &mut to)
            .unwrap();
        assert_eq!(to.metadata().unwrap().len(), 150_000);
    };
    let dir = tempfile::tempdir().unwrap();
    let from = dir.path().join("up.bin");
    std::fs::write(&from, &text).unwrap();
    let up = |i: usize| {
        let mut h = helpers[i].lock().unwrap();
        let f = h.0.update_file(&ids[i], &from).unwrap();
        assert_eq!((f.size, h.1.moved.load(Relaxed)), (150_000, 150_000));
    };

    assert!(time(&down) < 0.5 && time(&up) < 0.5, "no limit");
    g.limits.down.set(300_000);
    let secs = time(&down);
    assert!((0.8..1.6).contains(&secs), "down: {secs}");
    assert!(time(&up) < 0.5, "the other direction is free");
    g.limits.up.set(300_000);
    let secs = time(&up);
    assert!((0.8..1.6).contains(&secs), "up: {secs}");
}

/// Neither a new limit nor a stop has to wait for the old limit.
#[test]
fn a_speed_limit_can_be_changed_on_the_way() {
    let s = Server::start();
    let id = s.drive.d().add("root", "a", &"x".repeat(300_000));
    let mut g = drive(&s);
    let dir = tempfile::tempdir().unwrap();
    let from = dir.path().join("up.bin");
    std::fs::write(&from, "x".repeat(300_000)).unwrap();
    let limits = g.limits.clone();
    let later = |f: Box<dyn FnOnce() + Send>| {
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            f()
        })
    };
    // at this speed it would take half a minute
    limits.down.set(10_000);
    let l = limits.clone();
    let t = Instant::now();
    let help = later(Box::new(move || l.down.set(0)));
    g.download(&id, &mut tempfile::tempfile().unwrap()).unwrap();
    assert!((0.3..1.5).contains(&t.elapsed().as_secs_f64()));
    help.join().unwrap();

    limits.up.set(10_000);
    let stop = g.stop.clone();
    let t = Instant::now();
    let help = later(Box::new(move || stop.store(true, Relaxed)));
    assert_eq!(g.update_file(&id, &from), Err(RemoteError::Stopped));
    assert!((0.3..1.5).contains(&t.elapsed().as_secs_f64()));
    help.join().unwrap();
}

#[test]
fn request_limits() {
    let s = Server::start();
    let mut g = drive(&s);
    let mut to = tempfile::tempfile().unwrap();
    g.root_id().unwrap();
    let asked = || s.state.lock().unwrap().hits.len();
    // a short limit: a few tries, then a break for everything
    for (status, why) in
        [(403, "userRateLimitExceeded"), (429, "rateLimitExceeded")]
    {
        s.state.lock().unwrap().limit = Some((status, why, 0));
        let before = asked();
        assert_eq!(g.about(), Err(RemoteError::Busy));
        assert_eq!(asked() - before, 6);
        assert_eq!(g.download("x", &mut to), Err(RemoteError::Busy));
    }
    // the limit for the day: no more tries
    s.state.lock().unwrap().limit = Some((403, "dailyLimitExceeded", 0));
    let before = asked();
    assert_eq!(g.about(), Err(RemoteError::Busy));
    assert_eq!(asked() - before, 1);
    // waits as long as Google says
    s.state.lock().unwrap().limit = Some((429, "rateLimitExceeded", 1));
    let me = s.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(400));
        me.state.lock().unwrap().limit = None
    });
    let (t, before) = (Instant::now(), asked());
    assert!(g.about().is_ok());
    assert!(t.elapsed() >= Duration::from_secs(1) && asked() - before == 2);
}

#[test]
fn a_wait_can_be_broken_off() {
    let s = Server::start();
    s.state.lock().unwrap().trouble = 1;
    let mut g = drive(&s);
    g.patience = Duration::from_secs(30);
    let stop = g.stop.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        stop.store(true, Relaxed)
    });
    let t = Instant::now();
    assert_eq!(g.root_id(), Err(RemoteError::Stopped));
    assert!(t.elapsed() < Duration::from_secs(3));
}

#[test] // only Google's word on the sign-in itself counts, not a refusal
fn a_refusal_is_not_the_end_of_the_sign_in() {
    let s = Server::start();
    let mut g = drive(&s);
    let id = g.new_id().unwrap();
    g.create_folder(&id, "root", "a").unwrap();
    let mut f = tempfile::NamedTempFile::new().unwrap();
    f.write_all(b"text").unwrap();
    let file = g.new_id().unwrap();
    let deny = |n| s.state.lock().unwrap().deny = n;
    deny(4);
    assert!(g.get(&id).is_ok());
    deny(4);
    g.create_file(&file, &id, "b", f.path()).unwrap();
    deny(4);
    let mut to = tempfile::tempfile().unwrap();
    g.download(&file, &mut to).unwrap();
    // For good: it is tried again later, and nobody has to sign in.
    deny(u32::MAX);
    assert_eq!(g.get(&id), Err(RemoteError::Offline));
    assert_eq!(g.download(&file, &mut to), Err(RemoteError::Offline));
    s.state.lock().unwrap().revoked = true;
    assert_eq!(g.get(&id), Err(RemoteError::SignedOut));
}

/// A file on Drive with this content: its ID and checksum.
fn put(s: &Server, data: &[u8]) -> (String, String) {
    let id = s.drive.d().fresh_id();
    let f = s.drive.d().put(&id, "root", "film", Kind::File, data);
    (id, f.md5.unwrap())
}

/// Bytes that are different everywhere.
fn film(n: usize) -> Vec<u8> {
    let mut b = vec![0; n];
    server::stuff(0, &mut b);
    b
}

#[test]
fn a_piece_is_exactly_what_was_asked_for() {
    let s = Server::start();
    let data = film(3_000_000);
    let (id, md5) = put(&s, &data);
    let mut g = drive(&s);
    for (from, len) in [(0, 1), (0, 262_144), (1_234_567, 999_999), (5, 0)] {
        let p = g.piece(&id, &md5, from, len).unwrap();
        assert!(p == data[from as usize..(from + len) as usize])
    }
    assert_eq!(g.piece(&id, &md5, 2_999_999, 1).unwrap(), data[2_999_999..]);
    // Beyond the end, or the whole file instead of a part.
    let gone = Err(RemoteError::NotFound);
    assert_eq!(g.piece(&id, &md5, 3_000_000, 1), gone);
    s.state.lock().unwrap().no_parts = true;
    assert_eq!(g.piece(&id, &md5, 5, 10), gone);
}

#[test]
fn a_piece_is_never_from_another_version() {
    let s = Server::start();
    let (data, new) = (film(100_000), vec![7; 100_000]);
    let (id, md5) = put(&s, &data);
    let mut g = drive(&s);
    s.drive.d().edit(&id, &new);
    let gone = Err(RemoteError::NotFound);
    assert_eq!(g.piece(&id, &md5, 0, 100), gone);
    // It was the right one, but nobody can know that afterwards.
    s.drive.d().edit(&id, &data);
    s.state.lock().unwrap().surprise = vec![(false, Some(new))];
    assert_eq!(g.piece(&id, &md5, 0, 100), gone);
}

#[test]
fn a_whole_file_in_one_version() {
    let s = Server::start();
    let data = film(3_000_000);
    let (id, md5) = put(&s, &data);
    let mut g = drive(&s);
    let get = |g: &mut Google, begin: &[u8]| {
        let mut f = tempfile::tempfile().unwrap();
        f.write_all(begin).unwrap();
        let mut told = vec![];
        let end = g.version(&id, &md5, &mut f, &mut |n| told.push(n));
        let mut all = vec![];
        f.rewind().unwrap();
        f.read_to_end(&mut all).unwrap();
        assert!(told.is_sorted(), "what was there must not vanish");
        (end, all, told.last().copied())
    };
    let good = (Ok(()), data.clone(), Some(3_000_000));
    assert!(get(&mut g, b"") == good);
    assert!(get(&mut g, &data[..1_000_001]) == good);
    // It was complete already.
    assert_eq!(get(&mut g, &data).0, Ok(()));
    // The connection breaks, and it goes on; also if Google starts again.
    s.state.lock().unwrap().surprise = vec![(true, None)];
    assert!(get(&mut g, b"") == good);
    s.state.lock().unwrap().surprise = vec![(true, None)];
    s.state.lock().unwrap().no_parts = true;
    assert!(get(&mut g, b"") == good);
    s.state.lock().unwrap().no_parts = false;
    // It breaks, and then there is a new version: never both in one file.
    s.state.lock().unwrap().surprise = vec![(true, Some(vec![7; 3_000_000]))];
    let (end, all, _) = get(&mut g, b"");
    assert_eq!(end, Err(RemoteError::NotFound));
    assert!(all.len() < 3_000_000 && data.starts_with(&all));
    // Then nothing of the new one arrives.
    let (end, all, _) = get(&mut g, b"");
    assert!(end == Err(RemoteError::NotFound) && all.is_empty());
}

#[test]
fn without_a_connection_nobody_waits_long() {
    let s = Server::start();
    let (id, md5) = put(&s, &film(1000));
    let mut nowhere = s.endpoints();
    nowhere.api = "http://127.0.0.1:1".into();
    let account = Account {
        key: key(),
        refresh_token: "refresh-1".into(),
    };
    let mut g = Google::new(account, nowhere);
    let begin = Instant::now();
    assert_eq!(g.piece(&id, &md5, 0, 9), Err(RemoteError::Offline));
    let mut f = tempfile::tempfile().unwrap();
    let end = g.version(&id, &md5, &mut f, &mut |_| {});
    assert_eq!(end, Err(RemoteError::Offline));
    // With the usual patience, not the short one of the tests.
    assert!(begin.elapsed() < Duration::from_secs(4));
}

/// An upload that is broken off in the middle.
struct Cut {
    s: Server,
    dir: tempfile::TempDir,
    data: Vec<u8>,
}

impl Cut {
    const SIZE: usize = 26_000_001;

    fn new() -> Cut {
        let dir = tempfile::tempdir().unwrap();
        let data = film(Self::SIZE);
        fs::write(dir.path().join("big"), &data).unwrap();
        let s = Server::start();
        Cut { s, dir, data }
    }

    /// As after a start of GoSync.
    fn google(&self) -> Google {
        let mut g = drive(&self.s);
        g.remember(&self.dir.path().join("list"));
        let mut md5 = gosync_core::pretend::Sum::default();
        md5.add(&fs::read(self.dir.path().join("big")).unwrap());
        g.another(&gosync_core::Transfer {
            md5: md5.text(),
            ..Default::default()
        })
    }

    fn send(&self, g: &mut Google, id: &str) -> Result<String, RemoteError> {
        let at = self.dir.path().join("big");
        let got = if self.s.drive.d().items.contains_key(id) {
            g.update_file(id, &at)
        } else {
            g.create_file(id, "root", "big", &at)
        };
        got.map(|f| f.md5.unwrap())
    }

    /// Two pieces are through, and a part of the third.
    fn cut(&self, id: &str) {
        let mut g = self.google();
        g.limits.up.set(20_000_000);
        let (moved, stop) = (g.moved.clone(), g.stop.clone());
        let t = std::thread::spawn(move || {
            while moved.load(Relaxed) < 18_000_000 {
                std::thread::sleep(Duration::from_millis(2))
            }
            stop.store(true, Relaxed)
        });
        assert_eq!(self.send(&mut g, id), Err(RemoteError::Stopped));
        t.join().unwrap()
    }

    fn is_there(&self, id: &str, data: &[u8]) {
        assert!(self.s.drive.d().items[id].1 == data)
    }
}

/// What has arrived is not sent again, for a new file and for an edit.
#[test]
fn a_large_upload_goes_on_after_a_restart() {
    let c = Cut::new();
    let old = c.s.drive.d().add("root", "old", "old");
    for id in ["new", &old] {
        c.cut(id);
        let mut g = c.google();
        let sent = c.send(&mut g, id).unwrap();
        c.is_there(id, &c.data);
        assert_eq!(c.s.drive.d().items[id].0.md5, Some(sent));
        let again = g.traffic.load(Relaxed) as usize;
        assert!(again <= Cut::SIZE - (16 << 20), "{again}");
        assert_eq!(g.moved.load(Relaxed) as usize, Cut::SIZE);
    }
    // Nothing is left of it, and the next one is whole.
    let mut g = c.google();
    c.send(&mut g, &old).unwrap();
    assert_eq!(g.traffic.load(Relaxed) as usize, Cut::SIZE);
}

#[test]
fn a_file_that_changed_is_sent_from_the_start() {
    let c = Cut::new();
    c.cut("x");
    // The same size and the same time.
    let at = c.dir.path().join("big");
    let time = fs::metadata(&at).unwrap().modified().unwrap();
    let mut data = c.data.clone();
    data[5] ^= 1;
    fs::write(&at, &data).unwrap();
    fs::File::options()
        .write(true)
        .open(&at)
        .unwrap()
        .set_modified(time)
        .unwrap();
    let mut g = c.google();
    c.send(&mut g, "x").unwrap();
    c.is_there("x", &data);
    assert_eq!(g.traffic.load(Relaxed) as usize, Cut::SIZE);
}

#[test]
fn an_upload_that_google_forgot_starts_again() {
    let c = Cut::new();
    c.cut("x");
    c.s.state.lock().unwrap().end_uploads();
    let mut g = c.google();
    c.send(&mut g, "x").unwrap();
    c.is_there("x", &c.data);
    assert_eq!(g.traffic.load(Relaxed) as usize, Cut::SIZE);
}

/// All of it arrived, and then the power failed. Meanwhile the file was changed
/// on Drive: the old answer must not count.
#[test]
fn a_complete_upload_is_looked_at_again() {
    let c = Cut::new();
    let id = c.s.drive.d().add("root", "old", "old");
    c.cut(&id);
    let list = c.dir.path().join("list");
    let noted = fs::read(&list).unwrap();
    let sent = c.send(&mut c.google(), &id).unwrap();
    fs::write(&list, &noted).unwrap();
    assert_eq!(c.send(&mut c.google(), &id).as_ref(), Ok(&sent));
    fs::write(&list, &noted).unwrap();
    c.s.drive.d().edit(&id, b"edited there");
    assert_ne!(c.send(&mut c.google(), &id).as_ref(), Ok(&sent));
    c.is_there(&id, b"edited there");
}

/// The list decides where the user's token goes.
#[test]
fn a_foreign_address_is_not_used() {
    let c = Cut::new();
    c.cut("x");
    let list = c.dir.path().join("list");
    let text = fs::read_to_string(&list).unwrap();
    let host = c.s.at.split("://").nth(1).unwrap();
    let i = text.find("\"to\"").unwrap();
    let bad = text[i..].replace(host, "127.0.0.1:9");
    fs::write(&list, format!("{}{bad}", &text[..i])).unwrap();
    let mut g = c.google();
    c.send(&mut g, "x").unwrap();
    assert_eq!(g.traffic.load(Relaxed) as usize, Cut::SIZE);
}

/// The same with everything around it: a sync that is stopped, and another one
/// after a restart. An edit after that is sent from the start.
#[test]
fn a_sync_goes_on_with_a_large_upload() {
    let s = Server::start();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("sync");
    fs::create_dir(&root).unwrap();
    let mut data = film(Cut::SIZE);
    let engine = || {
        let mut g = drive(&s);
        g.remember(&dir.path().join("record.uploads"));
        let o = Options {
            mode: Mode::TwoWay,
            ..Default::default()
        };
        let record = dir.path().join("record.db");
        Engine::new(g, &record, &root, o).unwrap()
    };
    let at = root.join("big.bin");
    for round in 0..2 {
        fs::write(&at, &data).unwrap();
        let mut e = engine();
        e.remote.limits.up.set(20_000_000);
        let (sent, stop) = (e.remote.traffic.clone(), e.remote.stop.clone());
        let t = std::thread::spawn(move || {
            while sent.load(Relaxed) < 18_000_000 {
                std::thread::sleep(Duration::from_millis(2))
            }
            stop.store(true, Relaxed)
        });
        let _ = e.sync();
        t.join().unwrap();
        drop(e);
        let there = |s: &Server| {
            let d = s.drive.d();
            let mut all = d.items.values();
            all.find(|f| f.0.name == "big.bin").map(|f| f.1.clone())
        };
        assert!(there(&s).as_ref() != Some(&data), "it was broken off");
        let mut e = engine();
        let r = e.sync().unwrap();
        assert!(r.failed.is_empty(), "{:?}", r.failed);
        assert!(there(&s).as_ref() == Some(&data), "round {round}");
        let sent = e.remote.traffic.load(Relaxed) as usize;
        assert!(sent <= Cut::SIZE - (16 << 20), "{sent}");
        assert!(e.sync().unwrap().done.is_empty());
        data[7] ^= 1;
    }
}
