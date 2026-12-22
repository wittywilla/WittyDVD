// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! A DVD that is a disc image, in any form the scan and the player both read (LIB-022):
//!
//! - an `.iso`, `.img` or `.bin` of 2048-byte sectors, read by `witty-isofs` straight away;
//! - a CD-style image, whose data track `witty-disc-image` unwraps (`Disc::user_data`) into the 2048-byte sectors
//!   a file system is written in: an `.nrg` or `.chd`, an `.img`, `.bin` or `.iso` of raw 2352-byte sectors, or a
//!   sheet (`.cue`, `.ccd`, `.toc`, `.mds`) with the data file it names beside it.
//!
//! Every file is read by range through a [`RangeSource`]: in the scan, the Host API's `readScanFile`, which serves
//! the file the scan sent and, for a sheet, the files beside it; in the player, the item's own files
//! (`readItemFile`). `witty-disc-image`'s [`RangeFs`] makes that a file system the image readers open.

use std::{
    collections::HashMap,
    io,
    sync::{Arc, Mutex},
};
use witty_disc_fs::{Image, ImageFs, Kind, kind};
use witty_disc_image::{
    Disc, UserData,
    fs::{
        Fs, Src,
        range::{RANGE_BLOCK, RANGE_PART, RangeFs, RangePart, RangeSource, relative},
    },
};

/// The endings of a disc image, lower case and without the dot, as `extends.scan.extensions` lists them (with
/// the dot there).
pub const ENDINGS: [&str; 9] = ["iso", "img", "bin", "nrg", "chd", "cue", "ccd", "toc", "mds"];

/// The endings that may be plain 2048-byte sectors, tried with `witty-isofs` first.
const PLAIN: [&str; 3] = ["iso", "img", "bin"];

/// The sync pattern at the start of every raw 2352-byte sector.
const SYNC: [u8; 12] = [0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0];

/// A sheet: the image is in the files it names beside it.
pub const SHEETS: [&str; 4] = ["cue", "ccd", "toc", "mds"];

fn ending(name: &str) -> String {
    name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default()
}

/// Whether a file's name ends as a disc image does.
pub fn is_image(name: &str) -> bool {
    ENDINGS.contains(&ending(name).as_str())
}

/// Whether a file's name ends as a sheet does.
pub fn is_sheet(name: &str) -> bool {
    SHEETS.contains(&ending(name).as_str())
}

/// Opens the image at `path` (relative to the library, `/` between folders) as a DVD, reading it and anything
/// beside it through `src`. An image that holds no DVD, whatever else it holds, is a `NotFound` error, so nothing
/// that isn't WittyDVD's is ever played or claimed as a DVD.
pub fn open_dvd(src: Arc<dyn RangeSource>, path: &str) -> io::Result<ImageFs> {
    Ok(open_listed(src, path, &str::to_owned, false)?.fs)
}

/// A DVD found in an image.
pub struct Found {
    /// Its files.
    pub fs: ImageFs,
    /// Its sectors, when they lie in no file as one run of bytes: only this reads them.
    pub data: Option<UserData>,
}

/// [`open_dvd`], where `listed` spells a path as the host lists it: that is what a stream's bytes are named by. With
/// `by_route`, sectors that lie in no file are named as the module's own route has them (image_route.rs).
fn open_listed(src: Arc<dyn RangeSource>, path: &str, listed: &dyn Fn(&str) -> String, by_route: bool) -> io::Result<Found> {
    let name = path.rsplit('/').next().unwrap_or(path);
    let fs = Arc::new(RangeFs::new(Arc::new(Blocks::new(src))));
    let rooted = RangeFs::path_of(path);
    // The common case first: a plain image of 2048-byte sectors needs no unwrapping.
    if PLAIN.contains(&ending(name).as_str()) {
        let size = fs.stat(&rooted)?.len;
        let file = fs.open(&rooted)?;
        // A `.bin` is mostly raw sectors, which start with their sync pattern: no file system of 2048-byte
        // sectors is read from them, so such an image goes straight to its data track. (An `.iso` or `.img` is
        // mostly plain, and its file systems don't need its first block: it isn't read for this.)
        let mut head = [0u8; 12];
        let raw = ending(name) == "bin" && Bytes(file.clone()).read_at(&mut head, 0)? == head.len() && head == SYNC;
        if !raw {
            match ImageFs::from_image(name, Bytes(file), size) {
                Ok(dvd) if kind(&dvd) == Some(Kind::Dvd) => return Ok(Found { fs: dvd.inside(&listed(path), Some(0)), data: None }),
                // A file system read whole from 2048-byte sectors that holds no DVD: read as a CD-style image, its
                // data track would be the same sectors, so it isn't read again.
                Ok(_) => return Err(not_a_dvd("it holds another disc, or data")),
                Err(_) => {}
            }
        }
    }
    let disc = Arc::new(Disc::open(fs, &rooted).map_err(|e| not_a_dvd(&e.to_string()))?);
    for t in disc.tracks.iter().filter(|t| !t.audio) {
        let Some(data) = disc.user_data(t.number) else { continue };
        let len = data.len();
        let place = data.place();
        if let Ok(dvd) = ImageFs::from_image(name, Bytes(Arc::new(data.clone())), len)
            && kind(&dvd) == Some(Kind::Dvd)
        {
            // Where its video lies in the item's own file, for the host to stream it.
            let place = place.and_then(|(file, at)| Some((relative(&file)?, i64::try_from(at).ok()?)));
            return Ok(match place {
                Some((file, at)) => Found { fs: dvd.inside(&listed(&file), Some(at)), data: None },
                None if by_route => Found { fs: dvd.inside(crate::image_route::SOURCE, Some(0)), data: Some(data) },
                None => Found { fs: dvd.inside(&listed(path), None), data: Some(data) },
            });
        }
    }
    Err(not_a_dvd("no track of it holds a DVD"))
}

/// How many blocks [`Blocks`] keeps: a megabyte.
pub const KEEP: usize = 16;

/// A [`RangeSource`] that asks for every small read as whole aligned blocks of [`RANGE_BLOCK`] and keeps the
/// latest [`KEEP`] of them, of any file. The file systems' small reads, the size of a file and the second look
/// at an image (as a CD-style image, after it wasn't plain sectors) are answered from what the host already
/// sent: each host call is a round trip, and a small machine's library has thousands of images. Reads bigger
/// than a block go straight through.
pub struct Blocks {
    src: Arc<dyn RangeSource>,
    /// (path, block start, the block), newest last.
    kept: Mutex<Vec<(String, u64, Arc<RangePart>)>>,
}

impl Blocks {
    /// Reads through `src`.
    pub fn new(src: Arc<dyn RangeSource>) -> Self {
        Self { src, kept: Mutex::new(Vec::with_capacity(KEEP)) }
    }

    fn block(&self, path: &str, start: u64) -> io::Result<Arc<RangePart>> {
        {
            let mut kept = self.kept.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(i) = kept.iter().position(|(p, s, _)| *s == start && p == path) {
                let hit = kept.remove(i);
                let part = hit.2.clone();
                kept.push(hit);
                return Ok(part);
            }
        }
        let part = Arc::new(self.src.read_range(path, start, RANGE_BLOCK)?);
        let mut kept = self.kept.lock().unwrap_or_else(|e| e.into_inner());
        if kept.len() >= KEEP {
            kept.remove(0);
        }
        kept.push((path.to_owned(), start, part.clone()));
        Ok(part)
    }
}

impl RangeSource for Blocks {
    fn read_range(&self, path: &str, off: u64, len: u64) -> io::Result<RangePart> {
        // Only what fits in one block is kept: a bigger read, or one of a block's size that straddles two, goes
        // straight through in one call.
        if len == 0 || len > RANGE_BLOCK || (len == RANGE_BLOCK && !off.is_multiple_of(RANGE_BLOCK)) {
            return self.src.read_range(path, off, len);
        }
        let want = len as usize;
        let mut bytes = Vec::with_capacity(want);
        let mut total = 0;
        while bytes.len() < want {
            let at = off + bytes.len() as u64;
            let start = at - at % RANGE_BLOCK;
            let block = self.block(path, start)?;
            total = block.total;
            let have = block.bytes.get((at - start) as usize..).unwrap_or_default();
            let n = have.len().min(want - bytes.len());
            bytes.extend_from_slice(&have[..n]);
            // A block shorter than a block is the file's end.
            if n == 0 || (block.bytes.len() as u64) < RANGE_BLOCK {
                break;
            }
        }
        Ok(RangePart { bytes, total })
    }

    fn size(&self, path: &str) -> Option<u64> {
        self.src.size(path).or_else(|| {
            let kept = self.kept.lock().unwrap_or_else(|e| e.into_inner());
            kept.iter().find(|(p, _, _)| p == path).map(|(_, _, b)| b.total)
        })
    }
}

fn not_a_dvd(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, format!("not a DVD image: {why}"))
}

/// Bytes read at offsets, as `witty-isofs` reads an image: every read filled unless the bytes end.
struct Bytes(Src);

impl Image for Bytes {
    fn read_at(&self, buf: &mut [u8], offset: i64) -> io::Result<usize> {
        let Ok(offset) = u64::try_from(offset) else { return Err(io::Error::from(io::ErrorKind::InvalidInput)) };
        let mut done = 0;
        while done < buf.len() {
            match self.0.read_at(&mut buf[done..], offset + done as u64)? {
                0 => break,
                n => done += n,
            }
        }
        Ok(done)
    }
}

/// An item's files as a [`RangeSource`], by their paths: each read through its own reader, its size from the
/// item's listing. A name is found as the host's `readScanFile` finds a sheet's file: exactly, or else the one
/// file in the same folder whose name differs only in ASCII case (two such are neither), so what the scan claimed
/// plays.
#[derive(Clone)]
pub struct Files(HashMap<String, (Arc<dyn Image>, u64)>);

impl Files {
    /// The files, as `(path, reader, size)`.
    pub fn new(files: impl IntoIterator<Item = (String, Arc<dyn Image>, u64)>) -> Self {
        Self(files.into_iter().map(|(p, r, n)| (p, (r, n))).collect())
    }

    fn find(&self, path: &str) -> Option<(&String, &(Arc<dyn Image>, u64))> {
        if let Some(f) = self.0.get_key_value(path) {
            return Some(f);
        }
        let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
        let mut like = self.0.iter().filter(|(p, _)| {
            let (f, n) = p.rsplit_once('/').unwrap_or(("", p));
            f == folder && n.eq_ignore_ascii_case(name)
        });
        match (like.next(), like.next()) {
            (Some(f), None) => Some(f),
            _ => None,
        }
    }
}

impl RangeSource for Files {
    fn read_range(&self, path: &str, off: u64, len: u64) -> io::Result<RangePart> {
        let (_, (reader, total)) = self.find(path).ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        let want = len.min(RANGE_PART).min(total.saturating_sub(off));
        let mut bytes = vec![0; want as usize];
        let n = if want == 0 { 0 } else { reader.read_at(&mut bytes, i64::try_from(off).unwrap_or(i64::MAX))? };
        bytes.truncate(n);
        Ok(RangePart { bytes, total: *total })
    }

    fn size(&self, path: &str) -> Option<u64> {
        self.find(path).map(|(_, (_, n))| *n)
    }
}

/// Opens an item's image as a DVD: `main` is the image (or its sheet).
pub fn open_item_dvd(files: Files, main: &str, by_route: bool) -> io::Result<Found> {
    let names = files.clone();
    let listed = |p: &str| names.find(p).map_or_else(|| p.to_owned(), |(name, _)| name.clone());
    open_listed(Arc::new(files), main, &listed, by_route)
}
