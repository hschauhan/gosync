// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! How fast it goes, and how long it will take.

use crate::words::{count, size};
use crate::worker::{Far, Row, Step};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Bytes per second over the last seconds.
#[derive(Default)]
pub struct Speed(VecDeque<(Instant, u64)>);

impl Speed {
    /// Notes how many bytes are through by now.
    pub fn add(&mut self, now: Instant, bytes: u64) {
        // A new pass, a transfer that started over, or a window that was closed
        // for a while.
        if self.0.back().is_some_and(|(t, b)| {
            *b > bytes || now - *t > Duration::from_secs(5)
        }) {
            self.0.clear()
        }
        if self
            .0
            .back()
            .is_none_or(|(t, _)| now - *t >= Duration::from_millis(250))
        {
            self.0.push_back((now, bytes))
        }
        while self
            .0
            .front()
            .is_some_and(|(t, _)| now - *t > Duration::from_secs(20))
        {
            self.0.pop_front();
        }
    }

    /// None until there is enough to go by.
    pub fn get(&self) -> Option<f64> {
        let ((t0, b0), (t1, b1)) = (self.0.front()?, self.0.back()?);
        let secs = (*t1 - *t0).as_secs_f64();
        (secs >= 2.0).then(|| (b1 - b0) as f64 / secs)
    }
}

/// A limit in words.
pub fn limit_words(rate: u64) -> String {
    match rate {
        0 => "No limit".into(),
        r if r < 1_000_000 => format!("{} KB/s", r as f64 / 1e3),
        r => format!("{} MB/s", r as f64 / 1e6),
    }
}

/// Reads a limit such as "500K", "2.5M" or "off", in bytes a second. A bare
/// number is not accepted: nobody could know what was meant.
#[cfg(unix)]
pub fn parse_limit(text: &str) -> Option<u64> {
    let t = text.trim().to_lowercase();
    if ["off", "none", "0"].contains(&t.as_str()) {
        return Some(0);
    }
    let t = t.trim_end_matches("/s").trim_end_matches('b');
    let (number, unit) = match t.strip_suffix('k') {
        Some(n) => (n, 1e3),
        None => (t.strip_suffix('m')?, 1e6),
    };
    let rate = number.trim().parse::<f64>().ok()? * unit;
    // Below this, nothing would ever arrive.
    (10_000.0..=1e10).contains(&rate).then_some(rate as u64)
}

/// In words. None if hardly anything moves.
pub fn time_left(bytes: u64, speed: f64) -> Option<String> {
    if speed < 1000.0 {
        return None;
    }
    let mins = (bytes as f64 / speed / 60.0).ceil() as usize;
    Some(match mins {
        0 | 1 => "less than a minute left".into(),
        2..=89 => format!("about {mins} minutes left"),
        90..=2879 => {
            format!("about {} left", count((mins + 30) / 60, "hour", "hours"))
        }
        _ => format!("about {} days left", (mins + 720) / 1440),
    })
}

/// Bytes done and bytes in all: of everything chosen, until that has been
/// synced once.
fn bytes(s: &Step) -> (u64, u64) {
    let (p, moved) = (&s.at, s.rows.iter().map(Row::moved).sum::<u64>());
    p.whole.map_or((p.bytes_done + moved, p.bytes_total), |w| {
        (w.bytes_done + moved, w.bytes)
    })
}

/// The part of the job that is done, from 0 to 1.
pub fn overall(s: &Step) -> f32 {
    match bytes(s) {
        (_, 0) => s.at.done as f32 / s.at.total.max(1) as f32,
        (done, all) => (done as f64 / all as f64).min(1.0) as f32,
    }
}

/// Never "0%" when something is done, and never "100%" when something is left.
pub fn percent(part: f32) -> String {
    let p = part * 100.0;
    if p > 0.0 && p < 10.0 {
        format!("{:.1}%", p.max(0.1))
    } else if p < 100.0 {
        format!("{}%", p.floor())
    } else {
        "100%".into()
    }
}

/// The headline while syncing.
pub fn title(s: &Step) -> String {
    match s.at.whole {
        Some(w) if w.files > 0 => format!(
            "{} of {} synced",
            w.files_done,
            count(w.files, "file", "files")
        ),
        _ => format!(
            "Syncing {} of {}",
            (s.at.done + 1).min(s.at.total),
            s.at.total
        ),
    }
}

/// The part of the downloads that is done, from 0 to 1.
pub fn part(f: &Far) -> f32 {
    match f.of_bytes {
        0 => f.files as f32 / f.of.max(1) as f32,
        all => (f.bytes as f64 / all as f64).min(1.0) as f32,
    }
}

/// The headline while they are on their way.
pub fn downloading(f: &Far) -> String {
    format!("Downloading {} of {}", (f.files + 1).min(f.of), f.of)
}

/// As `summary`.
pub fn how_far(f: &Far, speed: &Speed) -> String {
    amount(f.bytes, f.of_bytes, speed)
}

/// "12.3 GB of 120.7 GB, about 6 hours left"
pub fn summary(s: &Step, speed: &Speed) -> String {
    let (done, all) = bytes(s);
    if all == 0 {
        return s.rows[0].words.into();
    }
    amount(done, all, speed)
}

fn amount(done: u64, all: u64, speed: &Speed) -> String {
    let left = speed
        .get()
        .and_then(|r| time_left(all.saturating_sub(done), r));
    format!(
        "{} of {}{}",
        size(done),
        size(all),
        left.map_or(String::new(), |l| format!(", {l}"))
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(unix)]
    fn limits_in_words_and_back() {
        for (text, rate, words) in [
            ("500K", 500_000, "500 KB/s"),
            ("2.5 MB/s", 2_500_000, "2.5 MB/s"),
            ("10m", 10_000_000, "10 MB/s"),
            ("off", 0, "No limit"),
        ] {
            assert_eq!(parse_limit(text), Some(rate), "{text}");
            assert_eq!(limit_words(rate), words);
        }
        for bad in ["", "5", "K", "-1M", "1K", "fast", "nanM", "infM"] {
            assert_eq!(parse_limit(bad), None, "{bad}");
        }
    }

    #[test]
    fn percentages() {
        assert_eq!(
            [0.0, 0.00001, 0.0066, 0.42, 0.9999, 1.0].map(percent),
            ["0%", "0.1%", "0.7%", "42%", "99%", "100%"]
        );
    }

    #[test]
    fn speed_and_time() {
        let (t, mut s) = (Instant::now(), Speed::default());
        let at = |ms: u64| t + Duration::from_millis(ms);
        s.add(at(0), 0);
        s.add(at(1000), 5_000_000);
        assert_eq!(s.get(), None, "too early to tell");
        s.add(at(4000), 20_000_000);
        assert_eq!(s.get(), Some(5e6));
        s.add(at(4500), 1000);
        assert_eq!(s.get(), None, "started over");
        assert_eq!(
            time_left(120_000_000_000, 5e6).unwrap(),
            "about 7 hours left"
        );
        assert_eq!(
            time_left(1_000_000, 5e6).unwrap(),
            "less than a minute left"
        );
        assert_eq!(
            time_left(3_000_000_000, 5e6).unwrap(),
            "about 10 minutes left"
        );
        assert_eq!(time_left(1, 0.0), None);
    }
}
