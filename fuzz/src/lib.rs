// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! What the targets share: files of sectors, of which only those written to are held.

use std::{collections::BTreeMap, io};

use witty_disc_fs::Image;

/// Bytes in a sector.
pub const SECTOR: usize = 2048;

/// A file with only the sectors something was written to.
#[derive(Clone, Default)]
pub struct Sparse {
    sectors: BTreeMap<usize, Box<[u8; SECTOR]>>,
    end: usize,
}

impl Sparse {
    /// Writes bytes at a place; the file then reaches at least to the end of that sector.
    pub fn write(&mut self, at: usize, b: &[u8]) {
        for (i, &v) in b.iter().enumerate() {
            let p = at + i;
            self.sectors.entry(p / SECTOR).or_insert_with(|| Box::new([0; SECTOR]))[p % SECTOR] = v;
        }
        self.end = self.end.max((at + b.len()).div_ceil(SECTOR).max(at / SECTOR + 1));
    }

    /// The file's size in bytes.
    pub fn size(&self) -> usize {
        self.end * SECTOR
    }

    /// The whole file, up to `max` bytes.
    pub fn bytes(&self, max: usize) -> Vec<u8> {
        let mut out = vec![0u8; self.size().min(max)];
        for (&i, s) in &self.sectors {
            if let Some(d) = out.get_mut(i * SECTOR..(i + 1) * SECTOR) {
                d.copy_from_slice(&s[..]);
            }
        }
        out
    }
}

impl Image for Sparse {
    fn read_at(&self, buf: &mut [u8], offset: i64) -> io::Result<usize> {
        let off = usize::try_from(offset).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        let n = self.size().saturating_sub(off).min(buf.len());
        buf[..n].fill(0);
        let first = off / SECTOR;
        for (&i, s) in self.sectors.range(first..(off + n).div_ceil(SECTOR).max(first)) {
            let (from, to) = ((i * SECTOR).max(off), ((i + 1) * SECTOR).min(off + n));
            buf[from - off..to - off].copy_from_slice(&s[from - i * SECTOR..to - i * SECTOR]);
        }
        Ok(n)
    }
}

/// Several files by number. Their encoding is a list of records: file (one byte), sector (three),
/// offset in it and length (two each), all big-endian, then that many bytes. A few kilobytes then
/// hold a whole disc, and the fuzzer can write anywhere on it.
#[derive(Default)]
pub struct Files(pub BTreeMap<u8, Sparse>);

impl Files {
    /// Writes the records over what is there; `each` may name a second file to write one to.
    pub fn apply(&mut self, mut b: &[u8], each: impl Fn(u8) -> Option<u8>) {
        while b.len() >= 8 {
            let file = b[0];
            let sector = usize::from(b[1]) << 16 | usize::from(b[2]) << 8 | usize::from(b[3]);
            let at = sector * SECTOR + usize::from(u16::from_be_bytes([b[4], b[5]])) % SECTOR;
            let n = usize::from(u16::from_be_bytes([b[6], b[7]])).min(b.len() - 8);
            for f in [Some(file), each(file)].into_iter().flatten() {
                self.0.entry(f).or_default().write(at, &b[8..8 + n]);
            }
            b = &b[8 + n..];
        }
    }

    /// What an input describes: its first byte picks files to start from (0 for none, else one of
    /// `bases`, which are inputs themselves), and the rest is written over them.
    pub fn from_input(data: &[u8], bases: &[&[u8]], each: impl Fn(u8) -> Option<u8>) -> Files {
        let mut f = Files::default();
        let Some((&first, rest)) = data.split_first() else {
            return f;
        };
        if let Some(base) = usize::from(first).checked_rem(bases.len() + 1).and_then(|i| i.checked_sub(1)) {
            f.apply(&bases[base][1..], |_| None);
        }
        f.apply(rest, each);
        f
    }
}
