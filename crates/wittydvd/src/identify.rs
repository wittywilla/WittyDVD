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
use std::{path::Path, sync::Arc};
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
    match crate::images::open_dvd(src, &i.path) {
        Ok(_) => {
            let stem = Path::new(name).file_stem().and_then(|s| s.to_str()).unwrap_or(name).trim();
            Identified { claim: true, kind: Some("dvd-iso".into()), title: Some(stem.to_owned()), ..Default::default() }
        }
        // Another disc, a data image, or no image at all: not WittyDVD's.
        Err(_) => Identified::default(),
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
