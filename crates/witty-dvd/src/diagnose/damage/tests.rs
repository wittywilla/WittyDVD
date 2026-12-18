// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The damage scan's tests: Go's `TestDiagnoseDamageScan*` and the ones beside them, with the same inputs
//! and the same expectations, on ISO 9660 images built here and on a Blu-ray stream folder.

use std::path::Path;

use super::*;
use crate::diagnose::Collector;
use crate::testkit::TempDir;

/// A video pack: the pack start code, a video packet and something that isn't empty.
fn video_pack() -> Vec<u8> {
    let mut p = vec![0u8; SCAN_SECTOR];
    p[..4].copy_from_slice(&[0, 0, 1, 0xba]);
    p[4] = 0x44;
    p[14..22].copy_from_slice(&[0, 0, 1, 0xe0, 0x07, 0xec, 0x80, 0]);
    p[64..80].fill(0x5a);
    p
}

/// `n` sectors of proper packs.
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
    if !l.is_multiple_of(2) {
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

fn put(into: &mut [u8], at: usize, what: &[u8]) -> usize {
    into[at..at + what.len()].copy_from_slice(what);
    what.len()
}

/// Writes a small ISO 9660 image with a VIDEO_TS folder. `claim` is what its volume descriptor says the
/// size is (0: the truth), and `overstate` can overstate a file's size to run past the end.
fn build_iso(path: &Path, files: &[IsoFile], claim: u32, overstate: &[(&str, u32)]) -> i64 {
    const ROOT_LBA: u32 = 18;
    const DIR_LBA: u32 = 19;
    let mut next = 20u32;
    let mut placed = Vec::new();
    for f in files {
        placed.push((f, next));
        next += (f.data.len() as u32).div_ceil(2048);
    }
    let mut img = vec![0u8; next as usize * 2048];
    let claim = if claim == 0 { next } else { claim };
    let pvd = 16 * 2048;
    img[pvd] = 1;
    put(&mut img, pvd + 1, b"CD001");
    img[pvd + 6] = 1;
    put(&mut img, pvd + 40, b"TESTLABEL");
    put(&mut img, pvd + 80, &claim.to_le_bytes());
    put(&mut img, pvd + 156, &dir_record(b"\x00", ROOT_LBA, 2048, true));
    let term = 17 * 2048;
    img[term] = 255;
    put(&mut img, term + 1, b"CD001");
    let root = ROOT_LBA as usize * 2048;
    let mut p = put(&mut img, root, &dir_record(b"\x00", ROOT_LBA, 2048, true));
    p += put(&mut img, root + p, &dir_record(b"\x01", ROOT_LBA, 2048, true));
    put(&mut img, root + p, &dir_record(b"VIDEO_TS", DIR_LBA, 2048, true));
    let dir = DIR_LBA as usize * 2048;
    let mut p = put(&mut img, dir, &dir_record(b"\x00", DIR_LBA, 2048, true));
    p += put(&mut img, dir + p, &dir_record(b"\x01", ROOT_LBA, 2048, true));
    for (f, lba) in placed {
        let size = overstate.iter().find(|(n, _)| *n == f.name).map_or(f.data.len() as u32, |(_, s)| *s);
        p += put(&mut img, dir + p, &dir_record(format!("{};1", f.name).as_bytes(), lba, size, false));
        put(&mut img, lba as usize * 2048, &f.data);
    }
    std::fs::write(path, &img).unwrap();
    img.len() as i64
}

fn open(p: &Path) -> Box<dyn DiscFs> {
    witty_disc_fs::open_path(p).unwrap()
}

/// Whether a finding of this severity has `title` in its title; any severity when `sev` is `None`.
fn has_finding(job: &Collector, sev: Option<Severity>, title: &str) -> bool {
    job.findings().iter().any(|f| sev.is_none_or(|s| f.severity == s) && f.title.contains(title))
}

fn list_findings(job: &Collector) -> String {
    let mut out = String::new();
    for f in job.findings() {
        out += &format!("{:?}: {}: {}\n", f.severity, f.title, f.what);
        for d in &f.details {
            out += &format!("    {d}\n");
        }
    }
    out
}

fn scan(fs: &dyn DiscFs, packs: bool, scrambled: bool, where_fn: Option<&WhereFn>) -> Collector {
    let job = Collector::default();
    scan_damage(&job, fs, &DamageOptions { from: 0.0, where_fn, packs, scrambled });
    job
}

#[test]
fn damage_scan_of_an_image() {
    let mut vob = good_vob(40);
    vob.extend(vec![0u8; 32 * 2048]); // what a copying tool leaves for a bad patch
    let junk: Vec<u8> = (0..8 * 2048).map(|i| (i % 251 + 1) as u8).collect();
    vob.extend(junk);
    vob.extend(good_vob(8));
    let t = TempDir::new().unwrap();
    let img = t.path().join("disc.iso");
    build_iso(&img, &[IsoFile { name: "VIDEO_TS.IFO", data: b"not really".to_vec() }, IsoFile { name: "VTS_01_1.VOB", data: vob }], 0, &[]);

    let fs = open(&img);
    assert!(fs.has_dir("VIDEO_TS") && fs.format() == "iso9660" && fs.label() == "TESTLABEL");
    let w: WhereFn = Box::new(|_, _| "the main title".to_string());
    let j = scan(fs.as_ref(), true, false, Some(&w));
    assert!(
        has_finding(&j, Some(Severity::Warn), "empty") && has_finding(&j, Some(Severity::Warn), "right format"),
        "{}",
        list_findings(&j)
    );
    let all = list_findings(&j);
    assert!(all.contains("VTS_01_1.VOB, at sector 40: 32 sectors (the main title)"), "where the zeros are:\n{all}");
    assert!(all.contains("at sector 72: 8 sectors"), "where the bad packs are:\n{all}");
    assert!(!has_finding(&j, Some(Severity::Ok), "No damage") && !has_finding(&j, Some(Severity::Problem), ""), "verdict:\n{all}");
}

#[test]
fn damage_scan_finds_a_short_image() {
    let t = TempDir::new().unwrap();
    let img = t.path().join("disc.iso");
    let size = build_iso(&img, &[IsoFile { name: "VTS_01_1.VOB", data: good_vob(16) }], 1000, &[("VTS_01_1.VOB", 2048 * 500)]);
    assert!(size < 1000 * 2048, "the fixture isn't short");
    let fs = open(&img);
    let j = scan(fs.as_ref(), true, false, None);
    assert!(
        has_finding(&j, Some(Severity::Problem), "incomplete") && has_finding(&j, Some(Severity::Problem), "past the end"),
        "{}",
        list_findings(&j)
    );
}

#[test]
fn clean_image_is_clean() {
    let t = TempDir::new().unwrap();
    let img = t.path().join("disc.iso");
    build_iso(&img, &[IsoFile { name: "VTS_01_1.VOB", data: good_vob(64) }], 0, &[]);
    let fs = open(&img);
    let j = scan(fs.as_ref(), true, false, None);
    assert!(has_finding(&j, Some(Severity::Ok), "No damage") && j.findings().len() == 1, "{}", list_findings(&j));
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
        let off = off as usize;
        if off >= self.data.len() {
            return Ok(0);
        }
        let n = p.len().min(self.data.len() - off);
        p[..n].copy_from_slice(&self.data[off..off + n]);
        Ok(n)
    }
}

#[test]
fn unreadable_sectors_are_counted_one_by_one() {
    let data = good_vob(2048); // 4 MiB: several chunks
    let h = FailingReader { data: data.clone(), bad: vec![700, 701, 702, 1500] };
    let job = Collector::default();
    let o = DamageOptions { from: 0.0, where_fn: None, packs: true, scrambled: false };
    let mut rd = Reader::new(&job, 0.0);
    rd.total = data.len() as i64;
    let mut found = Found::new(&o);
    let name = "VIDEO_TS/VTS_01_1.VOB";
    rd.read_all(&h, 0, data.len() as i64, &mut FileSink { found: &mut found, name, kind: Kind::Vob });
    assert!(found.unread.total == 4 && found.unread.stretches == 2, "{:?}", found.unread);
    assert_eq!(rd.bytes_read, data.len() as i64 - 4 * SECTOR, "read {}", rd.bytes_read);
    let s = &found.unread.spots;
    assert!(s[0].at == 700 && s[0].count == 3 && s[1].at == 1500, "{s:?}");
    assert_eq!(found.packs.total, 0, "good packs flagged: {:?}", found.packs);
}

#[test]
fn damage_scan_of_bluray_streams() {
    let t = TempDir::new().unwrap();
    let stream = t.path().join("BDMV/STREAM");
    std::fs::create_dir_all(&stream).unwrap();
    // 2000 units, of which 50 in a row lost their sync byte.
    let mut b = vec![0u8; 2000 * TS_UNIT];
    for i in 0..2000 {
        b[i * TS_UNIT] = 1; // the timestamp isn't empty
        b[i * TS_UNIT + 5] = 0x11;
        if !(1000..1050).contains(&i) {
            b[i * TS_UNIT + 4] = 0x47;
        }
    }
    std::fs::write(stream.join("00001.m2ts"), &b).unwrap();
    let fs = open(t.path());
    assert!(fs.has_dir("BDMV") && fs.files().len() == 1, "{:?}", fs.files());
    let j = scan(fs.as_ref(), false, false, None);
    assert!(has_finding(&j, Some(Severity::Warn), "rhythm"), "{}", list_findings(&j));
    let all = list_findings(&j);
    assert!(all.contains("00001.m2ts, at packet 1000: 50 packets"), "{all}");
    // On a scrambled disc that's expected, and nothing is said.
    let j = scan(fs.as_ref(), false, true, None);
    assert!(!has_finding(&j, Some(Severity::Warn), "rhythm") && has_finding(&j, Some(Severity::Ok), "No damage"), "{}", list_findings(&j));
}

fn file(name: &str, extents: &[(i64, i64)]) -> Placed {
    Placed { name: name.to_string(), extents: extents.iter().map(|&(o, l)| Extent::new(o, l)).collect() }
}

#[test]
fn image_regions_survive_overlaps() {
    let files = [
        file("A.VOB", &[(0, 4096), (8192, 2048)]),
        file("B.VOB", &[(2048, 4096)]),    // overlaps A
        file("C.VOB", &[(100_000, 4096)]), // past the end
    ];
    let regions = image_regions(&files, 16384);
    let got: Vec<(i64, i64, i64, &str)> = regions.iter().map(|r| (r.start, r.end, r.logical, r.name.as_str())).collect();
    // The first to claim a byte keeps it: B starts where A's first stretch ends, 2048 bytes into B. Nothing
    // is read twice, nothing overlaps, and a file past the end has no region.
    assert_eq!(got, vec![(0, 4096, 0, "A.VOB"), (4096, 6144, 2048, "B.VOB"), (8192, 10240, 4096, "A.VOB")]);
    assert!(got.windows(2).all(|w| w[0].1 <= w[1].0));
}
