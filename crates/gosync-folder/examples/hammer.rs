// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! For test computers only: writes, reads, cuts and maps a file at random and
//! compares every byte with what should be there.
//!
//! hammer FILE SECONDS SEED

use std::fs::File;
use std::os::fd::AsRawFd;
use std::os::unix::fs::FileExt;
use std::time::{Duration, Instant};

const MOST: usize = 1024 * 1024;

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let (path, seconds) = (&a[0], a[1].parse().unwrap());
    let mut state = a[2].parse::<u64>().unwrap() * 2 + 1;
    let mut below = |n: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 20) as usize % n
    };
    let open = || File::options().read(true).write(true).open(path).unwrap();
    // It may be there already, with a content that is only on Drive.
    let mut should = std::fs::read(path).unwrap_or_default();
    let mut f = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .unwrap();
    let (t, mut n) = (Instant::now(), 0u64);
    while t.elapsed() < Duration::from_secs(seconds) {
        n += 1;
        let at = below(MOST);
        let len = 1 + below(100_000);
        let kind = below(8);
        match kind {
            0..=1 => {
                let data: Vec<u8> =
                    (0..len).map(|i| (n as usize + i) as u8).collect();
                f.write_all_at(&data, at as u64).unwrap();
                if should.len() < at + len {
                    should.resize(at + len, 0)
                }
                should[at..at + len].copy_from_slice(&data);
            }
            2 => {
                f.set_len(at as u64).unwrap();
                should.resize(at, 0)
            }
            3 => f = open(),
            4 => f.sync_all().unwrap(),
            5 if !should.is_empty() => {
                // SAFETY: only this program uses the file, and the length is
                // that of the file.
                unsafe {
                    let p = libc::mmap(
                        std::ptr::null_mut(),
                        should.len(),
                        libc::PROT_READ | libc::PROT_WRITE,
                        libc::MAP_SHARED,
                        f.as_raw_fd(),
                        0,
                    );
                    assert_ne!(p, libc::MAP_FAILED);
                    let all = std::slice::from_raw_parts_mut(
                        p as *mut u8,
                        should.len(),
                    );
                    assert!(all == should, "mapped, step {n}");
                    let i = below(all.len());
                    all[i] = n as u8;
                    should[i] = n as u8;
                    let r = libc::msync(p, should.len(), libc::MS_SYNC);
                    assert_eq!(r, 0);
                    libc::munmap(p, should.len());
                }
            }
            _ => {
                let mut buf = vec![0; len];
                let mut have = 0;
                while have < len {
                    let k = f
                        .read_at(&mut buf[have..], (at + have) as u64)
                        .unwrap();
                    if k == 0 {
                        break;
                    }
                    have += k
                }
                let end = (at + len).min(should.len()).max(at);
                let want = should.get(at..end).unwrap_or_default();
                assert!(&buf[..have] == want, "read, step {n} at {at}");
            }
        }
        let size = f.metadata().unwrap().len();
        assert_eq!(size, should.len() as u64, "size, step {n} {kind}");
    }
    drop(f);
    assert!(std::fs::read(path).unwrap() == should, "at the end");
    println!("{n} steps, all as it should be");
}
