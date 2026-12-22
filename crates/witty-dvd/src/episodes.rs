// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! Episodes, versions, the feature's playlist, the decision with its confidence, the warnings and
//! the words of `Ranking::explain` (Go: `episodes.go`).

use std::collections::{HashMap, HashSet};
use std::fmt::Write;

use serde::{Deserialize, Serialize};

use crate::consistency::{bad_range, plural_word};
use crate::heuristics::*;
use crate::open::{TitleCell, TitleSummary};
use crate::paths::{ABSURD_CELL_SEC, played_title};
use crate::vm::RegisterOptions;

fn is_zero_i(n: &i64) -> bool {
    *n == 0
}

fn is_zero_f(n: &f64) -> bool {
    *n == 0.0
}

/// The most versions of a film that are listed.
const MAX_VERSIONS: usize = 16;
/// The shortest stretch of a play-all title that counts as something of its own; shorter ones (a
/// recap, a card between episodes) go with the episode they come before.
pub const MIN_SEGMENT_SEC: f64 = 90.0;

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Segment {
    pub(crate) start: f64,
    pub(crate) dur: f64,
    pub(crate) pgc: i64,
}

/// Cuts a title where `key` changes from one cell to the next, and folds the short pieces into
/// their neighbours.
pub(crate) fn segments(ts: &TitleSummary, key: impl Fn(&TitleCell) -> i64) -> Vec<Segment> {
    let mut raw: Vec<Segment> = Vec::new();
    let mut prev: i64 = -1;
    for (i, tc) in ts.cells.iter().enumerate() {
        let dur = if i + 1 < ts.cells.len() { ts.cells[i + 1].start - tc.start } else { ts.duration - tc.start };
        let k = key(tc);
        if k != prev || raw.is_empty() {
            raw.push(Segment { start: tc.start, dur: 0.0, pgc: tc.pgcn });
            prev = k;
        }
        if let Some(last) = raw.last_mut() {
            last.dur += dur;
        }
    }
    let mut out: Vec<Segment> = Vec::new();
    let mut carry: Option<Segment> = None;
    for mut s in raw {
        if let Some(c) = carry.take() {
            s = Segment { start: c.start, dur: s.dur + c.dur, pgc: c.pgc };
        }
        if s.dur < MIN_SEGMENT_SEC {
            carry = Some(s);
            continue;
        }
        out.push(s);
    }
    if let Some(c) = carry
        && let Some(last) = out.last_mut()
    {
        last.dur += c.dur;
    }
    out
}

pub(crate) fn even_episodes(segs: &[Segment]) -> bool {
    if segs.len() < 3 {
        return false;
    }
    let ds: Vec<f64> = segs.iter().map(|s| s.dur).collect();
    episode_like(&ds)
}

impl<'a> Analysis<'a> {
    fn dur(&self, fi: usize) -> f64 {
        self.cand(fi).duration
    }

    fn shared_of(&mut self, x: usize, y: usize) -> u64 {
        shared(&mut self.work, &self.feats[x], &self.feats[y]).0
    }

    /// Finds a TV disc's episodes: several clean titles of about the same length (within 15% of
    /// their median), and optionally one "play all" title that plays their video one after another.
    /// A disc whose episodes have no titles of their own, only a play-all title, has that title
    /// split (see `split_episodes`).
    pub(crate) fn detect_episodes(&mut self) {
        let mut pool: Vec<usize> = Vec::new();
        for fi in 0..self.feats.len() {
            let f = &self.feats[fi];
            let c = self.cand(fi);
            if self.is_decoy(fi) || c.flags.any(Flag::DUPLICATE | Flag::PART) || f.seq.is_empty() || f.sectors == 0 {
                continue;
            }
            // An episode is authored video: it plays forwards and plays nothing twice.
            if f.back > 0 || f.repeat > 0.02 {
                continue;
            }
            if c.duration < MIN_EPISODE_SEC || c.duration > MAX_EPISODE_SEC {
                continue;
            }
            pool.push(fi);
        }
        pool.sort_by(|&x, &y| cmp_f(self.dur(x), self.dur(y)));
        // The largest window of titles within +-15% of its median.
        let mut best: Vec<usize> = Vec::new();
        for i in 0..pool.len() {
            for j in ((i + 1)..=pool.len()).rev() {
                let g = &pool[i..j];
                if g.len() <= best.len() {
                    break;
                }
                let med = self.dur(g[g.len() / 2]);
                if self.dur(g[0]) >= med * (1.0 - EPISODE_TOLERANT) && self.dur(g[g.len() - 1]) <= med * (1.0 + EPISODE_TOLERANT) {
                    best = g.to_vec();
                    break;
                }
            }
        }
        // Titles that share most of their video are cuts of one thing, not episodes. Lower title
        // numbers are kept.
        best.sort_by_key(|&fi| self.feats[fi].title);
        let mut eps: Vec<usize> = Vec::new();
        for &fi in &best {
            let mut dup = false;
            for &e in &eps {
                let ov = self.shared_of(fi, e);
                if ov * 2 > self.feats[fi].sectors.min(self.feats[e].sectors) {
                    dup = true;
                    break;
                }
            }
            if !dup {
                eps.push(fi);
            }
        }
        // A play-all title holds (nearly) all the video of every episode and lasts about as long as
        // all of them together.
        let mut play_all: Option<usize> = None;
        if eps.len() >= 2 {
            let sum: f64 = eps.iter().map(|&e| self.dur(e)).sum();
            let inn: HashSet<usize> = eps.iter().copied().collect();
            for fi in 0..self.feats.len() {
                if inn.contains(&fi)
                    || self.is_decoy(fi)
                    || self.feats[fi].seq.is_empty()
                    || self.dur(fi) < sum * (1.0 - EPISODE_TOLERANT)
                    || self.dur(fi) > sum * (1.0 + EPISODE_TOLERANT)
                {
                    continue;
                }
                let mut covers = true;
                for &e in &eps {
                    let ov = self.shared_of(e, fi);
                    if self.feats[e].vts != self.feats[fi].vts || ov * 10 < self.feats[e].sectors * 9 {
                        covers = false;
                        break;
                    }
                }
                if covers {
                    play_all = Some(fi);
                    break;
                }
            }
        }
        if eps.len() < 2 || (play_all.is_none() && eps.len() < 3) {
            self.split_episodes(); // two titles of a length are no TV disc
            return;
        }
        // A film's disc often has a few featurettes of about the same length. They are extras, not
        // episodes, when a title that isn't their play-all is a film beside them: longer than all of
        // them together, and at least three times the longest.
        if play_all.is_none() {
            let sum: f64 = eps.iter().map(|&e| self.dur(e)).sum();
            let longest = eps.iter().fold(0.0f64, |m, &e| m.max(self.dur(e)));
            let inn: HashSet<usize> = eps.iter().copied().collect();
            for fi in 0..self.feats.len() {
                let f = &self.feats[fi];
                if inn.contains(&fi)
                    || self.is_decoy(fi)
                    || self.cand(fi).flags.any(Flag::DUPLICATE | Flag::PART)
                    || f.back > 0
                    || f.repeat > 0.02
                {
                    continue;
                }
                let d = self.cand(fi).distinct;
                if d >= MIN_FEATURE_SEC && d > sum && d >= 3.0 * longest {
                    return;
                }
            }
        }
        // Viewing order: where each episode starts inside the play-all title, else disc order
        // (title set, first sector), else title number.
        let mut pos: HashMap<usize, f64> = HashMap::new();
        if let Some(pa) = play_all {
            for &e in &eps {
                let p = self.feats[pa].start_of(self.feats[e].seq[0].first).unwrap_or(0.0);
                pos.insert(e, p);
            }
        }
        eps.sort_by(|&x, &y| {
            let (fx, fy) = (&self.feats[x], &self.feats[y]);
            if play_all.is_some() && pos[&x] != pos[&y] {
                return cmp_f(pos[&x], pos[&y]);
            }
            fx.vts.cmp(&fy.vts).then(fx.seq[0].first.cmp(&fy.seq[0].first)).then(fx.title.cmp(&fy.title))
        });
        let n = eps.len();
        for (i, &e) in eps.iter().enumerate() {
            let c = self.cand_mut(e);
            c.add("episode", 0.0, Flag::EPISODE, format!("episode {} of {}: a run of titles of about the same length", i + 1, n));
            let ep = Episode {
                index: i as i64 + 1,
                title: c.title_num,
                vts: c.vts,
                pgc: c.pgc,
                duration: c.duration,
                start_sec: 0.0,
                first_chapter: 1,
                source: "titles".to_string(),
            };
            self.r.episodes.push(ep);
        }
        if let Some(pa) = play_all {
            self.r.play_all = self.feats[pa].title;
            self.cand_mut(pa).add("playAll", 0.0, Flag::PLAY_ALL, format!("plays the {n} episodes one after another"));
        }
    }

    /// Looks for a play-all title that is the only way to its episodes: one long title made of three
    /// or more stretches of an episode's length, each a program chain of its own or a VOB of its
    /// own. A film is one chain and, but for the odd logo, one VOB, so it doesn't split.
    fn split_episodes(&mut self) {
        let mut i = 0;
        while i < self.r.candidates.len() && i < 3 {
            let title = self.r.candidates[i].title_num;
            i += 1;
            let Some(&fi) = self.by_title.get(&title) else { continue };
            if self.is_decoy(fi) || self.dur(fi) < 3.0 * MIN_EPISODE_SEC || self.cand(fi).flags.has(Flag::DUPLICATE) {
                continue;
            }
            let ts = self.feats[fi].ts.clone();
            let mut source = "pgcs";
            let mut segs = segments(&ts, |tc| tc.pgcn);
            if !even_episodes(&segs) {
                source = "vobs";
                segs = segments(&ts, |tc| tc.cell.vob_id);
            }
            if !even_episodes(&segs) {
                continue;
            }
            let (ftitle, fvts) = (self.feats[fi].title, self.feats[fi].vts);
            for (k, s) in segs.iter().enumerate() {
                let mut chapter = 1;
                for (n, t) in ts.chapters.iter().enumerate() {
                    if *t <= s.start + 0.5 {
                        chapter = n as i64 + 1;
                    }
                }
                self.r.episodes.push(Episode {
                    index: k as i64 + 1,
                    title: ftitle,
                    vts: fvts,
                    pgc: s.pgc,
                    duration: s.dur,
                    start_sec: s.start,
                    first_chapter: chapter,
                    source: source.to_string(),
                });
            }
            self.r.play_all = ftitle;
            let what = if source == "vobs" { "VOBs" } else { "program chains" };
            self.cand_mut(fi).add(
                "playAll",
                0.0,
                Flag::PLAY_ALL,
                format!(
                    "one title made of {} {} of an episode's length: it plays every episode, and none has a title of its own",
                    segs.len(),
                    what
                ),
            );
            return;
        }
    }

    /// Gives every title a class: the main title, episodes, decoys, then extras by length.
    pub(crate) fn classify(&mut self) {
        let main_title = self.r.main;
        let main = self.by_title.get(&main_title).copied();
        for fi in 0..self.feats.len() {
            let mut alternate = false;
            if let Some(m) = main
                && fi != m
                && self.feats[fi].sectors > 0
                && self.dur(fi) >= MIN_FEATURE_SEC / 2.0
            {
                let ov = self.shared_of(fi, m);
                alternate = ov * 10 >= self.feats[fi].sectors * 6;
            }
            let decoy = self.is_decoy(fi);
            let ci = self.feats[fi].ci;
            let c = &mut self.r.candidates[ci];
            let class = if c.title_num == main_title {
                CLASS_MAIN
            } else if c.flags.has(Flag::PLAY_ALL) {
                CLASS_PLAY_ALL
            } else if c.flags.has(Flag::EPISODE) {
                CLASS_EPISODE
            } else if decoy {
                c.flags |= Flag::DECOY;
                self.r.decoys.push(c.title_num);
                CLASS_DECOY
            } else if c.flags.has(Flag::PART) {
                CLASS_PART
            } else if c.flags.has(Flag::DUPLICATE) {
                CLASS_DUPLICATE
            } else if alternate {
                c.add("alternateCut", 0.0, Flag::ALTERNATE, format!("mostly the same video as title {main_title}: another cut of it"));
                CLASS_ALTERNATE
            } else if c.flags.has(Flag::INTRO) && c.duration < TRAILER_SEC {
                CLASS_INTRO
            } else if c.duration < STUB_SEC {
                CLASS_STUB
            } else if c.duration < TRAILER_SEC {
                CLASS_TRAILER
            } else if c.duration < FEATURETTE_SEC {
                CLASS_FEATURETTE
            } else {
                CLASS_EXTRA
            };
            c.class = class.to_string();
        }
        self.r.decoys.sort_unstable();
        if let Some(&fi) = self.by_title.get(&main_title) {
            self.cand_mut(fi).add("picked", 0.0, Flag::NONE, "picked as the main title: the highest score".to_string());
        }
    }
}

/// Version is one way the main feature can be seen.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Version {
    /// angle, parental or cut
    pub kind: String,
    /// The title that plays it.
    pub title: i64,
    /// The camera angle (kind angle).
    #[serde(default, skip_serializing_if = "is_zero_i")]
    pub angle: i64,
    /// The parental levels that get this cut (kind parental).
    #[serde(rename = "parentalLevels", default, skip_serializing_if = "Vec::is_empty")]
    pub levels: Vec<i64>,
    /// The play time.
    #[serde(rename = "durationSec")]
    pub duration: f64,
    /// The number of cells.
    pub cells: i64,
    /// How much of this version's video the main title also plays, from 0 to 1 (kind cut).
    #[serde(default, skip_serializing_if = "is_zero_f")]
    pub shared: f64,
    /// What to call it.
    pub label: String,
}

fn path_hash(ts: &TitleSummary) -> u64 {
    let mut h = 14695981039346656037u64;
    for c in &ts.cells {
        fnv_write(&mut h, &[(c.pgcn >> 8) as u8, c.pgcn as u8, c.cell_n as u8]);
    }
    h
}

impl<'a> Analysis<'a> {
    /// Enumerates the ways to see the main feature: each camera angle, each cut the parental levels
    /// choose between (seamless branching by parental block), and the other titles that are mostly
    /// the same video (a director's cut kept as a title of its own, sharing cells with the film).
    pub(crate) fn versions(&mut self) {
        let main_title = self.r.main;
        let Some(&mi) = self.by_title.get(&main_title) else { return };
        let (main_path, main_cells, main_vts, main_vts_title) =
            (self.feats[mi].ts.path.clone(), self.feats[mi].ts.cells.len() as i64, self.feats[mi].vts, self.cand(mi).vts_title);
        let angles = self.cand(mi).angles;
        let read = |a: &Analysis, ro: RegisterOptions| -> Option<TitleSummary> {
            if main_path != "commands" && ro.parental == 0 {
                return a.d.title_angle(main_title, ro.angle.max(1));
            }
            played_title(a.disc, main_title, ro, Some(a.fuel.clone()), main_cells + 8).map(|p| p.ts)
        };
        if angles > 1 {
            for k in 1..=angles.min(9) {
                if let Some(ts) = read(self, RegisterOptions { angle: k, ..Default::default() }) {
                    self.r.versions.push(Version {
                        kind: "angle".to_string(),
                        title: main_title,
                        angle: k,
                        duration: ts.duration,
                        cells: ts.cells.len() as i64,
                        label: format!("Angle {k}"),
                        ..Default::default()
                    });
                }
            }
        }
        let mut blocks = false;
        if let Some(v) = self.d.vts.get(&main_vts) {
            for e in &v.pgcs {
                if e.block_type == 1 && (e.title_number == 0 || e.title_number == main_vts_title) {
                    blocks = true;
                    break;
                }
            }
        }
        if blocks && self.d.vmg.as_ref().is_some_and(|v| !v.parental.is_empty()) {
            let mut cuts: Vec<(TitleSummary, Vec<i64>)> = Vec::new();
            let mut at: HashMap<u64, usize> = HashMap::new();
            for level in 1..=8 {
                let Some(ts) = read(self, RegisterOptions { parental: level, ..Default::default() }) else { continue };
                if ts.cells.is_empty() {
                    continue;
                }
                let h = path_hash(&ts);
                let idx = *at.entry(h).or_insert_with(|| {
                    cuts.push((ts, Vec::new()));
                    cuts.len() - 1
                });
                cuts[idx].1.push(level);
            }
            if cuts.len() > 1 {
                for (ts, levels) in &cuts {
                    let n = levels.len();
                    let label = if n > 1 {
                        format!("Parental levels {} to {}", levels[0], levels[n - 1])
                    } else {
                        format!("Parental level {}", levels[0])
                    };
                    self.r.versions.push(Version {
                        kind: "parental".to_string(),
                        title: main_title,
                        levels: levels.clone(),
                        duration: ts.duration,
                        cells: ts.cells.len() as i64,
                        label,
                        ..Default::default()
                    });
                }
            }
        }
        for i in 0..self.r.candidates.len() {
            if !self.r.candidates[i].flags.has(Flag::ALTERNATE) {
                continue;
            }
            let (ctitle, cdur, ccells) = {
                let c = &self.r.candidates[i];
                (c.title_num, c.duration, c.cells)
            };
            let Some(&fi) = self.by_title.get(&ctitle) else { continue };
            if self.r.versions.len() >= MAX_VERSIONS {
                break;
            }
            let ov = self.shared_of(fi, mi);
            let sectors = self.feats[fi].sectors;
            let share = if sectors > 0 { (100.0 * ov as f64 / sectors as f64).round() / 100.0 } else { 0.0 };
            let main_dur = self.dur(mi);
            let label = if cdur > main_dur + 1.0 {
                "Longer cut"
            } else if cdur < main_dur - 1.0 {
                "Shorter cut"
            } else {
                "Another cut"
            };
            self.r.versions.push(Version {
                kind: "cut".to_string(),
                title: ctitle,
                duration: cdur,
                cells: ccells,
                shared: share,
                label: format!("{label} (title {ctitle})"),
                ..Default::default()
            });
        }
    }
}

/// Playlist is exactly what to play for a feature, in order.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Playlist {
    /// The titles it runs through: one, unless the disc chains several into one film.
    pub titles: Vec<i64>,
    /// The play time.
    #[serde(rename = "durationSec")]
    pub duration: f64,
    /// How it was found: "chapters" (the title's chapter table), "commands" (a dry run of the
    /// title's commands) or "chain" (several titles the disc plays in a row).
    pub source: String,
    /// The runs of cells.
    pub segments: Vec<PlaylistSegment>,
}

/// PlaylistSegment is a run of consecutive cells of one program chain.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PlaylistSegment {
    /// The title.
    pub title: i64,
    /// The title set.
    pub vts: i64,
    /// The program chain.
    pub pgc: i64,
    /// The first cell.
    #[serde(rename = "firstCell")]
    pub first_cell: i64,
    /// The last cell.
    #[serde(rename = "lastCell")]
    pub last_cell: i64,
    /// Where it starts in the feature.
    #[serde(rename = "startSec")]
    pub start_sec: f64,
    /// The play time.
    #[serde(rename = "durationSec")]
    pub duration: f64,
    /// The first sector.
    #[serde(rename = "firstSector")]
    pub first_sector: u32,
    /// The last sector.
    #[serde(rename = "lastSector")]
    pub last_sector: u32,
}

/// The most segments a playlist lists.
pub const MAX_PLAYLIST_SEGMENTS: usize = 2048;

impl<'a> Analysis<'a> {
    /// Lays out what to play for the main title: its cells as runs of consecutive cells, leaving
    /// out cells that point at sectors that don't exist (a player passes over them), and running on
    /// through the titles the disc chains to it.
    pub(crate) fn feature(&mut self) {
        let main_title = self.r.main;
        let Some(&mi) = self.by_title.get(&main_title) else { return };
        let mut pl = Playlist { source: self.feats[mi].ts.path.clone(), ..Default::default() };
        let mut parts: Vec<usize> = vec![mi];
        let mc = self.cand(mi);
        if mc.continues != 0 && mc.flags.has(Flag::ASSEMBLED) {
            let ch = self.chain(mi);
            if ch.len() > 1 && self.cand(ch[1]).part_of == main_title {
                parts = ch;
                pl.source = "chain".to_string();
            }
        }
        for fi in parts {
            let (ftitle, fvts) = (self.feats[fi].title, self.feats[fi].vts);
            pl.titles.push(ftitle);
            let size = self.facts(fvts).size;
            let ts = self.feats[fi].ts.clone();
            for (i, tc) in ts.cells.iter().enumerate() {
                if bad_range(&tc.cell, size) || tc.cell.duration > ABSURD_CELL_SEC {
                    continue;
                }
                let dur = if i + 1 < ts.cells.len() { ts.cells[i + 1].start - tc.start } else { ts.duration - tc.start };
                if let Some(s) = pl.segments.last_mut()
                    && s.title == ftitle
                    && s.pgc == tc.pgcn
                    && tc.cell_n > s.last_cell
                    && tc.cell_n <= s.last_cell + 9
                    && tc.cell.first_sector > s.last_sector
                {
                    s.last_cell = tc.cell_n;
                    s.last_sector = tc.cell.last_sector;
                    s.duration += dur;
                    pl.duration += dur;
                    continue;
                }
                if pl.segments.len() >= MAX_PLAYLIST_SEGMENTS {
                    break;
                }
                pl.segments.push(PlaylistSegment {
                    title: ftitle,
                    vts: fvts,
                    pgc: tc.pgcn,
                    first_cell: tc.cell_n,
                    last_cell: tc.cell_n,
                    start_sec: pl.duration,
                    duration: dur,
                    first_sector: tc.cell.first_sector,
                    last_sector: tc.cell.last_sector,
                });
                pl.duration += dur;
            }
        }
        self.r.feature = Some(pl);
    }
}

/// Decision is one thing the engine decided, how sure it is, and why.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Decision {
    /// What was decided: main (which title is the feature), feature (what the feature is made of,
    /// when it isn't simply one title's chapters), episodes, decoys or chapters (where the main
    /// title's chapter times come from).
    pub kind: String,
    /// The titles it is about.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub titles: Vec<i64>,
    /// 0 to 1
    pub confidence: f64,
    /// high, medium or low
    pub level: String,
    /// The decision in words.
    pub summary: String,
    /// The evidence for, strongest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub because: Vec<Evidence>,
    /// The evidence against, strongest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub against: Vec<Evidence>,
    /// The best title that is something else than the pick (kind main).
    #[serde(rename = "runnerUp", default, skip_serializing_if = "is_zero_i")]
    pub runner_up: i64,
    /// How far the runner-up is behind, in points (kind main).
    #[serde(default, skip_serializing_if = "is_zero_f")]
    pub margin: f64,
}

/// The word for a confidence: high, medium or low.
pub fn level_of(conf: f64) -> &'static str {
    if conf >= 0.8 {
        "high"
    } else if conf >= 0.5 {
        "medium"
    } else {
        "low"
    }
}

/// Keeps a confidence between 0.05 and 0.99, to two places.
pub fn clamp_conf(v: f64) -> f64 {
    if v.is_nan() {
        return 0.05;
    }
    (100.0 * v.clamp(0.05, 0.99)).round() / 100.0
}

fn join_ints(v: &[i64]) -> String {
    v.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(", ")
}

impl<'a> Analysis<'a> {
    /// Writes the decisions with their confidence.
    pub(crate) fn decide(&mut self) {
        let Some(main) = self.r.candidate(self.r.main).cloned() else { return };
        let Some(&mfi) = self.by_title.get(&self.r.main) else { return };
        let main_title = self.r.main;
        // The runner-up is the best title that is a different thing: not a copy or another cut of
        // the pick, not a part of it, not a decoy, and on a TV disc not another episode.
        let mut rival: Option<Candidate> = None;
        for c in &self.r.candidates {
            if c.title_num == main_title || c.class == CLASS_DECOY || c.class == CLASS_ALTERNATE || c.part_of == main_title {
                continue;
            }
            if let Some(&fi) = self.by_title.get(&c.title_num)
                && c.flags.has(Flag::DUPLICATE)
                && same_seq(&self.feats[fi].seq, &self.feats[mfi].seq)
            {
                continue;
            }
            if !self.r.episodes.is_empty() && c.flags.any(Flag::EPISODE | Flag::PLAY_ALL) && main.flags.any(Flag::EPISODE | Flag::PLAY_ALL)
            {
                continue;
            }
            rival = Some(c.clone());
            break;
        }
        let margin = rival.as_ref().map_or(main.score, |r| main.score - r.score);
        // A lead of a quarter of an hour of video is about two to one.
        let mut conf = 1.0 - (-margin.max(0.0) / 15.0).exp();
        if main.flags.any(Flag::MENU_PLAY | Flag::FIRST_PLAY) {
            conf = conf.max(0.85) + 0.05;
        }
        if main.flags.any(
            Flag::OUT_OF_RANGE
                | Flag::REPEATS
                | Flag::UNLISTED
                | Flag::HOLLOW
                | Flag::OVERLAP
                | Flag::CELL_SPAM
                | Flag::ABSURD
                | Flag::NO_VIDEO
                | Flag::SHUFFLED
                | Flag::CLONE,
        ) {
            conf *= 0.7;
        }
        let elsewhere = |t: i64| -> bool {
            if t == 0 || t == main_title {
                return false;
            }
            match self.r.candidate(t) {
                None => true,
                Some(c) => {
                    c.class != CLASS_ALTERNATE
                        && c.class != CLASS_DUPLICATE
                        && c.part_of != main_title
                        && !c.flags.any(Flag::EPISODE | Flag::PLAY_ALL)
                }
            }
        };
        if elsewhere(self.r.menu_play) || elsewhere(self.r.first_play) {
            conf *= 0.6;
        }
        if main.distinct < 5.0 * 60.0 {
            conf *= 0.5;
        }
        let conf = clamp_conf(conf);
        self.r.confidence = conf;
        self.r.level = level_of(conf).to_string();
        let mut why = Decision {
            kind: "main".to_string(),
            titles: vec![main_title],
            confidence: conf,
            level: self.r.level.clone(),
            summary: format!("Title {} is the main feature because {}.", main_title, self.r.main_because(&main)),
            ..Default::default()
        };
        for e in &main.evidence {
            if e.points > 0.0 {
                why.because.push(e.clone());
            } else if e.points < 0.0 {
                why.against.push(e.clone());
            }
        }
        why.because.sort_by(|a, b| cmp_f(b.points, a.points));
        why.against.sort_by(|a, b| cmp_f(a.points, b.points));
        if let Some(rv) = &rival {
            why.runner_up = rv.title_num;
            why.margin = round1(margin);
            why.summary += &format!(" Title {} comes second, {:.1} points behind.", rv.title_num, margin);
        } else if let Some(d) =
            self.r.candidates.iter().find(|c| c.title_num != main_title && (c.class == CLASS_DECOY || c.class == CLASS_ALTERNATE))
        {
            // No other title is a contender; the best of the rest (a decoy, a copy or another cut of
            // the pick) is still named, as the one that came closest. The confidence stays with the
            // lead over real contenders.
            let behind = main.score - d.score;
            let what = if d.class == CLASS_DECOY {
                "a decoy"
            } else if d.flags.has(Flag::CLONE) {
                "a copy of it with parts swapped out"
            } else {
                "another cut of it"
            };
            why.runner_up = d.title_num;
            why.margin = round1(behind);
            why.summary += &format!(
                " No other title is a contender: the best of the rest, title {}, is {what}, {:.1} points behind.",
                d.title_num, behind
            );
        }
        self.r.decisions.push(why);

        if let Some(pl) = self.r.feature.clone()
            && pl.source != "chapters"
        {
            let mut d = Decision { kind: "feature".to_string(), titles: pl.titles.clone(), confidence: 0.75, ..Default::default() };
            if pl.source == "chain" {
                d.summary = format!(
                    "The feature runs through {} titles ({}), which the disc plays one after another by itself: {} in all.",
                    pl.titles.len(),
                    join_ints(&pl.titles),
                    fmt_dur(pl.duration)
                );
            } else {
                d.summary = format!(
                    "Title {}'s cells are put together by its commands, not by its chapter table: {} in {}.",
                    main_title,
                    fmt_dur(pl.duration),
                    plural_word(pl.segments.len() as i64, "run of cells", "runs of cells")
                );
            }
            // A dry run stands for one set of register values: a menu may set others before the
            // film starts.
            if main.flags.any(Flag::MENU_PLAY | Flag::FIRST_PLAY) {
                d.confidence = 0.85;
            }
            for e in &main.evidence {
                if e.signal == "assembled" || e.signal == "continues" {
                    d.because.push(e.clone());
                }
            }
            d.confidence = clamp_conf(d.confidence);
            d.level = level_of(d.confidence).to_string();
            self.r.decisions.push(d);
        }
        let n = self.r.episodes.len();
        if n > 0 {
            let mut d = Decision { kind: "episodes".to_string(), ..Default::default() };
            let (mut lo, mut hi) = (f64::INFINITY, 0.0f64);
            for e in &self.r.episodes {
                d.titles.push(e.title);
                lo = lo.min(e.duration);
                hi = hi.max(e.duration);
            }
            d.because.push(Evidence {
                signal: "similarLength".to_string(),
                points: 0.0,
                detail: format!("{} stretches of {} to {}", n, fmt_dur(lo), fmt_dur(hi)),
            });
            let src = self.r.episodes[0].source.clone();
            let pa = self.r.play_all;
            if src == "titles" && pa != 0 {
                d.confidence = 0.92;
                d.because.push(Evidence {
                    signal: "playAll".to_string(),
                    points: 0.0,
                    detail: format!("title {pa} plays them all, which also gives their order"),
                });
                d.summary = format!("A TV disc: {n} episodes, each a title of its own, in the order play-all title {pa} gives.");
            } else if src == "titles" {
                d.confidence = (0.6 + 0.05 * (n as f64 - 3.0)).min(0.8);
                d.against.push(Evidence {
                    signal: "noPlayAll".to_string(),
                    points: 0.0,
                    detail: "no title plays them all, so their order is the order they lie on the disc".to_string(),
                });
                d.summary = format!("Probably a TV disc: {n} titles of about the same length, in disc order.");
            } else if src == "pgcs" {
                d.confidence = 0.7;
                d.titles = vec![pa];
                d.summary = format!("Title {pa} plays {n} episodes, each a program chain of its own; none has a title of its own.");
            } else {
                d.confidence = 0.5;
                d.titles = vec![pa];
                d.against.push(Evidence {
                    signal: "oneChain".to_string(),
                    points: 0.0,
                    detail: "it is one program chain: only its VOBs tell the episodes apart".to_string(),
                });
                d.summary = format!("Title {pa} may be {n} episodes played in a row: it is made of {n} VOBs of about the same length.");
            }
            d.confidence = clamp_conf(d.confidence);
            d.level = level_of(d.confidence).to_string();
            self.r.decisions.push(d);
        }
        let n = self.r.decoys.len() as i64;
        if n > 0 {
            let mut d = Decision { kind: "decoys".to_string(), titles: self.r.decoys.clone(), ..Default::default() };
            let mut least = 99;
            let mut counts: HashMap<String, i64> = HashMap::new();
            for t in &self.r.decoys {
                let Some(&fi) = self.by_title.get(t) else { continue };
                least = least.min(decoy_signs(&self.feats[fi], self.cand(fi)));
                for e in &self.cand(fi).evidence {
                    if e.points < 0.0 {
                        *counts.entry(e.signal.clone()).or_insert(0) += 1;
                    }
                }
            }
            let mut signals: Vec<String> = counts.keys().cloned().collect();
            signals.sort_by(|a, b| counts[b].cmp(&counts[a]).then(a.cmp(b)));
            for s in signals {
                let detail = format!("{} this", plural_word(counts[&s], "decoy shows", "decoys show"));
                d.because.push(Evidence { signal: s, points: 0.0, detail });
            }
            d.confidence = clamp_conf([0.7, 0.7, 0.85, 0.95][least.clamp(0, 3) as usize]);
            d.level = level_of(d.confidence).to_string();
            d.summary =
                format!("{}: structures no player would show as they stand.", plural_word(n, "title is a decoy", "titles are decoys"));
            self.r.decisions.push(d);
        }
        let mut ch = Decision { kind: "chapters".to_string(), titles: vec![main_title], ..Default::default() };
        match main.chapter_source.as_str() {
            "chapterTable" => {
                ch.confidence = 0.95;
                ch.summary = format!(
                    "{}, from the chapter table and the play times of the cells.",
                    plural_word(main.chapters, "chapter", "chapters")
                );
                if main.flags.has(Flag::BAD_CHAPTERS) {
                    ch.confidence = 0.7;
                    ch.against.push(Evidence {
                        signal: "badChapters".to_string(),
                        points: 0.0,
                        detail: "some entries of the chapter table name nothing the title plays; they keep their number".to_string(),
                    });
                }
            }
            "programs" => {
                ch.confidence = 0.6;
                ch.summary = format!(
                    "{}, one for each program: the chapter table names nothing the title plays.",
                    plural_word(main.chapters, "chapter", "chapters")
                );
            }
            _ => {
                ch.confidence = 0.3;
                ch.summary = "No chapters could be placed.".to_string();
            }
        }
        if main.summary().is_some_and(|s| s.estimated) {
            ch.confidence *= 0.7;
            ch.against.push(Evidence {
                signal: "timesEstimated".to_string(),
                points: 0.0,
                detail: "some cells give no play time, so chapter times are worked out from the time map or the cells' sizes".to_string(),
            });
        }
        ch.confidence = clamp_conf(ch.confidence);
        ch.level = level_of(ch.confidence).to_string();
        self.r.decisions.push(ch);
        self.r.why = Some(self.r.decisions[0].clone());
    }

    /// Writes the disc-wide warnings.
    pub(crate) fn warn(&mut self) {
        let Some(main) = self.r.candidate(self.r.main).cloned() else { return };
        let n = self.r.decoys.len() as i64;
        if n > 0 {
            let mut kind = "Decoy titles like these are a structure-protection pattern or a damaged index.".to_string();
            if self.r.candidates.len() >= 20 {
                kind = format!("{} titles with {} decoys is the layout of structural copy protection.", self.r.candidates.len(), n);
            }
            let because = self.r.main_because(&main);
            self.r.warnings.push(format!(
                "This disc has {}; picked title {} because {}. {} Nothing is decrypted: the decoys are only skipped.",
                plural_word(n, "decoy title", "decoy titles"),
                main.title_num,
                because,
                kind
            ));
        }
        if let Some(w) = &self.r.why
            && w.runner_up != 0
            && w.margin < 5.0
            && let Some(next) = self.r.candidate(w.runner_up)
            && next.class != CLASS_DECOY
            && next.class != CLASS_ALTERNATE
        {
            let s = format!(
                "Close call: title {} scores {:.1} against title {}'s {:.1}. The disc's own menu is the surer guide.",
                main.title_num, main.score, next.title_num, next.score
            );
            self.r.warnings.push(s);
        }
        if main.flags.has(Flag::OUT_OF_RANGE) {
            self.r.warnings.push(format!(
                "The main title (title {}) has cells outside its video files: the copy may be incomplete or damaged.",
                main.title_num
            ));
        }
        if let Some(pl) = &self.r.feature
            && pl.source == "chain"
        {
            let s = format!("The feature is cut into {} titles ({}) that the disc plays in a row.", pl.titles.len(), join_ints(&pl.titles));
            self.r.warnings.push(s);
        }
        if !self.r.episodes.is_empty() {
            let mut s = format!("Looks like a TV disc: {}", plural_word(self.r.episodes.len() as i64, "episode", "episodes"));
            if self.r.play_all != 0 {
                s += &format!(", with title {} playing them all", self.r.play_all);
            }
            self.r.warnings.push(s + ".");
        }
        let fixed = self.d.repairs.iter().filter(|r| r.fixed).count() as i64;
        if fixed > 0 {
            self.r.warnings.push(format!(
                "The disc's tables disagreed in {}, mended from the tables that agree.",
                plural_word(fixed, "place", "places")
            ));
        }
    }
}

impl Ranking {
    /// Picks the strongest positive reasons for the main title.
    pub(crate) fn main_because(&self, c: &Candidate) -> String {
        let mut parts: Vec<String> = Vec::new();
        if c.flags.has(Flag::MENU_PLAY) {
            parts.push("the menu's Play button starts it".to_string());
        }
        if c.flags.has(Flag::FIRST_PLAY) {
            parts.push("the disc starts it by itself".to_string());
        }
        if c.evidence.iter().any(|e| e.signal == "cloneOriginal") {
            parts.push("the other titles of its length are copies of it with parts swapped out".to_string());
        }
        let most = !self.candidates.iter().any(|o| o.distinct > c.distinct && o.class != CLASS_DECOY);
        match &self.feature {
            Some(pl) if pl.source == "chain" => parts.push(format!(
                "it starts a feature of {} that the disc plays as {} titles in a row",
                fmt_dur(pl.duration),
                pl.titles.len()
            )),
            _ if most => parts.push(format!("it has the most distinct video ({})", fmt_dur(c.distinct))),
            _ => parts.push(format!("it has {} of distinct video and the best score", fmt_dur(c.distinct))),
        }
        if !c.flags.any(Flag::SHUFFLED | Flag::REPEATS | Flag::OUT_OF_RANGE | Flag::UNLISTED | Flag::HOLLOW | Flag::OVERLAP | Flag::CLONE) {
            parts.push("it plays its cells in order with nothing repeated or out of range".to_string());
        }
        parts.join(", ")
    }

    /// Words a ranking for people: the pick, the top candidates with their reasons, and the
    /// warnings.
    pub fn explain(&self) -> String {
        if self.candidates.is_empty() {
            return "No title to rank.".to_string();
        }
        let mut b = String::new();
        let _ = writeln!(b, "Main title: {} (confidence {:.0}%, {})", self.main, 100.0 * self.confidence, self.level);
        for d in &self.decisions {
            let _ = writeln!(b, "Decided ({}, {:.0}%): {}", d.kind, 100.0 * d.confidence, d.summary);
        }
        for w in &self.warnings {
            let _ = writeln!(b, "Warning: {w}");
        }
        if !self.episodes.is_empty() {
            let list: Vec<String> = self
                .episodes
                .iter()
                .map(|e| if e.source == "titles" { format!("{}", e.title) } else { format!("{}@{}", e.title, fmt_dur(e.start_sec)) })
                .collect();
            let _ = writeln!(b, "Episodes in order: {}", list.join(", "));
        }
        for v in &self.versions {
            let _ = writeln!(b, "Version: {}, {}", v.label, fmt_dur(v.duration));
        }
        for (i, c) in self.candidates.iter().enumerate() {
            if i >= 10 {
                let _ = writeln!(b, "... and {} more", self.candidates.len() - i);
                break;
            }
            let _ = write!(
                b,
                "{:2}. title {} (VTS {}, PGC {}) {} score {:.1} [{}]",
                i + 1,
                c.title_num,
                c.vts,
                c.pgc,
                fmt_dur(c.duration),
                round1(c.score),
                c.class
            );
            let fl = c.flags.to_string();
            if !fl.is_empty() {
                let _ = write!(b, " {{{fl}}}");
            }
            b.push('\n');
            for why in &c.reasons {
                let _ = writeln!(b, "      {why}");
            }
        }
        b
    }
}
