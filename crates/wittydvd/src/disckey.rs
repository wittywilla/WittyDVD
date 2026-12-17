// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! What was worked out about a disc is remembered for as long as the disc is the same one: a small cache keyed
//! by the item it is, the files it is made of and when it last changed (port of the server's `internal/disckey`).
//! A disc's analysis is asked for again and again (the scan, its page, each viewer's session) and costs a lot
//! of reading each time it isn't remembered.

use std::{
    collections::{HashMap, VecDeque},
    fmt::Write,
    sync::Mutex,
};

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
    #[cfg(test)]
    pub fn clear(&self) {
        let mut g = self.inner.lock().expect("never held over a panic");
        g.0.clear();
        g.1.clear();
    }

    /// How many answers are remembered.
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.inner.lock().expect("never held over a panic").0.len()
    }

    /// Whether none are.
    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}
