// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! What opening, ranking and seeking cost, counted and timed on the testkit's synthetic discs. The counts (reads
//! and sectors) are pinned so they can't grow unnoticed; the times are printed (`--nocapture`) for
//! docs/RUST-PORT.md's Budgets table.

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use witty_disc_fs::{DiscFs, Entry, Image, Place};
use witty_disc_session::{Prefs, Session, Start};

use crate::ifo::SECTOR;
use crate::open::{DvdError, FileExtent, Source, SourceError, Space, open_source};
use crate::player::open_session;
use crate::testkit::*;
use crate::{RankOptions, Ranking};

/// Reads made and bytes asked for.
#[derive(Default)]
pub(crate) struct Count {
    reads: AtomicU64,
    bytes: AtomicU64,
}

impl Count {
    fn add(&self, bytes: usize) {
        self.reads.fetch_add(1, Ordering::Relaxed);
        self.bytes.fetch_add(bytes as u64, Ordering::Relaxed);
    }

    /// (reads, bytes) since the last take.
    pub(crate) fn take(&self) -> (u64, u64) {
        (self.reads.swap(0, Ordering::Relaxed), self.bytes.swap(0, Ordering::Relaxed))
    }
}

struct CountedImage(Arc<dyn Image>, Arc<Count>);

impl Image for CountedImage {
    fn read_at(&self, buf: &mut [u8], offset: i64) -> io::Result<usize> {
        self.1.add(buf.len());
        self.0.read_at(buf, offset)
    }
}

/// A disc whose every read of a file is counted.
pub(crate) struct CountedFs(pub(crate) Box<dyn DiscFs>, pub(crate) Arc<Count>);

impl DiscFs for CountedFs {
    fn label(&self) -> &str {
        self.0.label()
    }
    fn files(&self) -> &[Entry] {
        self.0.files()
    }
    fn open(&self, path: &str) -> io::Result<Arc<dyn Image>> {
        Ok(Arc::new(CountedImage(self.0.open(path)?, self.1.clone())))
    }
    fn is_image(&self) -> bool {
        self.0.is_image()
    }
    fn find(&self, path: &str) -> Option<&Entry> {
        self.0.find(path)
    }
    fn format(&self) -> &'static str {
        self.0.format()
    }
    fn place(&self, path: &str) -> io::Result<Place> {
        self.0.place(path)
    }
    fn has_dir(&self, dir: &str) -> bool {
        self.0.has_dir(dir)
    }
}

/// A source whose index file reads are counted.
struct CountedSource(MemSource, Arc<Count>);

impl Source for CountedSource {
    fn read_ifo(&self, name: &str) -> Result<Vec<u8>, SourceError> {
        let b = self.0.read_ifo(name)?;
        self.1.add(b.len());
        Ok(b)
    }
    fn vob_extents(&self, sp: Space) -> Result<Vec<FileExtent>, DvdError> {
        self.0.vob_extents(sp)
    }
    fn open_file(&self, name: &str) -> io::Result<Arc<dyn Image>> {
        self.0.open_file(name)
    }
    fn close(&self) -> io::Result<()> {
        self.0.close()
    }
    fn describe(&self) -> String {
        self.0.describe()
    }
}

fn median(mut v: Vec<Duration>) -> Duration {
    v.sort();
    v[v.len() / 2]
}

/// Opens and ranks a disc `runs` times: the median times of each, the index reads of one open, and the ranking.
fn open_and_rank(files: &MemFiles, runs: usize) -> (Duration, Duration, (u64, u64), Ranking) {
    let (mut opens, mut ranks) = (vec![], vec![]);
    let mut io = (0, 0);
    let mut last = None;
    for _ in 0..runs {
        let count = Arc::new(Count::default());
        let src = CountedSource(MemSource::new(files.clone()), count.clone());
        let t = Instant::now();
        let o = open_source(Arc::new(src), "fixture", "folder").expect("the disc opens");
        let opened = t.elapsed();
        let r = o.disc.analyze(&RankOptions::default());
        ranks.push(t.elapsed() - opened);
        opens.push(opened);
        io = count.take();
        last = Some(r);
    }
    (median(opens), median(ranks), io, last.expect("one run"))
}

// The stress disc (99 titles, 2941 chains) and the decoy disc: the times are printed for the Budgets table, the
// index reads are pinned (each IFO and its backup once).
#[test]
fn open_and_rank_cost() {
    for (name, files, chains) in
        [("stress 30", stress_disc(30).files(), 2941), ("stress 80", stress_disc(80).files(), 7841), ("decoy99", decoy99().files(), 0)]
    {
        let (open, rank, (reads, bytes), r) = open_and_rank(&files, 5);
        eprintln!("speed: open+rank {name}: open {open:?}, rank {rank:?}, {reads} index reads, {bytes} bytes; main {}", r.main);
        if chains > 0 {
            assert!(r.main == 42 && r.decoys.len() == 98, "{name}: main {}, {} decoys", r.main, r.decoys.len());
        }
        assert_eq!(reads, 4, "{name}: VIDEO_TS and VTS_01_0, IFO and BUP, each read once");
    }
}

/// Seeks a title at each time: for each, the sectors read to land, and where it landed.
fn seeks(s: &mut dyn Session, count: &Count, at: &[f64]) -> Vec<(f64, u64, u64, f64, Duration)> {
    at.iter()
        .map(|&sec| {
            count.take();
            let t = Instant::now();
            let loc = s.locate(sec).expect("a place in the title");
            let took = t.elapsed();
            let (reads, bytes) = count.take();
            (sec, reads, bytes / SECTOR as u64, loc.sec, took)
        })
        .collect()
}

const SEEK_TIMES: [f64; 8] = [0.5, 37.0, 290.5, 601.0, 1234.0, 3333.3, 4800.0, 5999.0];

// Time-to-position in a film of real-sized VOBUs (500 to a cell, an uneven bit rate, a full VOBU map): the reads
// and sectors each seek takes, and that it lands on the VOBU playing at the time asked for, a second at most
// before it.
#[test]
fn seek_cost() {
    let t = many_vobus().write_folder().unwrap();
    let count = Arc::new(Count::default());
    let fs = CountedFs(witty_disc_fs::open_path(t.path()).unwrap(), count.clone());
    let mut s = open_session(Box::new(fs), false, Prefs::default()).unwrap();
    let p = s.start(&Start::Title { ttn: 1, chapter: 1 });
    assert_eq!(p.kind, "title");
    let (mut reads, mut sectors, mut off) = (0, 0, vec![]);
    for (sec, r, n, landed, took) in seeks(&mut s, &count, &SEEK_TIMES) {
        eprintln!("speed: seek {sec} s: {r} reads, {n} sectors, landed at {landed:.2} s, {took:?}");
        if landed > sec + 0.01 || sec - landed >= 1.5 {
            off.push((sec, landed));
        }
        reads += r;
        sectors += n;
    }
    eprintln!("speed: seek all: {reads} reads, {sectors} sectors for {} seeks", SEEK_TIMES.len());
    // A chapter starts where its cell does: nothing is read to find it.
    count.take();
    let p = s.start(&Start::Title { ttn: 1, chapter: 6 });
    let (r, b) = count.take();
    eprintln!("speed: chapter 6: {r} reads, {} sectors, starts at {} s", b / SECTOR as u64, p.title.as_ref().map_or(-1.0, |t| t.start_sec));
    assert!(off.is_empty(), "seeks that landed more than a second and a half early, or late: {off:?}");
    // Pinned: one NAV pack (one sector) a step, by the VOBU map. The search by reading took 50 reads and 1550
    // sectors for these 8 seeks, and landed up to 12 s early.
    assert_eq!((reads, sectors), (22, 22), "the seeks' reads and sectors");
    // In-title buttons are looked for at the start of a long cell: 48 NAV packs, one sector each.
    assert_eq!((r, b / SECTOR as u64), (48, 48), "starting a chapter");
}

// The same on a plain synthetic disc, whose cells are one VOBU each.
#[test]
fn seek_cost_one_vobu_cells() {
    let t = simple_movie().write_folder().unwrap();
    let count = Arc::new(Count::default());
    let fs = CountedFs(witty_disc_fs::open_path(t.path()).unwrap(), count.clone());
    let mut s = open_session(Box::new(fs), false, Prefs::default()).unwrap();
    s.start(&Start::Title { ttn: 1, chapter: 1 });
    let (mut reads, mut sectors) = (0, 0);
    for (sec, r, n, landed, took) in seeks(&mut s, &count, &[100.0, 1000.0, 5000.0]) {
        eprintln!("speed: one-VOBU seek {sec} s: {r} reads, {n} sectors, landed at {landed:.2} s, {took:?}");
        reads += r;
        sectors += n;
    }
    eprintln!("speed: one-VOBU seek all: {reads} reads, {sectors} sectors");
    // Pinned: the map lists one VOBU in the cell, so its NAV pack is the place: one sector. The search by reading
    // took 352 reads and 11005 sectors for these 3 seeks.
    assert_eq!((reads, sectors), (3, 3), "the seeks' reads and sectors");
}

// Opening the stress disc as a player does (a session: the index files, the protection check, the ranking) and
// what ranking it a second time on its own would add, as the protection check once did (`Disc::main_title`).
#[test]
fn session_open_cost() {
    let t = stress_disc(30).write_folder().unwrap();
    let (mut opens, mut again) = (vec![], vec![]);
    for _ in 0..3 {
        let start = Instant::now();
        let s = open_session(witty_disc_fs::open_path(t.path()).unwrap(), false, Prefs::default()).unwrap();
        let info = s.info();
        opens.push(start.elapsed());
        assert_eq!(info.main, 42);
        let o = crate::open::Opened::from_fs(witty_disc_fs::open_path(t.path()).unwrap(), "").unwrap();
        let start = Instant::now();
        assert_eq!(o.disc.main_title().map(|m| m.number), Some(42));
        again.push(start.elapsed());
    }
    eprintln!("speed: session open stress 30: {:?} with its one ranking; a second ranking adds {:?}", median(opens), median(again));
}

// Where opening the stress disc's index files goes: parsing each, and the cross-check of their tables.
#[test]
fn open_phases() {
    for n in [30, 80] {
        let files = stress_disc(n).files();
        let (mut vmgs, mut vtss, mut checks, mut drops) = (vec![], vec![], vec![], vec![]);
        for _ in 0..5 {
            let t = Instant::now();
            let vmg = crate::ifo::parse_vmg(&files["VIDEO_TS/VIDEO_TS.IFO"]).unwrap();
            vmgs.push(t.elapsed());
            let t = Instant::now();
            let vts = crate::ifo::parse_vts(&files[VTS_IFO], 1).unwrap();
            vtss.push(t.elapsed());
            let mut d = crate::ifo::Disc { vmg: Some(vmg), ..Default::default() };
            d.vts.insert(1, vts);
            let t = Instant::now();
            let fixes = d.cross_check();
            checks.push(t.elapsed());
            let t = Instant::now();
            drop((d, fixes));
            drops.push(t.elapsed());
        }
        eprintln!(
            "speed: open phases stress {n}: VMG {:?}, VTS {:?}, cross-check {:?}, drop {:?}",
            median(vmgs),
            median(vtss),
            median(checks),
            median(drops)
        );
    }
}
