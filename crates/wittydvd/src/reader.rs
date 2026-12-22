// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! A disc made of a host item's files: each file is read by range through the Host API's `readItemFile`
//! (`GET /v1/items/{id}/files/{index}`, capability `media.read`), and together they are a
//! [`witty_disc_fs::DiscFs`] (`from_listed`): an item that is one `.iso` is read as an image, an item of
//! several files (a `VIDEO_TS` folder) as a folder.
//!
//! The engine reads synchronously (`Image::read_at`), the module is asynchronous. The choice: the engine runs
//! on a blocking thread (`tokio::task::spawn_blocking`), and each read there takes the runtime's
//! `Handle::block_on` for one ranged request. The main runtime is single-threaded, which is fine: it keeps
//! driving the requests while the blocking thread waits. A read must never be made from a runtime thread
//! (`block_on` would panic): [`open_item`] and the engine are called inside `spawn_blocking` only.

use crate::{image_route::BY_ROUTE, images::Found};
use std::{io, sync::Arc};
use tokio::runtime::Handle;
use witty::{
    Problem,
    host::{HostClient, Item},
    web::{HeaderMap, header},
};
use witty_disc_fs::{DiscFs, Image, Listed, ReadAhead, from_listed};

/// The most one ranged request asks for: a bigger read is made in pieces, so a request never holds much.
pub const MAX_PIECE: usize = 1 << 20;

/// Where bytes of one file come from: `read(offset, length)` gives up to `length` bytes from `offset`.
pub trait Fetch: Send + Sync {
    /// Blocking.
    fn fetch(&self, offset: u64, length: usize) -> io::Result<Vec<u8>>;
}

/// One file of an item, read by range from the host.
pub struct HostFile {
    host: HostClient,
    runtime: Handle,
    item: String,
    index: i64,
}

impl HostFile {
    /// A file of an item. `runtime` is the module's own runtime.
    pub fn new(host: HostClient, runtime: Handle, item: &str, index: i64) -> Self {
        Self { host, runtime, item: item.into(), index }
    }
}

fn problem(p: Problem) -> io::Error {
    let kind = match p.status {
        404 => io::ErrorKind::NotFound,
        403 | 401 => io::ErrorKind::PermissionDenied,
        _ => io::ErrorKind::Other,
    };
    io::Error::new(kind, format!("{}: {}", p.title, p.detail))
}

impl Fetch for HostFile {
    fn fetch(&self, offset: u64, length: usize) -> io::Result<Vec<u8>> {
        if length == 0 {
            return Ok(vec![]);
        }
        let range = format!("bytes={offset}-{}", offset + length as u64 - 1);
        let mut headers = HeaderMap::new();
        headers.insert(header::RANGE, range.parse().map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?);
        self.runtime.block_on(async {
            let r = self
                .host
                .read_item_file(&self.item, self.index, &witty::host::ReadItemFileParams::default(), headers)
                .await
                .map_err(problem)?;
            // A host that ignores Range sends the whole file: that is only taken when it is small.
            let partial = r.status().as_u16() == 206;
            let skip = if partial { 0 } else { usize::try_from(offset).unwrap_or(usize::MAX) };
            let most = length.saturating_add(skip).saturating_add(1);
            let bytes = axum::body::to_bytes(r.into_body(), most)
                .await
                .map_err(|e| io::Error::other(format!("the host didn't answer the range: {e}")))?;
            Ok(bytes.get(skip..).unwrap_or_default().iter().take(length).copied().collect())
        })
    }
}

/// The files a scan may read, by range through the Host API's `readScanFile` (`GET /v1/scan/files`, capability
/// `media.read`, at most 1 MiB a call): for ten minutes, the file it sent to `scanIdentify` and, for a sheet, the
/// files beside it.
pub struct ScanFiles {
    host: HostClient,
    runtime: Handle,
    library: String,
    /// The file the scan sent, and its size.
    sent: (String, u64),
}

impl ScanFiles {
    /// The files of `library`, where `sent` (of `size` bytes) was just sent. `runtime` is the module's own.
    pub fn new(host: HostClient, runtime: Handle, library: &str, sent: &str, size: u64) -> Self {
        Self { host, runtime, library: library.into(), sent: (sent.into(), size) }
    }
}

/// The whole size in a `Content-Range` such as `bytes 0-99/2048`.
fn total_of(v: &str) -> Option<u64> {
    v.rsplit_once('/')?.1.trim().parse().ok()
}

impl witty_disc_image::fs::range::RangeSource for ScanFiles {
    fn read_range(&self, path: &str, off: u64, len: u64) -> io::Result<witty_disc_image::fs::range::RangePart> {
        use witty_disc_image::fs::range::{RANGE_PART, RangePart};
        let len = len.min(RANGE_PART);
        if len == 0 {
            return Ok(RangePart { bytes: vec![], total: self.size(path).unwrap_or(off) });
        }
        let q = witty::host::ReadScanFileParams {
            library: self.library.clone(),
            path: path.into(),
            range: format!("bytes={off}-{}", off + len - 1),
        };
        self.runtime.block_on(async {
            let r = match self.host.read_scan_file(&q, HeaderMap::new()).await {
                Ok(r) => r,
                // From its end on there is nothing more.
                Err(p) if p.status == 416 => return Ok(RangePart { bytes: vec![], total: self.size(path).unwrap_or(off) }),
                Err(p) => return Err(problem(p)),
            };
            let total = r.headers().get(header::CONTENT_RANGE).and_then(|v| v.to_str().ok()).and_then(total_of);
            let bytes = axum::body::to_bytes(r.into_body(), len as usize + 1)
                .await
                .map_err(|e| io::Error::other(format!("the host didn't answer the range: {e}")))?;
            let bytes: Vec<u8> = bytes.iter().take(len as usize).copied().collect();
            let total = total.unwrap_or(off + bytes.len() as u64);
            Ok(RangePart { bytes, total })
        })
    }

    fn size(&self, path: &str) -> Option<u64> {
        (path == self.sent.0).then_some(self.sent.1)
    }
}

/// A file as the engine reads it: positioned reads of at most [`MAX_PIECE`] at a time, beyond the end giving
/// what is left.
pub struct Reader<F: Fetch> {
    fetch: F,
    size: u64,
    /// What the disc reads ahead, and this file's number in it.
    ahead: Option<(Arc<ReadAhead>, u64)>,
}

impl<F: Fetch> Reader<F> {
    /// A file of `size` bytes.
    pub fn new(fetch: F, size: u64) -> Self {
        Self { fetch, size, ahead: None }
    }

    /// The same, reading ahead for a reader that reads on; all files of a disc share one [`ReadAhead`].
    pub fn ahead(mut self, disc: &Arc<ReadAhead>) -> Self {
        self.ahead = Some((disc.clone(), disc.file()));
        self
    }
}

impl<F: Fetch> Image for Reader<F> {
    fn read_at(&self, buf: &mut [u8], offset: i64) -> io::Result<usize> {
        let Ok(offset) = u64::try_from(offset) else { return Err(io::Error::from(io::ErrorKind::InvalidInput)) };
        if offset >= self.size {
            return Ok(0);
        }
        let want = buf.len().min(usize::try_from(self.size - offset).unwrap_or(usize::MAX));
        let mut done = match &self.ahead {
            Some((a, file)) => a.read(*file, &mut buf[..want], offset, self.size, |at, len| self.fetch.fetch(at, len.min(MAX_PIECE))),
            None => 0,
        };
        while done < want {
            let piece = (want - done).min(MAX_PIECE);
            let got = self.fetch.fetch(offset + done as u64, piece)?;
            if got.is_empty() {
                break;
            }
            let n = got.len().min(piece);
            buf[done..done + n].copy_from_slice(&got[..n]);
            done += n;
        }
        Ok(done)
    }
}

/// An item's files, each read by `make(index, size)`.
pub fn listed(item: &Item, make: impl Fn(i64, u64) -> Arc<dyn Image>) -> Vec<Listed> {
    item.files
        .iter()
        .map(|f| Listed {
            path: if f.path.is_empty() { f.name.clone() } else { f.path.clone() },
            size: f.size,
            reader: make(f.index, u64::try_from(f.size).unwrap_or(0)),
        })
        .collect()
}

/// A disc from an item's files, each read by `make(index, size)`.
pub fn open_with(item: &Item, make: impl Fn(i64, u64) -> Arc<dyn Image>) -> io::Result<Box<dyn DiscFs>> {
    open_listed(&item.title, listed(item, make), BY_ROUTE)
}

/// A disc from an item's files as a session opens it. An image whose video the host can't stream (compressed, or
/// with whole sectors kept) is refused here, with why, until it can read the module's own route for it.
pub fn open_session(title: &str, files: Vec<Listed>) -> io::Result<Box<dyn DiscFs>> {
    session_files(title, files, BY_ROUTE)
}

pub(crate) fn session_files(title: &str, files: Vec<Listed>, by_route: bool) -> io::Result<Box<dyn DiscFs>> {
    let fs = open_listed(title, files, by_route)?;
    if let Some(f) = fs.files().first()
        && let Err(e) = fs.place(&f.path)
        && e.kind() == io::ErrorKind::Unsupported
    {
        return Err(e);
    }
    Ok(fs)
}

/// A disc from an item's files, whatever form it is in: a folder, an image, or a sheet with its data file.
pub(crate) fn open_listed(title: &str, files: Vec<Listed>, by_route: bool) -> io::Result<Box<dyn DiscFs>> {
    if files.is_empty() {
        return Err(io::Error::new(io::ErrorKind::NotFound, "the item has no files"));
    }
    match open_image(&files, by_route) {
        Ok(found) => Ok(Box::new(found.fs)),
        Err(_) => from_listed(title, files),
    }
}

/// The DVD in an item that is a disc image; an error for any other item.
pub(crate) fn open_image(files: &[Listed], by_route: bool) -> io::Result<Found> {
    // A disc image (one file, or a sheet with the files it names): a DVD in it is found whatever form the image
    // is in, as the scan found it (LIB-022).
    let sheets: Vec<&Listed> = files.iter().filter(|f| crate::images::is_sheet(&f.path)).collect();
    let main = match (files, sheets.as_slice()) {
        ([one], _) if crate::images::is_image(&one.path) => one.path.clone(),
        (_, [sheet]) => sheet.path.clone(),
        _ => return Err(io::Error::new(io::ErrorKind::NotFound, "the item isn't a disc image")),
    };
    let all = crate::images::Files::new(files.iter().map(|f| (f.path.clone(), f.reader.clone(), u64::try_from(f.size).unwrap_or(0))));
    crate::images::open_item_dvd(all, &main, by_route)
}

/// A disc from a host item, read through `readItemFile`. Call it inside `spawn_blocking`.
pub fn open_item(host: &HostClient, runtime: &Handle, item: &Item) -> io::Result<Box<dyn DiscFs>> {
    let ahead = Arc::new(ReadAhead::default());
    open_with(item, |index, size| Arc::new(Reader::new(HostFile::new(host.clone(), runtime.clone(), &item.id, index), size).ahead(&ahead)))
}
