// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! What the scan and the player's open cost in host reads: every `readScanFile` (or `readItemFile`) is a round
//! trip to the host, so they are counted, per image, on the testkit's synthetic discs, and pinned. The counts are
//! printed (`--nocapture`) for docs/RUST-PORT.md's Budgets table.

use crate::{
    engine_glue,
    images::Files,
    reader::{Fetch, Reader, open_with},
};
use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};
use witty::{
    host::{Item, ItemFile},
    module::Identify,
};
use witty_disc_fs::Image;
use witty_disc_image::fs::range::{RangePart, RangeSource};
use witty_dvd::testkit;

/// Host calls made and bytes they answered.
#[derive(Default)]
struct Count {
    calls: AtomicU64,
    bytes: AtomicU64,
}

impl Count {
    fn add(&self, bytes: usize) {
        self.calls.fetch_add(1, Ordering::Relaxed);
        self.bytes.fetch_add(bytes as u64, Ordering::Relaxed);
    }

    fn take(&self) -> (u64, u64) {
        (self.calls.swap(0, Ordering::Relaxed), self.bytes.swap(0, Ordering::Relaxed))
    }
}

/// The host's `readScanFile`, counted: each call one round trip.
struct Counted(Files, Arc<Count>);

impl RangeSource for Counted {
    fn read_range(&self, path: &str, off: u64, len: u64) -> io::Result<RangePart> {
        // A call the host refuses (a file that isn't there) is a round trip too.
        let part = self.0.read_range(path, off, len);
        self.1.add(part.as_ref().map_or(0, |p| p.bytes.len()));
        part
    }

    fn size(&self, path: &str) -> Option<u64> {
        self.0.size(path)
    }
}

/// One file's bytes as the host serves them, each fetch counted (`readItemFile`).
#[derive(Clone)]
struct Served(Arc<Vec<u8>>, Arc<Count>);

impl Fetch for Served {
    fn fetch(&self, offset: u64, length: usize) -> io::Result<Vec<u8>> {
        let from = (offset as usize).min(self.0.len());
        let b = self.0[from..(from + length).min(self.0.len())].to_vec();
        self.1.add(b.len());
        Ok(b)
    }
}

fn file(b: &Arc<Vec<u8>>) -> Arc<dyn Image> {
    Arc::new(Reader::new(Served(b.clone(), Arc::default()), b.len() as u64))
}

fn ask(path: &str, size: usize) -> Identify {
    Identify { library: "lib-1".into(), kind: "movies".into(), path: path.into(), size: Some(size as i64), modified: None }
}

/// Asks the scan about `sent` with `files` beside it: whether it was claimed, and the host calls and bytes.
fn scan(sent: &str, files: &[(&str, &Arc<Vec<u8>>)]) -> (bool, u64, u64) {
    let count = Arc::new(Count::default());
    let all = Files::new(files.iter().map(|(p, b)| ((*p).to_owned(), file(b), b.len() as u64)));
    let size = files.iter().find(|(p, _)| *p == sent).map_or(0, |(_, b)| b.len());
    let got = crate::identify::identify(&ask(sent, size), Arc::new(Counted(all, count.clone())));
    let (calls, bytes) = count.take();
    (got.claim, calls, bytes)
}

fn image(d: &testkit::FxDisc, udf: bool, iso: bool) -> Arc<Vec<u8>> {
    let img = d.write_image(testkit::ImageOptions { udf, iso, ..Default::default() }).unwrap();
    Arc::new(std::fs::read(img.path()).unwrap())
}

/// The DVD's own bytes with its folder's name spoiled: a data image.
fn spoiled(b: &[u8]) -> Arc<Vec<u8>> {
    let mut data = b.to_vec();
    let mut at = 0;
    while let Some(i) = data[at..].windows(8).position(|w| w.eq_ignore_ascii_case(b"VIDEO_TS")) {
        data[at + i..at + i + 8].copy_from_slice(b"DATA_DIR");
        at += i + 8;
    }
    Arc::new(data)
}

/// A scan case: its name, whether it is claimed, the file sent, and the files there.
type Case<'a> = (&'a str, bool, &'a str, Vec<(&'a str, &'a Arc<Vec<u8>>)>);

// The host calls a scan makes for each kind of image, claimed or not.
#[test]
fn scan_reads_per_image() {
    let movie = testkit::simple_movie();
    let bridge = image(&movie, true, true);
    let udf = image(&movie, true, false);
    let iso = image(&movie, false, true);
    let stress = image(&testkit::stress_disc(30), true, true);
    let raw = Arc::new(crate::tests::raw_mode1(&bridge));
    let cue = Arc::new(crate::tests::cue_for("Film.bin"));
    let noise: Arc<Vec<u8>> = Arc::new((0..bridge.len()).map(|i| (i * 7 % 251) as u8).collect());
    let data = spoiled(&bridge);
    let raw_data = Arc::new(crate::tests::raw_mode1(&data));
    let cases: [Case; 10] = [
        ("bridge iso", true, "Films/Film.iso", vec![("Films/Film.iso", &bridge)]),
        ("udf iso", true, "Films/Film.iso", vec![("Films/Film.iso", &udf)]),
        ("iso9660 iso", true, "Films/Film.iso", vec![("Films/Film.iso", &iso)]),
        ("stress disc iso", true, "Films/Film.iso", vec![("Films/Film.iso", &stress)]),
        ("raw bin", true, "Films/Film.bin", vec![("Films/Film.bin", &raw)]),
        ("cue + bin", true, "Films/Film.cue", vec![("Films/Film.cue", &cue), ("Films/Film.bin", &raw)]),
        ("noise iso", false, "Films/Film.iso", vec![("Films/Film.iso", &noise)]),
        ("data iso", false, "Films/Film.iso", vec![("Films/Film.iso", &data)]),
        ("raw data bin", false, "Films/Film.bin", vec![("Films/Film.bin", &raw_data)]),
        ("cue + data bin", false, "Films/Film.cue", vec![("Films/Film.cue", &cue), ("Films/Film.bin", &raw_data)]),
    ];
    for (name, claim, sent, files) in cases {
        let (got, calls, bytes) = scan(sent, &files);
        eprintln!("speed: scan {name}: claimed {got}, {calls} host calls, {bytes} bytes");
        assert_eq!(got, claim, "{name}");
    }
}

// The host calls the player makes to open an image item and rank it.
#[test]
fn open_reads_per_item() {
    for (name, d) in [("simple movie", testkit::simple_movie()), ("stress disc", testkit::stress_disc(30))] {
        let img = image(&d, true, true);
        let count = Arc::new(Count::default());
        let files = vec![ItemFile { index: 0, name: "Film.iso".into(), size: img.len() as i64, mime: None, path: "Films/Film.iso".into() }];
        let item = Item { id: "9".into(), kind: "dvd-iso".into(), title: "Film".into(), files, ..Default::default() };
        let (bytes, c) = (img.clone(), count.clone());
        let make = move |_: i64, size: u64| -> Arc<dyn Image> { Arc::new(Reader::new(Served(bytes.clone(), c.clone()), size)) };
        let t = Instant::now();
        let o = witty_dvd::Opened::from_fs(open_with(&item, make).unwrap(), &item.title).unwrap();
        let (opened, open_bytes) = count.take();
        let (info, _) = engine_glue::analyze(&o);
        let took = t.elapsed();
        let (ranked, rank_bytes) = count.take();
        o.close().unwrap();
        eprintln!(
            "speed: open {name}: {opened} host calls, {open_bytes} bytes to open; {ranked} calls, {rank_bytes} bytes to rank; main {}; {took:?}",
            info.engine_main
        );
    }
}
