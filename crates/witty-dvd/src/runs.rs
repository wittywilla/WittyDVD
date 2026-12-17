// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! Title runs (Go: `runs.go`).
//!
//! A feature is usually one recording cut into cells at its chapters: the cells follow each other on
//! the disc, in one VOB, and their timestamps carry on from one to the next. The cut falls between
//! pictures, not between sounds: the first VOBU of a cell also holds the sound of the last quarter of
//! a second or so, which was stored ahead of its picture, and an audio frame can lie across the cut.
//! A player that reads on notices none of this. Reading each cell as an input of its own does: the
//! sound frame across the cut is lost, and an input is put on the timeline by its earliest packet,
//! which is that early sound, so the picture lands late by a different amount in every cell. Frames
//! are then repeated or dropped at each chapter. So a title is read in runs: stretches with nothing to
//! put together, each placed on the timeline by its first picture.

use std::collections::HashSet;

use crate::ifo::*;
use crate::menu::SectorReader;
use crate::navpack::{PCI, pack_packets, scan_sectors};
use crate::open::{DvdError, FileExtent, Opened, Space, TitleCell};

/// TitleRun is a stretch of a title that can be read straight through.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TitleRun {
    /// Where the run's bytes are.
    pub extents: Vec<FileExtent>,
    /// Duration is how long the run plays, in seconds.
    pub duration: f64,
    /// StartPTS is the presentation time of its first picture (90 kHz); 0 when the disc doesn't say.
    pub start_pts: u32,
    /// Lead is how long before its first picture the run's earliest packet lies, in seconds: the
    /// sound stored ahead of the picture (see `scan_lead`).
    pub lead: f64,
    /// Which of the given cells it starts at.
    pub first_cell: i64,
    /// How many of the given cells it plays.
    pub cells: i64,
}

/// A NAV pack is one sector, the first of its VOBU.
const NAV_SECTORS: i64 = 1;
/// leadSectors is how much of a run's start is searched for its earliest packet: every stream shows
/// up well within a second of a DVD's bit rate.
const LEAD_SECTORS: i64 = 512;
/// runPTSGap is how far (90 kHz) the times of two cells may differ for one to count as carrying on
/// from the other: a frame or two of authoring slack.
const RUN_PTS_GAP: u32 = 9000;

/// navPTM reads the NAV pack at a sector, if there is one.
pub fn nav_ptm(rd: &dyn SectorReader, sector: u32) -> Option<PCI> {
    let buf = rd.read_sectors(sector, NAV_SECTORS).ok()?;
    if buf.len() < SECTOR {
        return None;
    }
    scan_sectors(&buf, sector).navs.into_iter().next().and_then(|n| n.pci)
}

/// scanLead reads a stretch's first packets for how long before the given first picture (90 kHz) the
/// earliest of them lies. Sound counts, and sub-pictures only when they lie just ahead of it, which is
/// how a demuxer places an input.
pub fn scan_lead(buf: &[u8], first: u32) -> f64 {
    let mut seen: HashSet<i64> = HashSet::new();
    let (mut earliest, mut sub) = (-1i64, -1i64);
    for pack in buf.chunks_exact(SECTOR) {
        for p in pack_packets(pack) {
            if p.pts < 0 {
                continue;
            }
            let key = i64::from(p.id) << 8 | i64::from(p.sub & 0xff);
            if !seen.insert(key) {
                continue;
            }
            if p.id == 0xbd && (0x20..=0x3f).contains(&p.sub) {
                if sub < 0 || p.pts < sub {
                    sub = p.pts;
                }
            } else if earliest < 0 || p.pts < earliest {
                earliest = p.pts;
            }
        }
    }
    if sub >= 0 && (earliest < 0 || (sub < earliest && earliest - sub < 90000)) {
        earliest = sub;
    }
    if earliest < 0 || earliest >= i64::from(first) {
        return 0.0;
    }
    (i64::from(first) - earliest) as f64 / 90000.0
}

fn plain_cell(c: &Cell) -> bool {
    !c.interleaved && c.block_type != 1
}

impl Opened {
    /// TitleRuns groups the cells of a title (see `Disc::title`) into runs. Cells join a run when they
    /// follow each other on the disc in one VOB and their times carry on; interleaved cells (angles,
    /// seamless branching) and anything the disc marks as a new time base stand alone.
    pub fn title_runs(&self, sp: Space, cells: &[TitleCell]) -> Result<Vec<TitleRun>, DvdError> {
        let rd = self.reader(sp)?;
        let rd = rd.as_ref();
        title_runs(
            cells,
            |c| self.cell_extents(sp, c),
            |c| {
                let (mut start, mut end) = (0, 0);
                if let Ok(rs) = self.cell_ranges(sp, c) {
                    if let Some(r) = rs.first() {
                        if let Some(pci) = nav_ptm(rd, r.first) {
                            start = pci.vobu_start_ptm;
                        }
                    }
                }
                if plain_cell(c) && c.last_vobu_start >= c.first_sector {
                    if let Some(pci) = nav_ptm(rd, c.last_vobu_start) {
                        end = pci.vobu_end_ptm;
                    }
                }
                (start, end)
            },
            |c, start| {
                let Ok(rs) = self.cell_ranges(sp, c) else {
                    return 0.0;
                };
                let Some(r) = rs.first().filter(|_| start != 0) else {
                    return 0.0;
                };
                let count = LEAD_SECTORS.min(i64::from(r.last) - i64::from(r.first) + 1);
                match rd.read_sectors(r.first, count) {
                    Ok(buf) => scan_lead(&buf, start),
                    Err(_) => 0.0,
                }
            },
        )
    }
}

/// titleRuns is `title_runs` with the disc reads handed in: `times` gives the time of a cell's first
/// picture and of its end (90 kHz), 0 when the disc doesn't say.
pub fn title_runs(
    cells: &[TitleCell],
    extents: impl Fn(&Cell) -> Result<Vec<FileExtent>, DvdError>,
    times: impl Fn(&Cell) -> (u32, u32),
    lead: impl Fn(&Cell, u32) -> f64,
) -> Result<Vec<TitleRun>, DvdError> {
    let mut out: Vec<TitleRun> = Vec::new();
    let mut prev = Cell::default(); // the last cell of the run being built
    let mut end_pts = 0u32; // where it ends
    let mut ifo = 0f64; // the disc's own length for the run so far
    // Settles the run's length once its last cell is known.
    fn finish(out: &mut [TitleRun], end_pts: u32, ifo: f64) {
        let Some(r) = out.last_mut() else {
            return;
        };
        r.duration = ifo;
        // The timestamps are what the pictures keep to, and an NTSC cell's stated length is only
        // close. An end that disagrees widely is no use (a cell may end in VOBUs with no picture):
        // the stated length stands.
        if r.start_pts > 0 && end_pts > r.start_pts {
            let pts = f64::from(end_pts - r.start_pts) / 90000.0;
            let d = (pts - ifo).abs();
            if d < 1.0 && d < ifo / 100.0 {
                r.duration = pts;
            }
        }
    }
    for (i, c) in cells.iter().enumerate() {
        let mut ext = extents(&c.cell)?;
        if ext.is_empty() {
            continue; // nothing to read, so nothing on the timeline either
        }
        let (start, end) = times(&c.cell);
        let mut join = !out.is_empty()
            && plain_cell(&c.cell)
            && plain_cell(&prev)
            && !c.cell.stc_discontinuity
            && prev.vob_id == c.cell.vob_id
            && u64::from(prev.last_sector) + 1 == u64::from(c.cell.first_sector);
        if join && end_pts > 0 && start > 0 && (start > end_pts.saturating_add(RUN_PTS_GAP) || start.saturating_add(RUN_PTS_GAP) < end_pts)
        {
            join = false; // the next picture isn't where this one ended
        }
        if join {
            let r = out.last_mut().expect("a run to join");
            if let Some(last) = r.extents.last_mut() {
                if last.file == ext[0].file && last.offset + last.length == ext[0].offset {
                    last.length += ext[0].length;
                    ext.remove(0);
                }
            }
            r.extents.extend(ext);
            r.cells = i as i64 - r.first_cell + 1;
            ifo += c.cell.duration;
        } else {
            finish(&mut out, end_pts, ifo);
            out.push(TitleRun {
                extents: ext,
                start_pts: start,
                lead: lead(&c.cell, start),
                first_cell: i as i64,
                cells: 1,
                ..Default::default()
            });
            ifo = c.cell.duration;
        }
        prev = c.cell.clone();
        end_pts = end;
    }
    finish(&mut out, end_pts, ifo);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// A run of test cells, each with its place on the "disc" and its times.
    struct RunCell {
        c: Cell,
        start: u32,
        end: u32,
    }

    fn cell(vob: i64, first: u32, last: u32, duration: f64) -> Cell {
        Cell { vob_id: vob, first_sector: first, last_sector: last, duration, ..Default::default() }
    }

    fn rc(c: Cell, start: u32, end: u32) -> RunCell {
        RunCell { c, start, end }
    }

    fn build_runs(input: Vec<RunCell>) -> Vec<TitleRun> {
        let mut cells = Vec::new();
        let mut times: HashMap<u32, (u32, u32)> = HashMap::new();
        for x in &input {
            cells.push(TitleCell { cell: x.c.clone(), ..Default::default() });
            times.insert(x.c.first_sector, (x.start, x.end));
        }
        title_runs(
            &cells,
            |c| {
                Ok(vec![FileExtent {
                    file: "disc".into(),
                    offset: i64::from(c.first_sector) * SECTOR as i64,
                    length: (i64::from(c.last_sector) - i64::from(c.first_sector) + 1) * SECTOR as i64,
                }])
            },
            |c| times[&c.first_sector],
            |_, _| 0.25,
        )
        .unwrap()
    }

    /// Cells cut from one recording are read as one: there is nothing to put together at their
    /// chapters, and the whole of the disc between them is read.
    #[test]
    fn title_runs_join_cells_of_one_recording() {
        let runs = build_runs(vec![
            rc(cell(1, 0, 99, 10.0), 90000, 990000),
            rc(Cell { cell_id: 2, ..cell(1, 100, 149, 5.0) }, 990000, 1440000),
            rc(Cell { cell_id: 3, ..cell(1, 150, 299, 20.0) }, 1440000, 3240000),
        ]);
        assert!(runs.len() == 1 && runs[0].extents.len() == 1 && runs[0].cells == 3, "{runs:?}");
        let e = &runs[0].extents[0];
        assert!(e.offset == 0 && e.length == 300 * SECTOR as i64, "reads {e:?}");
        assert!(runs[0].duration == 35.0 && runs[0].start_pts == 90000, "duration {}, start {}", runs[0].duration, runs[0].start_pts);
    }

    /// What can't be read straight through stays apart, each part with its own first picture.
    #[test]
    fn title_runs_keep_real_joins_apart() {
        let cases: Vec<(&str, Vec<RunCell>)> = vec![
            ("another VOB", vec![rc(cell(1, 0, 99, 10.0), 90000, 990000), rc(cell(2, 100, 199, 10.0), 25000, 925000)]),
            (
                "a new time base",
                vec![
                    rc(cell(1, 0, 99, 10.0), 90000, 990000),
                    rc(Cell { stc_discontinuity: true, ..cell(1, 100, 199, 10.0) }, 990000, 1890000),
                ],
            ),
            ("a jump on the disc", vec![rc(cell(1, 0, 99, 10.0), 90000, 990000), rc(cell(1, 500, 599, 10.0), 990000, 1890000)]),
            ("times that don't carry on", vec![rc(cell(1, 0, 99, 10.0), 90000, 990000), rc(cell(1, 100, 199, 10.0), 3000000, 3900000)]),
            (
                "an interleaved cell",
                vec![rc(cell(1, 0, 99, 10.0), 90000, 990000), rc(Cell { interleaved: true, ..cell(1, 100, 199, 10.0) }, 990000, 0)],
            ),
            (
                "an angle block",
                vec![
                    rc(Cell { block_type: 1, ..cell(1, 0, 99, 10.0) }, 90000, 0),
                    rc(Cell { block_type: 1, ..cell(1, 100, 199, 10.0) }, 990000, 0),
                ],
            ),
        ];
        for (name, input) in cases {
            let second = input[1].start;
            let runs = build_runs(input);
            assert_eq!(runs.len(), 2, "{name}: {} runs", runs.len());
            assert!(runs[1].start_pts == second && runs[1].first_cell == 1, "{name}: second run {:?}", runs[1]);
        }
    }

    /// Timestamps win over a cell's stated length when they are close; a stated length that is close
    /// but rounded is what shifts every later picture otherwise.
    #[test]
    fn title_runs_length_comes_from_timestamps() {
        let r = build_runs(vec![rc(cell(1, 0, 99, 100.1), 90000, 90000 + 9000000)]);
        assert_eq!(r[0].duration, 100.0, "close");
        // Ending in VOBUs with no picture says nothing about the length.
        let r = build_runs(vec![rc(cell(1, 0, 99, 100.0), 90000, 90000 + 90000)]);
        assert_eq!(r[0].duration, 100.0, "far off");
        // No NAV pack at all: the stated length, and no anchor.
        let r = build_runs(vec![rc(cell(1, 0, 99, 7.0), 0, 0)]);
        assert!(r[0].duration == 7.0 && r[0].start_pts == 0, "no times: {:?}", r[0]);
    }

    /// One pack holding one PES packet with a presentation time.
    fn pes_sector(id: u8, sub: u8, pts: i64) -> Vec<u8> {
        let mut b = vec![0u8; SECTOR];
        b[..5].copy_from_slice(&[0, 0, 1, 0xba, 0x44]);
        let p = 14;
        b[p..p + 4].copy_from_slice(&[0, 0, 1, id]);
        b[p + 4] = 0;
        b[p + 5] = 20;
        b[p + 6] = 0x80;
        b[p + 7] = 0x80;
        b[p + 8] = 5;
        b[p + 9] = 0x21 | ((pts >> 30 & 7) as u8) << 1;
        b[p + 10] = (pts >> 22) as u8;
        b[p + 11] = 1 | ((pts >> 15) as u8) << 1;
        b[p + 12] = (pts >> 7) as u8;
        b[p + 13] = 1 | (pts as u8) << 1;
        b[p + 14] = sub;
        b
    }

    #[test]
    fn scan_lead_cases() {
        const FIRST: i64 = 900000;
        let video = |pts: i64| pes_sector(0xe0, 0, pts);
        let audio = |sub: u8, pts: i64| pes_sector(0xbd, sub, pts);
        let cases: Vec<(&str, Vec<Vec<u8>>, f64)> = vec![
            ("sound stored ahead of the picture", vec![video(FIRST), audio(0x80, FIRST - 21600)], 0.24),
            ("the earliest of several sound streams", vec![audio(0x80, FIRST - 9000), video(FIRST), audio(0x81, FIRST - 18000)], 0.2),
            ("each stream's first packet counts", vec![audio(0x80, FIRST - 9000), audio(0x80, 5), video(FIRST)], 0.1),
            ("nothing ahead of the picture", vec![video(FIRST), audio(0x80, FIRST)], 0.0),
            ("a sub-picture just ahead", vec![video(FIRST), audio(0x80, FIRST), audio(0x20, FIRST - 45000)], 0.5),
            ("a sub-picture long before", vec![video(FIRST), audio(0x80, FIRST), audio(0x20, FIRST - 180000)], 0.0),
        ];
        for (name, s, want) in cases {
            let buf: Vec<u8> = s.concat();
            let got = scan_lead(&buf, FIRST as u32);
            assert!((got - want).abs() <= 1e-6, "{name}: {got}, want {want}");
        }
    }

    #[test]
    fn scan_lead_never_panics() {
        for n in [0usize, 1, 100, SECTOR - 1, SECTOR + 7] {
            let _ = scan_lead(&vec![0xffu8; n], 5);
            let _ = scan_lead(&vec![0u8; n], 0);
        }
    }
}
