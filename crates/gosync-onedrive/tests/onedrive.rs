// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Sign-in and the OneDrive API against a server on this computer that behaves
//! like Microsoft's, also on bad days.

mod server;
use gosync_core::sum;
use gosync_core::{
    Engine, Kind, Mode, Options, Remote, RemoteError, SyncError, Transfer,
};
use gosync_google::{About, SignInError};
use gosync_onedrive::{sign_in, Account, AppId, OneDrive};
use server::{pairs, Server};
use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn app() -> AppId {
    AppId::parse("01234567-89ab-cdef-0123-456789abcdef").unwrap()
}

/// The sign-in as it is kept on the disk.
type Kept = Arc<Mutex<Account>>;

fn kept() -> Kept {
    Arc::new(Mutex::new(Account {
        app: app(),
        refresh_token: "refresh-0".into(),
    }))
}

fn drive(s: &Server, kept: &Kept) -> OneDrive {
    let account = kept.lock().unwrap().clone();
    let mut d = OneDrive::new(account, s.endpoints());
    d.patience = Duration::from_millis(1);
    let kept = kept.clone();
    d.renewed = Some(Arc::new(move |a| *kept.lock().unwrap() = a.clone()));
    d
}

fn visit(back: &str, args: &str) -> String {
    let at = back.strip_prefix("http://localhost:").unwrap();
    let mut c = TcpStream::connect(format!("127.0.0.1:{at}")).unwrap();
    write!(c, "GET /?{args} HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
    let mut t = String::new();
    c.read_to_string(&mut t).unwrap();
    t
}

/// Plays the browser: gets the address GoSync opens and answers as Microsoft
/// would.
fn browser(
    s: &Server,
    answer: impl Fn(&str) -> String + Send + 'static,
) -> Result<Account, SignInError> {
    let me = s.clone();
    sign_in(
        &app(),
        &s.endpoints(),
        move |url| {
            let q = pairs(url.split_once('?').unwrap().1);
            assert_eq!(q["scope"], server::SCOPES);
            assert_eq!(q["code_challenge_method"], "S256");
            std::thread::spawn(move || {
                me.code("good", &q["code_challenge"], &q["redirect_uri"]);
                assert!(visit(&q["redirect_uri"], "code=evil&state=wrong")
                    .contains("404"));
                let real = answer(&q["state"]);
                assert!(visit(&q["redirect_uri"], &real).contains("200"));
            });
        },
        &AtomicBool::new(false),
    )
}

#[test]
fn signing_in() {
    let s = Server::start();
    let a = browser(&s, |state| format!("state={state}&code=good")).unwrap();
    assert!(!format!("{a:?}").contains("refresh"), "no tokens in logs");
    let mut d = OneDrive::new(a, s.endpoints());
    assert_eq!(
        d.about().unwrap(),
        About {
            picture: b"picture".to_vec().into(),
            name: "John Doe".into(),
            email: "john@example.org".into(),
            used: 123,
            limit: Some(5_000_000_000)
        }
    );
}

#[test]
fn not_signing_in() {
    let s = Server::start();
    assert_eq!(
        browser(&s, |state| format!("error=access_denied&state={state}")),
        Err(SignInError::Declined)
    );
    let other = |r| matches!(r, Err(SignInError::Other(_)));
    assert!(other(browser(&s, |state| format!(
        "code=stolen&state={state}"
    ))));
    s.state.lock().unwrap().scope = "User.Read".into();
    assert!(other(browser(&s, |state| format!(
        "code=good&state={state}"
    ))));
    // With the address of Graph before the name.
    s.state.lock().unwrap().scope =
        "https://graph.microsoft.com/Files.ReadWrite".into();
    assert!(browser(&s, |state| format!("code=good&state={state}")).is_ok());
}

/// Each refresh token is good for one time here. All connections have to use the
/// newest one, and it has to be kept for the next start.
#[test]
fn the_newest_token_is_kept() {
    let s = Server::start();
    s.state.lock().unwrap().token_uses = 2;
    let kept = kept();
    let mut one = drive(&s, &kept);
    let mut two = one.another(&Transfer::default());
    for _ in 0..9 {
        one.root_id().unwrap();
        two.root_id().unwrap();
    }
    assert_eq!(
        kept.lock().unwrap().refresh_token,
        s.state.lock().unwrap().refresh
    );
    drive(&s, &kept).root_id().unwrap();
    s.state.lock().unwrap().revoked = true;
    assert_eq!(drive(&s, &kept).root_id(), Err(RemoteError::SignedOut));
}

fn same(s: &Server, root: &Path) -> usize {
    let there = s.drive.d().tree();
    for (p, text) in &there {
        let at = root.join(p);
        match text {
            Some(t) => assert!(fs::read_to_string(&at).unwrap() == *t, "{p}"),
            None => assert!(at.is_dir(), "{p}"),
        }
    }
    there.len()
}

/// With the engine, until nothing fails any more.
fn sync(s: &Server, kept: &Kept, dir: &Path) -> gosync_core::Report {
    for _ in 0..80 {
        let o = Options {
            mode: Mode::TwoWay,
            ..Default::default()
        };
        let mut d = drive(s, kept);
        d.remember(&dir.join("unfinished"));
        let mut e =
            Engine::new(d, &dir.join("record.db"), &dir.join("sync"), o)
                .unwrap();
        match e.sync() {
            Ok(r) if r.failed.is_empty() => return r,
            Ok(r) => println!("again: {:?}", r.failed),
            Err(SyncError::Remote(
                RemoteError::Offline | RemoteError::Busy,
            )) => {}
            Err(e) => panic!("{e}"),
        }
    }
    panic!("never finished")
}

fn whole_sync(trouble: u64) {
    let (s, kept) = (Server::start(), kept());
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("sync");
    fs::create_dir_all(root.join("up/déjà vu")).unwrap();
    let big: String = (0..3_000_000)
        .map(|i| char::from(b'a' + (i * 7 % 26) as u8))
        .collect::<String>()
        .repeat(8); // 24 MB, three pieces
    fs::write(root.join("up/big.bin"), &big).unwrap();
    fs::write(root.join("up/empty"), "").unwrap();
    fs::write(root.join("up/déjà vu/it's 100% & more #1.txt"), "x").unwrap();
    {
        let mut d = s.drive.d();
        let f = d.mkdir("root", "down");
        for i in 0..23 {
            d.add(&f, &format!("{i}.txt"), &format!("file {i}"));
        }
        d.add(&f, "large", &big[..900_000]);
        d.add(&f, "none", "");
    }
    {
        let mut st = s.state.lock().unwrap();
        (st.trouble, st.token_uses) = (trouble, 40);
        st.no_sums = trouble == 5
    }
    let sync = || sync(&s, &kept, dir.path());
    sync();
    assert_eq!(same(&s, &root), 31);
    assert!(sync().done.is_empty());
    fs::write(root.join("down/3.txt"), "edited here").unwrap();
    fs::write(root.join("up/empty"), "not any more").unwrap();
    fs::write(root.join("down/7.txt"), "").unwrap();
    fs::rename(root.join("down/4.txt"), root.join("up/four.txt")).unwrap();
    fs::remove_file(root.join("down/5.txt")).unwrap();
    {
        let six = s.drive.d().id("down/6.txt");
        let up = s.drive.d().id("up");
        s.drive.d().edit(&six, b"edited there");
        s.drive.d().mv(&up, "root", "UP");
    }
    s.state.lock().unwrap().resync = trouble == 11;
    sync();
    assert_eq!(same(&s, &root), 30);
    assert_eq!(
        fs::read_to_string(root.join("down/6.txt")).unwrap(),
        "edited there"
    );
    assert_eq!(s.drive.d().tree()["UP/four.txt"].as_deref(), Some("file 4"));
    assert!(sync().done.is_empty());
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
    let (s, kept) = (Server::start(), kept());
    let mut d = drive(&s, &kept);
    assert_eq!(d.get("nothing"), Err(RemoteError::NotFound));
    let dir = tempfile::tempdir().unwrap();
    let at = dir.path().join("a");
    fs::write(&at, "text").unwrap();
    s.state.lock().unwrap().full = true;
    let full = d.create_file("", "root", "a", &at);
    assert!(matches!(full, Err(RemoteError::Other(t)) if t.contains("full")));
    s.state.lock().unwrap().limit = Some((429, 0));
    assert_eq!(d.root_id(), Err(RemoteError::Busy));
    s.state.lock().unwrap().limit = Some((503, 0));
    assert_eq!(d.root_id(), Err(RemoteError::Offline));
}

#[test]
fn a_wait_can_be_broken_off() {
    let (s, kept) = (Server::start(), kept());
    s.state.lock().unwrap().limit = Some((429, 200));
    let mut d = drive(&s, &kept);
    let (stop, begin) = (d.stop.clone(), Instant::now());
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        stop.store(true, std::sync::atomic::Ordering::Relaxed)
    });
    assert_eq!(d.root_id(), Err(RemoteError::Stopped));
    assert!(begin.elapsed() < Duration::from_secs(5));
}

/// What was looked at a moment ago is only replaced or deleted if it is still
/// the same.
#[test]
fn nobody_loses_an_edit_from_between() {
    let (s, kept) = (Server::start(), kept());
    let dir = tempfile::tempdir().unwrap();
    let at = dir.path().join("a");
    fs::write(&at, "mine").unwrap();
    let id = s.drive.d().add("root", "a", "old");
    let mut d = drive(&s, &kept);
    d.get(&id).unwrap();
    s.drive.d().edit(&id, b"theirs");
    assert_eq!(d.trash(&id), Err(RemoteError::Changed));
    d.get(&id).unwrap();
    s.drive.d().edit(&id, b"theirs again");
    // The upload runs on another connection.
    let mut other = d.another(&Transfer::default());
    assert_eq!(other.update_file(&id, &at), Err(RemoteError::Changed));
    assert_eq!(s.drive.d().tree()["a"].as_deref(), Some("theirs again"));
    // Otherwise both work.
    d.get(&id).unwrap();
    assert_eq!(other.update_file(&id, &at).unwrap().size, 4);
    d.get(&id).unwrap();
    assert!(d.trash(&id).unwrap().trashed);
    assert_eq!(s.drive.d().trashed(), 1);
}

#[test]
fn a_new_file_never_replaces_another() {
    let (s, kept) = (Server::start(), kept());
    let dir = tempfile::tempdir().unwrap();
    let at = dir.path().join("a");
    fs::write(&at, "mine").unwrap();
    let mut d = drive(&s, &kept);
    // It turns up while ours is on its way.
    s.state.lock().unwrap().rival = Some(("a".into(), "theirs".into()));
    let r = d.create_file("", "root", "a", &at);
    assert_eq!(r, Err(RemoteError::AlreadyExists));
    assert_eq!(s.drive.d().tree()["a"].as_deref(), Some("theirs"));
    assert_eq!(d.made("", "root", "a").unwrap().size, 6);
    // In other letters it is the same name for OneDrive. Nobody can solve that
    // but the user.
    let r = d.create_file("", "root", "A", &at);
    assert_eq!(r, Err(RemoteError::AlreadyExists));
    let Err(RemoteError::Other(why)) = d.made("", "root", "A") else {
        panic!()
    };
    assert!(why.contains("\"a\""), "{why}");
    // An empty file goes another way.
    fs::write(&at, "").unwrap();
    let r = d.create_file("", "root", "a", &at);
    assert_eq!(r, Err(RemoteError::AlreadyExists));
    assert_eq!(s.drive.d().tree().len(), 1);
}

#[test]
fn a_name_that_onedrive_refuses_is_not_even_sent() {
    let (s, kept) = (Server::start(), kept());
    let mut d = drive(&s, &kept);
    let r = d.create_folder("", "root", "a:b");
    assert!(matches!(r, Err(RemoteError::Other(_))), "{r:?}");
    assert!(s.state.lock().unwrap().hits.is_empty());
}

/// The same in a whole sync: everything else goes on, and nothing is renamed or
/// deleted.
#[test]
fn names_that_do_not_fit_stay_here() {
    let (s, kept) = (Server::start(), kept());
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("sync");
    fs::create_dir_all(root.join("what?")).unwrap();
    for p in ["what?/in", "10:30", "fine", "Twice", "twice"] {
        fs::write(root.join(p), p).unwrap();
    }
    for _ in 0..3 {
        let d = drive(&s, &kept);
        let o = Options {
            mode: Mode::TwoWay,
            ..Default::default()
        };
        let record = dir.path().join("record.db");
        let mut e = Engine::new(d, &record, &root, o).unwrap();
        let r = e.sync().unwrap();
        assert_eq!(r.failed.len(), 3, "{:?}", r.failed);
    }
    let there: Vec<_> = s.drive.d().tree().into_keys().collect();
    assert_eq!(there.len(), 2);
    assert!(there.contains(&"fine".into()));
    // Not on a disk that takes both for the same name.
    for p in ["what?/in", "10:30", "fine", "Twice", "twice"] {
        assert!(root.join(p).exists(), "{p}")
    }
}

fn film(n: usize) -> Vec<u8> {
    (0..n).map(|i| b'a' + (i * i / 9 % 23) as u8).collect()
}

fn put(s: &Server, data: &[u8]) -> (String, String) {
    let mut d = s.drive.d();
    let id = d.fresh_id();
    let f = d.put(&id, "root", "film", Kind::File, data);
    (id, f.md5.unwrap())
}

#[test]
fn a_piece_is_exactly_what_was_asked_for() {
    let (s, kept, all) = (Server::start(), kept(), film(300_000));
    let (id, sum) = put(&s, &all);
    let mut d = drive(&s, &kept);
    assert_eq!(d.piece(&id, &sum, 1000, 5000).unwrap(), all[1000..6000]);
    assert_eq!(d.piece(&id, &sum, 0, 300_000).unwrap(), all);
    // Half of it, and then once more.
    s.state.lock().unwrap().surprise = vec![(true, None)];
    assert_eq!(d.piece(&id, &sum, 7, 9000).unwrap(), all[7..9007]);
    let past = d.piece(&id, &sum, 300_000, 5);
    assert_eq!(past, Err(RemoteError::NotFound));
}

#[test]
fn nothing_comes_from_another_version() {
    let (s, kept, all) = (Server::start(), kept(), film(300_000));
    let (id, sum) = put(&s, &all);
    let mut d = drive(&s, &kept);
    s.state.lock().unwrap().surprise = vec![(false, Some(film(300_001)))];
    let r = d.piece(&id, &sum, 1000, 5000);
    assert_eq!(r, Err(RemoteError::NotFound));
    // The same checksum, but another date: see `sum`.
    let f = s.drive.d().edit(&id, &all);
    let noted = format!("{sum}~{:x}", f.modified_ms);
    assert!(d.piece(&id, &noted, 0, 9).is_ok());
    s.drive.d().edit(&id, &all);
    let r = d.piece(&id, &noted, 0, 9);
    assert_eq!(r, Err(RemoteError::NotFound));
}

#[test]
fn a_whole_file_goes_on_where_it_stopped() {
    let (s, kept, all) = (Server::start(), kept(), film(3_000_000));
    let (id, sum) = put(&s, &all);
    let mut d = drive(&s, &kept);
    s.state.lock().unwrap().surprise = vec![(true, None), (true, None)];
    let mut to = tempfile::tempfile().unwrap();
    to.write_all(&all[..1000]).unwrap();
    let mut told = vec![];
    d.version(&id, &sum, &mut to, &mut |n| told.push(n))
        .unwrap();
    assert!(told.windows(2).all(|w| w[0] <= w[1]));
    let mut got = vec![];
    std::io::Seek::rewind(&mut to).unwrap();
    to.read_to_end(&mut got).unwrap();
    assert!(got == all);
    assert!(s.drive.d().sent < 2 * all.len(), "{}", s.drive.d().sent);
}

/// An upload of some pieces that is broken off after the first.
struct Cut {
    s: Server,
    kept: Kept,
    dir: tempfile::TempDir,
    data: Vec<u8>,
}

impl Cut {
    fn new() -> Cut {
        let c = Cut {
            s: Server::start(),
            kept: kept(),
            dir: tempfile::tempdir().unwrap(),
            data: film(25 << 20),
        };
        fs::write(c.at(), &c.data).unwrap();
        c
    }

    fn at(&self) -> std::path::PathBuf {
        self.dir.path().join("film")
    }

    /// With the list of unfinished uploads, as after a restart.
    fn send(&self, stop_at: u64) -> Result<(), RemoteError> {
        let mut d = drive(&self.s, &self.kept);
        d.remember(&self.dir.path().join("list"));
        let data = fs::read(self.at()).unwrap();
        let kind = gosync_core::SumKind::QuickXor;
        let t = Transfer {
            md5: sum::of_data(&data, kind).sum,
            ..Default::default()
        };
        let mut h = d.another(&t);
        let over = Arc::new(AtomicBool::new(false));
        use std::sync::atomic::Ordering::Relaxed;
        let (done, t2) = (over.clone(), t.clone());
        let watch = std::thread::spawn(move || {
            while !done.load(Relaxed) {
                if t2.moved.load(Relaxed) > stop_at {
                    t2.cancel.store(true, Relaxed)
                }
                std::thread::sleep(Duration::from_micros(100))
            }
        });
        let r = h.create_file("", "root", "film", &self.at());
        over.store(true, Relaxed);
        watch.join().unwrap();
        r.map(|_| ())
    }

    fn pieces(&self) -> usize {
        let st = self.s.state.lock().unwrap();
        st.hits.iter().filter(|h| h.starts_with("PUT /up")).count()
    }

    fn is_there(&self, data: &[u8]) {
        let d = self.s.drive.d();
        assert_eq!(d.live().len(), 1);
        assert!(d.items[&d.id("film")].1 == data);
    }
}

#[test]
fn a_large_upload_goes_on_after_a_restart() {
    let c = Cut::new();
    assert_eq!(c.send(11 << 20), Err(RemoteError::Stopped));
    let before = c.pieces();
    c.send(u64::MAX).unwrap();
    assert!(c.pieces() - before < 3, "it began again");
    c.is_there(&c.data)
}

#[test]
fn a_file_that_changed_is_sent_from_the_start() {
    let c = Cut::new();
    assert_eq!(c.send(11 << 20), Err(RemoteError::Stopped));
    let mut other = c.data.clone();
    other[5] ^= 1;
    fs::write(c.at(), &other).unwrap();
    c.send(u64::MAX).unwrap();
    c.is_there(&other)
}

#[test]
fn an_upload_that_was_thrown_away_starts_again() {
    let c = Cut::new();
    assert_eq!(c.send(11 << 20), Err(RemoteError::Stopped));
    c.s.state.lock().unwrap().end_uploads();
    c.send(u64::MAX).unwrap();
    c.is_there(&c.data)
}

/// An address in the record or in an answer that leads to somebody else must
/// not get the token.
#[test]
fn the_token_goes_to_nobody_else() {
    let (s, other, kept) = (Server::start(), Server::start(), kept());
    let mut d = drive(&s, &kept);
    d.root_id().unwrap();
    for bad in [
        format!("{}/v1.0/me/drive/root/delta?token=1", other.at),
        format!("{}/v1.0.evil/delta", s.at),
        "nonsense".into(),
    ] {
        let r = d.changes(&bad);
        assert_eq!(r.unwrap_err(), RemoteError::TokenExpired, "{bad}");
    }
    assert!(other.state.lock().unwrap().hits.is_empty());
}
