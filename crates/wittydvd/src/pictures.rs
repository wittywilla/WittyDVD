// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! A picture of each chapter of the film, for the Scenes shelf on a disc's page.
//!
//! The first time someone looks at the shelf, the rows go out as they are (no picture) and one job starts in the
//! background: it opens the disc once, finds where each chapter is (the same `Start::Title` the player plays),
//! and asks the host for one frame of each (`transcode` with `still`), a few seconds in so a fade from black
//! isn't what shows, at a thumbnail's height and the disc's own aspect. Each picture is kept in the module's
//! data folder (`scenes/<item>/`) with an index of what was made for which disc; a row carries its picture
//! (`images.backdrop`, read from [`route`]) once it is made. The address carries the picture's version (the
//! disc's key and where the chapter starts), so another disc under the same item has new addresses at once and
//! an app may keep a picture for as long as it likes. Nothing runs when nobody looks: a job runs only
//! after a page view, one at a time, and stops when the shelf is done or the host says no.

use crate::{engine_glue, model::Title, reader};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    future::Future,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
};
use witty::{
    HostClient, Problem,
    host::{Item, TranscodeRequest},
};
use witty_disc_session::{Media, Session, Start};

/// How tall a picture is made: a card on the Scenes shelf, never a backdrop.
pub const HEIGHT: i64 = 180;
/// How far into a chapter the picture is taken, at most: past a fade from black.
pub const LEAD_SEC: f64 = 5.0;
/// ... and at most this share of the chapter, so a short one is still itself.
pub const LEAD_SHARE: f64 = 0.1;
/// The most chapters of a title that get pictures: more than any film's shelf shows.
pub const MOST: usize = 200;

/// Where in a chapter from `start` to `end` (seconds) its picture is taken: 10% in or 5 s, whichever is less,
/// and never outside it. A chapter with no length is taken at its start.
pub fn point(start: f64, end: f64) -> f64 {
    let len = end - start;
    if !start.is_finite() || !len.is_finite() || len <= 0.0 {
        return start.max(0.0);
    }
    start + (len * LEAD_SHARE).min(LEAD_SEC)
}

/// Where chapter `n` of title `ttn` of a disc is kept, in the module's data folder.
pub fn file(item: &str, ttn: i64, n: i64) -> String {
    format!("scenes/{item}/{ttn}-{n}.jpg")
}

/// The index of a disc's pictures, beside them.
fn index_file(dir: &Path, item: &str) -> PathBuf {
    dir.join("scenes").join(item).join("index.json")
}

/// The address an app loads chapter `n`'s picture from, at version `v` ([`version`]).
pub fn route(item: &str, ttn: i64, n: i64, v: &str) -> String {
    format!("/api/v2/modules/wittydvd/discs/{item}/scene/{ttn}/{n}/{v}")
}

/// A picture's version: the disc it is of ([`engine_glue::key`]) and where its chapter starts, as 16 hex digits
/// (FNV-1a, 64 bits). The same chapter of the same disc always has the same one; anything else, another.
pub fn version(key: &str, ttn: i64, n: i64, start_sec: f64) -> String {
    let what = format!("{key}|{ttn}|{n}|{}", (start_sec * 1000.0).round() as i64);
    let h = what.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
    format!("{h:016x}")
}

/// What was made of one title.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Made {
    /// The chapters that have a picture, with its version.
    #[serde(default)]
    pub made: BTreeMap<i64, String>,
    /// The chapters that can't have one (the disc won't play them): not asked for again.
    #[serde(default)]
    pub none: BTreeSet<i64>,
}

/// What was made for a disc: the disc it was made of ([`engine_glue::key`]) and, by title, which chapters.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Index {
    /// The disc's key: another disc under the same item has none of these pictures.
    pub disc: String,
    /// Title number (as text) to what was made of it.
    #[serde(default)]
    pub titles: BTreeMap<String, Made>,
}

impl Index {
    /// The index of a disc's pictures as kept, or an empty one for this disc when there is none or it was of
    /// another disc.
    pub fn read(dir: &Path, item: &str, key: &str) -> Index {
        std::fs::read(index_file(dir, item))
            .ok()
            .and_then(|b| serde_json::from_slice::<Index>(&b).ok())
            .filter(|i| i.disc == key)
            .unwrap_or_else(|| Index { disc: key.to_owned(), titles: BTreeMap::new() })
    }

    fn write(&self, dir: &Path, item: &str) -> std::io::Result<()> {
        let f = index_file(dir, item);
        if let Some(p) = f.parent() {
            std::fs::create_dir_all(p)?;
        }
        std::fs::write(f, serde_json::to_vec(self).unwrap_or_default())
    }

    /// What was made of a title.
    pub fn title(&self, ttn: i64) -> Made {
        self.titles.get(&ttn.to_string()).cloned().unwrap_or_default()
    }

    fn title_mut(&mut self, ttn: i64) -> &mut Made {
        self.titles.entry(ttn.to_string()).or_default()
    }
}

/// Each chapter found, by number: its media and the second to take, or `None` when the disc won't play it.
pub type Found = Vec<(i64, Option<(Media, f64)>)>;

/// The chapters of `title` still to be tried, at most [`MOST`].
pub fn wanted(title: &Title, m: &Made) -> Vec<i64> {
    title.chapters.iter().take(MOST).map(|c| c.n).filter(|n| !m.made.contains_key(n) && !m.none.contains(n)).collect()
}

/// Where each wanted chapter of `title` is: its media and the second to take, by starting the title at it in a
/// session of the disc. A chapter the disc won't play (a parental limit, nothing there) has `None`.
pub fn chapter_media(s: &mut dyn Session, title: &Title, wanted: &[i64]) -> Found {
    let cs = &title.chapters;
    cs.iter()
        .enumerate()
        .filter(|(_, c)| wanted.contains(&c.n))
        .map(|(i, c)| {
            // The chapter ends where the next begins, or with the title.
            let end = cs.get(i + 1).map_or(title.duration_sec, |x| x.start);
            let p = s.start(&Start::Title { ttn: title.ttn, chapter: c.n });
            let got = p.media.filter(|m| m.kind == "clip" && !m.extents.is_empty()).map(|m| {
                let from = m.start_sec.max(0.0);
                let mut to = from + (end - c.start).max(0.0);
                if m.duration > from {
                    to = to.min(m.duration);
                }
                let at = point(from, to);
                (m, at)
            });
            (c.n, got)
        })
        .collect()
}

/// The host's still of `media` at `at`, kept in the data folder as `file`.
pub fn request(item: &str, media: &Media, at: f64, file: &str) -> Result<TranscodeRequest, Problem> {
    let mut b = serde_json::json!({
        "item": item,
        "profile": "video-hls",
        "media": media,
        "start": at,
        "still": true,
        "maxHeight": HEIGHT,
        "output": {"format": "jpeg", "to": format!("data:{file}")},
    });
    if !media.aspect.is_empty() {
        b["aspect"] = media.aspect.clone().into();
    }
    engine_glue::typed(b)
}

/// Whoever makes the pictures: the host's `transcode`, or a stand-in in the tests.
pub trait Ask: Send + Sync {
    /// Makes one still into the data folder.
    fn still(&self, req: &TranscodeRequest) -> impl Future<Output = Result<(), Problem>> + Send;
}

impl Ask for HostClient {
    async fn still(&self, req: &TranscodeRequest) -> Result<(), Problem> {
        self.transcode(req).await.map(drop)
    }
}

/// Asks for each chapter's picture, one at a time, keeping the index after each so the shelf fills as they
/// come. The first refusal stops it: what was made is kept, and the rest stay as they were.
pub async fn paint<A: Ask>(ask: &A, dir: &Path, item: &str, key: &str, ttn: i64, found: Found) -> Result<Index, Problem> {
    let mut idx = Index::read(dir, item, key);
    if idx.titles.is_empty() {
        // Another disc's pictures (or none): start clean.
        let _ = std::fs::remove_dir_all(dir.join("scenes").join(item));
    }
    for (n, got) in found {
        match got {
            None => {
                idx.title_mut(ttn).none.insert(n);
            }
            Some((media, at)) => {
                let name = file(item, ttn, n);
                ask.still(&request(item, &media, at, &name)?).await?;
                if dir.join(&name).is_file() {
                    idx.title_mut(ttn).made.insert(n, version(key, ttn, n, media.start_sec));
                } else {
                    idx.title_mut(ttn).none.insert(n);
                }
            }
        }
        idx.write(dir, item).map_err(|e| Problem::new(500, "WD0506", "The pictures can't be kept", e.to_string()))?;
    }
    Ok(idx)
}

/// The discs whose pictures are being made now, by item.
static RUNNING: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Mutex::default);
/// The discs the host would not make pictures of, by key: not asked again while the module runs.
static REFUSED: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Mutex::default);
/// One job at a time: a slow machine is never asked for many discs' pictures at once.
static ONE: LazyLock<tokio::sync::Mutex<()>> = LazyLock::new(tokio::sync::Mutex::default);

/// Takes the disc off the running list when its job ends, however it ends.
struct Running(String);

impl Drop for Running {
    fn drop(&mut self) {
        if let Ok(mut r) = RUNNING.lock() {
            r.remove(&self.0);
        }
    }
}

/// The chapters of `title` that have a picture, with its version, for the shelf now; when some are still to be made, starts the
/// job that makes them in the background (unless one runs for this disc or the host said no).
pub fn shelf(host: &HostClient, dir: &Path, item: &Item, title: &Title) -> BTreeMap<i64, String> {
    let key = engine_glue::key(item);
    let idx = Index::read(dir, &item.id, &key);
    let m = idx.title(title.ttn);
    if wanted(title, &m).is_empty() || REFUSED.lock().is_ok_and(|r| r.contains(&key)) {
        return m.made;
    }
    let Ok(mut running) = RUNNING.lock() else { return m.made };
    if !running.insert(item.id.clone()) {
        return m.made;
    }
    drop(running);
    let guard = Running(item.id.clone());
    let (host, dir, item, title) = (host.clone(), dir.to_owned(), item.clone(), title.clone());
    tokio::spawn(async move {
        let _guard = guard;
        let _one = ONE.lock().await;
        if make(&host, &dir, &item, &key, &title).await.is_err()
            && let Ok(mut r) = REFUSED.lock()
        {
            r.insert(key);
        }
    });
    m.made
}

/// The job: opens the disc once, finds each wanted chapter, and has the host make its picture.
async fn make(host: &HostClient, dir: &Path, item: &Item, key: &str, title: &Title) -> Result<Index, Problem> {
    let want = wanted(title, &Index::read(dir, &item.id, key).title(title.ttn));
    let prefs = host.get_settings().await.map(|s| engine_glue::session_prefs(&s)).unwrap_or_default();
    let (h, rt, it, t) = (host.clone(), tokio::runtime::Handle::current(), item.clone(), title.clone());
    let found = tokio::task::spawn_blocking(move || -> Result<_, String> {
        let fs = reader::open_item(&h, &rt, &it).map_err(|e| e.to_string())?;
        let mut s = witty_dvd::player::open_session(fs, false, prefs).map_err(|e| e.to_string())?;
        let found = chapter_media(&mut s, &t, &want);
        let _ = s.close();
        Ok(found)
    })
    .await
    .map_err(|e| Problem::new(500, "WD0507", "The pictures stopped", e.to_string()))?
    .map_err(|e| Problem::new(422, "WD0422", "This disc can't be read", e))?;
    paint(host, dir, &item.id, key, title.ttn, found).await
}

/// The picture of chapter `n` of title `ttn` at version `v`, for [`route`]; `None` when it isn't made (yet)
/// or `v` is not its version now (an old disc's).
pub fn picture(dir: &Path, item: &Item, ttn: i64, n: i64, v: &str) -> Option<Vec<u8>> {
    let idx = Index::read(dir, &item.id, &engine_glue::key(item));
    if idx.title(ttn).made.get(&n).is_none_or(|have| have != v) {
        return None;
    }
    std::fs::read(dir.join(file(&item.id, ttn, n))).ok()
}

/// Drops a disc's pictures, when its item is gone.
pub fn forget(dir: &Path, item: &str) {
    let _ = std::fs::remove_dir_all(dir.join("scenes").join(item));
}
