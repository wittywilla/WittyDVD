// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! Which disc images are DVDs (LIB-022): the scan's `scanIdentify` for `.iso` and `.img` files. WittyDVD looks
//! inside each one and claims it as `dvd-iso` only when it holds a DVD (`VIDEO_TS/VIDEO_TS.IFO`); a Blu-ray image
//! is WittyBluray's, an audio CD image WittyCD's, and a data image stays the host's, so none of those is claimed.
//!
//! The bytes come through [`Fetch`], the same ranged reads a disc's files are played with, cut to
//! [`crate::reader::MAX_PIECE`]. In the module it will be the Host API's `readScanFile`
//! (`GET /v1/scan/files?library=&path=`, capability `media.read`, at most 1 MiB a call, only for a path the scan
//! just sent), which module-sdk is adding. Until that call is in the SDK, `witty.json` doesn't ask for `identify`
//! and nothing is claimed: a claim by name alone would make Blu-ray, audio and data images into broken DVDs.
//! More endings (BIN/CUE, CCD, TOC, NRG, MDF, CHD) come with WittyDisc's shared `witty-disc-image` readers.

use crate::reader::{Fetch, Reader};
use std::path::Path;
use witty::module::{Identified, Identify};
use witty_disc_fs::{ImageFs, Kind, kind};

/// The endings looked inside, lower case and without the dot, as `extends.scan.extensions` will list them.
pub const ENDINGS: [&str; 2] = ["iso", "img"];

/// The library kinds a DVD image is looked for in: the module's `libraryKinds`. A music library's images are
/// audio CDs (WittyCD's).
pub const LIBRARY_KINDS: [&str; 5] = ["movies", "shows", "anime", "videos", "discs"];

/// The smallest image that can hold a DVD: the 16 empty sectors at the start, the volume descriptors and a
/// `VIDEO_TS.IFO`. Anything smaller isn't read at all.
pub const MIN_SIZE: i64 = 32 * 2048;

/// Whether a file is worth reading: an image ending, in a library where DVDs are, not a system's sidecar
/// (`._name`), and big enough to be a disc.
pub fn wanted(i: &Identify) -> bool {
    let name = Path::new(&i.path).file_name().and_then(|n| n.to_str()).unwrap_or_default();
    let ending = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    !name.starts_with("._")
        && ENDINGS.contains(&ending.as_str())
        && LIBRARY_KINDS.contains(&i.kind.as_str())
        && i.size.is_some_and(|s| s >= MIN_SIZE)
}

/// Says whether an image is a DVD, reading only what its file systems need. Blocking: called off the runtime's
/// thread, as the engine is.
pub fn identify(i: &Identify, fetch: impl Fetch + 'static) -> Identified {
    if !wanted(i) {
        return Identified::default();
    }
    let size = i.size.unwrap_or_default() as u64;
    let name = Path::new(&i.path).file_name().and_then(|n| n.to_str()).unwrap_or_default();
    match ImageFs::from_image(name, Reader::new(fetch, size), size) {
        Ok(fs) if kind(&fs) == Some(Kind::Dvd) => {
            let stem = Path::new(name).file_stem().and_then(|s| s.to_str()).unwrap_or(name).trim();
            Identified { claim: true, kind: Some("dvd-iso".into()), title: Some(stem.to_owned()), ..Default::default() }
        }
        // Another disc, a data image, or no image at all: not WittyDVD's.
        _ => Identified::default(),
    }
}
