// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! What was worked out about a disc is remembered for as long as the disc is the same one: a small cache keyed
//! by where the disc is, how large it is and when it last changed (port of the server's `internal/disckey`).
//! A disc's analysis is asked for again and again (the scan, its page, each viewer's session) and costs a lot
//! of reading each time it isn't remembered.

use std::{
    collections::{HashMap, VecDeque},
    fmt::Write,
    path::Path,
    sync::Mutex,
    time::UNIX_EPOCH,
};

/// What changes when a disc folder's contents do. A folder's own time moves only when entries come and go,
/// so the files a disc is read from are looked at as well.
const INDEX_FILES: &[&str] = &["VIDEO_TS/VIDEO_TS.IFO", "VIDEO_TS.IFO"];

fn nanos(t: std::io::Result<std::time::SystemTime>) -> i128 {
    t.ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| i128::try_from(d.as_nanos()).unwrap_or(0))
}

/// Names the disc at a path on this machine as it is now: its place, size and time, and for a folder those of
/// the files its structure is read from. `extra` tells apart answers that differ for the same disc, such as the
/// version of the module that gave them. `None` when the disc can't be looked at: nothing is remembered then.
pub fn of(path: &Path, extra: &str) -> Option<String> {
    let abs = std::path::absolute(path).ok()?;
    let md = std::fs::metadata(&abs).ok()?;
    let mut key = format!("{}|{}|{}|{extra}", abs.display(), md.len(), nanos(md.modified()));
    if md.is_dir() {
        for name in INDEX_FILES {
            if let Ok(f) = std::fs::metadata(abs.join(name)) {
                let _ = write!(key, "|{name}:{}:{}", f.len(), nanos(f.modified()));
            }
        }
        // A folder whose index is spelled in small letters, on a file system that minds.
        if let Ok(entries) = std::fs::read_dir(&abs) {
            let mut seen: Vec<_> = entries.flatten().take(65).collect();
            if seen.len() <= 64 {
                seen.sort_by_key(std::fs::DirEntry::file_name);
                for e in seen {
                    if let Ok(m) = e.metadata() {
                        let _ = write!(key, "|{}:{}", e.file_name().to_string_lossy(), nanos(m.modified()));
                    }
                }
            }
        }
    }
    Some(key)
}

/// Names a disc made of a host item's files: the item, and each file's number, name and size. The host
/// serves no modified time, so the item's own changes are told by the `changed` it gives (its `added` time or
/// whatever else it moves with).
pub fn of_item(item: &str, files: &[(i64, &str, i64)], changed: &str, extra: &str) -> String {
    let mut key = format!("item:{item}|{changed}|{extra}");
    for (index, name, size) in files {
        let _ = write!(key, "|{index}:{name}:{size}");
    }
    key
}

/// The latest answers, at most `max` of them. The oldest goes first: a library's discs are looked at in runs,
/// and one that is being watched is asked about by the same few requests.
#[derive(Debug)]
pub struct Cache<T> {
    max: usize,
    inner: Mutex<(HashMap<String, T>, VecDeque<String>)>,
}

impl<T: Clone> Cache<T> {
    /// A cache of at most `max` answers (16 when 0).
    pub fn new(max: usize) -> Self {
        Self { max: if max == 0 { 16 } else { max }, inner: Mutex::default() }
    }

    /// What is remembered under a key.
    pub fn get(&self, key: &str) -> Option<T> {
        self.inner.lock().expect("never held over a panic").0.get(key).cloned()
    }

    /// Remembers an answer, forgetting the oldest when there are too many.
    pub fn put(&self, key: &str, v: T) {
        let mut g = self.inner.lock().expect("never held over a panic");
        if g.0.insert(key.to_owned(), v).is_none() {
            g.1.push_back(key.to_owned());
        }
        while g.1.len() > self.max {
            if let Some(old) = g.1.pop_front() {
                g.0.remove(&old);
            }
        }
    }

    /// Forgets one answer.
    pub fn forget(&self, key: &str) {
        let mut g = self.inner.lock().expect("never held over a panic");
        g.0.remove(key);
        g.1.retain(|k| k != key);
    }

    /// Forgets everything.
    pub fn clear(&self) {
        let mut g = self.inner.lock().expect("never held over a panic");
        g.0.clear();
        g.1.clear();
    }

    /// How many answers are remembered.
    pub fn len(&self) -> usize {
        self.inner.lock().expect("never held over a panic").0.len()
    }

    /// Whether none are.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}
