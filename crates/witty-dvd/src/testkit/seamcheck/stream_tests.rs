// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! These tests make a disc-like stream with FFmpeg, cut it where a disc cuts it, plan it with the
//! engine's own title runs and encode that plan as the host would, then check that the encode has
//! no seams. Nothing copyrighted is needed, only FFmpeg (`FFMPEG`, or on `PATH`); they skip,
//! saying why, without it.
//!
//! In Rust the module doesn't encode: the engine plans which cells and bytes make a stream
//! (`Opened::title_runs`, whose pure part is `runs::title_runs`) and the host's FFmpeg encodes them.
//! The host's transcode in the SDK's test host makes only a fixed stand-in, so `encode` here runs
//! FFmpeg itself, over the runs as a concat list of byte ranges.
//!
//! Left out against the Go tests, which exercised the Go server's own HLS session (its segment
//! cache, restarts and seeks, and its copy mode): see the report with the commit.

use std::path::{Path, PathBuf};

use super::*;
use crate::ifo::{Cell, SECTOR};
use crate::open::{FileExtent, TitleCell};
use crate::runs::{TitleRun, scan_lead, title_runs};

const TEST_FPS: f64 = 25.0;
const TEST_SEC: i64 = 36;

/// The FFmpeg to test with, or why the test is skipped.
fn tools(test: &str) -> Option<Tools> {
    let t = match Tools::locate() {
        Ok(t) => t,
        Err(e) => {
            eprintln!("{test}: skipped, no FFmpeg: {e}");
            return None;
        }
    };
    if !t.has_encoders(&["libx264", "mpeg2video", "ac3", "aac"]) {
        eprintln!("{test}: skipped, this FFmpeg lacks the encoders for the test stream");
        return None;
    }
    Some(t)
}

fn run(t: &Tools, args: &[String]) {
    if let Err(e) = t.ffmpeg_run(args) {
        panic!("{e}");
    }
}

fn s(a: &[&str]) -> Vec<String> {
    strings(a)
}

/// Picture and sound of the test film: every frame and moment is unlike the others.
fn source(sec: i64) -> Vec<String> {
    let rate = TEST_FPS as i64;
    s(&[
        "-f",
        "lavfi",
        "-i",
        &format!("testsrc2=size=320x180:rate={rate}:duration={sec}"),
        "-f",
        "lavfi",
        "-i",
        &format!("anoisesrc=d={sec}:c=pink:r=48000:s=7:a=0.5,aformat=channel_layouts=stereo"),
    ])
}

/// Writes an MPEG program stream as a DVD holds one: 2048-byte packs, sound stored ahead of its
/// picture, and a navigation pack at each group of pictures, whose picture starts in the next pack.
/// That is what the dvd muxer adds over the plain vob one: there a group of pictures starts part way
/// into a pack, after the end of the picture before it, so a cut there loses that end and the decoder
/// may drop the picture, depending on how many slices the encoder (one per thread) made of it. A
/// disc's cells start at a navigation pack.
fn make_vob(t: &Tools, dir: &Path) -> PathBuf {
    let p = dir.join("film.vob");
    let mut a = source(TEST_SEC);
    a.extend(s(&[
        "-c:v",
        "mpeg2video",
        "-flags",
        "+cgop",
        "-sc_threshold",
        "1000000000",
        "-g",
        "12",
        "-bf",
        "2",
        "-b:v",
        "1500k",
        "-maxrate",
        "4M",
        "-bufsize",
        "1800k",
        "-c:a",
        "ac3",
        "-b:a",
        "192k",
        "-packetsize",
        "2048",
        "-f",
        "dvd",
    ]));
    a.push(p.to_string_lossy().into_owned());
    run(t, &a);
    p
}

/// Finds the navigation packs, which start each group of pictures, nearest to each of the given
/// times: the places a disc may start a cell.
fn cut_points(path: &Path, at: &[f64]) -> Vec<i64> {
    let b = std::fs::read(path).unwrap();
    // A navigation pack: the pack header, then the system header.
    let starts: Vec<i64> =
        (0..b.len() / SECTOR).map(|i| i * SECTOR).filter(|&o| b[o + 14..o + 18] == [0, 0, 1, 0xbb]).map(|o| o as i64).collect();
    assert!(starts.len() >= 4, "no navigation packs in the test stream");
    let size = b.len() as f64;
    at.iter()
        .map(|sec| {
            // Near enough: the bit rate is even, and the exact place doesn't matter.
            let want = (size * sec / TEST_SEC as f64) as i64;
            *starts.iter().min_by_key(|&&o| (o - want).abs()).unwrap()
        })
        .collect()
}

/// An input that is a byte range of a file.
fn subfile_url(e: &FileExtent) -> String {
    format!("subfile,,start,{},end,{},,:{}", e.offset, e.offset + e.length, e.file)
}

/// The start time of an input's first video stream and of the file as a whole.
fn first_pts(t: &Tools, url: &str) -> (f64, f64) {
    let o = std::process::Command::new(&t.ffprobe)
        .args([
            "-v",
            "error",
            "-protocol_whitelist",
            "file,subfile",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=start_time:format=start_time",
            "-of",
            "csv=p=0",
            url,
        ])
        .output()
        .unwrap();
    assert!(o.status.success(), "ffprobe: {}", String::from_utf8_lossy(&o.stderr));
    let text = String::from_utf8_lossy(&o.stdout).replace(',', " ");
    let f: Vec<&str> = text.split_whitespace().collect();
    assert!(f.len() >= 2, "no times in {text:?}");
    (f[0].parse().unwrap(), f[f.len() - 1].parse().unwrap())
}

/// One cell as the test cut it.
struct TestCell {
    extent: FileExtent,
    /// Where its first picture lies, from the start of the film.
    start: f64,
    /// Where its first picture lies on the clock (seconds).
    first: f64,
    /// How far its sound lies ahead of its first picture.
    late_by: f64,
    duration: f64,
}

/// Cuts a program stream into cells at those offsets.
fn cut_cells(t: &Tools, path: &Path, cuts: &[i64], frames: usize) -> Vec<TestCell> {
    let size = std::fs::metadata(path).unwrap().len() as i64;
    let bounds: Vec<i64> = std::iter::once(0).chain(cuts.iter().copied()).chain(std::iter::once(size)).collect();
    let mut cells: Vec<TestCell> = Vec::new();
    let mut t0 = 0.0;
    for (i, w) in bounds.windows(2).enumerate() {
        let extent = FileExtent { file: path.to_string_lossy().into_owned(), offset: w[0], length: w[1] - w[0] };
        let (first, file_start) = first_pts(t, &subfile_url(&extent));
        if i == 0 {
            t0 = first;
        }
        cells.push(TestCell { extent, start: first - t0, first, late_by: first - file_start, duration: 0.0 });
    }
    for i in 0..cells.len() {
        let end = if i + 1 < cells.len() { cells[i + 1].start } else { frames as f64 / TEST_FPS };
        cells[i].duration = end - cells[i].start;
    }
    cells
}

/// The engine's plan for these cells: its own title runs (`split` gives each cell a new time base,
/// so none is joined to the one before). Each run's lead is read from the bytes with the engine's
/// own `scan_lead`.
fn plan(cells: &[TestCell], split: bool) -> Vec<TitleRun> {
    let title: Vec<TitleCell> = cells
        .iter()
        .enumerate()
        .map(|(i, c)| TitleCell {
            cell: Cell {
                vob_id: 1,
                cell_id: i as i64 + 1,
                first_sector: (c.extent.offset / SECTOR as i64) as u32,
                last_sector: ((c.extent.offset + c.extent.length) / SECTOR as i64 - 1) as u32,
                duration: c.duration,
                stc_discontinuity: split && i > 0,
                ..Default::default()
            },
            cell_n: i as i64 + 1,
            ..Default::default()
        })
        .collect();
    let by_sector =
        |c: &Cell| cells.iter().find(|x| (x.extent.offset / SECTOR as i64) as u32 == c.first_sector).expect("a cell of the plan");
    let pts = |sec: f64| (sec * 90000.0).round() as u32;
    title_runs(
        &title,
        |c| Ok(vec![by_sector(c).extent.clone()]),
        |c| {
            let x = by_sector(c);
            (pts(x.first), pts(x.first + x.duration))
        },
        |c, start| {
            let x = by_sector(c);
            let want = (512 * SECTOR as u64).min(x.extent.length as u64) as usize;
            let mut buf = vec![0u8; want];
            let mut f = std::fs::File::open(&x.extent.file).unwrap();
            std::io::Read::read_exact(
                &mut std::io::Seek::seek(&mut f, std::io::SeekFrom::Start(x.extent.offset as u64)).map(|_| &mut f).unwrap(),
                &mut buf,
            )
            .unwrap();
            scan_lead(&buf, start)
        },
    )
    .unwrap()
}

/// The runs as a list of inputs for FFmpeg's concat reader, each placed on the timeline by its
/// earliest packet, as the demuxer does by itself. Anchoring a run by its first picture (the engine's
/// `lead`) is the host's part of the work and isn't done here.
fn write_concat(dir: &Path, name: &str, runs: &[TitleRun]) -> PathBuf {
    let mut text = String::from("ffconcat version 1.0\n");
    for r in runs {
        assert_eq!(r.extents.len(), 1, "the test stream has one extent a run");
        text += &format!("file '{}'\nduration {:.6}\n", subfile_url(&r.extents[0]), r.duration);
    }
    let p = dir.join(format!("{name}.ffconcat"));
    std::fs::write(&p, text).unwrap();
    p
}

fn concat_input(list: &Path) -> Vec<String> {
    s(&["-f", "concat", "-safe", "0", "-protocol_whitelist", "file,subfile,concat", "-i", &list.to_string_lossy()])
}

/// Encodes a plan as the host does for a player: picture and the first sound stream, on a steady
/// frame rate, sound placed by its timestamps.
fn encode(t: &Tools, dir: &Path, name: &str, runs: &[TitleRun]) -> PathBuf {
    let list = write_concat(dir, name, runs);
    let out = dir.join(format!("{name}.ts"));
    let mut a = concat_input(&list);
    a.extend(s(&[
        "-map",
        "0:v:0",
        "-map",
        "0:a:0",
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-r",
        "25",
        "-c:a",
        "aac",
        "-ac",
        "2",
        "-af",
        "aresample=async=1:first_pts=0",
        "-f",
        "mpegts",
    ]));
    a.push(out.to_string_lossy().into_owned());
    run(t, &a);
    out
}

fn play_through(t: &Tools, dir: &Path, name: &str, runs: &[TitleRun]) -> (Pictures, Vec<i16>) {
    let ts = encode(t, dir, name, runs);
    let (p, sound) = decode(t, &["-i".to_string(), ts.to_string_lossy().into_owned()], TEST_FPS, "", "0:a:0").unwrap();
    (p, sound.unwrap())
}

fn straight_read(path: &Path) -> Vec<String> {
    vec!["-i".into(), path.to_string_lossy().into_owned()]
}

/// What a join has to be: nothing lost or moved, picture or sound.
fn no_seams(rows: &[Boundary]) {
    for r in rows {
        assert!(r.lost == 0 && r.repeated == 0, "{}: {} frames lost, {} repeated", r.label, r.lost, r.repeated);
        assert!(
            r.shift_ms.abs() <= 1.0 && r.mark_ms.abs() <= 1000.0 / TEST_FPS,
            "{}: picture moved {:.0} ms, the chapter shows {:.0} ms off",
            r.label,
            r.shift_ms,
            r.mark_ms
        );
        assert!(!(r.sound_confidence > 0.5 && r.sound_jump_ms.abs() > 5.0), "{}: sound jumps {:.1} ms", r.label, r.sound_jump_ms);
    }
}

fn boundaries(cells: &[TestCell]) -> (Vec<f64>, Vec<String>) {
    cells[1..].iter().enumerate().map(|(i, c)| (c.start, format!("cell {}", i + 2))).unzip()
}

fn measure_rows(reference: &Pictures, ref_sound: &[i16], out: &Pictures, sound: &[i16], at: &[f64], labels: &[String]) -> Vec<Boundary> {
    measure(Input { reference, out, ref_sound: Some(ref_sound), out_sound: Some(sound), boundaries: at, labels })
}

/// Go: TestCellSeams. DVD: cells of one recording, cut where the sound stored ahead of the first
/// picture makes them start early, so measuring from the earliest packet moves the picture. The
/// engine plans them as one run (nothing to put together, and the encode has no seams), and, where
/// the disc gives each cell a new time base, as a run a cell with the lead it found for each (checked
/// against FFprobe). Placing those runs by their earliest packet, as the old way did, is checked too:
/// if it shows nothing wrong, the join above would prove nothing.
#[test]
fn cell_seams() {
    let Some(t) = tools("cell_seams") else { return };
    let tmp = ScratchDir::new("cells").unwrap();
    let dir = tmp.path();
    let vob = make_vob(&t, dir);
    let cuts = cut_points(&vob, &[8.0, 16.0, 24.0]);
    let (reference, ref_sound) = reference(&t, &[straight_read(&vob)], TEST_FPS, "", "0:a:0").unwrap();
    let ref_sound = ref_sound.unwrap();
    let cells = cut_cells(&t, &vob, &cuts, reference.frames.len());
    let lead: f64 = cells[1..].iter().map(|c| c.late_by).sum();
    assert!(lead != 0.0, "the test stream has no sound ahead of its pictures: it can't show this bug");
    let (at, labels) = boundaries(&cells);

    // Cells that follow on are one run: no join to get wrong.
    let one = plan(&cells, false);
    assert!(one.len() == 1 && one[0].cells == 4, "the engine plans {one:?}");
    let (out, sound) = play_through(&t, dir, "joined", &one);
    let rows = measure_rows(&reference, &ref_sound, &out, &sound, &at, &labels);
    eprintln!("read on as one run:\n{}", table(&rows));
    no_seams(&rows);

    // Where the disc gives each cell a new time base, each is a run of its own, and the engine finds
    // how far ahead of its first picture its sound lies: what the host places it by.
    let split = plan(&cells, true);
    assert_eq!(split.len(), 4, "the engine plans {split:?}");
    for (r, c) in split.iter().zip(&cells) {
        assert!((r.lead - c.late_by).abs() <= 1.0 / TEST_FPS, "the engine finds a lead of {:.3} s, FFprobe {:.3} s", r.lead, c.late_by);
    }

    // The runs placed by their earliest packet, as they used to be: the picture lands late.
    let (old, old_sound) = play_through(&t, dir, "unanchored", &split);
    let before = measure_rows(&reference, &ref_sound, &old, &old_sound, &at, &labels);
    eprintln!("placed by the earliest packet:\n{}", table(&before));
    assert!(
        before.iter().any(|r| r.mark_ms > 1000.0 / TEST_FPS),
        "the old way shows no late picture: this test can't see the bug any more"
    );
}

/// Go: TestFirstFrameSecCountsEarlySound. A straight read that starts mid-film has its sound ahead
/// of its first picture. The reference has to allow for that, or sound looks out of step when it isn't.
#[test]
fn first_frame_sec_counts_early_sound() {
    let Some(t) = tools("first_frame_sec_counts_early_sound") else { return };
    let tmp = ScratchDir::new("first").unwrap();
    let dir = tmp.path();
    let vob = make_vob(&t, dir);
    let cells = cut_cells(&t, &vob, &cut_points(&vob, &[8.0]), (TEST_SEC as f64 * TEST_FPS) as usize);
    let c = &cells[1];
    assert!(c.late_by != 0.0, "the test stream has no sound ahead of its pictures: it can't show this");
    let list = write_concat(dir, "cell", &[TitleRun { extents: vec![c.extent.clone()], duration: c.duration, ..Default::default() }]);
    let got = first_frame_sec(&t, &concat_input(&list));
    assert!((got - c.late_by).abs() <= 1.0 / TEST_FPS, "first picture at {got:.3} s, want {:.3}", c.late_by);
}

/// Go: TestOneReadHasNoSeams. Cells that follow on read as one input have no join at all.
#[test]
fn one_read_has_no_seams() {
    let Some(t) = tools("one_read_has_no_seams") else { return };
    let tmp = ScratchDir::new("one").unwrap();
    let dir = tmp.path();
    let vob = make_vob(&t, dir);
    let (reference, ref_sound) = reference(&t, &[straight_read(&vob)], TEST_FPS, "", "0:a:0").unwrap();
    let ref_sound = ref_sound.unwrap();
    let size = std::fs::metadata(&vob).unwrap().len() as i64;
    let duration = reference.frames.len() as f64 / TEST_FPS;
    let run = TitleRun {
        extents: vec![FileExtent { file: vob.to_string_lossy().into_owned(), offset: 0, length: size }],
        duration,
        cells: 1,
        ..Default::default()
    };
    let (out, sound) = play_through(&t, dir, "one", &[run]);
    let at = [4.0, 8.0, 12.0, 16.0, 20.0, 24.0, 28.0, 32.0];
    let rows = measure_rows(&reference, &ref_sound, &out, &sound, &at, &[]);
    no_seams(&rows);
}
