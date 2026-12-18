// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The synthetic disc generator the tests use, public so that the module crate and the player can
//! build discs for their own tests (compiled under `cfg(test)` or the `testkit` feature).
//!
//! `fixture` writes real index file bytes, `synth` adds the VOBs (sparse files holding only NAV
//! packs) and lays a disc out as a VIDEO_TS folder or a UDF / ISO 9660 / bridge image, and `discs`
//! holds the ready-made discs the tests share. This file has the small helpers around them.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::ifo::SECTOR;
use crate::open::{DvdError, FileExtent, Opened, Source, SourceError, Space, open_source};

pub mod discs;
pub mod fixture;
pub mod seamcheck;
pub mod synth;

pub use discs::*;
pub use fixture::*;
pub use synth::*;

/// The index files of a synthetic disc by name (`VIDEO_TS/VTS_01_0.IFO`), as Go's `fstest.MapFS`.
pub type MemFiles = BTreeMap<String, Vec<u8>>;

/// The name of title set 1's IFO in a `MemFiles`.
pub const VTS_IFO: &str = "VIDEO_TS/VTS_01_0.IFO";
/// The name of title set 1's backup in a `MemFiles`.
pub const VTS_BUP: &str = "VIDEO_TS/VTS_01_0.BUP";

/// A Source over a `MemFiles` holding a VIDEO_TS folder (Go: `fsSource`). It has no VOBs: everything
/// it says comes from the index files.
pub struct MemSource {
    files: MemFiles,
}

impl MemSource {
    /// A source over these files.
    pub fn new(files: MemFiles) -> MemSource {
        MemSource { files }
    }
}

impl Source for MemSource {
    fn read_ifo(&self, name: &str) -> Result<Vec<u8>, SourceError> {
        self.files
            .get(&format!("VIDEO_TS/{name}"))
            .cloned()
            .ok_or_else(|| SourceError::new(format!("open VIDEO_TS/{name}: file does not exist")))
    }

    fn vob_extents(&self, _sp: Space) -> Result<Vec<FileExtent>, DvdError> {
        Ok(Vec::new())
    }

    fn open_file(&self, name: &str) -> io::Result<Arc<dyn Image>> {
        Err(io::Error::new(io::ErrorKind::NotFound, format!("{name}: a source in memory has no VOBs")))
    }

    fn close(&self) -> io::Result<()> {
        Ok(())
    }

    fn describe(&self) -> String {
        "memory".to_string()
    }
}

/// The reader trait of the disc files (re-exported so a test can implement it).
pub use witty_disc_fs::Image;

/// Opens the index files of a `MemFiles` (Go: `openFS`). Panics when the disc is refused.
pub fn open_fs(files: MemFiles) -> Opened {
    open_source(Arc::new(MemSource::new(files)), "fixture", "folder").expect("the fixture disc opens")
}

static NEXT: AtomicU64 = AtomicU64::new(0);

/// A folder in the system's temporary folder that is removed, with everything in it, when this is
/// dropped (Go: `t.TempDir()`).
pub struct TempDir(PathBuf);

impl TempDir {
    /// Makes a new, empty, uniquely named folder.
    pub fn new() -> io::Result<TempDir> {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("wittydvd-{}-{}-{:x}", std::process::id(), n, nanos));
        std::fs::create_dir_all(&p)?;
        Ok(TempDir(p))
    }

    /// The folder.
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A small deterministic random source for the scratch tests (xorshift64*; Go used `math/rand`, so
/// the sequences differ).
pub struct Rng(u64);

impl Rng {
    /// A source from a seed.
    pub fn new(seed: u64) -> Rng {
        Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
    }

    /// The next number.
    pub fn next_u64(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    /// A number below `n` (0 when `n` is 0).
    pub fn below(&mut self, n: usize) -> usize {
        if n == 0 { 0 } else { (self.next_u64() % n as u64) as usize }
    }
}

/// A NAV pack: pack header, then the PCI and DSI private stream 2 packets (Go: `navSector`).
pub fn nav_sector(pci: &[u8], dsi: &[u8]) -> Vec<u8> {
    let mut b = vec![0u8; SECTOR];
    b[..5].copy_from_slice(&[0, 0, 1, 0xba, 0x44]);
    let mut p = 14;
    for (sub, data) in [(0u8, pci), (1u8, dsi)] {
        b[p..p + 4].copy_from_slice(&[0, 0, 1, 0xbf]);
        b[p + 4..p + 6].copy_from_slice(&((data.len() + 1) as u16).to_be_bytes());
        b[p + 6] = sub;
        let n = data.len().min(SECTOR.saturating_sub(p + 7));
        b[p + 7..p + 7 + n].copy_from_slice(&data[..n]);
        p += 7 + data.len();
        if p + 7 > SECTOR {
            break;
        }
    }
    b
}

/// A hand-made VIDEO_TS.IFO with one title (VTS 1, title 1), a menu VOB of 40 sectors and a parental
/// table for "US" that maps level 8 to mask 0x0002 and every other level to 0x0001 for title set 1
/// (Go: `testVMG`, ifo_test.go).
pub fn hand_vmg() -> Vec<u8> {
    let mut b = vec![0u8; 3 * SECTOR];
    b[..12].copy_from_slice(b"DVDVIDEO-VMG");
    put32(&mut b, 0x0c, 3 + 40 + 3 - 1); // last sector of the VMG: IFO, menu VOB, BUP
    put32(&mut b, 0x1c, 2); // last sector of the IFO
    put16(&mut b, 0x3e, 1);
    put32(&mut b, 0xc0, 3); // menu VOB
    put32(&mut b, 0xc4, 1); // TT_SRPT
    put32(&mut b, 0xcc, 2); // PTL_MAIT
    let tt = SECTOR;
    put16(&mut b, tt, 1);
    put32(&mut b, tt + 4, 8 + 12 - 1);
    b[tt + 8] = 0x3c; // playback type
    b[tt + 9] = 1; // angles
    put16(&mut b, tt + 10, 1); // chapters
    b[tt + 14] = 1; // VTS 1
    b[tt + 15] = 1; // title 1
    let pt = 2 * SECTOR;
    put16(&mut b, pt, 1); // countries
    put16(&mut b, pt + 2, 1); // title sets
    b[pt + 8..pt + 10].copy_from_slice(b"us");
    put16(&mut b, pt + 12, 16); // offset of the country's masks
    for level in (1..=8usize).rev() {
        let blk = pt + 16 + 2 * (8 - level) * 2;
        put16(&mut b, blk, 0xffff);
        put16(&mut b, blk + 2, if level == 8 { 0x0002 } else { 0x0001 });
    }
    b
}

/// A hand-made VTS_01_0.IFO with one title made of PGCs given as (cells, parental mask, block mode<<2
/// | block type); the title VOB holds 100 sectors (Go: `testVTS`, ifo_test.go).
pub fn hand_vts(pgcs: &[[i64; 3]]) -> Vec<u8> {
    let mut b = vec![0u8; 4 * SECTOR];
    b[..12].copy_from_slice(b"DVDVIDEO-VTS");
    put32(&mut b, 0x0c, 4 + 10 + 100 + 4 - 1); // IFO, menu VOB, title VOB, BUP
    put32(&mut b, 0x1c, 3);
    put32(&mut b, 0xc0, 4); // menu VOB
    put32(&mut b, 0xc4, 14); // title VOB
    put32(&mut b, 0xc8, 1); // PTT_SRPT
    put32(&mut b, 0xcc, 2); // PGCIT
    let pt = SECTOR;
    put16(&mut b, pt, 1);
    put32(&mut b, pt + 4, 12 + 4 - 1);
    put32(&mut b, pt + 8, 12);
    put16(&mut b, pt + 12, 1);
    put16(&mut b, pt + 14, 1);
    let it = 2 * SECTOR;
    put16(&mut b, it, pgcs.len() as i64);
    let mut at = 8 + 8 * pgcs.len();
    for (i, spec) in pgcs.iter().enumerate() {
        let (cells, mask, block) = (spec[0] as usize, spec[1], spec[2]);
        let mut cat = mask | block << 20;
        if i == 0 {
            cat |= 0x8100_0000; // 0x81 in the top byte: entry PGC of title 1
        }
        put32(&mut b, it + 8 + i * 8, cat);
        put32(&mut b, it + 12 + i * 8, at as i64);
        let p = it + at;
        b[p + 2] = cells as u8;
        b[p + 3] = cells as u8;
        put16(&mut b, p + 0xe6, 0xec);
        put16(&mut b, p + 0xe8, 0xec + cells as i64);
        for c in 0..cells {
            b[p + 0xec + c] = c as u8 + 1;
            let cp = p + 0xec + cells + c * 24;
            put32(&mut b, cp + 8, c as i64 * 10);
            put32(&mut b, cp + 20, c as i64 * 10 + 9);
        }
        at += 0xec + cells + cells * 24;
    }
    b
}

/// The synthetic discs the scratch and fuzz seeds start from (Go: `seedDiscs`, built from the
/// scenarios; this list holds the small ones this crate has so far).
pub fn seed_discs() -> Vec<FxDisc> {
    vec![simple_movie(), tv_disc(), multi_angle(), guarded_feature()]
}
