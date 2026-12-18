// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! A DVD that is one image file, in any form the scan and the player both read (LIB-022):
//!
//! - an `.iso` or `.img` of 2048-byte sectors, read by `witty-isofs` straight away;
//! - a CD-style container, an `.nrg` or `.chd`, or an `.img`, `.bin` or `.iso` of raw 2352-byte sectors, whose data
//!   track `witty-disc-image` unwraps (`Disc::user_data`) into the 2048-byte sectors a file system is written in.
//!
//! The one file is all there is: a scan may read only the path it was sent (`readScanFile`) and an item's player
//! only its own files. So an image that needs a sheet beside it (`.cue`, `.ccd`, `.toc`, `.mds`) isn't looked
//! for, which is the same in the scan as in the player.

use std::{
    io,
    path::{Path, PathBuf},
    sync::Arc,
};
use witty_disc_fs::{DiscFs, Image, ImageFs, Kind, kind};
use witty_disc_image::{
    Disc,
    fs::{Entry, Fs, Meta, ReadAt, Src},
};

/// The endings of a one-file disc image, lower case and without the dot, as `extends.scan.extensions` lists them.
pub const ENDINGS: [&str; 5] = ["iso", "img", "bin", "nrg", "chd"];

/// Whether a file's name ends as a one-file image does.
pub fn is_image(name: &str) -> bool {
    let ending = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    ENDINGS.contains(&ending.as_str())
}

/// Opens one image file as a DVD. `name` is the file's name, `image` its bytes. An image that holds no DVD,
/// whatever else it holds, is a `NotFound` error, so nothing that isn't WittyDVD's is ever played or claimed as
/// a DVD.
pub fn open_dvd(name: &str, image: Arc<dyn Image>, size: u64) -> io::Result<ImageFs> {
    // The common case first: a plain image of 2048-byte sectors needs no unwrapping.
    if let Ok(fs) = ImageFs::from_image(name, Shared(image.clone()), size)
        && kind(&fs) == Some(Kind::Dvd)
    {
        return Ok(fs);
    }
    let path = PathBuf::from(name);
    let one = OneFile { path: path.clone(), image, size };
    let disc = Arc::new(Disc::open(Arc::new(one), &path).map_err(|e| not_a_dvd(&e.to_string()))?);
    for t in disc.tracks.iter().filter(|t| !t.audio) {
        let Some(data) = disc.user_data(t.number) else { continue };
        let len = data.len();
        if let Ok(fs) = ImageFs::from_image(name, UserData(data), len)
            && kind(&fs) == Some(Kind::Dvd)
        {
            return Ok(fs);
        }
    }
    Err(not_a_dvd("no track of it holds a DVD"))
}

/// Opens one image file as a DVD's files, boxed as the engine takes them.
pub fn open_dvd_boxed(name: &str, image: Arc<dyn Image>, size: u64) -> io::Result<Box<dyn DiscFs>> {
    Ok(Box::new(open_dvd(name, image, size)?))
}

fn not_a_dvd(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, format!("not a DVD image: {why}"))
}

struct Shared(Arc<dyn Image>);

impl Image for Shared {
    fn read_at(&self, buf: &mut [u8], offset: i64) -> io::Result<usize> {
        self.0.read_at(buf, offset)
    }
}

/// A data track's user data as a file system reads it: every read filled unless the track ends, where
/// `witty-disc-image` gives at most 64 sectors a call.
struct UserData(witty_disc_image::UserData);

impl Image for UserData {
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

/// The one file `witty-disc-image` may open: the image itself. Anything beside it (a sheet, a sidecar) isn't
/// there, so the image is read for what it is alone.
struct OneFile {
    path: PathBuf,
    image: Arc<dyn Image>,
    size: u64,
}

impl OneFile {
    fn is(&self, path: &Path) -> io::Result<()> {
        if path == self.path { Ok(()) } else { Err(io::Error::from(io::ErrorKind::NotFound)) }
    }
}

impl Fs for OneFile {
    fn stat(&self, path: &Path) -> io::Result<Meta> {
        self.is(path)?;
        Ok(Meta { is_file: true, len: self.size, ..Meta::default() })
    }
    fn lstat(&self, path: &Path) -> io::Result<Meta> {
        self.stat(path)
    }
    fn open(&self, path: &Path) -> io::Result<Src> {
        self.is(path)?;
        Ok(Arc::new(Bytes(self.image.clone())))
    }
    fn read_dir(&self, _: &Path) -> io::Result<Vec<Entry>> {
        Ok(vec![])
    }
    fn real_path(&self, path: &Path) -> io::Result<PathBuf> {
        Ok(path.to_path_buf())
    }
}

struct Bytes(Arc<dyn Image>);

impl ReadAt for Bytes {
    fn read_at(&self, buf: &mut [u8], off: u64) -> io::Result<usize> {
        let Ok(off) = i64::try_from(off) else { return Ok(0) };
        self.0.read_at(buf, off)
    }
}
