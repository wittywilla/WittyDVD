// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! `GET /discs/{item}/image/{key}`: the 2048-byte sectors of a disc image whose video lies in no file as one run of
//! bytes (raw 2352-byte sectors, a compressed `.chd`), for the host's `transcode` to read by range. The extents of
//! such a disc's streams count in these bytes.
//!
//! The host names the route in `transcode`'s request and reads it over the module's own socket; nobody else may call
//! it ([`BY_ROUTE`] says that such images play this way).
//!
//! In front of the bytes: the address has a [`secret`] only the host is told, the person must see the item, the disc is
//! checked for protection as a session checks it, and every sector read is looked at before it is sent.

use crate::{
    engine_glue,
    host::{CxServer, Server},
    images, reader,
};
use axum::{
    body::Body,
    extract::Path,
    response::{IntoResponse, Response},
};
use std::{
    hash::{DefaultHasher, Hash, Hasher},
    io,
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore};
use witty::{
    Cx, Problem,
    host::Item,
    web::{HeaderMap, StatusCode, header},
};
use witty_disc_fs::{Listed, ReadAhead};
use witty_disc_image::fs::ReadAt;
use witty_dvd::{Opened, navpack::pack_scrambled, player::check_protection};

/// Whether such images play through this route.
pub const BY_ROUTE: bool = true;

/// What a stream's bytes are named by when they come from here. No file of an item has such a path.
pub const SOURCE: &str = "//image";

/// A DVD's sector.
const SECTOR: u64 = 2048;

/// The most one read makes, in whole sectors: what a stream holds in memory.
const PIECE: u64 = 128 * SECTOR;

/// How many images stay open for the next request, each with about two megabytes, and for how long.
const MOST_OPEN: usize = 4;
const KEEP_OPEN: Duration = Duration::from_secs(300);

/// How many answers are sent at once: two for each of the 16 discs that may be open.
const MOST_ANSWERS: usize = 32;

static ANSWERS: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(MOST_ANSWERS)));

/// The images open now, by [`tag_of`], the latest used last.
static OPEN: LazyLock<Mutex<Vec<(String, Instant, Arc<Sectors>)>>> = LazyLock::new(Mutex::default);

/// The part of the address only the host is told, new each time the module starts. Someone who may see a disc may not
/// always download it.
fn secret() -> &'static str {
    static SECRET: LazyLock<String> = LazyLock::new(|| {
        let mut b = [0u8; 32];
        getrandom::fill(&mut b).expect("the system's random numbers");
        b.iter().map(|b| format!("{b:02x}")).collect()
    });
    &SECRET
}

/// The operationId of the route in `api.json`.
const ROUTE: &str = "discImageBytes";

/// The route the host reads an item's sectors from, as `transcode`'s `route` takes it.
pub fn route(item: &str) -> serde_json::Value {
    serde_json::json!({"operationId": ROUTE, "path": {"item": item, "key": secret()}})
}

/// Compares without telling by the time it takes how much was right.
fn is_secret(key: &str) -> bool {
    let want = secret().as_bytes();
    key.len() == want.len() && key.bytes().zip(want).fold(0, |d, (a, b)| d | (a ^ b)) == 0
}

/// Names the bytes: the same as long as the item's files are.
fn tag_of(item: &Item) -> String {
    let mut h = DefaultHasher::new();
    engine_glue::key(item).hash(&mut h);
    for f in &item.files {
        format!("{:?}", f.modified).hash(&mut h);
    }
    format!("\"{:016x}\"", h.finish())
}

/// An image's sectors, of a disc that isn't protected.
pub struct Sectors {
    data: Box<dyn ReadAt>,
    len: u64,
    tag: String,
}

fn protected() -> Problem {
    Problem::new(403, "WD0403", "This disc is encrypted", "encrypted discs aren't supported").fix("Nothing was changed or copied.")
}

impl Sectors {
    /// Sectors nobody has checked: [`open`] checks the disc first.
    pub(crate) fn new(data: Box<dyn ReadAt>, len: u64, tag: &str) -> Self {
        Self { data, len, tag: tag.into() }
    }

    /// The bytes from `at`, up to `to` or a piece's length. A scrambled sector is never given (`PermissionDenied`), and
    /// bytes the image doesn't have are an error, for the length was already told.
    fn piece(&self, at: u64, to: u64) -> io::Result<Vec<u8>> {
        let from = at - at % SECTOR;
        let end = to.min(self.len).next_multiple_of(SECTOR).min(from + PIECE).min(self.len);
        let mut b = vec![0; usize::try_from(end.saturating_sub(from)).map_err(io::Error::other)?];
        let mut done = 0;
        while done < b.len() {
            match self.data.read_at(&mut b[done..], from + done as u64)? {
                0 => return Err(io::ErrorKind::UnexpectedEof.into()),
                n => done += n,
            }
        }
        if b.chunks(SECTOR as usize).any(pack_scrambled) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        b.truncate((to.min(end) - from) as usize);
        b.drain(..(at - from) as usize);
        Ok(b)
    }
}

/// Opens an item's image for the route. Blocking. A protected disc is refused here as a session refuses it.
pub(crate) fn open(title: &str, files: Vec<Listed>, tag: &str) -> Result<Sectors, Problem> {
    let unreadable = |e: String| Problem::new(422, "WD0422", "This disc can't be read", e);
    let found = reader::open_image(&files, true).map_err(|e| unreadable(e.to_string()))?;
    let Some(data) = found.data else {
        return Err(Problem::new(404, "WD0408", "No such image", "this disc's video is read from its own files"));
    };
    let disc = Opened::from_fs(Box::new(found.fs), title).map_err(|e| unreadable(e.to_string()))?;
    check_protection(&disc, false).map_err(|_| protected())?;
    let len = data.len();
    Ok(Sectors::new(Box::new(data), len, tag))
}

/// The item's image, open already or opened now. One is opened at a time.
async fn opened(cx: &Cx, item: Item) -> Result<Arc<Sectors>, Problem> {
    let tag = tag_of(&item);
    let mut open = OPEN.lock().await;
    open.retain(|(_, used, _)| used.elapsed() < KEEP_OPEN);
    if let Some(i) = open.iter().position(|(t, ..)| *t == tag) {
        let (tag, _, image) = open.remove(i);
        open.push((tag, Instant::now(), image.clone()));
        return Ok(image);
    }
    // Room first, so the one that goes is gone before the next is read.
    if open.len() >= MOST_OPEN {
        open.remove(0);
    }
    let (host, runtime, name) = (cx.host().clone(), tokio::runtime::Handle::current(), tag.clone());
    let image = tokio::task::spawn_blocking(move || {
        let ahead = Arc::new(ReadAhead::default());
        let files = reader::listed(&item, |index, size| {
            Arc::new(reader::Reader::new(reader::HostFile::new(host.clone(), runtime.clone(), &item.id, index), size).ahead(&ahead))
        });
        self::open(&item.title, files, &name)
    })
    .await
    .map_err(|e| Problem::new(500, "WD0500", "The image wasn't opened", e.to_string()))??;
    let image = Arc::new(image);
    open.push((tag, Instant::now(), image.clone()));
    Ok(image)
}

/// The one range a request asks for, as its first byte and the one after its last. `None` for the whole; `Err` for a
/// range the image doesn't have. Several ranges are answered with the whole, as HTTP allows.
fn range(asked: Option<&str>, len: u64) -> Result<Option<(u64, u64)>, ()> {
    let Some(spec) = asked.and_then(|r| r.trim().strip_prefix("bytes=")).filter(|s| !s.contains(',')) else { return Ok(None) };
    let (a, b) = spec.split_once('-').ok_or(())?;
    let number = |s: &str| s.trim().parse::<u64>().map_err(drop);
    let (from, to) = match (a.trim(), b.trim()) {
        ("", n) => (len.saturating_sub(number(n)?), len),
        (a, "") => (number(a)?, len),
        (a, b) => (number(a)?, number(b)?.saturating_add(1).min(len)),
    };
    if from < to { Ok(Some((from, to))) } else { Err(()) }
}

async fn piece(image: &Arc<Sectors>, at: u64, to: u64) -> io::Result<Vec<u8>> {
    let image = image.clone();
    tokio::task::spawn_blocking(move || image.piece(at, to)).await.map_err(io::Error::other)?
}

/// Answers a request for an image's bytes. The next piece is read when the last one is taken, so a reader that waits
/// costs one piece.
pub(crate) async fn answer(image: Arc<Sectors>, headers: &HeaderMap) -> Result<Response, Problem> {
    let said = |name: header::HeaderName| headers.get(name).and_then(|v| v.to_str().ok());
    let fixed =
        [(header::ACCEPT_RANGES, "bytes".to_string()), (header::ETAG, image.tag.clone()), (header::CACHE_CONTROL, "no-store".into())];
    if said(header::IF_MATCH).is_some_and(|m| m.trim() != "*" && !m.split(',').any(|t| t.trim() == image.tag)) {
        return Ok((StatusCode::PRECONDITION_FAILED, fixed).into_response());
    }
    // A range of other bytes than these isn't answered as one.
    let same = said(header::IF_RANGE).is_none_or(|t| t.trim() == image.tag);
    let len = image.len;
    let asked = match range(said(header::RANGE).filter(|_| same), len) {
        Ok(r) => r,
        Err(()) => {
            return Ok((StatusCode::RANGE_NOT_SATISFIABLE, fixed, [(header::CONTENT_RANGE, format!("bytes */{len}"))]).into_response());
        }
    };
    let place = ANSWERS
        .clone()
        .try_acquire_owned()
        .map_err(|_| Problem::new(503, "WD0429", "Too many streams", format!("at most {MOST_ANSWERS} at once")))?;
    let (from, to) = asked.unwrap_or((0, len));
    // The first piece is read before anything is said, so a protected or broken image gets a real answer.
    let first = piece(&image, from, to).await.map_err(|e| match e.kind() {
        io::ErrorKind::PermissionDenied => protected(),
        _ => Problem::new(502, "WD0422", "This disc can't be read", e.to_string()),
    })?;
    let left = Left { at: from + first.len() as u64, to, first: Some(first), image, _place: place };
    let body = Body::from_stream(futures_util::stream::try_unfold(left, Left::next));
    let length = [(header::CONTENT_TYPE, "application/octet-stream".to_string()), (header::CONTENT_LENGTH, (to - from).to_string())];
    Ok(match asked {
        Some(_) => {
            let place = [(header::CONTENT_RANGE, format!("bytes {from}-{}/{len}", to - 1))];
            (StatusCode::PARTIAL_CONTENT, fixed, length, place, body).into_response()
        }
        None => (StatusCode::OK, fixed, length, body).into_response(),
    })
}

/// What an answer has still to send.
struct Left {
    image: Arc<Sectors>,
    at: u64,
    to: u64,
    first: Option<Vec<u8>>,
    _place: OwnedSemaphorePermit,
}

impl Left {
    async fn next(mut self) -> io::Result<Option<(Vec<u8>, Self)>> {
        if let Some(first) = self.first.take() {
            return Ok(Some((first, self)));
        }
        if self.at >= self.to {
            return Ok(None);
        }
        let b = piece(&self.image, self.at, self.to).await?;
        self.at += b.len() as u64;
        Ok(Some((b, self)))
    }
}

/// The route. Whoever hasn't the secret, or may not see the item, is told there is no such thing.
pub async fn get_image(cx: Cx, Path((id, key)): Path<(String, String)>, headers: HeaderMap) -> Result<Response, Problem> {
    let none = || Problem::new(404, "WD0408", "No such image", "");
    if !is_secret(&key) {
        return Err(none());
    }
    let item = CxServer(&cx).item(&id).await.map_err(|e| if matches!(e.status, 403 | 404) { none() } else { e })?;
    if !engine_glue::KINDS.contains(&item.kind.as_str()) || !item.files.iter().any(|f| images::is_image(&f.name)) {
        return Err(none());
    }
    answer(opened(&cx, item).await?, &headers).await
}

/// A request as `transcode` takes it: bytes that come from here are named by the route, not by a file of the media.
pub fn name_source(item: &str, request: &mut serde_json::Value) {
    let files = request["media"]["files"].as_array();
    if files.is_some_and(|f| f.len() == 1 && f[0] == SOURCE) {
        request["media"]["files"] = serde_json::json!([]);
        request["route"] = route(item);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_range_is_read_exactly_or_refused() {
        for (asked, want) in [
            (None, Ok(None)),
            (Some("bytes=0-"), Ok(Some((0, 100)))),
            (Some("bytes=10-19"), Ok(Some((10, 20)))),
            (Some("bytes=90-5000"), Ok(Some((90, 100)))),
            (Some("bytes=-7"), Ok(Some((93, 100)))),
            (Some("bytes=0-18446744073709551615"), Ok(Some((0, 100)))),
            (Some("bytes=0-1,5-6"), Ok(None)),
            (Some("bytes=100-"), Err(())),
            (Some("bytes=-0"), Err(())),
            (Some("bytes=9-3"), Err(())),
            (Some("bytes=x-3"), Err(())),
        ] {
            assert_eq!(range(asked, 100), want, "{asked:?}");
        }
    }

    fn plain(sectors: u64) -> Vec<u8> {
        (0..sectors * SECTOR).map(|n| (n % 251) as u8).collect()
    }

    async fn ask(image: &Arc<Sectors>, h: &[(header::HeaderName, &str)]) -> (u16, HeaderMap, Result<Vec<u8>, axum::Error>) {
        let headers = h.iter().map(|(n, v)| (n.clone(), v.parse().unwrap())).collect();
        let r = match answer(image.clone(), &headers).await {
            Ok(r) => r,
            Err(p) => return (p.status, HeaderMap::new(), Ok(vec![])),
        };
        let (status, headers) = (r.status().as_u16(), r.headers().clone());
        (status, headers, axum::body::to_bytes(r.into_body(), usize::MAX).await.map(|b| b.to_vec()))
    }

    #[tokio::test]
    async fn the_bytes_asked_for_are_sent_with_where_they_are() {
        let bytes = plain(300);
        let image = Arc::new(Sectors::new(Box::new(bytes.clone()), bytes.len() as u64, "\"a\""));
        let (status, h, b) = ask(&image, &[(header::RANGE, "bytes=2000-400000")]).await;
        assert_eq!((status, b.unwrap()), (206, bytes[2000..=400_000].to_vec()));
        assert_eq!(h[header::CONTENT_RANGE], format!("bytes 2000-400000/{}", bytes.len()));
        assert_eq!((&h[header::ETAG], &h[header::CONTENT_LENGTH]), (&"\"a\"".parse().unwrap(), &"398001".parse().unwrap()));
        let (status, _, b) = ask(&image, &[]).await;
        assert_eq!((status, b.unwrap().len()), (200, bytes.len()));
        let (status, h, _) = ask(&image, &[(header::RANGE, "bytes=9999999-")]).await;
        assert_eq!((status, &h[header::CONTENT_RANGE]), (416, &format!("bytes */{}", bytes.len()).parse().unwrap()));
        // Bytes of another image aren't mixed with these.
        assert_eq!(ask(&image, &[(header::RANGE, "bytes=0-9"), (header::IF_RANGE, "\"b\"")]).await.0, 200);
        assert_eq!(ask(&image, &[(header::RANGE, "bytes=0-9"), (header::IF_MATCH, "\"b\"")]).await.0, 412);
    }

    // The check of the whole disc looks at samples; the route looks at every sector.
    #[tokio::test]
    async fn a_scrambled_sector_is_never_sent() {
        let mut bytes = plain(300);
        let at = 200 * SECTOR as usize;
        bytes[at..at + 2048].copy_from_slice(&crate::image_tests::scrambled_pack());
        let image = Arc::new(Sectors::new(Box::new(bytes.clone()), bytes.len() as u64, "\"a\""));
        // Asked for first, or in part: refused. Reached later: the answer breaks off before it.
        assert_eq!(ask(&image, &[(header::RANGE, &format!("bytes={}-{}", at + 100, at + 109))]).await.0, 403);
        assert!(ask(&image, &[]).await.2.is_err());
        assert_eq!(ask(&image, &[(header::RANGE, "bytes=0-2047")]).await.2.unwrap(), bytes[..2048]);
    }

    #[tokio::test]
    async fn an_image_shorter_than_it_says_breaks_off() {
        let image = Arc::new(Sectors::new(Box::new(plain(10)), 20 * SECTOR, "\"a\""));
        assert_eq!(ask(&image, &[(header::RANGE, "bytes=0-")]).await.0, 502);
    }

    #[test]
    fn only_the_host_knows_the_address() {
        let r = route("i1");
        let key = r["path"]["key"].as_str().unwrap();
        assert!(key.len() == 64 && is_secret(key));
        assert!(!is_secret("") && !is_secret(&key[1..]) && !is_secret(&"0".repeat(64)));
        let mut m = serde_json::json!({"media": {"files": [SOURCE], "extents": [[0, 0, 2048]]}});
        name_source("i1", &mut m);
        assert_eq!(m, serde_json::json!({"media": {"files": [], "extents": [[0, 0, 2048]]}, "route": r}));
        let mut m = serde_json::json!({"media": {"files": ["Films/Film.iso"]}});
        name_source("i1", &mut m);
        assert_eq!(m, serde_json::json!({"media": {"files": ["Films/Film.iso"]}}));
    }
}
