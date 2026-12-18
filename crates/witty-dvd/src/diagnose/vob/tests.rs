// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The DVD hook of the damage scan: Go's `TestDiagnoseDamageScan` and the pack checks beside it, on ISO 9660
//! images built here and run through WittyDisc's `scan_damage`. What the scan does with any disc (short
//! images, unreadable sectors, overlapping files, Blu-ray streams) is tested in `witty-disc-check`.

use std::path::Path;

use witty_disc_check::{Collector, DamageOptions, NoRest, scan_damage};
use witty_disc_fs::DiscFs;

use super::*;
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

fn scan(fs: &dyn DiscFs, scrambled: bool, where_fn: Option<&WhereFn>) -> Collector {
    let job = Collector::default();
    let o = DamageOptions { from: 0.0, where_fn, scrambled, formats: vec![Box::new(Vob::new())] };
    scan_damage(&job, &NoRest, fs, o);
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
    let j = scan(fs.as_ref(), false, Some(&w));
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
fn clean_image_is_clean() {
    let t = TempDir::new().unwrap();
    let img = t.path().join("disc.iso");
    build_iso(&img, &[IsoFile { name: "VTS_01_1.VOB", data: good_vob(64) }], 0, &[]);
    let fs = open(&img);
    let j = scan(fs.as_ref(), false, None);
    assert!(has_finding(&j, Some(Severity::Ok), "No damage") && j.findings().len() == 1, "{}", list_findings(&j));
}

#[test]
fn packs_are_checked_on_scrambled_video_too() {
    let mut vob = good_vob(40);
    vob.extend(vec![0x5au8; 8 * 2048]); // sectors that don't start a pack
    let t = TempDir::new().unwrap();
    let img = t.path().join("disc.iso");
    build_iso(&img, &[IsoFile { name: "VTS_01_1.VOB", data: vob }], 0, &[]);
    let fs = open(&img);
    let j = scan(fs.as_ref(), false, None);
    assert!(has_finding(&j, Some(Severity::Warn), "right format"), "{}", list_findings(&j));
    assert!(list_findings(&j).contains("VTS_01_1.VOB, at sector 40: 8 sectors"), "{}", list_findings(&j));
    // A scrambled disc keeps its pack headers in the clear: the same bad stretch is found.
    let j = scan(fs.as_ref(), true, None);
    assert!(has_finding(&j, Some(Severity::Warn), "right format"), "{}", list_findings(&j));
    assert!(list_findings(&j).contains("VTS_01_1.VOB, at sector 40: 8 sectors"), "{}", list_findings(&j));
}

#[test]
fn only_video_files_are_wanted() {
    let v = Vob::new();
    assert!(v.wants("VIDEO_TS/VTS_01_1.VOB", false) && v.wants("video_ts/vts_01_1.vob", false));
    assert!(v.wants("VIDEO_TS/VTS_01_1.VOB", true));
    assert!(!v.wants("VIDEO_TS/VIDEO_TS.IFO", false) && !v.wants("BDMV/STREAM/00001.m2ts", false));
    assert!(v.is_video("VIDEO_TS/VTS_01_1.VOB") && !v.is_video("VIDEO_TS/VTS_01_1.IFO"));
}

#[test]
fn a_hook_checks_sectors_by_their_place_in_the_file() {
    // Data that starts mid-sector is looked at from the next sector on; empty sectors are left to the scan.
    let mut v = Vob::new();
    let mut data = vec![7u8; 100];
    data.extend(good_vob(1));
    data.extend(vec![0u8; SCAN_SECTOR]);
    data.extend(vec![9u8; SCAN_SECTOR]);
    v.feed("A.VOB", 2048 - 100, &data[..100 + 3 * SCAN_SECTOR], None);
    let f = v.findings();
    assert_eq!(f.len(), 1);
    assert_eq!(f[0].details, vec!["A.VOB, at sector 3: 1 sector"]);
}
