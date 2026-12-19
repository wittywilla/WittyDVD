// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The ranking's tests (Go: `heuristics_test.go`, `scenarios_test.go`, `retail_test.go`,
//! `bench_test.go`, `export_synth_test.go` and the `TestMainTitleSkipsDecoys` of `ifo_test.go`).
//! The scenario builders live here; the ready-made discs (`simple_movie`, `decoy99`, `tv_disc`,
//! `feature28`, `multi_angle`, `guarded_feature`) come from the testkit.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, Instant};

use crate::consistency::plural_word;
use crate::heuristics::*;
use crate::ifo::*;
use crate::open::Opened;
use crate::reach::ButtonCommand;
use crate::testkit::*;
use crate::vm::{Command, Domain};

const MIN_: f64 = MIN;

fn flags_of(c: Option<&Candidate>) -> String {
    c.map_or_else(|| "<nil>".to_string(), |c| c.flags.to_string())
}

fn shuffle<T>(v: &mut [T], rng: &mut Rng) {
    for i in (1..v.len()).rev() {
        v.swap(i, rng.below(i + 1));
    }
}

/// A disc of one title set, the pieces most builders share.
fn one_vts(titles: usize, title_sectors: u32, audio: i64, pgcs: Vec<FxPgc>) -> FxDisc {
    FxDisc { titles: titles_for(1, titles), vts: vec![FxVts { title_sectors, audio, pgcs, ..Default::default() }], ..Default::default() }
}

fn pgc(title: i64, cells: Vec<FxCell>) -> FxPgc {
    FxPgc { title, cells, ..Default::default() }
}

/// Title 1 plays the feature's cells (title 2) in scrambled order plus a few minutes more, so it has
/// more distinct video than the feature itself.
pub(crate) fn shuffled_decoy() -> FxDisc {
    let feature = cells_at(0, 20, 5.0 * MIN_, 1000);
    let order = [7, 2, 15, 0, 11, 19, 4, 9, 13, 1, 17, 6, 3, 18, 10, 5, 14, 8, 16, 12];
    let mut decoy: Vec<FxCell> = order.iter().map(|&i| feature[i].clone()).collect();
    decoy.extend(cells_at(20000, 2, 2.0 * MIN_, 1000));
    one_vts(2, 30000, 1, vec![pgc(1, decoy), pgc(2, feature)])
}

/// Title 1 is a long, clean title, but first play goes to the root menu whose only button plays
/// title 3.
pub(crate) fn menu_disc(fp_title: i64) -> FxDisc {
    let mut d = FxDisc {
        titles: titles_for(1, 3),
        vts: vec![FxVts {
            title_sectors: 60000,
            audio: 1,
            pgcs: vec![
                pgc(1, cells_at(0, 25, 4.0 * MIN_, 1000)),     // 1:40:00
                pgc(2, cells_at(26000, 1, 3.0 * MIN_, 1000)),  // trailer
                pgc(3, cells_at(30000, 18, 5.0 * MIN_, 1000)), // 1:30:00
            ],
            ..Default::default()
        }],
        first_play: Some(vec![jump_root_menu()]),
        menus: vec![FxPgc {
            menu: 3,
            cells: vec![FxCell { first: 0, last: 0, dur: 10.0, still: 255, ..Default::default() }],
            ..Default::default()
        }],
        ..Default::default()
    };
    if fp_title != 0 {
        d.first_play = Some(vec![jump_tt(fp_title)]);
    }
    d
}

/// Title 1 hides ten long cells among 240 sub-second ones; title 2 claims a nine-hour cell; title 3
/// is the feature.
pub(crate) fn spam_disc() -> FxDisc {
    let mut spam = cells_at(40000, 240, 0.4, 2);
    spam.extend(cells_at(41000, 10, 12.0 * MIN_, 500));
    one_vts(
        3,
        60000,
        1,
        vec![
            pgc(1, spam),
            pgc(2, vec![FxCell { first: 50000, last: 50999, dur: 9.0 * 3600.0, ..Default::default() }]),
            pgc(3, cells_at(0, 25, 4.0 * MIN_, 1000)),
        ],
    )
}

/// Besides the film, titles that claim hours of video in the zone of the disc that was pressed
/// unreadable. The sectors are inside the VOB, but the title set's cell address table doesn't know
/// them.
pub(crate) fn unreadable_zone() -> FxDisc {
    let bad = |at: u32, n: usize| {
        let mut c = cells_at(at, n, 6.0 * MIN_, 400);
        for x in c.iter_mut() {
            x.unlisted = true;
        }
        c
    };
    FxDisc {
        titles: titles_for(1, 4),
        vts: vec![FxVts {
            title_sectors: 80000,
            audio: 2,
            pgcs: vec![
                pgc(1, bad(40000, 30)), // 3:00:00 of nothing
                pgc(2, feature28()),
                pgc(3, bad(60000, 25)),
                pgc(4, cells_at(30000, 2, 2.0 * MIN_, 1000)),
            ],
            ..Default::default()
        }],
        ..Default::default()
    }
}

/// One feature, and five hundred program chains of junk around it, with every title but one
/// pointing at a slice of them.
pub(crate) fn fake_pgcs() -> FxDisc {
    let mut rng = Rng::new(7);
    let feature = feature28();
    let mut pgcs: Vec<FxPgc> = Vec::new();
    const REAL: i64 = 61;
    for t in 1..=99i64 {
        if t == REAL {
            pgcs.push(pgc(t, feature.clone()));
            continue;
        }
        // A decoy title: a chain of five program chains of the film's cells, drawn at random, some
        // of them over and over.
        for k in 0..5 {
            let cells: Vec<FxCell> = (0..12).map(|_| feature[rng.below(feature.len())].clone()).collect();
            let mut p = FxPgc { cells, ..Default::default() };
            if k == 0 {
                p.title = t;
            }
            if k < 4 {
                p.next = pgcs.len() as i64 + 2;
            }
            pgcs.push(p);
        }
    }
    one_vts(99, 30000, 1, pgcs)
}

/// A title made of cells that lie over each other, so its play time adds up to more than the film's
/// from the same video.
pub(crate) fn overlapping_cells() -> FxDisc {
    let over: Vec<FxCell> = (0..60u32)
        .map(|i| {
            let f = i * 450;
            FxCell { first: f, last: f + 999, dur: 4.0 * MIN_, vob: 9, id: i64::from(i) + 1, unlisted: false, ..Default::default() }
        })
        .collect();
    FxDisc {
        titles: titles_for(1, 2),
        vts: vec![FxVts {
            title_sectors: 30000,
            audio: 1,
            no_cadt: true,
            no_admap: true,
            pgcs: vec![pgc(1, over), pgc(2, feature28())], // 4:00:00 claimed
            ..Default::default()
        }],
        ..Default::default()
    }
}

/// A title whose cells claim two hours and are a few sectors each.
pub(crate) fn hollow_cells() -> FxDisc {
    one_vts(
        2,
        30000,
        1,
        vec![
            pgc(1, cells_at(28500, 40, 5.0 * MIN_, 8)), // 3:20:00 in 320 sectors
            pgc(2, feature28()),
        ],
    )
}

/// Five title sets, of which only the third has video files. The others are an index each, claiming
/// a longer film.
pub(crate) fn fake_title_sets() -> FxDisc {
    let mut d = FxDisc::default();
    for n in 1..=5 {
        let mut v = FxVts {
            title_sectors: 60000,
            audio: 1,
            no_vob: n != 3,
            pgcs: vec![pgc(1, cells_at(0, 36, 5.0 * MIN_, 1000))],
            ..Default::default()
        };
        if n == 3 {
            v.title_sectors = 30000;
            v.pgcs = vec![pgc(1, feature28())];
        }
        d.vts.push(v);
        d.titles.push(FxTitle { vts: n, vts_title: 1 });
    }
    d
}

/// Title 1's chapter table names a program chain of ten seconds. Its commands link on, out of order,
/// through the chains that hold the film; nothing but the commands says so.
pub(crate) fn linked_feature() -> FxDisc {
    let f = feature28();
    let mut ptt = BTreeMap::new();
    ptt.insert(1, vec![PTT { pgcn: 1, pgn: 1 }]);
    ptt.insert(2, vec![PTT { pgcn: 2, pgn: 1 }]);
    FxDisc {
        titles: titles_for(1, 2),
        vts: vec![FxVts {
            title_sectors: 40000,
            audio: 1,
            pgcs: vec![
                FxPgc { title: 1, cells: cells_at(30000, 1, 10.0, 200), post: vec![link_pgcn(4)], ..Default::default() },
                pgc(2, cells_at(31000, 6, 5.0 * MIN_, 1000)), // a featurette
                FxPgc { title: 1, no_entry: true, cells: f[14..].to_vec(), ..Default::default() }, // PGC 3: second half
                FxPgc { title: 1, no_entry: true, cells: f[..7].to_vec(), post: vec![link_pgcn(5)], ..Default::default() }, // PGC 4: first quarter
                FxPgc { title: 1, no_entry: true, cells: f[7..14].to_vec(), post: vec![link_pgcn(3)], ..Default::default() }, // PGC 5: second quarter
            ],
            ptt,
            ..Default::default()
        }],
        ..Default::default()
    }
}

/// The film is cut into four titles of uneven length that play on into each other, among decoys
/// longer than any one part.
pub(crate) fn chained_titles() -> FxDisc {
    let f = cells_at(0, 30, 4.0 * MIN_, 1000); // 2:00:00
    let parts: BTreeMap<i64, Vec<FxCell>> =
        [(7, f[..6].to_vec()), (3, f[6..16].to_vec()), (9, f[16..21].to_vec()), (2, f[21..].to_vec())].into_iter().collect();
    let next: BTreeMap<i64, i64> = [(7, 3), (3, 9), (9, 2)].into_iter().collect();
    let mut pgcs = Vec::new();
    for t in 1..=10i64 {
        let mut p = FxPgc { title: t, ..Default::default() };
        match parts.get(&t) {
            Some(cells) => {
                p.cells = cells.clone();
                if let Some(&n) = next.get(&t) {
                    p.post = vec![jump_tt(n)];
                }
            }
            None => {
                // 50 minutes of the film's cells, shuffled
                for i in 0..12i64 {
                    p.cells.push(f[((i * 7 + t) as usize) % f.len()].clone());
                }
                p.cells.push(f[0].clone());
            }
        }
        pgcs.push(p);
    }
    let mut d = one_vts(10, 40000, 1, pgcs);
    d.first_play = Some(vec![jump_tt(7)]);
    d
}

/// Six episodes as six program chains of one title; no episode has a title of its own.
pub(crate) fn play_all_only() -> FxDisc {
    let mut pgcs = Vec::new();
    for e in 0..6i64 {
        let mut p = FxPgc {
            title: 1,
            no_entry: e > 0,
            cells: cells_at(e as u32 * 6000, 6, (3.6 + 0.05 * e as f64) * MIN_, 1000),
            ..Default::default()
        };
        if e < 5 {
            p.next = e + 2;
        }
        pgcs.push(p);
    }
    pgcs.push(pgc(2, cells_at(40000, 1, 90.0, 500)));
    one_vts(2, 50000, 1, pgcs)
}

/// Four episodes in one program chain, each a VOB.
pub(crate) fn play_all_one_chain() -> FxDisc {
    let mut cells: Vec<FxCell> = Vec::new();
    let mut progs: Vec<i64> = Vec::new();
    for e in 0..4u32 {
        let mut c = cells_at(e * 8000, 5, 5.0 * MIN_, 1500);
        for (i, x) in c.iter_mut().enumerate() {
            x.vob = i64::from(e) + 1;
            x.id = i as i64 + 1;
        }
        progs.push(cells.len() as i64 + 1);
        cells.extend(c);
    }
    one_vts(1, 40000, 1, vec![FxPgc { title: 1, cells, programs: Some(progs), ..Default::default() }])
}

/// A theatrical cut and a longer one as two titles that share most of their cells (seamless
/// branching), and a trailer.
pub(crate) fn two_cuts() -> FxDisc {
    let f = cells_at(0, 24, 5.0 * MIN_, 1000);
    let extra = cells_at(24000, 3, 5.0 * MIN_, 1000);
    let mut long: Vec<FxCell> = f[..10].to_vec();
    long.extend(extra);
    long.extend(f[10..].iter().cloned());
    one_vts(
        3,
        40000,
        2,
        vec![
            pgc(1, f), // 2:00:00
            pgc(2, cells_at(30000, 1, 2.0 * MIN_, 1000)),
            FxPgc { title: 3, cells: long, programs: Some(vec![1, 11, 14]), ..Default::default() }, // 2:15:00
        ],
    )
}

/// One title, three program chains; the middle one comes in a tame and an uncut version, chosen by
/// the player's parental level.
pub(crate) fn parental_cuts() -> FxDisc {
    let f = cells_at(0, 24, 5.0 * MIN_, 1000);
    let mut ptt = BTreeMap::new();
    ptt.insert(1, vec![PTT { pgcn: 1, pgn: 1 }, PTT { pgcn: 3, pgn: 1 }, PTT { pgcn: 4, pgn: 1 }]);
    FxDisc {
        titles: titles_for(1, 1),
        parental: Some(vec![1, 1, 1, 1, 1, 2, 2, 2]), // levels 1 to 5 get mask 1, 6 to 8 mask 2
        vts: vec![FxVts {
            title_sectors: 40000,
            audio: 1,
            pgcs: vec![
                FxPgc { title: 1, cells: f[..8].to_vec(), next: 2, ..Default::default() },
                FxPgc {
                    title: 1,
                    no_entry: true,
                    cells: f[8..12].to_vec(),
                    next: 4,
                    block_type: 1,
                    block_mode: 1,
                    mask: 1,
                    ..Default::default()
                }, // tame: 20 minutes
                FxPgc {
                    title: 1,
                    no_entry: true,
                    cells: f[8..16].to_vec(),
                    next: 4,
                    block_type: 1,
                    block_mode: 3,
                    mask: 2,
                    ..Default::default()
                }, // uncut: 40 minutes
                FxPgc { title: 1, no_entry: true, cells: f[16..].to_vec(), ..Default::default() },
            ],
            ptt,
            ..Default::default()
        }],
        ..Default::default()
    }
}

/// The film's chapter table names program chains that don't exist, in both copies of the index.
pub(crate) fn broken_chapters() -> FxDisc {
    let mut d = simple_movie();
    d.vts[0].pgcs[0].programs = Some(vec![1, 6, 11, 16, 21, 26]);
    d.vts[0].ptt.insert(1, vec![PTT { pgcn: 40, pgn: 1 }, PTT { pgcn: 41, pgn: 1 }, PTT { pgcn: 42, pgn: 1 }]);
    d
}

/// A clean title a little longer than the film, in order and in the cell address table, whose
/// program chain turns on no soundtrack.
pub(crate) fn silent_bait() -> FxDisc {
    one_vts(
        2,
        70000,
        2,
        vec![FxPgc { title: 1, cells: cells_at(30000, 31, 4.0 * MIN_, 1000), silent: true, ..Default::default() }, pgc(2, feature28())],
    )
}

/// Five episodes as five titles, numbered against their order on the disc, and no title that plays
/// them all.
pub(crate) fn tv_no_play_all() -> FxDisc {
    let order = [3i64, 1, 5, 2, 4]; // title numbers, in disc order
    let mut pgcs: Vec<FxPgc> = (0..6).map(|_| FxPgc::default()).collect();
    for (i, &t) in order.iter().enumerate() {
        pgcs[t as usize - 1] = pgc(t, cells_at(i as u32 * 9000, 8, (5.3 + 0.1 * i as f64) * MIN_, 1100));
    }
    pgcs[5] = pgc(6, cells_at(46000, 1, 100.0, 800));
    one_vts(6, 50000, 1, pgcs)
}

/// The play-all title plays each episode as one long cell, where the episodes' own titles have six
/// cells each.
pub(crate) fn tv_one_cell_play_all() -> FxDisc {
    let mut d = tv_disc();
    let mut long = Vec::new();
    for t in [5usize, 2, 3, 4] {
        let c = &d.vts[0].pgcs[t - 1].cells;
        let dur: f64 = c.iter().map(|x| x.dur).sum();
        long.push(FxCell { first: c[0].first, last: c[c.len() - 1].last, dur, vob: 50, id: t as i64, ..Default::default() });
    }
    d.vts[0].pgcs[0] = pgc(1, long);
    d
}

/// Adds `n` decoy titles to title set 1 of a disc, of the kinds structure protection uses, drawn at
/// random.
pub(crate) fn add_decoys(d: &FxDisc, rng: &mut Rng, n: usize) -> FxDisc {
    let mut out = d.clone();
    let v = &mut out.vts[0];
    let mut pool: Vec<FxCell> = Vec::new();
    for p in &v.pgcs {
        pool.extend(p.cells.iter().cloned());
    }
    let mut vts_titles = v.pgcs.iter().map(|p| p.title).max().unwrap_or(0);
    let mut i = 0;
    while i < n && out.titles.len() < 99 && !pool.is_empty() {
        let v = &mut out.vts[0];
        let cells: Vec<FxCell> = match rng.below(5) {
            0 => {
                // the disc's cells, shuffled
                let mut idx: Vec<usize> = (0..pool.len()).collect();
                shuffle(&mut idx, rng);
                idx.into_iter().map(|k| pool[k].clone()).collect()
            }
            1 => (0..60).map(|k| pool[(i + k % 3) % pool.len()].clone()).collect(), // a few cells over and over
            2 => cells_at(v.title_sectors + rng.below(100000) as u32, 40, 6.0 * MIN_, 100), // hours outside the VOB
            3 => {
                // zero-length spam
                let mut c = cells_at(rng.below(1000) as u32, 200, 0.0, 1);
                for x in c.iter_mut() {
                    x.unlisted = true;
                }
                c
            }
            _ => {
                // hollow cells that claim hours
                let mut c = cells_at(v.title_sectors - 400 + rng.below(50) as u32, 30, 8.0 * MIN_, 4);
                for x in c.iter_mut() {
                    x.unlisted = rng.below(2) == 0;
                }
                c
            }
        };
        vts_titles += 1;
        v.pgcs.push(pgc(vts_titles, cells));
        if !v.ptt.is_empty() {
            v.ptt.insert(vts_titles, vec![PTT { pgcn: v.pgcs.len() as i64, pgn: 1 }]);
        }
        out.titles.push(FxTitle { vts: 1, vts_title: vts_titles });
        i += 1;
    }
    out
}

fn linked_among_decoys() -> FxDisc {
    add_decoys(&linked_feature(), &mut Rng::new(11), 40)
}

/// The film cut into chained titles, in the only title set with video; three more title sets are an
/// index each, claiming a film longer than all the parts together.
fn chained_among_fakes() -> FxDisc {
    let mut d = chained_titles();
    for n in 2..=4 {
        d.vts.push(FxVts {
            title_sectors: 90000,
            audio: 3,
            subp: 8,
            no_vob: true,
            pgcs: vec![pgc(1, cells_at(0, 50, 4.0 * MIN_, 1500))],
            ..Default::default()
        });
        d.titles.push(FxTitle { vts: n, vts_title: 1 });
    }
    d
}

fn tv_among_decoys() -> FxDisc {
    add_decoys(&tv_disc(), &mut Rng::new(5), 60)
}

/// What every ranking must satisfy, whatever disc it came from (Go: `checkRanking`).
pub(crate) fn check_ranking(r: &Ranking) {
    if r.candidates.is_empty() {
        assert_eq!(r.main, 0, "a main title and no candidates");
        return;
    }
    assert!(r.candidate(r.main).is_some() && r.why.is_some() && r.feature.is_some(), "main {}: ranking incomplete", r.main);
    assert!(r.confidence > 0.0 && r.confidence < 1.0, "confidence {}", r.confidence);
    for c in &r.candidates {
        assert!(
            c.score.is_finite() && c.distinct >= 0.0 && !c.class.is_empty(),
            "title {}: score {}, distinct {}, class {:?}",
            c.title_num,
            c.score,
            c.distinct,
            c.class
        );
    }
    serde_json::to_string(r).expect("the ranking can't be written as JSON");
    let _ = r.explain();
}

/// Names the discs by what they hold; the scratch and fuzz seeds use the small ones (Go:
/// `seedDiscs`).
pub(crate) fn seed_discs_all() -> Vec<FxDisc> {
    scenarios()
        .iter()
        .filter(|s| s.name != "five hundred fake program chains" && s.name != "99 titles, 98 decoys")
        .map(|s| (s.disc)())
        .collect()
}

pub(crate) struct Scenario {
    pub(crate) name: &'static str,
    pub(crate) disc: fn() -> FxDisc,
    /// The scenario needs the VOB files: it is then read from a folder, and `Opened::analyze` is
    /// what is checked.
    pub(crate) opened: bool,
    /// Scratches the index files before they are read.
    pub(crate) damage: Option<fn(&mut MemFiles)>,
    pub(crate) main: i64,
    /// At least this many.
    pub(crate) decoys: usize,
    pub(crate) class: Vec<(i64, &'static str)>,
    pub(crate) flags: Vec<(i64, Flag)>,
    pub(crate) without: Vec<(i64, Flag)>,
    pub(crate) episodes: Vec<i64>,
    /// Where each episode starts, when one title holds them.
    pub(crate) starts: Vec<f64>,
    pub(crate) play_all: i64,
    /// The titles the feature runs through.
    pub(crate) feature: Option<Vec<i64>>,
    /// Of the feature, in minutes.
    pub(crate) length: f64,
    /// Of the main title.
    pub(crate) chapters: i64,
    pub(crate) versions: Option<Vec<&'static str>>,
    pub(crate) level: &'static str,
}

fn sc(name: &'static str, disc: fn() -> FxDisc, main: i64) -> Scenario {
    Scenario {
        name,
        disc,
        opened: false,
        damage: None,
        main,
        decoys: 0,
        class: vec![],
        flags: vec![],
        without: vec![],
        episodes: vec![],
        starts: vec![],
        play_all: 0,
        feature: None,
        length: 0.0,
        chapters: 0,
        versions: None,
        level: "",
    }
}

fn damage_linked(files: &mut MemFiles) {
    wipe_table(files.get_mut(VTS_IFO).unwrap(), 0xc8);
    wipe_table(files.get_mut(VTS_BUP).unwrap(), 0xe0);
}

pub(crate) fn scenarios() -> Vec<Scenario> {
    use Flag as F;
    vec![
        Scenario {
            length: 120.0,
            chapters: 30,
            level: "high",
            class: vec![(1, CLASS_MAIN), (2, CLASS_TRAILER), (3, CLASS_FEATURETTE)],
            ..sc("simple movie", simple_movie, 1)
        },
        Scenario {
            decoys: 98,
            length: 112.0,
            flags: vec![(5, F::SHUFFLED), (6, F::SHUFFLED), (7, F::OUT_OF_RANGE), (8, F::REPEATS), (9, F::CELL_SPAM)],
            ..sc("99 titles, 98 decoys", decoy99, 37)
        },
        Scenario { decoys: 1, flags: vec![(1, F::SHUFFLED | F::DECOY)], ..sc("shuffled-cell decoy", shuffled_decoy, 2) },
        Scenario {
            episodes: vec![5, 2, 3, 4],
            play_all: 1,
            class: vec![(2, CLASS_EPISODE), (5, CLASS_EPISODE), (6, CLASS_TRAILER)],
            ..sc("TV disc with play all", tv_disc, 1)
        },
        Scenario {
            flags: vec![(3, F::FIRST_PLAY)],
            class: vec![(1, CLASS_EXTRA)],
            ..sc("first play jumps to a non-obvious title", || menu_disc(3), 3)
        },
        Scenario {
            decoys: 2,
            flags: vec![(1, F::CELL_SPAM | F::DECOY), (2, F::ABSURD | F::DECOY)],
            ..sc("zero-length cell spam", spam_disc, 3)
        },
        Scenario {
            decoys: 2,
            length: 112.0,
            flags: vec![(1, F::UNLISTED | F::DECOY), (3, F::UNLISTED | F::DECOY)],
            without: vec![(2, F::UNLISTED)],
            ..sc("titles in the unreadable zone", unreadable_zone, 2)
        },
        Scenario { decoys: 90, length: 112.0, ..sc("five hundred fake program chains", fake_pgcs, 61) },
        Scenario { decoys: 1, flags: vec![(1, F::OVERLAP | F::DECOY)], ..sc("overlapping cells", overlapping_cells, 2) },
        Scenario { decoys: 1, flags: vec![(1, F::HOLLOW | F::DECOY)], ..sc("hollow cells", hollow_cells, 2) },
        Scenario {
            opened: true,
            decoys: 4,
            flags: vec![(1, F::NO_VIDEO | F::DECOY), (5, F::NO_VIDEO)],
            ..sc("fake title sets", fake_title_sets, 3)
        },
        Scenario {
            length: 112.0 + 10.0 / 60.0,
            feature: Some(vec![1]),
            flags: vec![(1, F::ASSEMBLED)],
            class: vec![(2, CLASS_FEATURETTE)],
            ..sc("feature linked together by commands", linked_feature, 1)
        },
        Scenario {
            feature: Some(vec![7, 3, 9, 2]),
            length: 120.0,
            flags: vec![(7, F::ASSEMBLED | F::FIRST_PLAY), (3, F::PART), (9, F::PART), (2, F::PART)],
            class: vec![(3, CLASS_PART), (2, CLASS_PART)],
            decoys: 6,
            ..sc("feature cut into chained titles", chained_titles, 7)
        },
        Scenario {
            play_all: 1,
            episodes: vec![1, 1, 1, 1, 1, 1],
            starts: vec![0.0, 21.6, 43.5, 65.7, 88.2, 111.0],
            ..sc("play all only, a chain per episode", play_all_only, 1)
        },
        Scenario {
            play_all: 1,
            episodes: vec![1, 1, 1, 1],
            starts: vec![0.0, 25.0, 50.0, 75.0],
            ..sc("play all only, one chain", play_all_one_chain, 1)
        },
        Scenario {
            length: 89.0,
            chapters: 4,
            versions: Some(vec!["angle 1 89", "angle 2 90", "angle 3 91"]),
            ..sc("three camera angles", multi_angle, 1)
        },
        Scenario {
            length: 135.0,
            chapters: 3,
            class: vec![(1, CLASS_ALTERNATE), (2, CLASS_TRAILER)],
            versions: Some(vec!["cut 1 120"]),
            ..sc("two cuts sharing cells", two_cuts, 3)
        },
        Scenario { versions: Some(vec!["parental 1-5 100", "parental 6-8 120"]), ..sc("parental block", parental_cuts, 1) },
        Scenario {
            opened: true,
            level: "high",
            flags: vec![(2, F::MENU_PLAY)],
            ..sc("guarded feature behind the Play button", guarded_feature, 2)
        },
        Scenario { chapters: 6, length: 120.0, ..sc("chapter table points nowhere", broken_chapters, 1) },
        Scenario { length: 112.0, ..sc("a longer title with no soundtrack", silent_bait, 2) },
        Scenario {
            episodes: vec![3, 1, 5, 2, 4],
            class: vec![(3, CLASS_EPISODE), (6, CLASS_TRAILER)],
            ..sc("TV disc without play all", tv_no_play_all, 4)
        },
        Scenario { episodes: vec![5, 2, 3, 4], play_all: 1, ..sc("play all of one cell per episode", tv_one_cell_play_all, 1) },
        // Adversarial combinations.
        Scenario {
            feature: Some(vec![1]),
            length: 112.0 + 10.0 / 60.0,
            decoys: 30,
            flags: vec![(1, F::ASSEMBLED)],
            damage: Some(damage_linked),
            ..sc("linked film, forty decoys, a table gone from each copy", linked_among_decoys, 1)
        },
        Scenario {
            opened: true,
            feature: Some(vec![7, 3, 9, 2]),
            length: 120.0,
            decoys: 9,
            flags: vec![(11, F::NO_VIDEO | F::DECOY), (7, F::ASSEMBLED | F::FIRST_PLAY)],
            ..sc("chained film among fake title sets", chained_among_fakes, 7)
        },
        Scenario { episodes: vec![5, 2, 3, 4], play_all: 1, decoys: 40, ..sc("TV disc among sixty decoys", tv_among_decoys, 1) },
        // Decoys of the film's length, beyond what the Go engine looked for.
        Scenario {
            decoys: 9,
            length: 112.0,
            level: "high",
            flags: vec![
                (1, F::SHUFFLED | F::DECOY),
                (2, F::SHUFFLED | F::DECOY),
                (8, F::SHUFFLED | F::DECOY),
                (10, F::SHUFFLED | F::DECOY),
            ],
            ..sc("scrambled-order decoys of the film's length", scrambled_decoys, 6)
        },
        Scenario {
            decoys: 5,
            length: 112.0,
            level: "high",
            class: vec![(7, CLASS_TRAILER), (8, CLASS_FEATURETTE)],
            flags: vec![
                (1, F::OVERLAP | F::DECOY),
                (2, F::OVERLAP | F::DECOY),
                (3, F::CLONE | F::DECOY),
                (5, F::CLONE | F::OUT_OF_RANGE | F::DECOY),
                (6, F::CLONE | F::DECOY),
            ],
            without: vec![(4, F::CLONE | F::OVERLAP | F::OUT_OF_RANGE)],
            ..sc("overlapping and salted decoys of the film's length", overlapping_decoys, 4)
        },
        // Copies that are clean but for the parts they swap stay visible, as another cut: real discs
        // carry same-length variants. Only a second sign makes a copy a decoy.
        Scenario {
            length: 112.0,
            level: "high",
            class: vec![(1, CLASS_ALTERNATE), (12, CLASS_ALTERNATE)],
            flags: vec![(1, F::CLONE), (12, F::CLONE)],
            without: vec![(9, F::CLONE), (1, F::DECOY), (12, F::DECOY)],
            ..sc("same-length copies with cells swapped out", clone_decoys, 9)
        },
        Scenario {
            opened: true,
            length: 112.0,
            level: "high",
            flags: vec![(9, F::MENU_PLAY), (1, F::CLONE)],
            without: vec![(1, F::DECOY)],
            ..sc("the Play button among same-length copies", clone_decoys, 9)
        },
    ]
}

impl Scenario {
    pub(crate) fn run(&self, d: &FxDisc) -> Ranking {
        if self.opened {
            let folder = d.write_folder().unwrap();
            let o = Opened::open(folder.path()).unwrap();
            let r = o.analyze().clone();
            o.close().unwrap();
            r
        } else {
            let mut files = d.files();
            if let Some(f) = self.damage {
                f(&mut files);
            }
            let o = open_fs(files);
            let r = o.disc.analyze(&RankOptions::default());
            let m = o.disc.main_title();
            assert!(m.as_ref().is_some_and(|m| m.number == r.main), "{}: main_title disagrees with the ranking: {m:?}", self.name);
            r
        }
    }

    pub(crate) fn check(&self, r: &Ranking) {
        let fail = |msg: String| -> ! { panic!("{}: {}\n{}", self.name, msg, r.explain()) };
        if r.main != self.main {
            fail(format!("main title {}, want {}", r.main, self.main));
        }
        let main = r.candidate(r.main).unwrap_or_else(|| fail("no main candidate".to_string()));
        if !main.flags.has(Flag::MAIN) || main.reasons.is_empty() || main.evidence.is_empty() {
            fail(format!("main candidate unexplained: {main:?}"));
        }
        match &r.why {
            Some(w) if w.kind == "main" && !w.because.is_empty() && !w.summary.is_empty() && r.confidence > 0.0 && r.confidence < 1.0 => {}
            w => fail(format!("no usable explanation of the pick: {w:?}, confidence {}", r.confidence)),
        }
        if !self.level.is_empty() && r.level != self.level {
            fail(format!("confidence {} ({}), want {}", r.confidence, r.level, self.level));
        }
        if r.decoys.len() < self.decoys {
            fail(format!("{} decoys, want at least {}: {:?}", r.decoys.len(), self.decoys, r.decoys));
        }
        for &(n, want) in &self.class {
            let got = r.candidate(n).map(|c| c.class.clone());
            assert_eq!(got.as_deref(), Some(want), "{}: title {n} class", self.name);
        }
        for &(n, want) in &self.flags {
            let c = r.candidate(n);
            assert!(c.is_some_and(|c| c.flags.has(want)), "{}: title {n} flags {}, want {want}", self.name, flags_of(c));
        }
        for &(n, not) in &self.without {
            let c = r.candidate(n);
            assert!(c.is_some_and(|c| !c.flags.any(not)), "{}: title {n} flags {}, want none of {not}", self.name, flags_of(c));
        }
        let eps: Vec<i64> = r.episodes.iter().map(|e| e.title).collect();
        if eps != self.episodes || r.play_all != self.play_all {
            fail(format!("episodes {:?} with play all {}, want {:?} with {}", eps, r.play_all, self.episodes, self.play_all));
        }
        for (i, want) in self.starts.iter().enumerate() {
            let got = r.episodes[i].start_sec / 60.0;
            if (got - want).abs() > 0.05 {
                fail(format!("episode {} starts at {:.2} min, want {:.2}", i + 1, got, want));
            }
        }
        let feature = match &r.feature {
            Some(f) if !f.segments.is_empty() => f,
            _ => fail("no feature playlist".to_string()),
        };
        if let Some(want) = &self.feature
            && &feature.titles != want
        {
            fail(format!("the feature runs through titles {:?}, want {:?}", feature.titles, want));
        }
        if self.length != 0.0 && (feature.duration / 60.0 - self.length).abs() > 0.05 {
            fail(format!("the feature lasts {:.2} min, want {:.2}", feature.duration / 60.0, self.length));
        }
        if self.chapters != 0 && main.chapters != self.chapters {
            fail(format!("{} chapters, want {}", main.chapters, self.chapters));
        }
        if let Some(want) = &self.versions {
            let got: Vec<String> = r
                .versions
                .iter()
                .map(|v| match v.kind.as_str() {
                    "angle" => format!("angle {} {:.0}", v.angle, v.duration / 60.0),
                    "parental" => format!("parental {}-{} {:.0}", v.levels[0], v.levels[v.levels.len() - 1], v.duration / 60.0),
                    _ => format!("{} {} {:.0}", v.kind, v.title, v.duration / 60.0),
                })
                .collect();
            if got.join("; ") != want.join("; ") {
                fail(format!("versions {:?}, want {:?}", got, want));
            }
        }
        assert!(r.explain().contains("Main title: "), "Explain says nothing");
    }
}

#[test]
fn scenarios_all() {
    for sc in scenarios() {
        sc.check(&sc.run(&(sc.disc)()));
    }
}

/// Names a title by what it plays, not by its number: its title set and the sectors of its cells in
/// order.
fn content_of(r: &Ranking, title: i64) -> String {
    let Some(c) = r.candidate(title) else { return String::new() };
    let Some(s) = c.summary() else { return String::new() };
    let mut b = format!("vts{}", c.vts);
    for tc in &s.cells {
        b.push_str(&format!(" {}-{}", tc.cell.first_sector, tc.cell.last_sector));
    }
    b
}

fn episode_content(r: &Ranking) -> Vec<String> {
    r.episodes.iter().map(|e| format!("{}@{:.0}", content_of(r, e.title), e.start_sec)).collect()
}

/// Gives the titles of a disc new numbers: `perm[i]` is the old index of the title that becomes
/// title i+1. Jumps by title number in first play, menus and post-commands are rewritten to match.
fn renumber(d: &FxDisc, perm: &[usize]) -> FxDisc {
    let mut new_num: BTreeMap<usize, u8> = BTreeMap::new();
    let mut out = d.clone();
    out.titles = perm.iter().map(|&old| d.titles[old]).collect();
    for (i, &old) in perm.iter().enumerate() {
        new_num.insert(old + 1, (i + 1) as u8);
    }
    let fix = |cmds: &[Command]| -> Vec<Command> {
        cmds.iter()
            .map(|&c| {
                let mut c = c;
                if c.0[0] == 0x30 && c.0[1] & 0x0f == 0x02 {
                    c.0[5] = new_num.get(&usize::from(c.0[5])).copied().unwrap_or(0);
                }
                c
            })
            .collect()
    };
    let fix_pgcs = |pgcs: &[FxPgc]| -> Vec<FxPgc> {
        pgcs.iter()
            .map(|p| {
                let mut p = p.clone();
                p.pre = fix(&p.pre);
                p.post = fix(&p.post);
                p.cell_cmds = fix(&p.cell_cmds);
                p.buttons = fix(&p.buttons);
                p
            })
            .collect()
    };
    if let Some(fp) = &d.first_play {
        out.first_play = Some(fix(fp));
    }
    out.menus = fix_pgcs(&d.menus);
    for v in out.vts.iter_mut() {
        v.pgcs = fix_pgcs(&v.pgcs);
        v.menus = fix_pgcs(&v.menus);
    }
    out
}

/// However the titles are numbered, and however many decoys are thrown in, the engine picks the
/// same film, the same episodes and the same feature.
#[test]
fn ranking_invariants() {
    let rounds = 12;
    for sc in scenarios() {
        if sc.opened {
            continue;
        }
        let base = (sc.disc)();
        let r0 = open_fs(base.files()).disc.analyze(&RankOptions::default());
        let want = content_of(&r0, r0.main);
        let want_eps = episode_content(&r0);
        let mut rng = Rng::new(sc.name.len() as u64 * 7919);
        for i in 0..rounds {
            let mut d = base.clone();
            let what;
            if i % 2 == 1 && base.vts.len() == 1 {
                let k = 1 + rng.below(30);
                d = add_decoys(&d, &mut rng, k);
                what = "with decoys added";
            } else {
                what = "renumbered";
            }
            let mut perm: Vec<usize> = (0..d.titles.len()).collect();
            shuffle(&mut perm, &mut rng);
            let d = renumber(&d, &perm);
            let r = open_fs(d.files()).disc.analyze(&RankOptions::default());
            let got = content_of(&r, r.main);
            assert_eq!(got, want, "{}: {what} (round {i}): the pick changed\n{}", sc.name, r.explain());
            let mut got = episode_content(&r);
            if sc.starts.is_empty() {
                // Episodes that are titles keep their viewing order.
                assert_eq!(got, want_eps, "{}: {what} (round {i}): the episodes changed\n{}", sc.name, r.explain());
            } else {
                got.sort();
                let mut w = want_eps.clone();
                w.sort();
                assert_eq!(got, w, "{}: {what} (round {i}): the episodes changed\n{}", sc.name, r.explain());
            }
            let same = match (&r0.feature, &r.feature) {
                (None, None) => true,
                (Some(a), Some(b)) => (a.duration - b.duration).abs() <= 0.5,
                _ => false,
            };
            assert!(same, "{}: {what} (round {i}): the feature changed: {:?}\n{}", sc.name, r.feature, r.explain());
        }
    }
}

// ----------------------------------------------------------------------------------------------
// heuristics_test.go
// ----------------------------------------------------------------------------------------------

#[test]
fn decoy_warning() {
    let r = open_fs(decoy99().files()).disc.analyze(&RankOptions::default());
    let found = r
        .warnings
        .iter()
        .any(|w| w.contains("98 decoy titles") && w.contains("picked title 37 because") && w.contains("Nothing is decrypted"));
    assert!(found, "no decoy warning: {:?}", r.warnings);
}

/// Each decoy pattern of the film's length is picked apart, and the pick says why: which title came
/// second, and what gave the film away.
#[test]
fn same_length_decoys_are_explained() {
    // Copies with cells swapped out: the film is the one the others copy.
    let r = open_fs(clone_decoys().files()).disc.analyze(&RankOptions::default());
    let why = r.why.clone().unwrap();
    assert!(r.main == 9 && why.summary.contains("copies of it with parts swapped out"), "{}", r.explain());
    assert!(
        why.runner_up != 0 && why.runner_up != 9 && why.summary.contains("is a copy of it with parts swapped out"),
        "runner-up {}: {}",
        why.runner_up,
        why.summary
    );
    let ru = r.candidate(why.runner_up).unwrap();
    assert!(ru.flags.has(Flag::CLONE) && !ru.flags.has(Flag::DECOY), "the runner-up {}: {}", ru.title_num, ru.flags);
    assert!(r.decoys.is_empty(), "clean copies aren't decoys: {:?}", r.decoys);
    let c = r.candidate(1).unwrap();
    assert!(c.reasons.iter().any(|x| x.contains("a copy of title 9 with parts swapped out")), "title 1: {:?}", c.reasons);
    assert!(r.candidate(9).unwrap().evidence.iter().any(|e| e.signal == "cloneOriginal"), "{}", r.explain());
    assert!(!r.warnings.iter().any(|w| w.starts_with("Close call")), "{:?}", r.warnings);

    // Scrambled orders: the film is the one that plays forwards.
    let r = open_fs(scrambled_decoys().files()).disc.analyze(&RankOptions::default());
    assert!(r.main == 6, "{}", r.explain());
    assert!(r.why.as_ref().unwrap().summary.contains("plays its cells in order"), "{:?}", r.why);
    for t in [1, 3, 5, 10] {
        let c = r.candidate(t).unwrap();
        assert!(c.reasons.iter().any(|x| x.contains("plays title 6's cells in a scrambled order")), "title {t}: {:?}", c.reasons);
    }

    // Look-alikes with nothing in common: from the index alone nothing tells, and the ranking says
    // so; the menu's Play button does tell.
    let d = lookalike_titles();
    let r = open_fs(d.files()).disc.analyze(&RankOptions::default());
    assert!(r.warnings.iter().any(|w| w.contains("only the disc's own menu can tell")), "{:?}", r.warnings);
    assert!(r.level != "high", "from the index alone a pick among look-alikes is a guess: {} {}", r.confidence, r.level);
    let folder = d.write_folder().unwrap();
    let o = Opened::open(folder.path()).unwrap();
    let r = o.analyze();
    assert!(r.main == 5 && r.menu_play == 5 && r.level == "high", "{}", r.explain());
    let c = r.candidate(5).unwrap();
    assert!(c.flags.has(Flag::MENU_PLAY) && c.evidence.iter().any(|e| e.signal == "menuAmongClones"), "{}", r.explain());
    assert!(r.why.as_ref().unwrap().summary.contains("the menu's Play button starts it"), "{:?}", r.why);
    assert!(!r.warnings.iter().any(|w| w.contains("only the disc's own menu can tell")), "{:?}", r.warnings);
    o.close().unwrap();
}

/// Three real variants of the film that differ only in their credits, two sharing theirs: the one
/// with credits of its own looks like a copy, and still nothing is hidden. The pick is the film and
/// every variant can be played from the guide.
#[test]
fn credit_variants_stay_visible() {
    let folder = credit_variants().write_folder().unwrap();
    let o = Opened::open(folder.path()).unwrap();
    let r = o.analyze().clone();
    assert!(r.main == 2 || r.main == 3, "{}", r.explain());
    assert!(r.decoys.is_empty(), "decoys {:?}\n{}", r.decoys, r.explain());
    let c = r.candidate(1).unwrap();
    assert!(c.flags.has(Flag::CLONE) && !c.flags.has(Flag::DECOY) && c.class != CLASS_DECOY, "title 1: {} {}", c.flags, c.class);
    let g = crate::player::guide(&o);
    assert_eq!(g.feature.as_ref().map(|f| f.title), Some(r.main));
    assert_eq!(g.hidden, 0, "nothing is hidden: {g:?}");
    for t in [1, 2, 3].into_iter().filter(|&t| t != r.main) {
        assert!(g.others.iter().chain(g.versions.iter()).any(|x| x.title == t), "title {t} can't be played from the guide: {g:?}");
    }
    o.close().unwrap();
}

/// The menu's default button plays title 3: only an opened disc can see it, from the NAV pack of the
/// menu VOB. The IFOs alone still pick title 1.
#[test]
fn menu_play_button() {
    let mut d = menu_disc(0);
    d.menus = vec![FxPgc { menu: 3, buttons: vec![jump_tt(3)], ..Default::default() }];
    let folder = d.write_folder().unwrap();
    let o = Opened::open(folder.path()).unwrap();
    let m = o.disc.main_title();
    assert!(m.as_ref().is_some_and(|m| m.number == 1), "from the IFOs alone the longest clean title wins: {m:?}");
    let r = o.analyze();
    assert!(r.menu_play == 3 && r.main == 3, "menu play {}, main {}\n{}", r.menu_play, r.main, r.explain());
    let c = r.candidate(3).unwrap();
    assert!(c.flags.has(Flag::MENU_PLAY | Flag::MENU_TARGET), "flags {}", c.flags);
    assert!(r.buttons_read && r.level == "high", "buttons read {}, confidence {} {}", r.buttons_read, r.confidence, r.level);
    // Titles 1 and 2 are on the disc, and nothing leads to them.
    for n in [1, 2] {
        let c = r.candidate(n);
        assert!(c.is_some_and(|c| c.flags.has(Flag::UNREACHABLE)), "title {n} flags {}, want unreachable", flags_of(c));
    }
    o.close().unwrap();
}

#[test]
fn corrupt_ifo_good_bup() {
    let good = simple_movie();
    let mut bad = simple_movie();
    // The IFO parses, but the feature's cells point far outside the VOB.
    bad.vts[0].pgcs[0].cells = cells_at(900000, 30, 4.0 * MIN_, 1000);
    let mut files = good.files();
    files.insert(VTS_IFO.to_string(), encode_vts(&bad.vts[0]));
    let o = open_fs(files.clone());
    let rep = o.disc.ifo_reports.iter().find(|x| x.vts == 1).cloned().unwrap_or_default();
    assert!(rep.used == "BUP" && rep.mismatch, "report {rep:?}");
    let r = o.disc.analyze(&RankOptions::default());
    assert!(
        r.main == 1 && r.candidates[0].flags.any(Flag::FROM_BACKUP) && !r.candidates[0].flags.any(Flag::OUT_OF_RANGE),
        "main {} {}\n{}",
        r.main,
        r.candidates[0].flags,
        r.explain()
    );
    // A wrecked header: only the backup parses.
    files.insert(VTS_IFO.to_string(), vec![0u8; 4096]);
    let o = open_fs(files);
    let m = o.disc.main_title();
    assert!(m.as_ref().is_some_and(|m| m.number == 1 && m.duration == 30.0 * 4.0 * MIN_), "main from the backup: {m:?}");
    // Identical copies: the IFO, no mismatch.
    let o = open_fs(good.files());
    for x in &o.disc.ifo_reports {
        assert!(x.used == "IFO" && !x.mismatch, "clean disc report {x:?}");
    }
}

#[test]
fn looping_chain_and_bad_chapters() {
    use crate::ifo::{Cell, PGC, PGCEntry, TitleSearch, VMG, VTS};
    let cell = |a: u32, b: u32, d: f64| Cell { first_sector: a, last_sector: b, duration: d, ..Default::default() };
    let v = VTS {
        title_vob_sectors: 100000,
        pgcs: vec![
            PGCEntry {
                entry: true,
                title_number: 1,
                pgc: Some(Arc::new(PGC { next_pgcn: 2, cells: vec![cell(0, 999, 3000.0)], ..Default::default() })),
                ..Default::default()
            },
            PGCEntry {
                pgc: Some(Arc::new(PGC { next_pgcn: 1, cells: vec![cell(1000, 1999, 3000.0)], ..Default::default() })),
                ..Default::default()
            },
            PGCEntry {
                entry: true,
                title_number: 2,
                pgc: Some(Arc::new(PGC { cells: vec![cell(5000, 9999, 5400.0)], ..Default::default() })),
                ..Default::default()
            },
        ],
        ptt: vec![vec![PTT { pgcn: 1, pgn: 1 }, PTT { pgcn: 9, pgn: 1 }], vec![PTT { pgcn: 3, pgn: 1 }]],
        ..Default::default()
    };
    let d = Disc {
        vmg: Some(VMG {
            titles: vec![
                TitleSearch { number: 1, vts: 1, vts_title: 1, ..Default::default() },
                TitleSearch { number: 2, vts: 1, vts_title: 2, ..Default::default() },
            ],
            ..Default::default()
        }),
        vts: [(1, v)].into_iter().collect(),
        ..Default::default()
    };
    let r = d.analyze(&RankOptions::default());
    let c = r.candidate(1).unwrap();
    assert!(
        c.flags.has(Flag::LOOP | Flag::BAD_CHAPTERS) && c.class == CLASS_DECOY && r.main == 2,
        "main {}, title 1 {} {}\n{}",
        r.main,
        c.class,
        c.flags,
        r.explain()
    );
}

#[test]
fn flag_json() {
    let c = Candidate { title_num: 1, flags: Flag::MAIN | Flag::DECOY, ..Default::default() };
    let b = serde_json::to_string(&c).unwrap();
    assert!(b.contains(r#""flags":["main","decoy"]"#), "{b}");
    let back: Candidate = serde_json::from_str(&b).unwrap();
    assert_eq!(back.flags, Flag::MAIN | Flag::DECOY);
    // Unknown names are ignored.
    let f: Flag = serde_json::from_str(r#"["main","nonsense"]"#).unwrap();
    assert_eq!(f, Flag::MAIN);
}

#[test]
fn rank_empty() {
    let d = Disc { vmg: Some(Default::default()), ..Default::default() };
    assert!(d.main_title().is_none() && d.rank_titles().is_empty() && d.episodes().is_empty(), "an empty disc has no main title");
    assert!(Disc::default().analyze(&RankOptions::default()).candidates.is_empty(), "candidates from nothing");
}

/// Reads whatever the index files say: no input may crash it or keep it from coming back (the seeds
/// of Go's FuzzRankTitles).
fn rank_titles_body(vmg_b: &[u8], vts_b: &[u8]) {
    let Ok(vmg) = parse_vmg(vmg_b) else { return };
    let mut d = Disc { vmg: Some(vmg), ..Default::default() };
    if let Ok(v) = parse_vts(vts_b, 1) {
        d.vts.insert(1, v);
        let mut cp = vts_b.to_vec();
        if cp.len() > 0x10 {
            cp[0x0c..0x10].copy_from_slice(&0u32.to_be_bytes()); // also with no VOB size
        }
        if let Ok(v2) = parse_vts(&cp, 2) {
            d.vts.insert(2, v2);
        }
    }
    let opt =
        RankOptions { menu_play: 1, menu_targets: vec![1, 2, 99], file_sectors: [(1, 10u32)].into_iter().collect(), ..Default::default() };
    let r = d.analyze(&opt);
    let _ = r.explain();
    let _ = d.main_title();
    let _ = d.episodes();
    assert!(r.candidates.is_empty() || r.candidate(r.main).is_some(), "main title not among the candidates");
}

#[test]
fn fuzz_rank_titles() {
    for d in [simple_movie(), shuffled_decoy(), tv_disc(), menu_disc(3), spam_disc()] {
        let m = d.files();
        rank_titles_body(&m["VIDEO_TS/VIDEO_TS.IFO"], &m[VTS_IFO]);
    }
    rank_titles_body(&hand_vmg(), &hand_vts(&[[2, 1, 1 << 2 | 1], [1, 2, 3 << 2 | 1]]));
    // Scratched copies of the same, through the same body.
    let mut rng = Rng::new(5);
    for d in seed_discs_all() {
        let (vmg, vts) = (encode_vmg(&d), encode_vts(&d.vts[0]));
        for _ in 0..4 {
            let (mut a, mut b) = (vmg.clone(), vts.clone());
            for _ in 0..8 {
                let k = rng.below(a.len());
                a[k] ^= 1 << rng.below(8);
                let k = rng.below(b.len());
                b[k] ^= 1 << rng.below(8);
            }
            rank_titles_body(&a, &b);
        }
    }
}

// ----------------------------------------------------------------------------------------------
// ifo_test.go
// ----------------------------------------------------------------------------------------------

#[test]
fn main_title_skips_decoys() {
    // Title 1 is the feature: cells 0..3 in disc order. Title 2 is a decoy that plays the same cells
    // backwards and repeats them; title 3 points past the end of the title VOB.
    let cells = |order: &[u32]| -> Arc<PGC> {
        let mut p = PGC::default();
        for &c in order {
            p.cells.push(Cell { first_sector: c * 1000, last_sector: c * 1000 + 999, duration: 600.0, ..Default::default() });
        }
        Arc::new(p)
    };
    let v = VTS {
        number: 1,
        title_vob_sectors: 4000,
        pgcs: vec![
            PGCEntry { entry: true, title_number: 1, pgc: Some(cells(&[0, 1, 2, 3])), ..Default::default() },
            PGCEntry { entry: true, title_number: 2, pgc: Some(cells(&[3, 2, 1, 0, 3, 2])), ..Default::default() },
            PGCEntry { entry: true, title_number: 3, pgc: Some(cells(&[7, 8, 9, 10, 11, 12])), ..Default::default() },
        ],
        ptt: vec![vec![PTT { pgcn: 1, pgn: 1 }], vec![PTT { pgcn: 2, pgn: 1 }], vec![PTT { pgcn: 3, pgn: 1 }]],
        ..Default::default()
    };
    let titles = (1..=3).map(|n| TitleSearch { number: n, vts: 1, vts_title: n, ..Default::default() }).collect();
    let d = Disc { vmg: Some(VMG { titles, ..Default::default() }), vts: [(1, v)].into_iter().collect(), ..Default::default() };
    let m = d.main_title();
    assert!(m.as_ref().is_some_and(|m| m.number == 1), "main title: {m:?}");
}

// ----------------------------------------------------------------------------------------------
// retail_test.go
// ----------------------------------------------------------------------------------------------

/// A film, and four titles of ten to twenty-three cells of about half a second each, which the menus
/// jump to: frame-by-frame animations, as a menu's transitions and games are authored.
fn animated_shorts() -> FxDisc {
    let mut pgcs = vec![pgc(1, cells_at(0, 21, 253.0, 1500))];
    let mut at = 40000u32;
    for (i, n) in [23usize, 10, 23, 10].into_iter().enumerate() {
        pgcs.push(pgc(i as i64 + 2, cells_at(at, n, 0.5, 20)));
        at += 1000;
    }
    let mut d = one_vts(5, 50000, 2, pgcs);
    d.first_play = Some(vec![jump_tt(1)]);
    d
}

/// An animation of very short cells is not cell spam, and a disc with some is not called
/// copy-protected.
#[test]
fn short_animations_are_not_decoys() {
    let r = open_fs(animated_shorts().files()).disc.analyze(&RankOptions::default());
    assert!(r.main == 1 && r.decoys.is_empty(), "main {} with decoys {:?}, want title 1 and none\n{}", r.main, r.decoys, r.explain());
    for n in 2..=5 {
        let c = r.candidate(n);
        assert!(c.is_some_and(|c| !c.flags.any(Flag::CELL_SPAM | Flag::DECOY)), "title {n}: {}", flags_of(c));
    }
    for w in &r.warnings {
        assert!(!w.contains("decoy") && !w.contains("protection"), "warned: {w}");
    }
    // Spam is still spam: cells of no length, or short cells padding a long title.
    let sp = open_fs(spam_disc().files()).disc.analyze(&RankOptions::default());
    let c = sp.candidate(1);
    assert!(c.is_some_and(|c| c.flags.has(Flag::CELL_SPAM | Flag::DECOY)), "the padded title is no longer spam: {}", flags_of(c));
}

/// A film of an hour and a half and four featurettes of nine to eleven minutes, each in a title set
/// of its own.
fn film_with_featurettes() -> FxDisc {
    let mut d = FxDisc { first_play: Some(vec![jump_tt(1)]), ..Default::default() };
    let mut add = |cells: Vec<FxCell>, sectors: u32| {
        d.vts.push(FxVts { title_sectors: sectors, audio: 1, pgcs: vec![pgc(1, cells)], ..Default::default() });
        let n = d.vts.len() as i64;
        d.titles.push(FxTitle { vts: n, vts_title: 1 });
    };
    add(cells_at(0, 19, 281.0, 2000), 40000);
    for sec in [641.0, 595.0, 564.0, 536.0] {
        add(cells_at(0, 4, sec / 4.0, 1500), 7000);
    }
    d
}

/// Featurettes of about one length beside a film are extras, not a TV disc's episodes; the same
/// titles without the film still are episodes.
#[test]
fn featurettes_beside_a_film_are_not_episodes() {
    let mut d = film_with_featurettes();
    let r = open_fs(d.files()).disc.analyze(&RankOptions::default());
    assert!(
        r.main == 1 && r.episodes.is_empty() && r.play_all == 0,
        "main {}, episodes {:?}, play all {}: want the film and no episodes\n{}",
        r.main,
        r.episodes,
        r.play_all,
        r.explain()
    );
    for w in &r.warnings {
        assert!(!w.contains("TV disc"), "warned: {w}");
    }
    for n in 2..=5 {
        let c = r.candidate(n);
        assert!(c.is_some_and(|c| !c.flags.has(Flag::EPISODE) && c.class != CLASS_EPISODE), "title {n} is called an episode: {c:?}");
    }
    d.vts.remove(0);
    d.titles.truncate(4);
    d.first_play = None;
    let tv = open_fs(d.files()).disc.analyze(&RankOptions::default());
    assert_eq!(tv.episodes.len(), 4, "without the film, {} episodes, want 4\n{}", tv.episodes.len(), tv.explain());
}

// ----------------------------------------------------------------------------------------------
// bench_test.go
// ----------------------------------------------------------------------------------------------

/// Opening the worst disc there is must stay quick and small on a small machine: 99 titles,
/// thousands of program chains, every one a decoy but one, with commands that send a dry run round
/// in circles. (The bytes allocated are bounded by `tests/memory_budget.rs`, which counts them; the time guard
/// stays.)
#[test]
fn stress_disc_is_bounded() {
    let d = stress_disc(30);
    let files = d.files();
    let start = Instant::now();
    let o = open_fs(files);
    let opened = start.elapsed();
    let r = o.disc.analyze(&RankOptions::default());
    let took = start.elapsed();
    assert_eq!(o.disc.vts[&1].pgcs.len(), 98 * 30 + 1, "program chains");
    assert!(r.main == 42 && r.decoys.len() == 98, "main {}, {} decoys\n{}", r.main, r.decoys.len(), r.explain());
    eprintln!("opened in {opened:?}, ranked in {:?}", took - opened);
    // The time is only a guard against the analysis going quadratic. A debug build on a busy
    // machine is slow.
    let limit = Duration::from_secs(120);
    assert!(took < limit, "opening and ranking took {took:?}");
    // Nearly three times the chains: the work is bounded by budgets, not by what the disc claims,
    // so the answer still comes, and is the same.
    let big = stress_disc(80).files();
    let start = Instant::now();
    let ob = open_fs(big);
    let rb = ob.disc.analyze(&RankOptions::default());
    let took = start.elapsed();
    assert!(
        took < 4 * limit && rb.main == 42 && rb.decoys.len() == 98,
        "7841 chains: {took:?}, main {}, {} decoys",
        rb.main,
        rb.decoys.len()
    );
}

/// What the analysis may spend is fixed, whatever the disc holds: a disc whose every title walks a
/// chapter table of thousands of entries at every cell runs the dry runs out of fuel, and is ranked
/// from its tables.
#[test]
fn dry_runs_are_bounded() {
    let cells: Vec<FxCell> = (0..250u32).map(|i| FxCell { first: i * 100, last: i * 100 + 99, dur: 30.0, ..Default::default() }).collect();
    let mut pgcs: Vec<FxPgc> = Vec::new();
    let mut ptt: BTreeMap<i64, Vec<PTT>> = BTreeMap::new();
    for t in 1..=99i64 {
        let first = pgcs.len() as i64 + 1;
        for k in 0..8i64 {
            let mut p = FxPgc { cells: cells.clone(), pre: vec![set_gprm(1, k)], next: pgcs.len() as i64 + 2, ..Default::default() };
            if k == 0 {
                p.title = t;
            }
            if k == 7 {
                p.next = 0;
            }
            pgcs.push(p);
            for pg in 1..=250 {
                ptt.entry(t).or_default().push(PTT { pgcn: first + k, pgn: pg });
            }
        }
    }
    let d = FxDisc {
        titles: titles_for(1, 99),
        vts: vec![FxVts { title_sectors: 30000, audio: 1, pgcs, ptt, no_tmap: true, ..Default::default() }],
        ..Default::default()
    };
    let o = open_fs(d.files());
    let opt = RankOptions::default();
    let mut a = Analysis {
        disc: &o.disc,
        d: &o.disc,
        opt: &opt,
        w: DEFAULT_WEIGHTS,
        r: Ranking::default(),
        fuel: Arc::new(AtomicI64::new(ANALYSIS_FUEL)),
        work: ANALYSIS_WORK,
        vts: Default::default(),
        feats: Vec::new(),
        by_title: Default::default(),
        reach: Default::default(),
        clean: Default::default(),
    };
    for t in &o.disc.vmg.as_ref().unwrap().titles {
        let (f, _) = a.title(t.number).unwrap_or_else(|| panic!("title {}: none", t.number));
        assert_eq!(
            f.ts.cells.len(),
            2000,
            "title {}: {} cells by {}, fuel {}",
            t.number,
            f.ts.cells.len(),
            f.ts.path,
            a.fuel.load(Ordering::Relaxed)
        );
    }
    let left = a.fuel.load(Ordering::Relaxed);
    assert!(left <= 0, "{left} of {ANALYSIS_FUEL} fuel left: the walk through the chapter table isn't charged");
    let r = o.disc.analyze(&RankOptions::default());
    assert!(r.main != 0 && r.candidates.len() == 99, "main {} of {}", r.main, r.candidates.len());
}

/// Go's BenchmarkOpenStressDisc, BenchmarkAnalyzeStressDisc, BenchmarkAnalyzeMovie and
/// BenchmarkAnalyzeDecoy99: run once each, timed, with `cargo test -- --ignored`.
#[test]
#[ignore = "benchmark"]
fn bench_analyze() {
    let time = |what: &str, f: &mut dyn FnMut()| {
        let t = Instant::now();
        for _ in 0..5 {
            f();
        }
        eprintln!("{what}: {:?} per run", t.elapsed() / 5);
    };
    let stress = stress_disc(30).files();
    time("open stress disc", &mut || {
        let _ = open_fs(stress.clone());
    });
    let o = open_fs(stress);
    time("analyze stress disc", &mut || assert_eq!(o.disc.analyze(&RankOptions::default()).main, 42));
    let o = open_fs(simple_movie().files());
    time("analyze movie", &mut || {
        let _ = o.disc.analyze(&RankOptions::default());
    });
    let o = open_fs(decoy99().files());
    time("analyze decoy99", &mut || {
        let _ = o.disc.analyze(&RankOptions::default());
    });
}

// ----------------------------------------------------------------------------------------------
// export_synth_test.go
// ----------------------------------------------------------------------------------------------

/// The scenarios written out: a plain disc, and the obfuscated ones a caller most needs to get
/// right.
const EXPORTED: [(&str, &str); 5] = [
    ("simple movie", "simple"),
    ("play all only, a chain per episode", "playall"),
    ("two cuts sharing cells", "cuts"),
    ("linked film, forty decoys, a table gone from each copy", "linked-decoys-damaged"),
    ("chained film among fake title sets", "chained-fakes"),
];

#[test]
fn export_synthetic_discs() {
    let Some(out) = std::env::var_os(ENV_SYNTH_OUT) else {
        eprintln!("set {ENV_SYNTH_OUT} to a folder to write the synthetic discs there");
        return;
    };
    export_discs(&std::path::PathBuf::from(out), None);
}

/// Writes the exported scenario discs (all, or those whose folder name is listed) to `out`, with
/// `expected.json`, and says what it wrote.
pub(crate) fn export_discs(out: &std::path::Path, only: Option<&[&str]>) -> Vec<SynthDisc> {
    std::fs::create_dir_all(out).unwrap();
    let mut list: Vec<SynthDisc> = Vec::new();
    let verify = |sc: &Scenario, path: &std::path::Path| -> i64 {
        let o = Opened::open(path).unwrap_or_else(|e| panic!("{}: {e}", sc.name));
        sc.check(o.analyze());
        let n = o.disc.vmg.as_ref().map_or(0, |v| v.titles.len() as i64);
        o.close().unwrap();
        n
    };
    for sc in scenarios() {
        let Some(&(_, slug)) = EXPORTED.iter().find(|(n, _)| *n == sc.name) else { continue };
        if only.is_some_and(|o| !o.iter().any(|x| slug.starts_with(x))) {
            continue;
        }
        let d = (sc.disc)();
        let dir = out.join(slug);
        let _ = std::fs::remove_dir_all(&dir);
        d.write_folder_at(&dir).unwrap();
        if let Some(damage) = sc.damage {
            let mut files = d.files();
            damage(&mut files);
            for (name, data) in files {
                std::fs::write(dir.join(&name), data).unwrap();
            }
        }
        let mut entry = SynthDisc {
            name: sc.name.to_string(),
            path: slug.to_string(),
            main: sc.main,
            feature: sc.feature.clone().unwrap_or_default(),
            feature_sec: sc.length * 60.0,
            chapters: sc.chapters,
            episodes: sc.episodes.clone(),
            play_all: sc.play_all,
            min_decoys: sc.decoys as i64,
            versions: sc.versions.as_ref().map(|v| v.iter().map(|s| s.to_string()).collect()).unwrap_or_default(),
            ..Default::default()
        };
        entry.episode_starts = sc.starts.iter().map(|s| s * 60.0).collect();
        entry.titles = verify(&sc, &dir);
        list.push(entry.clone());
        if slug.starts_with("chained") && sc.damage.is_none() {
            // The same disc as a pressed disc's image: UDF and ISO 9660 together.
            let img = out.join(format!("{slug}.iso"));
            d.write_image_at(ImageOptions { udf: true, iso: true, ..Default::default() }, &img).unwrap();
            let mut image = entry;
            image.name = format!("{}, as an image", sc.name);
            image.path = format!("{slug}.iso");
            image.image = true;
            verify(&sc, &img);
            list.push(image);
        }
    }
    assert!(only.is_some() || list.len() >= EXPORTED.len(), "{} of {} scenarios were found by name", list.len(), EXPORTED.len());
    let mut b = serde_json::to_string_pretty(&list).unwrap();
    b.push('\n');
    std::fs::write(out.join("expected.json"), b).unwrap();
    list
}

// ----------------------------------------------------------------------------------------------
// Reach and the dry runs: what the Go fuzzers FuzzVM and FuzzVOB reach into this file's code.
// ----------------------------------------------------------------------------------------------

#[test]
fn fuzz_vm_reach_and_falls_through() {
    let mut rng = Rng::new(17);
    for round in 0..200 {
        let n = 1 + rng.below(12);
        let cmds: Vec<Command> = (0..n)
            .map(|_| {
                let mut c = [0u8; 8];
                for b in c.iter_mut() {
                    *b = rng.below(256) as u8;
                }
                Command(c)
            })
            .collect();
        let _ = crate::reach::falls_through(&cmds);
        let d = Disc {
            vmg: Some(VMG {
                first_play: Some(PGC { pre: cmds.clone(), post: cmds.clone(), ..Default::default() }),
                titles: vec![TitleSearch { number: 1, vts: 1, vts_title: 1, ..Default::default() }],
                ..Default::default()
            }),
            ..Default::default()
        };
        let r = d.reachable(&[ButtonCommand { domain: Domain::Vmgm, pgcn: 1, cmd: cmds[0], ..Default::default() }]);
        assert!(r.complete || round > 0);
    }
    // A real disc: first play jumps to the menu, whose button jumps to a title.
    let mut d = menu_disc(0);
    d.menus = vec![FxPgc { menu: 3, buttons: vec![jump_tt(3)], ..Default::default() }];
    let o = open_fs(d.files());
    let r = o.disc.reachable(&[]);
    assert!(r.complete && r.depth.is_empty(), "without the buttons nothing leads to a title: {r:?}");
    let b = ButtonCommand { domain: Domain::Vmgm, vts: 0, unit: 0, pgcn: 1, cmd: jump_tt(3) };
    let r = o.disc.reachable(&[b]);
    assert!(r.depth.contains_key(&3) && r.direct.get(&3) == Some(&1), "{r:?}");
    let j = serde_json::to_string(&b).unwrap();
    assert_eq!(j, r#"{"domain":1,"vts":0,"unit":0,"pgcn":1,"cmd":[48,2,0,0,0,3,0,0]}"#);
    assert_eq!(serde_json::from_str::<ButtonCommand>(&j).unwrap(), b);
}

#[test]
fn fmt_dur_and_floats_match_go() {
    assert_eq!(fmt_dur(0.0), "0:00:00");
    assert_eq!(fmt_dur(5415.4), "1:30:15");
    assert_eq!(fmt_dur(5415.5), "1:30:16");
    assert_eq!(fmt_dur(-3.0), "0:00:00");
    assert_eq!(fmt_dur(f64::NAN), "0:00:00");
    assert_eq!(fmt_dur(f64::INFINITY), "0:00:00");
    // %+.1f, %.0f and %.1f the way Go prints them (ties to even on the exact binary value).
    let mut c = Candidate::default();
    c.add("a", 3.0, Flag::NONE, "x".to_string());
    c.add("b", -0.04, Flag::NONE, "y".to_string());
    c.add("c", 0.0, Flag::NONE, "z".to_string());
    assert_eq!(c.reasons, vec!["+3.0 x", "-0.0 y", "z"]);
    assert_eq!(format!("{:.0} {:.0} {:.0}", 0.5, 1.5, 2.5), "0 2 2");
    assert_eq!(format!("{:.1} {:.1}", 0.25, 0.35), "0.2 0.3");
    assert_eq!(round1(2.25), 2.3);
    assert_eq!(plural_word(1, "command", "commands"), "1 command");
    assert_eq!(plural_noun(2, "title", "titles"), "titles");
}
