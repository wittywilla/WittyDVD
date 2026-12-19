// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The subcommands (DVD-051 to DVD-059), each run as a function with output buffers on a synthetic disc.

use super::*;
use witty_dvd::testkit::{self, FxDisc, ImageOptions, SynthImage, TempDir};

fn args(a: &[&str]) -> Vec<String> {
    a.iter().map(|s| s.to_string()).collect()
}

/// Runs a command; says (exit code, what it printed, what it complained of).
fn go(cmd: &str, a: &[&str]) -> (u8, String, String) {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run_with(cmd, &args(a), &mut out, &mut err);
    (code, String::from_utf8_lossy(&out).into_owned(), String::from_utf8_lossy(&err).into_owned())
}

fn folder(d: &FxDisc) -> (TempDir, String) {
    let t = d.write_folder().unwrap();
    let p = t.path().to_string_lossy().into_owned();
    (t, p)
}

/// A disc with a menu of three buttons: the first plays the film, the other two go to a title that isn't there.
fn menu_disc() -> FxDisc {
    let mut d = testkit::guarded_feature();
    d.menus[0].buttons = vec![testkit::jump_tt(2), testkit::jump_tt(50), testkit::jump_tt(51)];
    d
}

// DVD-059
#[test]
fn version_in_three_spellings() {
    for c in ["version", "--version", "-v"] {
        assert!(is_command(c));
        let (code, out, err) = go(c, &[]);
        assert_eq!((code, out, err), (0, format!("wittydvd {}\n", env!("CARGO_PKG_VERSION")), String::new()));
    }
    assert!(!is_command("serve"));
    let (code, _, err) = go("nonsense", &[]);
    assert_eq!(code, 2);
    assert!(err.starts_with("wittydvd: inspect DVD-Video images"));
}

// DVD-051
#[test]
fn info_lists_titles_and_menus() {
    let (_t, p) = folder(&testkit::guarded_feature());
    let (code, out, _) = go("info", &[&p]);
    assert_eq!(code, 0);
    let lines: Vec<&str> = out.lines().collect();
    assert!(
        lines[0].starts_with("label=\"")
            && lines[0].contains(" format=folder provider=\"")
            && lines[0].contains(" region-mask=")
            && lines[0].ends_with(" titlesets=1"),
        "{}",
        lines[0]
    );
    assert!(lines.iter().any(|l| l.starts_with("first-play: 1 pre / 0 cells / 0 post commands")), "{out}");
    assert!(lines.iter().any(|l| l.starts_with("   pre  1: ")), "{out}");
    assert!(lines.iter().any(|l| l.starts_with("title  2: vts 1/2  1:52:00  chapters=28 angles=1 video=ntsc 16:9")), "{out}");
    assert!(lines.iter().any(|l| l.starts_with("VTS 01: 2 title pgcs, 0 menu LUs, audio: en/ac3/6ch")), "{out}");
    assert!(lines.last().unwrap().starts_with("main title: "), "{out}");
    // A folder, an image or nothing at all.
    let (code, _, err) = go("info", &["/nonexistent/disc"]);
    assert_eq!(code, 1);
    assert!(!err.is_empty());
    assert_eq!(go("info", &[]).0, 2);
}

// DVD-052
#[test]
fn rank_says_which_title_is_the_film_and_why() {
    let (_t, p) = folder(&testkit::simple_movie());
    let (code, out, _) = go("rank", &[&p]);
    assert_eq!(code, 0);
    assert!(out.contains("Title 1"), "{out}");
    let (code, json, _) = go("rank", &[&p, "json"]);
    assert_eq!(code, 0);
    let r: witty_dvd::Ranking = serde_json::from_str(&json).unwrap();
    assert_eq!((r.main, r.candidates.len()), (1, 3));
    assert!(json.starts_with("{\n  \""), "pretty, as Go wrote it");
}

// DVD-053
#[test]
fn walk_follows_first_play_and_presses_buttons() {
    let (_t, p) = folder(&menu_disc());
    let (code, out, _) = go("walk", &[&p]);
    assert_eq!(code, 0);
    assert!(out.starts_with("step: menu vmgm vts=0 pgc=1 cell=1"), "{out}");
    assert!(out.contains("buttons=3 default=1"), "{out}");
    assert!(out.contains("     btn  1 ("), "{out}");
    // Pressing the first button plays the film, and the walk stops there.
    let (code, out, _) = go("walk", &[&p, "1"]);
    assert_eq!(code, 0);
    assert!(out.contains("press button 1\nstep: title vts vts=1"), "{out}");
    assert!(out.contains("playing the feature; stopping walk"), "{out}");
    // A button that leads nowhere stops the disc.
    let (_, out, _) = go("walk", &[&p, "2"]);
    assert!(out.contains("press button 2\nstep: stop "), "{out}");
}

// DVD-054
#[test]
fn crawl_reports_screens_and_dead_ends() {
    let (_t, p) = folder(&menu_disc());
    let (code, out, _) = go("crawl", &[&p]);
    assert_eq!(code, 0);
    assert!(out.starts_with("[start] menu vmgm vts=0 pgc=1 cell=1"), "{out}");
    assert!(out.contains("buttons=3"), "{out}");
    assert!(out.contains("<-- PROBLEM"), "{out}");
    assert!(out.contains("→ stop: "), "{out}");
    assert!(out.contains("→ plays title 2 (1:52:00)"), "{out}");
    assert!(out.ends_with("1 screens visited, 2 problems\n"), "{out}");
    // No menu: first play goes straight to the film.
    let (_t, p) = folder(&testkit::simple_movie());
    let (code, out, _) = go("crawl", &[&p, "10"]);
    assert_eq!(code, 1);
    assert!(out.starts_with("first play: title vts"), "{out}");
}

// DVD-055
#[test]
fn render_writes_the_menu_as_png() {
    let (_t, p) = folder(&menu_disc());
    let out_dir = TempDir::new().unwrap();
    let dir = out_dir.path().join("pics");
    let (code, out, _) = go("render", &[&p, dir.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}");
    assert!(out.starts_with("wrote vmgm-vts0-pgc1-cell1 with 3 buttons to "), "{out}");
    // The raw start of the cell is kept for a frame to be taken from.
    let vob = std::fs::read(dir.join("vmgm-vts0-pgc1-cell1.vob")).unwrap();
    assert!(!vob.is_empty() && vob.len().is_multiple_of(2048));
    // Any picture it wrote is a PNG.
    for e in std::fs::read_dir(&dir).unwrap().flatten() {
        if e.path().extension().is_some_and(|x| x == "png") {
            assert_eq!(&std::fs::read(e.path()).unwrap()[..8], b"\x89PNG\r\n\x1a\n");
        }
    }
    // No out-dir, no go; a disc with no menu reaches none.
    assert_eq!(go("render", &[&p]).0, 2);
    let (_t2, p2) = folder(&testkit::simple_movie());
    let (code, out, _) = go("render", &[&p2, dir.to_str().unwrap()]);
    assert_eq!(code, 1);
    assert!(out.starts_with("no menu with buttons reached: "), "{out}");
}

#[test]
fn a_bitmap_is_drawn_on_its_frame_as_png() {
    let dir = TempDir::new().unwrap();
    let r = RGBA { x: 1, y: 1, width: 2, height: 1, pix: vec![255, 0, 0, 255, 0, 255, 0, 255] };
    let f = dir.path().join("a.png");
    write_png(&f, Some(&r), 4, 3).unwrap();
    let dec = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(&f).unwrap()));
    let mut rd = dec.read_info().unwrap();
    let mut buf = vec![0; rd.output_buffer_size().unwrap()];
    let info = rd.next_frame(&mut buf).unwrap();
    assert_eq!((info.width, info.height), (4, 3));
    assert_eq!(&buf[(4 + 1) * 4..(4 + 1) * 4 + 8], &[255, 0, 0, 255, 0, 255, 0, 255]);
    assert_eq!(&buf[..4], &[0, 0, 0, 0]);
    assert!(write_png(&f, None, 0, 3).is_err());
}

// DVD-056 and DVD-058
#[test]
fn pgc_and_dump_name_a_chain_by_kind_and_number() {
    let (_t, p) = folder(&testkit::guarded_feature());
    for cmd in ["pgc", "dump"] {
        let (code, out, _) = go(cmd, &[&p, "fp", "0", "1"]);
        assert_eq!(code, 0, "{out}");
        assert!(out.starts_with("fp vts=0 pgc=1 cells=0 programs=[] "), "{out}");
        assert!(out.contains("  pre   1: "), "{out}");
        let (code, out, _) = go(cmd, &[&p, "vts", "1", "2"]);
        assert_eq!(code, 0);
        assert!(out.starts_with("vts vts=1 pgc=2 cells=28 programs="), "{out}");
        assert!(out.contains("  cell  1: sectors 0..999 dur=240.00s still=0 cmd=0 block=0/0"), "{out}");
        let (code, out, _) = go(cmd, &[&p, "vmgm", "0", "1"]);
        assert_eq!(code, 0, "{out}");
        assert!(out.starts_with("vmgm vts=0 pgc=1 cells="), "{out}");
        // No such chain.
        for bad in [["vts", "1", "9"], ["vts", "7", "1"], ["vts", "1", "0"], ["vtsm", "1", "1"], ["zzz", "0", "1"]] {
            let (code, out, _) = go(cmd, &[&p, bad[0], bad[1], bad[2]]);
            assert_eq!((code, out.as_str()), (1, "no such pgc\n"), "{bad:?}");
        }
    }
    assert_eq!(go("pgc", &[&p, "fp"]).0, 2);
}

// DVD-057
#[test]
fn disc_lists_and_reads_the_files_of_an_image() {
    let img: SynthImage = testkit::simple_movie().write_image(ImageOptions { udf: true, iso: true, ..Default::default() }).unwrap();
    let p = img.path().to_string_lossy().into_owned();
    let (code, out, _) = go("disc", &["ls", &p]);
    assert_eq!(code, 0);
    assert!(out.starts_with("format=udf label=\""), "{out}");
    let size = std::fs::metadata(img.path()).unwrap().len();
    assert!(out.lines().next().unwrap().ends_with(&format!(" size={size}")), "{out}");
    let l = out
        .lines()
        .find(|l| l.ends_with("VIDEO_TS/VIDEO_TS.IFO") || l.contains("VIDEO_TS/VIDEO_TS.IFO"))
        .expect("the main index is listed");
    assert!(l.contains("@sector "), "{l}");
    // cat gives a file's bytes, all of them.
    let (mut out, mut err) = (Vec::new(), Vec::new());
    assert_eq!(run_with("disc", &args(&["cat", &p, "video_ts/video_ts.ifo"]), &mut out, &mut err), 0);
    assert!(out.starts_with(b"DVDVIDEO-VMG"), "{:?}", &out[..12]);
    let want = witty_disc_fs::open_path(img.path()).unwrap().find("VIDEO_TS/VIDEO_TS.IFO").unwrap().size;
    assert_eq!(out.len() as i64, want);
    // A file that isn't there, a bad subcommand, too few words.
    let (code, _, err) = go("disc", &["cat", &p, "VIDEO_TS/NOPE.IFO"]);
    assert_eq!((code, err.as_str()), (1, "not a file in this image: VIDEO_TS/NOPE.IFO\n"));
    assert_eq!(go("disc", &["rm", &p]).0, 2);
    assert_eq!(go("disc", &["ls"]).0, 2);
    assert_eq!(go("disc", &["cat", &p]).0, 2);
    // A folder is listed too.
    let (_t, f) = folder(&testkit::simple_movie());
    let (code, out, _) = go("disc", &["ls", &f]);
    assert_eq!(code, 0);
    assert!(out.starts_with("format=folder label="), "{out}");
    assert!(out.contains("VIDEO_TS/VTS_01_1.VOB"), "{out}");
}

#[test]
fn go_text_is_matched() {
    assert_eq!(quoted("a\"b\\c\n"), "\"a\\\"b\\\\c\\n\"");
    assert_eq!(hms(5399.9), "1:29:59");
    assert_eq!(still_text(f64::INFINITY), "inf");
    assert_eq!(still_text(2.5), "2.5");
    assert_eq!(format!("{:08b}", 5), "00000101");
}

// `play`: the film plays as the player would play it, from a folder and from an image; the stream it reads is
// MPEG packs, and no more than asked for.
#[test]
fn play_reads_the_films_stream() {
    let d = testkit::simple_movie();
    let (_t, dir) = folder(&d);
    let img: SynthImage = d.write_image(ImageOptions { udf: true, iso: true, ..Default::default() }).unwrap();
    for p in [dir.as_str(), img.path().to_str().unwrap()] {
        let (code, out, err) = go("play", &[p, "1"]);
        assert_eq!(code, 0, "{p}: {err}");
        assert!(out.starts_with("played title ") && out.contains("(mpeg, "), "{out}");
        let read: i64 = out.split(": ").nth(1).and_then(|r| r.split(' ').next()).and_then(|n| n.parse().ok()).unwrap();
        assert!(read > 0 && read <= 1 << 20, "{out}");
        assert!(!out.contains(" 0 packs"), "{out}");
    }
    assert_eq!(go("play", &[]).0, 2);
    assert_eq!(go("play", &["/no/such/disc.iso"]).0, 1);
}
