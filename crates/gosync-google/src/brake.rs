// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Keeps the transfers from using up the whole connection.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The largest piece that is read or sent at once.
pub const PIECE: usize = 256 * 1024;

/// The limits for all transfers together. They can be changed at any time, and
/// count at once.
#[derive(Debug, Default)]
pub struct Limits {
    pub down: Brake,
    pub up: Brake,
}

/// A limit for one direction, shared by all transfers that go this way.
///
/// Whoever has moved some bytes leaves a debt, which goes down as fast as the
/// limit allows. The next one waits until it is paid off.
#[derive(Debug, Default)]
pub struct Brake {
    /// Bytes a second; 0 is no limit.
    rate: AtomicU64,
    /// Bytes that were ahead of their time, and when that was worked out.
    debt: Mutex<(Option<Instant>, f64)>,
}

impl Brake {
    /// Bytes a second; 0 is no limit.
    pub fn get(&self) -> u64 {
        self.rate.load(Relaxed)
    }

    /// Changes the limit, also for transfers that are running.
    pub fn set(&self, rate: u64) {
        self.rate.store(rate, Relaxed)
    }

    /// How much to move at once: about a tenth of a second's worth, so that
    /// many transfers take turns quickly and none of them looks dead.
    pub(crate) fn piece(&self) -> usize {
        match self.get() {
            0 => PIECE,
            rate => (rate / 10).clamp(1024, PIECE as u64) as usize,
        }
    }

    /// Notes `bytes` if it is their turn. Otherwise says how long to wait
    /// before asking again.
    fn take(&self, bytes: usize) -> Option<Duration> {
        let rate = self.get();
        let mut d = self.debt.lock().unwrap_or_else(|e| e.into_inner());
        if rate == 0 {
            *d = (None, 0.0);
            return None;
        }
        let now = Instant::now();
        let paid = d.0.map_or(0.0, |t| (now - t).as_secs_f64() * rate as f64);
        *d = (Some(now), (d.1 - paid).max(0.0));
        if d.1 > 0.0 {
            return Some(Duration::from_secs_f64(d.1 / rate as f64));
        }
        d.1 = bytes as f64;
        None
    }

    /// Waits until `bytes` more fit into the limit. False if `stopped` said so
    /// in the meantime.
    pub(crate) fn hold(
        &self,
        bytes: usize,
        stopped: impl Fn() -> bool,
    ) -> bool {
        while let Some(wait) = self.take(bytes) {
            if stopped() {
                return false;
            }
            // Short naps, because the limit may be changed any time.
            let nap = wait.min(Duration::from_millis(100));
            std::thread::sleep(nap.max(Duration::from_millis(1)));
        }
        !stopped()
    }
}
