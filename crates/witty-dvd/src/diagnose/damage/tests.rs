// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The damage scan's tests: the Go ones, with the same inputs and expectations.

use std::path::Path;
use std::sync::Arc;

use super::*;
use crate::diagnose::{Collector, DiscOptions};
use crate::testkit::TempDir;

const S: usize = SECTOR as usize;

/// A video pack: it starts the way MPEG data must, and isn't empty.
fn video_pack() -> Vec<u8> {
    let mut p = vec![0u8; S];
    p[..4].copy_from_slice(&[0, 0, 1, 0xba]);
    p[4] = 0x44;
    p[14..22].copy_from_slice(&[0, 0, 1, 0xe0, 0x07, 0xec, 0x80, 0]);
    p[64..72].copy_from_slice(b"contents");
    p
}

/// n sectors of proper packs.
fn good_vob(n: usize) -> Vec<u8> {
    (0..n).flat_map(|_| video_pack()).collect()
}

/// A file of the VIDEO_TS folder in a test image.
struct IsoFile {
    name: &'static str,
    data: Vec<u8>,
}

fn dir_record(name: &[u8], lba: u32, size: u32, dir: bool) -> Vec<u8> {
    let mut l = 33 + name.len();
    if l % 2 != 0 {
        l += 1;
    }
    let mut r = vec![0u8; l];
    r[0] = l as u8;
    r[2..6].copy_from_slice(&lba.to_le_bytes());
    r[6..10].copy_from_slice(&lba.to_be_bytes());
    r[10..14].copy_from_slice(&size.to_le_bytes());
    r[14..18].copy_from_slice(&size.to_be_bytes());
    if dir {
        r[25] = 2;
    }
    r[32] = name.len() as u8;
    r[33..33 + name.len()].copy_from_slice(name);
    r
}

fn put(img: &mut [u8], at: usize, bytes: &[u8]) -> usize {
    img[at..at + bytes.len()].copy_from_slice(bytes);
    bytes.len()
}

/// Writes a small ISO 9660 image with a VIDEO_TS folder. `claim` is what its volume descriptor says the size
/// is (0: the truth), and `overstate` can make a file's size run past the end. Gives the image's size.
fn build_iso(path: &Path, files: &[IsoFile], claim: u32, overstate: &[(&str, u32)]) -> usize {
    const ROOT: u32 = 18;
    const DIR: u32 = 19;
    let mut next = 20u32;
    let mut placed = Vec::new();
    for f in files {
        placed.push((f, next));
        next += f.data.len().div_ceil(S) as u32;
    }
    let mut img = vec![0u8; next as usize * S];
    let claim = if claim == 0 { next } else { claim };
    let pvd = 16 * S;
    img[pvd] = 1;
    put(&mut img, pvd + 1, b"CD001");
    img[pvd + 6] = 1;
    put(&mut img, pvd + 40, b"TESTLABEL");
    img[pvd + 80..pvd + 84].copy_from_slice(&claim.to_le_bytes());
    put(&mut img, pvd + 156, &dir_record(b"\x00", ROOT, 2048, true));
    let term = 17 * S;
    img[term] = 255;
    put(&mut img, term + 1, b"CD001");
    let root = ROOT as usize * S;
    let mut p = put(&mut img, root, &dir_record(b"\x00", ROOT, 2048, true));
    p += put(&mut img, root + p, &dir_record(b"\x01", ROOT, 2048, true));
    put(&mut img, root + p, &dir_record(b"VIDEO_TS", DIR, 2048, true));
    let dir = DIR as usize * S;
    let mut p = put(&mut img, dir, &dir_record(b"\x00", DIR, 2048, true));
    p += put(&mut img, dir + p, &dir_record(b"\x01", ROOT, 2048, true));
    for (f, lba) in placed {
        let size = overstate.iter().find(|(n, _)| *n == f.name).map_or(f.data.len() as u32, |(_, s)| *s);
        p += put(&mut img, dir + p, &dir_record(format!("{};1", f.name).as_bytes(), lba, size, false));
        put(&mut img, lba as usize * S, &f.data);
    }
    std::fs::write(path, &img).unwrap();
    img.len()
}

fn open(p: &Path) -> Box<dyn DiscFs> {
    witty_disc_fs::open_path(p).unwrap()
}

fn run(fs: &dyn DiscFs, o: &DamageOptions) -> Collector {
    let c = Collector::default();
    scan(&c, fs, o);
    c
}

fn has(c: &Collector, sev: Severity, title: &str) -> bool {
    c.findings().iter().any(|f| f.severity == sev && f.title.contains(title))
}

fn list(c: &Collector) -> String {
    c.findings().iter().map(|f| format!("{:?} {}: {}\n  {}\n", f.severity, f.title, f.what, f.details.join("\n  "))).collect()
}

// Go: TestDiagnoseDamageScanOfAnImage
#[test]
fn damage_scan_of_an_image() {
    let mut vob = good_vob(40);
    vob.extend(vec![0u8; 32 * S]); // what a copying tool leaves for a bad patch
    vob.extend((0..8 * S).map(|i| (i % 251 + 1) as u8));
    vob.extend(good_vob(8));
    let t = TempDir::new().unwrap();
    let img = t.path().join("disc.iso");
    build_iso(&img, &[IsoFile { name: "VIDEO_TS.IFO", data: b"not really".to_vec() }, IsoFile { name: "VTS_01_1.VOB", data: vob }], 0, &[]);
    let fs = open(&img);
    assert!(witty_disc_fs::kind(fs.as_ref()) == Some(witty_disc_fs::Kind::Dvd) && fs.format() == "iso9660" && fs.label() == "TESTLABEL");
    let main: WhereFn = Box::new(|_, _| "the main title".to_string());
    let c = run(fs.as_ref(), &DamageOptions { packs: true, where_fn: Some(&main), ..Default::default() });
    let all = list(&c);
    assert!(has(&c, Severity::Warn, "empty") && has(&c, Severity::Warn, "right format"), "{all}");
    assert!(all.contains("VTS_01_1.VOB, at sector 40: 32 sectors (the main title)"), "where the zeros are:\n{all}");
    assert!(all.contains("at sector 72: 8 sectors"), "where the bad packs are:\n{all}");
    assert!(!has(&c, Severity::Ok, "No damage") && !has(&c, Severity::Problem, ""), "verdict:\n{all}");
}

// Go: TestDiagnoseDamageScanFindsAShortImage
#[test]
fn damage_scan_finds_a_short_image() {
    let t = TempDir::new().unwrap();
    let img = t.path().join("disc.iso");
    let size = build_iso(&img, &[IsoFile { name: "VTS_01_1.VOB", data: good_vob(16) }], 1000, &[("VTS_01_1.VOB", 2048 * 500)]);
    assert!(size < 1000 * S, "the fixture isn't short");
    let fs = open(&img);
    let c = run(fs.as_ref(), &DamageOptions { packs: true, ..Default::default() });
    assert!(has(&c, Severity::Problem, "incomplete") && has(&c, Severity::Problem, "past the end"), "{}", list(&c));
}

// Go: TestDiagnoseCleanImageIsClean
#[test]
fn clean_image_is_clean() {
    let t = TempDir::new().unwrap();
    let img = t.path().join("disc.iso");
    build_iso(&img, &[IsoFile { name: "VTS_01_1.VOB", data: good_vob(64) }], 0, &[]);
    let fs = open(&img);
    let c = run(fs.as_ref(), &DamageOptions { packs: true, ..Default::default() });
    assert!(has(&c, Severity::Ok, "No damage") && c.findings().len() == 1, "{}", list(&c));
}

/// Fails on a few sectors, as a bad patch of a disk does.
struct FailingReader {
    data: Vec<u8>,
    bad: Vec<i64>,
}

impl Image for FailingReader {
    fn read_at(&self, p: &mut [u8], off: i64) -> io::Result<usize> {
        let mut s = off / SECTOR;
        while s * SECTOR < off + p.len() as i64 {
            if self.bad.contains(&s) {
                return Err(io::Error::other("input/output error"));
            }
            s += 1;
        }
        if off >= self.data.len() as i64 {
            return Ok(0);
        }
        let n = p.len().min(self.data.len() - off as usize);
        p[..n].copy_from_slice(&self.data[off as usize..off as usize + n]);
        Ok(n)
    }
}

// Go: TestDiagnoseUnreadableSectorsAreCountedOneByOne
#[test]
fn unreadable_sectors_are_counted_one_by_one() {
    let data = good_vob(2048); // 4 MiB: several chunks
    let total = data.len() as i64;
    let rd_img = FailingReader { data, bad: vec![700, 701, 702, 1500] };
    let job = Collector::default();
    let o = DamageOptions { packs: true, ..Default::default() };
    let mut marks = Marks::new(&o);
    let mut rd = Reader::new(&job, 0.0);
    rd.total = total;
    let name = "VIDEO_TS/VTS_01_1.VOB";
    let mut seen = 0i64;
    rd.read_all(
        &rd_img,
        0,
        total,
        &mut marks,
        &mut |m, off, b| {
            seen += b.len() as i64;
            m.feed(name, Kind::Vob, off, b);
        },
        &mut |m, off| m.unread.add(name, off / SECTOR, 1, &String::new),
    );
    assert!(marks.unread.total == 4 && marks.unread.stretches == 2, "{:?}", marks.unread);
    assert_eq!(seen, total - 4 * SECTOR, "read {seen}");
    let sp = &marks.unread.spots;
    assert!(sp[0].at == 700 && sp[0].count == 3 && sp[1].at == 1500, "{sp:?}");
    assert_eq!(marks.packs.total, 0, "good packs flagged: {:?}", marks.packs);
}

// Go: TestDiagnoseDamageScanOfBlurayStreams
#[test]
fn damage_scan_of_bluray_streams() {
    let t = TempDir::new().unwrap();
    let stream = t.path().join("BDMV/STREAM");
    std::fs::create_dir_all(&stream).unwrap();
    // 2000 units, of which 50 in a row lost their sync byte.
    let unit = TS_UNIT as usize;
    let mut b = vec![0u8; 2000 * unit];
    for i in 0..2000 {
        b[i * unit] = 1; // the timestamp isn't empty
        b[i * unit + 5] = 0x11;
        if !(1000..1050).contains(&i) {
            b[i * unit + 4] = 0x47;
        }
    }
    std::fs::write(stream.join("00001.m2ts"), &b).unwrap();
    let fs = open(t.path());
    assert_eq!(fs.files().len(), 1);
    let c = run(fs.as_ref(), &DamageOptions { ts: true, ..Default::default() });
    assert!(has(&c, Severity::Warn, "rhythm"), "{}", list(&c));
    assert!(list(&c).contains("00001.m2ts, at packet 1000: 50 packets"), "{}", list(&c));
    // On a scrambled disc that's expected, and nothing is said.
    let c = run(fs.as_ref(), &DamageOptions { ts: true, scrambled: true, ..Default::default() });
    assert!(!has(&c, Severity::Warn, "rhythm") && has(&c, Severity::Ok, "No damage"), "{}", list(&c));
}

// Go: TestDiagnoseImageRegionsSurviveOverlaps
#[test]
fn image_regions_survive_overlaps() {
    let files = vec![
        ("A.VOB".to_string(), vec![Extent::new(0, 4096), Extent::new(8192, 2048)]),
        ("B.VOB".to_string(), vec![Extent::new(2048, 4096)]), // overlaps A
        ("C.VOB".to_string(), vec![Extent::new(100000, 4096)]), // past the end
    ];
    let got = image_regions(&files, 16384);
    let r = |name: &str, start, end, logical| Region { start, end, logical, name: name.to_string() };
    // The first to claim a byte keeps it; the rest of B follows A, and C is past the end.
    assert_eq!(got, vec![r("A.VOB", 0, 4096, 0), r("B.VOB", 4096, 6144, 2048), r("A.VOB", 8192, 10240, 4096)]);
}

// The module's check runs the scan after the check, and the bar never goes back.
#[test]
fn a_check_with_damage_runs_the_scan_last() {
    let t = crate::testkit::discs::simple_movie().write_folder().unwrap();
    let fs: Arc<dyn DiscFs> = Arc::from(open(t.path()));
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let s2 = seen.clone();
    let c = Collector::with_progress(move |f, _| s2.lock().unwrap().push(f));
    let o = DiscOptions::on_bar(false, true);
    crate::diagnose::check(&c, fs.clone(), &o);
    let f = c.findings();
    let at = |t: &str| f.iter().position(|x| x.title == t);
    assert!(at("This is a DVD").unwrap() < at("Long stretches of the video are empty").unwrap(), "{f:?}");
    let fr = seen.lock().unwrap().clone();
    assert!(fr.windows(2).all(|w| w[0] <= w[1]) && fr.iter().all(|x| (0.0..=1.0).contains(x)), "{fr:?}");
    // Without it nothing is read but the index.
    let c = Collector::default();
    crate::diagnose::check(&c, fs, &DiscOptions::default());
    assert!(c.findings().iter().all(|x| x.title != "Long stretches of the video are empty"));
}
