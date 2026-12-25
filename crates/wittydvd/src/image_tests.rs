// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! Every kind of disc image a session opens, with a DVD that plays and with one that is copy-protected.

use crate::{
    reader::{open_listed, open_session, session_files},
    tests::{cue_for, raw_mode1},
};
use std::sync::Arc;
use witty_disc_fs::{Image, Listed};
use witty_disc_session::{Prefs, Start, is_protected};
use witty_dvd::{Opened, player::opener, testkit};

/// A pack of video whose PES says it is scrambled.
pub(crate) fn scrambled_pack() -> Vec<u8> {
    let mut b = vec![0u8; 2048];
    b[..5].copy_from_slice(&[0, 0, 1, 0xba, 0x44]);
    b[14..20].copy_from_slice(&[0, 0, 1, 0xe0, 0x07, 0xf0]);
    b[20] = 0xb0;
    b
}

/// A film's image as 2048-byte sectors; with `protected`, the middle of its first cell is scrambled, where the
/// engine looks.
fn iso(protected: bool) -> Vec<u8> {
    let img = testkit::simple_movie().write_image(testkit::ImageOptions { udf: true, iso: true, ..Default::default() }).unwrap();
    let mut bytes = std::fs::read(img.path()).unwrap();
    if protected {
        let main = Opened::open(img.path()).unwrap().disc.main_title().unwrap();
        let c = &main.cells[0].cell;
        let at = i64::from(c.first_sector + (c.last_sector - c.first_sector) / 2) * 2048;
        let vob = witty_disc_fs::open_path(img.path()).unwrap().place("VIDEO_TS/VTS_01_1.VOB").unwrap();
        let at = (vob.extents[0].offset + at) as usize;
        bytes[at..at + 2048].copy_from_slice(&scrambled_pack());
    }
    bytes
}

/// A Nero image of one data track of 2048-byte sectors.
fn nrg(iso: &[u8]) -> Vec<u8> {
    let mut dao = vec![0u8; 4 + 13];
    dao.extend([0, 0, 0, 1, 1]);
    dao.extend([0; 12]);
    dao.extend(2048u16.to_be_bytes());
    dao.extend([0; 4]);
    for v in [0, 0, iso.len() as u64] {
        dao.extend(v.to_be_bytes());
    }
    let mut out = iso.to_vec();
    out.extend(b"DAOX");
    out.extend((dao.len() as u32).to_be_bytes());
    out.extend(dao);
    out.extend(b"END!\0\0\0\0NER5");
    out.extend((iso.len() as u64).to_be_bytes());
    out
}

/// A CloneCD sheet for one raw Mode 1 track.
fn ccd(sectors: usize) -> Vec<u8> {
    let entry = |n: i64, point: i64, at: usize| {
        let m = at + 150;
        format!(
            "[Entry {n}]\nSession=1\nPoint=0x{point:02x}\nADR=0x01\nControl=0x04\nTrackNo=0\nAMin=0\nASec=0\nAFrame=0\nALBA=-150\nZero=0\nPMin={}\nPSec={}\nPFrame={}\nPLBA={at}\n",
            m / 4500,
            m / 75 % 60,
            m % 75
        )
    };
    (entry(0, 1, 0) + &entry(1, 0xa2, sectors) + "[TRACK 1]\nMODE=1\nINDEX 1=0\n").into_bytes()
}

/// An Alcohol descriptor of a DVD: one track of 2048-byte sectors in the .mdf beside it.
fn mds(sectors: usize) -> Vec<u8> {
    let (session, lead_in, track, footer) = (92, 116, 196, 276);
    let name = footer + 16;
    let mut b = vec![0u8; name + 6];
    b[..16].copy_from_slice(b"MEDIA DESCRIPTOR");
    b[16..18].copy_from_slice(&[1, 5]);
    b[18..20].copy_from_slice(&0x10u16.to_le_bytes());
    b[20..22].copy_from_slice(&1u16.to_le_bytes());
    b[80..84].copy_from_slice(&(session as u32).to_le_bytes());
    b[session + 4..session + 8].copy_from_slice(&(sectors as u32).to_le_bytes());
    b[session + 8..session + 10].copy_from_slice(&1u16.to_le_bytes());
    b[session + 10..session + 12].copy_from_slice(&[2, 1]);
    b[session + 20..session + 24].copy_from_slice(&(lead_in as u32).to_le_bytes());
    b[lead_in + 4] = 0xa0;
    b[track] = 0xaa;
    b[track + 2] = 0x41;
    b[track + 4] = 1;
    b[track + 16..track + 18].copy_from_slice(&2048u16.to_le_bytes());
    b[track + 48..track + 52].copy_from_slice(&1u32.to_le_bytes());
    b[track + 52..track + 56].copy_from_slice(&(footer as u32).to_le_bytes());
    b[footer..footer + 4].copy_from_slice(&(name as u32).to_le_bytes());
    b[name..name + 5].copy_from_slice(b"*.mdf");
    b
}

/// A CHD that isn't compressed, holding one raw Mode 1 track with its subcode left empty.
fn chd(raw: &[u8]) -> Vec<u8> {
    const FRAME: usize = 2352 + 96;
    const HUNK: usize = FRAME * 8;
    let sectors = raw.len() / 2352;
    let logical = (sectors.next_multiple_of(4) * FRAME) as u64;
    let hunks = (logical as usize).div_ceil(HUNK);
    let track = format!("TRACK:1 TYPE:MODE1_RAW SUBTYPE:NONE FRAMES:{sectors} PREGAP:0 PGTYPE:NONE PGSUB:NONE POSTGAP:0");
    let mut out = vec![0u8; 124];
    out[..8].copy_from_slice(b"MComprHD");
    out[8..12].copy_from_slice(&124u32.to_be_bytes());
    out[12..16].copy_from_slice(&5u32.to_be_bytes());
    out[32..40].copy_from_slice(&logical.to_be_bytes());
    out[48..56].copy_from_slice(&124u64.to_be_bytes());
    out[56..60].copy_from_slice(&(HUNK as u32).to_be_bytes());
    out[60..64].copy_from_slice(&(FRAME as u32).to_be_bytes());
    out.extend(b"CHT2");
    out.extend(((track.len() as u32 + 1) | 1 << 24).to_be_bytes());
    out.extend(0u64.to_be_bytes());
    out.extend(track.as_bytes());
    out.push(0);
    let map = out.len();
    out[40..48].copy_from_slice(&(map as u64).to_be_bytes());
    out.resize((map + hunks * 4).next_multiple_of(HUNK), 0);
    let first = out.len() / HUNK;
    for i in 0..hunks {
        out[map + i * 4..map + i * 4 + 4].copy_from_slice(&((first + i) as u32).to_be_bytes());
    }
    for s in raw.chunks(2352) {
        out.extend_from_slice(s);
        out.resize(out.len() + FRAME - s.len(), 0);
    }
    out.resize((first + hunks) * HUNK, 0);
    out
}

/// A kind of image: its files, and whether its video lies in one of them as the host can stream it.
type Made = (&'static str, Vec<(&'static str, Vec<u8>)>, bool);

/// Makes one kind of image from the 2048-byte sectors of a disc.
fn made(kind: usize, iso: Vec<u8>) -> Option<Made> {
    let sectors = iso.len() / 2048;
    let cooked = b"FILE \"Film.bin\" BINARY\n  TRACK 01 MODE1/2048\n    INDEX 01 00:00:00\n".to_vec();
    Some(match kind {
        0 => ("plain image", vec![("Film.iso", iso)], true),
        1 => ("raw image", vec![("Film.bin", raw_mode1(&iso))], false),
        2 => ("cue sheet", vec![("Film.cue", cooked), ("Film.bin", iso)], true),
        3 => ("cue sheet of raw sectors", vec![("Film.cue", cue_for("Film.bin")), ("Film.bin", raw_mode1(&iso))], false),
        4 => ("toc sheet", vec![("Film.toc", b"CD_ROM\nTRACK MODE1\nDATAFILE \"Film.bin\"\n".to_vec()), ("Film.bin", iso)], true),
        5 => ("ccd sheet", vec![("Film.ccd", ccd(sectors)), ("Film.img", raw_mode1(&iso))], false),
        6 => ("mds sheet", vec![("Film.mds", mds(sectors)), ("Film.mdf", iso)], true),
        7 => ("nrg image", vec![("Film.nrg", nrg(&iso))], true),
        8 => ("chd image", vec![("Film.chd", chd(&raw_mode1(&iso)))], false),
        _ => return None,
    })
}

fn listed(files: &[(&'static str, Vec<u8>)]) -> Vec<Listed> {
    files
        .iter()
        .map(|(name, b)| Listed { path: format!("Films/{name}"), size: b.len() as i64, reader: Arc::new(b.clone()) as Arc<dyn Image> })
        .collect()
}

#[test]
fn every_kind_of_image_plays_or_says_why_not() {
    let iso = iso(false);
    for kind in 0.. {
        let Some((what, files, streams)) = made(kind, iso.clone()) else { break };
        // By what the host alone can stream: without the image route.
        let fs = match session_files("Film", listed(&files), false) {
            Ok(fs) => fs,
            Err(e) => {
                assert!(!streams, "{what}: {e}");
                assert!(e.to_string().contains("can't be streamed"), "{what}: {e}");
                continue;
            }
        };
        assert!(streams, "{what} opened, though the host can't read its video");
        // The film's bytes are named in the item's own file, where they really are.
        let place = fs.place("VIDEO_TS/VTS_01_0.IFO").unwrap();
        let (_, data) = files.iter().find(|(n, _)| place.source == format!("Films/{n}")).unwrap_or_else(|| panic!("{what}: {place:?}"));
        let at = place.extents[0].offset as usize;
        assert_eq!(&data[at..at + 12], b"DVDVIDEO-VTS", "{what}");
        let mut s = opener()(fs, false, Prefs::default()).unwrap_or_else(|e| panic!("{what}: {e}"));
        let p = s.start(&Start::Title { ttn: 1, chapter: 1 });
        assert!(p.kind == "title" && p.media.is_some(), "{what}: {p:?}");
        s.close().unwrap();
    }
}

#[test]
fn a_protected_disc_is_refused_in_every_kind_of_image() {
    let iso = iso(true);
    for kind in 0.. {
        let Some((what, files, streams)) = made(kind, iso.clone()) else { break };
        // As a session opens it: refused as protected, or before that because the host can't stream such an image.
        match session_files("Film", listed(&files), false) {
            Ok(fs) => {
                assert!(streams, "{what}");
                let e = opener()(fs, false, Prefs::default()).err().unwrap_or_else(|| panic!("{what}: a protected disc was opened"));
                assert!(is_protected(&*e), "{what}: {e}");
            }
            Err(e) => assert!(!streams, "{what}: {e}"),
        }
        // The engine refuses it by itself too, whatever the image keeps.
        let fs = open_listed("Film", listed(&files), false).unwrap_or_else(|e| panic!("{what}: {e}"));
        let e = opener()(fs, false, Prefs::default()).err().unwrap_or_else(|| panic!("{what}: a protected disc was opened"));
        assert!(is_protected(&*e), "{what}: {e}");
    }
}

// What the image route adds once it is switched on: an image the host can't read itself plays from the route's bytes,
// where the extents are, and a protected one is refused by the session and by the route.
#[test]
fn an_image_the_host_cant_read_plays_by_the_route() {
    let bytes = iso(false);
    for kind in 0.. {
        let Some((what, files, streams)) = made(kind, bytes.clone()) else { break };
        let fs = session_files("Film", listed(&files), true).unwrap_or_else(|e| panic!("{what}: {e}"));
        let place = fs.place("VIDEO_TS/VTS_01_0.IFO").unwrap();
        assert_eq!(place.source == crate::image_route::SOURCE, !streams, "{what}: {place:?}");
        let route = crate::image_route::open("Film", listed(&files), "\"a\"");
        if streams {
            assert_eq!(route.err().map(|p| p.status), Some(404), "{what}");
            continue;
        }
        assert!(route.is_ok(), "{what}");
        // The route's bytes are the disc's own sectors.
        let at = place.extents[0].offset as usize;
        assert_eq!(&bytes[at..at + 12], b"DVDVIDEO-VTS", "{what}");
        let mut s = opener()(fs, false, Prefs::default()).unwrap_or_else(|e| panic!("{what}: {e}"));
        let m = s.start(&Start::Title { ttn: 1, chapter: 1 }).media.unwrap_or_else(|| panic!("{what}: nothing plays"));
        assert_eq!(m.files, [crate::image_route::SOURCE], "{what}");
        s.close().unwrap();
    }
}

#[test]
fn a_protected_disc_is_refused_by_the_route_in_every_kind_of_image() {
    let bytes = iso(true);
    for kind in 0.. {
        let Some((what, files, streams)) = made(kind, bytes.clone()) else { break };
        let fs = session_files("Film", listed(&files), true).unwrap_or_else(|e| panic!("{what}: {e}"));
        let e = opener()(fs, false, Prefs::default()).err().unwrap_or_else(|| panic!("{what}: a protected disc was opened"));
        assert!(is_protected(&*e), "{what}: {e}");
        let refused = crate::image_route::open("Film", listed(&files), "\"a\"").err().map(|p| p.status);
        assert_eq!(refused, Some(if streams { 404 } else { 403 }), "{what}");
    }
}
