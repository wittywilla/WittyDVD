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

use std::{io, sync::Arc};
use tokio::runtime::Handle;
use witty::{
    Problem,
    host::{HostClient, Item},
    web::{HeaderMap, header},
};
use witty_disc_fs::{DiscFs, Image, Listed, from_listed};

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

/// A file the scan just sent to `scanIdentify`, read by range through the Host API's `readScanFile`
/// (`GET /v1/scan/files`, capability `media.read`, at most 1 MiB a call, for ten minutes after it was sent).
pub struct ScanFile {
    host: HostClient,
    runtime: Handle,
    library: String,
    path: String,
}

impl ScanFile {
    /// The file at `path` of `library`, as `scanIdentify` named it. `runtime` is the module's own runtime.
    pub fn new(host: HostClient, runtime: Handle, library: &str, path: &str) -> Self {
        Self { host, runtime, library: library.into(), path: path.into() }
    }
}

impl Fetch for ScanFile {
    fn fetch(&self, offset: u64, length: usize) -> io::Result<Vec<u8>> {
        if length == 0 {
            return Ok(vec![]);
        }
        let q = witty::host::ReadScanFileParams {
            library: self.library.clone(),
            path: self.path.clone(),
            range: format!("bytes={offset}-{}", offset + length as u64 - 1),
        };
        self.runtime.block_on(async {
            let r = self.host.read_scan_file(&q, HeaderMap::new()).await.map_err(problem)?;
            let bytes = axum::body::to_bytes(r.into_body(), length.saturating_add(1))
                .await
                .map_err(|e| io::Error::other(format!("the host didn't answer the range: {e}")))?;
            Ok(bytes.iter().take(length).copied().collect())
        })
    }
}

/// A file as the engine reads it: positioned reads of at most [`MAX_PIECE`] at a time, beyond the end giving
/// what is left.
pub struct Reader<F: Fetch> {
    fetch: F,
    size: u64,
}

impl<F: Fetch> Reader<F> {
    /// A file of `size` bytes.
    pub fn new(fetch: F, size: u64) -> Self {
        Self { fetch, size }
    }
}

impl<F: Fetch> Image for Reader<F> {
    fn read_at(&self, buf: &mut [u8], offset: i64) -> io::Result<usize> {
        let Ok(offset) = u64::try_from(offset) else { return Err(io::Error::from(io::ErrorKind::InvalidInput)) };
        if offset >= self.size {
            return Ok(0);
        }
        let want = buf.len().min(usize::try_from(self.size - offset).unwrap_or(usize::MAX));
        let mut done = 0;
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

/// A disc from an item's files, each read by `make(index, size)`.
pub fn open_with(item: &Item, make: impl Fn(i64, u64) -> Arc<dyn Image>) -> io::Result<Box<dyn DiscFs>> {
    let files = item
        .files
        .iter()
        .map(|f| Listed {
            path: if f.path.is_empty() { f.name.clone() } else { f.path.clone() },
            size: f.size,
            reader: make(f.index, u64::try_from(f.size).unwrap_or(0)),
        })
        .collect::<Vec<_>>();
    if files.is_empty() {
        return Err(io::Error::new(io::ErrorKind::NotFound, "the item has no files"));
    }
    // One image file: a DVD in it is found whatever form the image is in, as the scan found it (LIB-022).
    if let [one] = files.as_slice()
        && crate::images::is_image(&one.path)
        && let Ok(fs) = crate::images::open_dvd_boxed(&one.path, one.reader.clone(), u64::try_from(one.size).unwrap_or(0))
    {
        return Ok(fs);
    }
    from_listed(&item.title, files)
}

/// A disc from a host item, read through `readItemFile`. Call it inside `spawn_blocking`.
pub fn open_item(host: &HostClient, runtime: &Handle, item: &Item) -> io::Result<Box<dyn DiscFs>> {
    open_with(item, |index, size| Arc::new(Reader::new(HostFile::new(host.clone(), runtime.clone(), &item.id, index), size)))
}
