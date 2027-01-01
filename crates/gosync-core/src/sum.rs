// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Checksums. Each cloud drive has its own kind, and a file here can only be
//! compared with one there if both are of the same kind.
//!
//! OneDrive's QuickXorHash is weak: if two blocks of a file change places, it
//! often stays the same. So there is an MD5 beside it for files that are here,
//! and the date for those on the drive. If one of these says that the content
//! is another one although the checksum is the same, something is written
//! behind the checksum, after a "~". Then it is equal to no other version, but
//! the content can still be checked with the part before that.

use md5::{Digest, Md5};
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

/// Which checksum a cloud drive gives for its files.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SumKind {
    /// Google Drive.
    #[default]
    Md5,
    /// OneDrive.
    QuickXor,
}

/// The length of a QuickXorHash as text. An MD5 has 32 digits.
const QUICK: usize = 40;

/// The checksums of a file that is here.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Sums {
    /// The one to compare with the cloud drive.
    pub sum: String,
    /// The MD5, if the other one is weak. Otherwise empty.
    pub strong: String,
}

impl SumKind {
    /// The kind of a checksum that is known.
    pub fn of(sum: &str) -> SumKind {
        if is_weak(sum) {
            SumKind::QuickXor
        } else {
            SumKind::Md5
        }
    }
}

/// Without what is behind "~".
pub fn plain(sum: &str) -> &str {
    sum.split('~').next().unwrap_or_default()
}

/// Whether files with the same checksum can still differ.
pub fn is_weak(sum: &str) -> bool {
    plain(sum).len() == QUICK
}

/// Whether both stand for the same content, as far as the drive can say.
pub fn same(a: &str, b: &str) -> bool {
    plain(a) == plain(b)
}

/// The same, but not if it is known that the content changed without another
/// checksum. Then nobody can say which of the two this is.
pub fn same_for_sure(a: &str, b: &str) -> bool {
    a == b || same(a, b) && !a.contains('~') && !b.contains('~')
}

/// Whether this can be a checksum.
pub fn is_sum(text: &str) -> bool {
    let hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
    let (first, more) = match text.split_once('~') {
        Some((a, b)) => (a, Some(b)),
        None => (text, None),
    };
    first.bytes().all(hex)
        && match more {
            None => first.len() == 32 || first.len() == QUICK,
            Some(m) => {
                first.len() == QUICK && !m.is_empty() && m.bytes().all(hex)
            }
        }
}

/// Microsoft's QuickXorHash: every byte is added with XOR, each 11 bits further
/// than the one before it, in a ring of 160 bits. The length comes at the end.
#[derive(Clone, Default)]
struct QuickXor {
    /// What was added at the same place of the ring: that repeats after 160
    /// bytes, so most of the work is done on whole blocks.
    block: Vec<u8>,
    at: usize,
    length: u64,
}

impl QuickXor {
    fn update(&mut self, mut data: &[u8]) {
        self.block.resize(160, 0);
        self.length += data.len() as u64;
        while !data.is_empty() {
            let n = data.len().min(160 - self.at);
            let (now, rest) = data.split_at(n);
            for (b, d) in self.block[self.at..].iter_mut().zip(now) {
                *b ^= d
            }
            self.at = (self.at + n) % 160;
            data = rest
        }
    }

    fn finish(&self) -> [u8; 20] {
        let mut out = [0u8; 20];
        for (i, b) in self.block.iter().enumerate() {
            let bit = i * 11 % 160;
            let two = u16::from(*b) << (bit % 8);
            out[bit / 8] ^= two as u8;
            out[(bit / 8 + 1) % 20] ^= (two >> 8) as u8
        }
        for (o, l) in out[12..].iter_mut().zip(self.length.to_le_bytes()) {
            *o ^= l
        }
        out
    }
}

/// Computes the checksums of something that comes in pieces.
#[derive(Clone)]
pub struct Hasher {
    md5: Md5,
    quick: Option<QuickXor>,
}

/// As text, in small letters.
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

impl Hasher {
    pub fn new(kind: SumKind) -> Hasher {
        Hasher {
            md5: Md5::new(),
            quick: (kind == SumKind::QuickXor).then(QuickXor::default),
        }
    }

    pub fn update(&mut self, data: &[u8]) {
        self.md5.update(data);
        if let Some(q) = &mut self.quick {
            q.update(data)
        }
    }

    pub fn finish(&self) -> Sums {
        let md5 = hex(&self.md5.clone().finalize());
        match &self.quick {
            None => Sums {
                sum: md5,
                strong: String::new(),
            },
            Some(q) => Sums {
                sum: hex(&q.finish()),
                strong: md5,
            },
        }
    }
}

/// The checksums of what is in memory.
pub fn of_data(data: &[u8], kind: SumKind) -> Sums {
    let mut h = Hasher::new(kind);
    h.update(data);
    h.finish()
}

/// Reads in small pieces, so that large files need no more memory than small
/// ones. `tell` hears about every piece that was read.
pub fn of_file(
    path: &Path,
    kind: SumKind,
    tell: impl Fn(u64),
) -> io::Result<Sums> {
    let mut f = File::open(path)?;
    let mut h = Hasher::new(kind);
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        match f.read(&mut buf)? {
            0 => return Ok(h.finish()),
            n => {
                h.update(&buf[..n]);
                tell(n as u64)
            }
        }
    }
}

/// Whether the content of a file has this checksum.
pub fn fits(path: &Path, sum: &str) -> io::Result<bool> {
    Ok(of_file(path, SumKind::of(sum), |_| {})?.sum == plain(sum))
}

/// The same for what is in memory.
pub fn data_fits(data: &[u8], sum: &str) -> bool {
    of_data(data, SumKind::of(sum)).sum == plain(sum)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Straight from the description: one bit after the other.
    fn slow(data: &[u8]) -> String {
        let mut ring = [false; 160];
        for (i, b) in data.iter().enumerate() {
            for bit in 0..8 {
                ring[(i * 11 + bit) % 160] ^= b >> bit & 1 == 1
            }
        }
        let mut out = [0u8; 20];
        for (i, on) in ring.iter().enumerate() {
            out[i / 8] |= u8::from(*on) << (i % 8)
        }
        for (i, b) in (data.len() as u64).to_le_bytes().iter().enumerate() {
            out[12 + i] ^= b
        }
        hex(&out)
    }

    #[test]
    fn quick_xor_is_computed_as_described() {
        let data: Vec<u8> = (0..5000u32).map(|i| (i * i / 7) as u8).collect();
        for n in [0, 1, 2, 14, 15, 159, 160, 161, 320, 4999] {
            let sums = of_data(&data[..n], SumKind::QuickXor);
            assert_eq!(sums.sum, slow(&data[..n]), "{n} bytes");
            // In pieces it is the same.
            let mut h = Hasher::new(SumKind::QuickXor);
            for piece in data[..n].chunks(37) {
                h.update(piece)
            }
            assert_eq!(h.finish(), sums)
        }
        // Worked out with another program.
        assert_eq!(
            of_data(b"abc", SumKind::QuickXor).sum,
            "6110c31800000000000000000300000000000000"
        );
    }

    #[test]
    fn two_blocks_that_change_places_are_noticed() {
        let one: Vec<u8> = (0..40960u32).map(|i| (i * i / 7) as u8).collect();
        let mut two = one.clone();
        two.rotate_left(20480);
        assert_ne!(one, two);
        let sums = |d: &[u8]| of_data(d, SumKind::QuickXor);
        assert_eq!(sums(&one).sum, sums(&two).sum);
        assert_ne!(sums(&one).strong, sums(&two).strong);
    }

    #[test]
    fn checksums_are_recognised() {
        let (md5, quick) = ("0a".repeat(16), "0a".repeat(20));
        for good in [md5.clone(), quick.clone(), format!("{quick}~12ab")] {
            assert!(is_sum(&good), "{good}")
        }
        for bad in [
            String::new(),
            "0a".repeat(17),
            "0A".repeat(16),
            format!("{md5}~12"),
            format!("{quick}~"),
            format!("{quick}~x"),
            format!("{quick}~1~2"),
        ] {
            assert!(!is_sum(&bad), "{bad}")
        }
        assert!(same(&quick, &format!("{quick}~12ab")));
        assert!(!same(&quick, &md5));
        assert!(data_fits(b"abc", "900150983cd24fb0d6963f7d28e17f72"));
    }
}
