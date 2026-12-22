// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! Ready-made synthetic discs the tests share (Go: the builders of `heuristics_test.go` and
//! `scenarios_test.go` that the open, read and robustness tests use). The scenario port reuses them.

use super::Rng;
use super::fixture::*;
use crate::tables::CellRange;

/// One minute in seconds (Go: `min_`).
pub const MIN: f64 = 60.0;

/// A plain disc: a feature of 30 cells, a short extra and four more cells.
pub fn simple_movie() -> FxDisc {
    FxDisc {
        titles: titles_for(1, 3),
        vts: vec![FxVts {
            title_sectors: 60000,
            audio: 2,
            subp: 3,
            pgcs: vec![
                FxPgc { title: 1, cells: cells_at(0, 30, 4.0 * MIN, 1000), ..Default::default() },
                FxPgc { title: 2, cells: cells_at(40000, 1, 2.0 * MIN, 1000), ..Default::default() },
                FxPgc { title: 3, cells: cells_at(41000, 4, 5.0 * MIN, 1000), ..Default::default() },
            ],
            ..Default::default()
        }],
        ..Default::default()
    }
}

/// 99 titles, one real one (title 37) and 98 decoys of the kinds structure protection uses: shuffled
/// and rotated copies of the feature, cells far outside the VOB, the same few cells replayed for
/// hours, and zero-length cell spam.
pub fn decoy99() -> FxDisc {
    const REAL: i64 = 37;
    let feature = cells_at(0, 28, 4.0 * MIN, 1000); // 1:52:00
    let mut pgcs = Vec::new();
    for t in 1..=99i64 {
        let cells: Vec<FxCell> = match t {
            REAL => feature.clone(),
            _ if t % 5 == 0 => feature.iter().rev().cloned().collect(), // reversed feature
            _ if t % 5 == 1 => {
                // rotated feature: a single jump back
                let k = (1 + t % 27) as usize;
                feature[k..].iter().chain(feature[..k].iter()).cloned().collect()
            }
            _ if t % 5 == 2 => cells_at(500000 + t as u32 * 100, 24, 5.0 * MIN, 50), // longer than the feature, all outside the VOB
            _ if t % 5 == 3 => {
                // three cells replayed thirty times
                let k = (t % 25) as usize;
                (0..30).flat_map(|_| [feature[k].clone(), feature[k + 1].clone(), feature[k + 2].clone()]).collect()
            }
            _ => cells_at(t as u32 * 10, 120, 0.0, 1), // zero-length spam
        };
        pgcs.push(FxPgc { title: t, cells, ..Default::default() });
    }
    FxDisc {
        titles: titles_for(1, 99),
        vts: vec![FxVts { title_sectors: 30000, audio: 1, pgcs, ..Default::default() }],
        ..Default::default()
    }
}

/// A TV disc: four episodes, a play-all title that chains them, and a trailer.
pub fn tv_disc() -> FxDisc {
    let ep5 = cells_at(0, 6, 3.5 * MIN, 1000); // 21:00
    let ep2 = cells_at(6000, 6, 3.7 * MIN, 1000); // 22:12
    let ep3 = cells_at(12000, 6, 3.9 * MIN, 1000); // 23:24
    let ep4 = cells_at(18000, 6, 4.0 * MIN, 1000); // 24:00
    let mut all = Vec::new();
    for e in [&ep5, &ep2, &ep3, &ep4] {
        all.extend(e.iter().cloned());
    }
    FxDisc {
        titles: titles_for(1, 6),
        vts: vec![FxVts {
            title_sectors: 30000,
            audio: 1,
            subp: 1,
            pgcs: vec![
                FxPgc { title: 1, cells: all, programs: Some(vec![1, 7, 13, 19]), ..Default::default() },
                FxPgc { title: 2, cells: ep2, ..Default::default() },
                FxPgc { title: 3, cells: ep3, ..Default::default() },
                FxPgc { title: 4, cells: ep4, ..Default::default() },
                FxPgc { title: 5, cells: ep5, ..Default::default() },
                FxPgc { title: 6, cells: cells_at(25000, 1, 1.5 * MIN, 1000), ..Default::default() }, // a trailer
            ],
            ..Default::default()
        }],
        ..Default::default()
    }
}

/// A feature of 28 cells (1:52:00).
pub fn feature28() -> Vec<FxCell> {
    cells_at(0, 28, 4.0 * MIN, 1000)
}

/// A film with a three-angle block in the middle: ten interleaved units of 100 sectors per angle.
pub fn multi_angle() -> FxDisc {
    let f = cells_at(0, 20, 5.0 * MIN, 1000);
    let mut cells: Vec<FxCell> = Vec::new();
    cells.extend(f[..8].iter().cloned());
    for a in 0..3u32 {
        let mut c = FxCell {
            first: 8000,
            last: 10999,
            dur: (4.0 + f64::from(a)) * MIN,
            typ: 1,
            mode: [1, 2, 3][a as usize],
            interleaved: true,
            vob: 2,
            id: i64::from(a) + 1,
            ..Default::default()
        };
        let mut pieces = Vec::new();
        for u in 0..10u32 {
            let s = 8000 + u * 300 + a * 100;
            pieces.push(CellRange { first: s, last: s + 99 });
        }
        c.pieces = Some(pieces);
        cells.push(c);
    }
    cells.extend(f[11..].iter().cloned());
    FxDisc {
        titles: titles_for(1, 1),
        vts: vec![FxVts {
            title_sectors: 30000,
            audio: 2,
            pgcs: vec![FxPgc { title: 1, cells, programs: Some(vec![1, 5, 9, 12]), ..Default::default() }],
            ..Default::default()
        }],
        ..Default::default()
    }
}

/// A feature that only its menu leads to: title 1 is bait (the film's cells backwards and a few
/// more), title 2 is the film, and first play goes to a menu whose first button plays title 2.
pub fn guarded_feature() -> FxDisc {
    let mut bait = cells_at(0, 28, 4.0 * MIN, 1000);
    bait.reverse();
    bait.extend(cells_at(29000, 3, 4.0 * MIN, 300));
    FxDisc {
        titles: titles_for(1, 2),
        first_play: Some(vec![jump_title_menu()]),
        menus: vec![FxPgc { menu: 2, buttons: vec![jump_tt(2), jump_tt(1)], ..Default::default() }],
        vts: vec![FxVts {
            title_sectors: 30000,
            audio: 1,
            pgcs: vec![FxPgc { title: 1, cells: bait, ..Default::default() }, FxPgc { title: 2, cells: feature28(), ..Default::default() }],
            ..Default::default()
        }],
        ..Default::default()
    }
}

/// A film whose VOBUs are a real disc's: ten cells of ten minutes, each 12000 sectors cut into 500 VOBUs whose
/// start times run unevenly (the bit rate swings), and a VOBU address map that lists every one. The seek tests'
/// disc.
pub fn many_vobus() -> FxDisc {
    FxDisc {
        titles: titles_for(1, 1),
        vts: vec![FxVts {
            title_sectors: 120000,
            audio: 1,
            subp: 1,
            pgcs: vec![FxPgc { title: 1, cells: cells_at(0, 10, 10.0 * MIN, 12000), ..Default::default() }],
            vobu_sectors: 24,
            ..Default::default()
        }],
        ..Default::default()
    }
}

/// 99 titles over `pgcs_per_title` program chains each (2970 chains at 30): every title but one
/// chains its way through junk made of the film's cells, and every chain carries commands.
pub fn stress_disc(pgcs_per_title: usize) -> FxDisc {
    let mut rng = Rng::new(3);
    let feature = cells_at(0, 60, 2.0 * MIN, 500); // 2:00:00
    const REAL: i64 = 42;
    let mut pgcs: Vec<FxPgc> = Vec::new();
    for t in 1..=99i64 {
        if t == REAL {
            pgcs.push(FxPgc { title: t, cells: feature.clone(), post: vec![jump_title_menu()], ..Default::default() });
            continue;
        }
        let first = pgcs.len() as i64 + 1;
        for k in 0..pgcs_per_title {
            let cells: Vec<FxCell> = (0..40).map(|_| feature[rng.below(feature.len())].clone()).collect();
            let mut p = FxPgc {
                cells,
                pre: vec![set_gprm((k % 16) as i64, k as i64)],
                cell_cmds: vec![link_cn(1 + (k % 40) as i64)],
                ..Default::default()
            };
            if k == 0 {
                p.title = t;
            }
            p.next = pgcs.len() as i64 + 2;
            if k == pgcs_per_title - 1 {
                p.next = first; // round in a circle
                p.post = vec![link_pgcn(first)];
            }
            if k % 7 == 3 {
                p.cells[5].cmd = 1; // a cell command that jumps back
            }
            pgcs.push(p);
        }
    }
    FxDisc {
        titles: titles_for(1, 99),
        first_play: Some(vec![jump_title_menu()]),
        menus: vec![FxPgc { menu: 2, buttons: vec![jump_tt(REAL), jump_tt(1), jump_tt(99)], ..Default::default() }],
        vts: vec![FxVts { title_sectors: 30000, audio: 2, subp: 4, pgcs, no_tmap: true, ..Default::default() }],
        ..Default::default()
    }
}

/// A film of 28 cells (1:52:00) with 200 sectors of other video after each cell: room for a copy of
/// it to swap a cell for one of the same length that isn't the film's, and still play forwards.
pub fn gapped_feature() -> Vec<FxCell> {
    (0..28u32).map(|i| FxCell { first: i * 1200, last: i * 1200 + 999, dur: 4.0 * MIN, ..Default::default() }).collect()
}

/// The cell in the gap after `gapped_feature`'s cell `i`: as long as it, of other video.
pub fn gap_cell(i: usize) -> FxCell {
    let f = i as u32 * 1200 + 1000;
    FxCell { first: f, last: f + 199, dur: 4.0 * MIN, ..Default::default() }
}

/// Twelve titles that all last 1:52:00, play forwards and are clean. Title 9 is the film; each of
/// the others is the film with one or two of its cells swapped for a cell of its own of the same
/// length. Nothing about one title alone tells them apart. First play goes to a menu whose Play
/// button plays title 9; two more buttons play titles 1 and 2.
pub fn clone_decoys() -> FxDisc {
    const REAL: i64 = 9;
    let film = gapped_feature();
    let mut pgcs = Vec::new();
    for t in 1..=12i64 {
        let mut cells = film.clone();
        if t != REAL {
            let a = (t as usize * 5) % 28;
            cells[a] = gap_cell(a);
            if t % 2 == 0 {
                let b = (t as usize * 11 + 3) % 28;
                cells[b] = gap_cell(b);
            }
        }
        pgcs.push(FxPgc { title: t, cells, ..Default::default() });
    }
    FxDisc {
        titles: titles_for(1, 12),
        first_play: Some(vec![jump_title_menu()]),
        menus: vec![FxPgc { menu: 2, buttons: vec![jump_tt(REAL), jump_tt(1), jump_tt(2)], ..Default::default() }],
        vts: vec![FxVts { title_sectors: 34000, audio: 1, pgcs, ..Default::default() }],
        ..Default::default()
    }
}

/// Ten titles that all last 1:52:00 and play the same 28 cells. Title 6 is the film, in disc order;
/// the others play its cells in orders that jump back, from one swapped pair to the film reversed.
pub fn scrambled_decoys() -> FxDisc {
    const REAL: i64 = 6;
    let film = feature28();
    let n = film.len();
    let id: Vec<usize> = (0..n).collect();
    let swap = |a: usize, b: usize| {
        let mut o = id.clone();
        o.swap(a, b);
        o
    };
    let rotate = |k: usize| -> Vec<usize> { (0..n).map(|i| (i + k) % n).collect() };
    let orders: Vec<Vec<usize>> = vec![
        swap(3, 4),                                           // one pair of neighbours swapped
        id.iter().rev().copied().collect(),                   // reversed
        rotate(14),                                           // halves swapped
        (0..n).step_by(2).chain((1..n).step_by(2)).collect(), // every other cell, then the rest
        (0..4).chain(8..n).chain(4..8).collect(),             // a block moved to the end
        id.clone(),                                           // the film
        swap(2, 20),                                          // two cells far apart swapped
        rotate(1),                                            // the first cell moved to the end
        (0..n).map(|i| i ^ 1).collect(),                      // every pair swapped
        std::iter::once(n - 1).chain(0..n - 1).collect(),     // the last cell moved to the front
    ];
    let pgcs = orders
        .iter()
        .enumerate()
        .map(|(i, o)| FxPgc { title: i as i64 + 1, cells: o.iter().map(|&k| film[k].clone()).collect(), ..Default::default() })
        .collect();
    debug_assert_eq!(orders[REAL as usize - 1], id);
    FxDisc {
        titles: titles_for(1, 10),
        vts: vec![FxVts { title_sectors: 30000, audio: 1, pgcs, ..Default::default() }],
        ..Default::default()
    }
}

/// Eight titles. Title 4 is the film (28 cells, 1:52:00). Titles 1 and 2 last as long and play
/// forwards, from cells that lie over each other: title 1's overlap their neighbours by 400 sectors,
/// title 2's start at the same four VOBUs again and again. Titles 3, 5 and 6 are the film with one
/// cell swapped for a cell past the end of the title VOB, so they last as long too; title 3 also
/// carries three zero-length cells. Title 7 is a trailer and title 8 a featurette.
pub fn overlapping_decoys() -> FxDisc {
    let film = feature28();
    let staggered: Vec<FxCell> =
        (0..28u32).map(|i| FxCell { first: i * 600, last: i * 600 + 999, dur: 4.0 * MIN, ..Default::default() }).collect();
    let reused: Vec<FxCell> = (0..28u32)
        .map(|i| {
            let f = (i / 7) * 1000;
            FxCell { first: f, last: f + 999 + (i % 7) * 10, dur: 4.0 * MIN, ..Default::default() }
        })
        .collect();
    let salted = |k: usize, at: u32| {
        let mut c = film.clone();
        c[k] = FxCell { first: at, last: at + 999, dur: 4.0 * MIN, ..Default::default() };
        c
    };
    let mut zeroes = salted(10, 90000);
    for (i, k) in [3usize, 12, 20].into_iter().enumerate() {
        let s = 29000 + i as u32 * 10;
        zeroes.insert(k, FxCell { first: s, last: s, dur: 0.0, ..Default::default() });
    }
    let pgc = |title: i64, cells: Vec<FxCell>| FxPgc { title, cells, ..Default::default() };
    FxDisc {
        titles: titles_for(1, 8),
        vts: vec![FxVts {
            title_sectors: 40000,
            audio: 1,
            no_cadt: true,
            no_admap: true,
            pgcs: vec![
                pgc(1, staggered),
                pgc(2, reused),
                pgc(3, zeroes),
                pgc(4, film.clone()),
                pgc(5, salted(15, 91000)),
                pgc(6, salted(22, 92000)),
                pgc(7, cells_at(34000, 1, 3.0 * MIN, 1000)),
                pgc(8, cells_at(30000, 4, 5.0 * MIN, 1000)),
            ],
            ..Default::default()
        }],
        ..Default::default()
    }
}

/// Eight titles that each last 1:52:00, play forwards and are clean, each from a stretch of the disc
/// of its own: nothing in the index tells the film from the rest. First play goes to a menu whose
/// Play button plays title 5, the film.
pub fn lookalike_titles() -> FxDisc {
    let pgcs =
        (1..=8i64).map(|t| FxPgc { title: t, cells: cells_at((t as u32 - 1) * 4200, 28, 4.0 * MIN, 150), ..Default::default() }).collect();
    FxDisc {
        titles: titles_for(1, 8),
        first_play: Some(vec![jump_title_menu()]),
        menus: vec![FxPgc { menu: 2, buttons: vec![jump_tt(5)], ..Default::default() }],
        vts: vec![FxVts { title_sectors: 34000, audio: 1, pgcs, ..Default::default() }],
        ..Default::default()
    }
}

/// Three real variants of one film that last as long as each other and differ only in their
/// credits, as discs carry a film once per language: title 1 has credits of its own, titles 2 and 3
/// share theirs, and title 3 ends on half a second of black. Title 1 looks like a copy of the others
/// with a part swapped out, and is still a film a viewer may want.
pub fn credit_variants() -> FxDisc {
    let body = feature28()[..27].to_vec(); // 1:48:00
    let with = |credits: u32, black: bool| {
        let mut c = body.clone();
        c.push(FxCell { first: credits, last: credits + 999, dur: 4.0 * MIN, ..Default::default() });
        if black {
            c.push(FxCell { first: 29000, last: 29009, dur: 0.5, ..Default::default() });
        }
        c
    };
    FxDisc {
        titles: titles_for(1, 3),
        vts: vec![FxVts {
            title_sectors: 30000,
            audio: 2,
            pgcs: vec![
                FxPgc { title: 1, cells: with(27000, false), ..Default::default() },
                FxPgc { title: 2, cells: with(28000, false), ..Default::default() },
                FxPgc { title: 3, cells: with(28000, true), ..Default::default() },
            ],
            ..Default::default()
        }],
        ..Default::default()
    }
}
