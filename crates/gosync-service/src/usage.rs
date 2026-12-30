// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What fills the Drive.

/// Bytes in each of `GROUPS`: on Drive, and the part of it that is on this
/// computer too.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize,
)]
pub struct Usage {
    pub all: [u64; 5],
    pub here: [u64; 5],
}

impl Usage {
    /// Counts a file.
    pub fn add(&mut self, name: &str, bytes: u64, here: bool) {
        let g = group(name);
        self.all[g] += bytes;
        if here {
            self.here[g] += bytes
        }
    }

    /// A file, or a part of it, that was on Drive only.
    pub fn arrived(&mut self, name: &str, bytes: u64) {
        let g = group(name);
        self.here[g] = (self.here[g] + bytes).min(self.all[g]);
    }

    /// A file that is on Drive only now.
    pub fn left(&mut self, name: &str, bytes: u64) {
        let g = group(name);
        self.here[g] = self.here[g].saturating_sub(bytes);
    }

    /// Takes out the files in this folder that only look as if they were here.
    pub fn without_marks(mut self, top: &std::path::Path) -> Usage {
        #[cfg(unix)]
        for (path, m) in crate::demand::marks(top).unwrap_or_default() {
            self.left(&path.to_string_lossy(), m.size)
        }
        #[cfg(not(unix))]
        let _ = (&mut self, top);
        self
    }

    /// Bytes in all files on Drive.
    pub fn files(&self) -> u64 {
        self.all.iter().sum()
    }
}

/// The place in `GROUPS` for a file, by the end of its name.
pub fn group(name: &str) -> usize {
    let ext = name
        .rsplit_once('.')
        .map_or(String::new(), |e| e.1.to_ascii_lowercase());
    match ext.as_str() {
        "mp4" | "mov" | "mkv" | "avi" | "webm" | "m4v" | "mpg" | "mpeg"
        | "3gp" | "3g2" | "wmv" | "flv" | "mts" | "m2ts" | "vob" | "ogv"
        | "divx" | "rmvb" => 0,
        "jpg" | "jpeg" | "png" | "heic" | "heif" | "gif" | "webp" | "bmp"
        | "tif" | "tiff" | "svg" | "avif" | "ico" | "psd" | "xcf" | "ai"
        | "dng" | "raw" | "cr2" | "cr3" | "nef" | "arw" | "orf" | "rw2"
        | "raf" => 1,
        "pdf" | "doc" | "docx" | "odt" | "rtf" | "txt" | "md" | "tex"
        | "xls" | "xlsx" | "ods" | "csv" | "ppt" | "pptx" | "odp" | "key"
        | "pages" | "numbers" | "epub" | "mobi" | "djvu" | "ps" | "html"
        | "htm" | "vcf" | "ics" | "eml" => 2,
        "mp3" | "flac" | "wav" | "m4a" | "aac" | "ogg" | "oga" | "opus"
        | "wma" | "aif" | "aiff" | "amr" | "ape" | "mid" | "midi" => 3,
        _ => 4,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downloads_fill_the_bar() {
        let mut u = Usage::default();
        u.add("a.mp4", 100, false);
        u.add("b.jpg", 10, true);
        u.arrived("x/a.mp4", 40);
        assert_eq!((u.files(), u.here[0], u.here[1]), (110, 40, 10));
        u.arrived("x/a.mp4", 90);
        assert_eq!(u.here[0], 100, "never more than there is");
    }
}
