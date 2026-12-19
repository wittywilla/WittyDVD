// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! Which disc images are DVDs (LIB-022): the scan's `scanIdentify` for disc images (`.iso`, `.img`, `.bin`,
//! `.nrg`, `.chd`, and the sheets `.cue`, `.ccd`, `.toc`, `.mds`). WittyDVD looks inside each one and claims it as
//! `dvd-iso` only when it holds a DVD (`VIDEO_TS/VIDEO_TS.IFO`), as a plain image or in a CD-style image's data
//! track ([`crate::images`]); a Blu-ray image is WittyBluray's, an audio CD image WittyCD's, and a data image stays
//! the host's, so none of those is claimed. A claim by name alone would make them broken DVDs.
//!
//! The bytes come through a [`RangeSource`]: in the module, the Host API's `readScanFile`
//! ([`crate::reader::ScanFiles`]), at most 1 MiB a call, for the file the scan sent and, for a sheet, the files
//! beside it.

use crate::reader::ScanFiles;
use std::{
    path::Path,
    sync::{Arc, Mutex},
};
use witty::{
    Cx, Problem,
    module::{Identified, Identify},
};
use witty_disc_image::fs::range::RangeSource;

/// The library kinds a DVD image is looked for in: the module's `libraryKinds`. A music library's images are
/// audio CDs (WittyCD's).
pub const LIBRARY_KINDS: [&str; 5] = ["movies", "shows", "anime", "videos", "discs"];

/// The smallest image that can hold a DVD: the 16 empty sectors at the start, the volume descriptors and a
/// `VIDEO_TS.IFO`. Anything smaller isn't read at all.
pub const MIN_SIZE: i64 = 32 * 2048;

/// Whether a file is worth reading: an image ending, in a library where DVDs are, not a system's sidecar
/// (`._name`), and big enough to be a disc (a sheet is small: the disc is in the files it names).
pub fn wanted(i: &Identify) -> bool {
    let name = Path::new(&i.path).file_name().and_then(|n| n.to_str()).unwrap_or_default();
    !name.starts_with("._")
        && crate::images::is_image(name)
        && LIBRARY_KINDS.contains(&i.kind.as_str())
        && i.size.is_some_and(|s| s > 0 && (s >= MIN_SIZE || crate::images::is_sheet(name)))
}

/// Says whether an image is a DVD, reading only what its file systems need. Blocking: called off the runtime's
/// thread, as the engine is.
pub fn identify(i: &Identify, src: Arc<dyn RangeSource>) -> Identified {
    if !wanted(i) {
        return Identified::default();
    }
    let name = Path::new(&i.path).file_name().and_then(|n| n.to_str()).unwrap_or_default();
    let seen = Arc::new(Seen { src, sent: i.path.clone(), read: Mutex::new(vec![]) });
    match crate::images::open_dvd(seen.clone(), &i.path) {
        Ok(_) => {
            let stem = Path::new(name).file_stem().and_then(|s| s.to_str()).unwrap_or(name).trim();
            // A sheet's item is the sheet and the files it named, as they were read: the host makes them one item.
            let files = seen.read.lock().unwrap_or_else(|e| e.into_inner()).clone();
            Identified { claim: true, kind: Some("dvd-iso".into()), title: Some(stem.to_owned()), files, ..Default::default() }
        }
        // Another disc, a data image, or no image at all: not WittyDVD's.
        Err(_) => Identified::default(),
    }
}

/// The most files a claim may name beside its own.
pub const MAX_FILES: usize = 64;

/// A source that remembers which other files of the same folder were read, in order: the files a sheet named.
struct Seen {
    src: Arc<dyn RangeSource>,
    sent: String,
    read: Mutex<Vec<String>>,
}

impl RangeSource for Seen {
    fn read_range(&self, path: &str, off: u64, len: u64) -> std::io::Result<witty_disc_image::fs::range::RangePart> {
        let part = self.src.read_range(path, off, len)?;
        let folder = |p: &str| p.rsplit_once('/').map_or("", |(f, _)| f).to_owned();
        let mut read = self.read.lock().unwrap_or_else(|e| e.into_inner());
        if path != self.sent && folder(path) == folder(&self.sent) && !read.iter().any(|p| p == path) && read.len() < MAX_FILES {
            read.push(path.to_owned());
        }
        Ok(part)
    }

    fn size(&self, path: &str) -> Option<u64> {
        self.src.size(path)
    }
}

/// The module's `scanIdentify`: reads the file the scan sent through `readScanFile`, on a blocking thread, as the
/// engine reads.
pub async fn on_host(cx: Cx, i: Identify) -> Result<Identified, Problem> {
    if !wanted(&i) {
        return Ok(Identified::default());
    }
    let size = u64::try_from(i.size.unwrap_or_default()).unwrap_or(0);
    let src = Arc::new(ScanFiles::new(cx.host().clone(), tokio::runtime::Handle::current(), &i.library, &i.path, size));
    tokio::task::spawn_blocking(move || identify(&i, src))
        .await
        .map_err(|e| Problem::new(500, "WD0500", "The image couldn't be read", e.to_string()))
}
