// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! What a player can show about the engine's ranking of a disc, and the choices it offers besides
//! what the disc's own menus lead to (Go: `guide.go`). WittyBluray answers with the same shape, so a
//! window draws one chooser for both.

use std::collections::HashSet;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use witty_disc_session::{CODE_MISSING, RefusalError, Start};

use crate::episodes::PlaylistSegment;
use crate::heuristics::*;
use crate::ifo::*;
use crate::open::{Opened, TitleCell, TitleSummary};

/// A cell that claims more than this is not played (the engine's own limit).
const ABSURD_CELL_SEC: f64 = 4.0 * 3600.0;

fn is_zero_i(n: &i64) -> bool {
    *n == 0
}
fn is_zero_f(n: &f64) -> bool {
    *n == 0.0
}
fn is_false(b: &bool) -> bool {
    !*b
}

/// Guide is the engine's reading of a disc, in a form for a window.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Guide {
    /// `dvd`.
    pub kind: String,
    /// What the engine picked as the film, `None` when the disc has no title.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub feature: Option<Choice>,
    /// One sentence on why that pick.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub why: String,
    /// What else was decided.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub reasons: Vec<String>,
    /// How sure the pick is, from 0 to 1.
    pub confidence: f64,
    /// The same as `high`, `medium` or `low`.
    pub level: String,
    /// Other ways to see the feature: camera angles, the cuts parental levels choose, and other titles
    /// that are mostly the same video.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub versions: Vec<Choice>,
    /// A TV disc's episodes in viewing order.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub episodes: Vec<Choice>,
    /// The title that plays the episodes one after another.
    #[serde(rename = "playAll", skip_serializing_if = "Option::is_none")]
    pub play_all: Option<Choice>,
    /// The titles a viewer might want instead, best first. Decoys are left out.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub others: Vec<Choice>,
    /// How many decoys there are.
    #[serde(skip_serializing_if = "is_zero_i")]
    pub decoys: i64,
    /// How many titles are not listed at all.
    #[serde(skip_serializing_if = "is_zero_i")]
    pub hidden: i64,
    /// The engine's notes for people.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// Where the disc's tables disagreed.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub repairs: Vec<String>,
    /// How many such places there were in all.
    #[serde(rename = "repairCount", skip_serializing_if = "is_zero_i")]
    pub repair_count: i64,
    /// How many sectors the engine could not read and took as empty so far.
    #[serde(rename = "paddedSectors", skip_serializing_if = "is_zero_i")]
    pub padded_sectors: i64,
    /// How many reads it tried again.
    #[serde(rename = "readRetries", skip_serializing_if = "is_zero_i")]
    pub read_retries: i64,
}

/// Choice is one thing a viewer can ask for by its ID.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Choice {
    /// The ID to ask for it by.
    pub id: String,
    /// `feature`, `version`, `episode`, `playAll` or `title`.
    pub kind: String,
    /// What to call it.
    pub label: String,
    /// More words about it.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub detail: String,
    /// The title that plays it.
    pub title: i64,
    /// All the titles, in order, when the disc cuts a film into several.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub titles: Vec<i64>,
    /// The play time.
    #[serde(rename = "durationSec")]
    pub duration: f64,
    /// How many chapters.
    #[serde(skip_serializing_if = "is_zero_i")]
    pub chapters: i64,
    /// Where it begins inside `title`: an episode of a title that plays them all.
    #[serde(rename = "startSec", skip_serializing_if = "is_zero_f")]
    pub start_sec: f64,
    /// The chapter it begins at.
    #[serde(skip_serializing_if = "is_zero_i")]
    pub chapter: i64,
    /// The camera angle a version sets before it plays.
    #[serde(skip_serializing_if = "is_zero_i")]
    pub angle: i64,
    /// The parental level a version sets before it plays.
    #[serde(rename = "parentalLevel", skip_serializing_if = "is_zero_i")]
    pub parental_level: i64,
    /// Every parental level that chooses the version, low to high.
    #[serde(skip)]
    pub levels: Vec<i64>,
    /// How a feature was found: `chapters`, `commands` or `chain`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub source: String,
    /// A feature in several titles plays as one stream with one seek bar. Without it the disc's own
    /// commands carry it from title to title.
    #[serde(rename = "oneStream", skip_serializing_if = "is_false")]
    pub one_stream: bool,
}

/// Chosen is what a choice asks of a session: how to start, and what to set first.
#[derive(Clone, Debug, PartialEq)]
pub struct Chosen {
    /// Where to start.
    pub start: Start,
    /// The camera angle to set first, 0 to leave it.
    pub angle: i64,
    /// The parental level to set first, 0 to leave it.
    pub parental: i64,
    /// The choice is the feature itself: angle 1, and the parental level the session began with.
    pub feature: bool,
}

/// The time as `h:mm:ss`.
pub fn clock(sec: f64) -> String {
    let n = (sec + 0.5) as i64;
    format!("{}:{:02}:{:02}", n / 3600, n / 60 % 60, n % 60)
}

fn join_ints(v: &[i64]) -> String {
    v.iter().map(i64::to_string).collect::<Vec<_>>().join(", ")
}

/// A title's class in words for a menu.
pub fn class_words(class: &str) -> &'static str {
    match class {
        CLASS_PLAY_ALL => "plays all the episodes",
        CLASS_EPISODE => "episode",
        CLASS_DUPLICATE => "the same as another title",
        CLASS_ALTERNATE => "another cut of the feature",
        CLASS_PART => "part of the feature",
        CLASS_INTRO => "intro",
        CLASS_STUB => "a few seconds",
        CLASS_TRAILER => "trailer",
        CLASS_FEATURETTE => "featurette",
        CLASS_EXTRA => "extra",
        _ => "",
    }
}

/// A decision's summary cut down to its first sentence.
fn first_sentence(s: &str) -> String {
    match s.find(". ") {
        Some(at) => s[..at + 1].to_string(),
        None => s.to_string(),
    }
}

/// FeaturePlan is the main feature laid out on one timeline, when that is more than its title's
/// chapter table gives: a film the disc cuts into several titles and plays in a row, one its
/// commands put together, or one with cells that point at nothing.
#[derive(Clone, Debug)]
pub(crate) struct FeaturePlan {
    /// Every cell of the feature; its number is the title the feature starts at.
    pub(crate) ts: Arc<TitleSummary>,
    /// The title each of `ts.cells` belongs to.
    pub(crate) titles: Arc<Vec<i64>>,
}

impl FeaturePlan {
    /// The place of a cell in the plan.
    pub(crate) fn find(&self, ttn: i64, pgcn: i64, cell_n: i64) -> Option<usize> {
        self.ts.cells.iter().enumerate().position(|(i, c)| self.titles[i] == ttn && c.pgcn == pgcn && c.cell_n == cell_n)
    }
}

/// Whether the engine's playlist plays a cell of a title.
fn in_segments(segs: &[PlaylistSegment], title: i64, tc: &TitleCell) -> bool {
    let c = &tc.cell;
    if c.last_sector < c.first_sector || c.duration > ABSURD_CELL_SEC {
        return false;
    }
    segs.iter().any(|sg| {
        sg.title == title
            && sg.pgc == tc.pgcn
            && tc.cell_n >= sg.first_cell
            && tc.cell_n <= sg.last_cell
            && c.first_sector >= sg.first_sector
            && c.last_sector <= sg.last_sector
    })
}

/// Whether two program chains map the title set's audio and subtitle streams the same way and colour
/// subtitles alike, so their cells can share one stream.
fn same_streams(a: &Arc<PGC>, b: &Arc<PGC>) -> bool {
    Arc::ptr_eq(a, b) || (a.audio_control == b.audio_control && a.palette == b.palette && a.subp_control == b.subp_control)
}

/// Builds the feature's plan from the engine's playlist. `None` when the feature is simply its title
/// as the chapter table gives it, or when its parts can't share a stream: then the navigator plays it
/// title by title, as the disc says.
pub(crate) fn feature_plan(o: &Opened) -> Option<FeaturePlan> {
    let r = o.analyze();
    let pl = r.feature.as_ref()?;
    if pl.segments.is_empty() || pl.titles.is_empty() {
        return None;
    }
    let head = r.candidate(pl.titles[0])?;
    let hs = head.summary()?;
    let mut out = TitleSummary {
        number: hs.number,
        vts: hs.vts,
        vts_title: hs.vts_title,
        angles: hs.angles,
        audio: hs.audio.clone(),
        subp: hs.subp.clone(),
        video: hs.video.clone(),
        chapter_source: hs.chapter_source.clone(),
        estimated: hs.estimated,
        truncated: hs.truncated,
        path: pl.source.clone(),
        ..Default::default()
    };
    let v = o.disc.vts.get(&hs.vts)?;
    let mut titles: Vec<i64> = Vec::new();
    let mut first: Option<Arc<PGC>> = None;
    let mut dropped = false;
    for &t in &pl.titles {
        let c = r.candidate(t)?;
        let ts = c.summary()?;
        if c.vts != hs.vts {
            return None; // parts in different title sets have different streams
        }
        // Where each cell of this part lands on the feature's timeline, for its chapters; -1 for a
        // cell that isn't played.
        let mut at = vec![-1.0f64; ts.cells.len()];
        for (i, tc) in ts.cells.iter().enumerate() {
            if !in_segments(&pl.segments, t, tc) {
                dropped = true;
                continue;
            }
            if tc.pgcn < 1 || tc.pgcn > v.pgcs.len() as i64 {
                return None;
            }
            let p = v.pgcs[(tc.pgcn - 1) as usize].pgc.clone()?;
            match &first {
                None => first = Some(p),
                Some(f) => {
                    if !same_streams(f, &p) {
                        return None;
                    }
                }
            }
            let mut dur = if i + 1 < ts.cells.len() { ts.cells[i + 1].start - tc.start } else { ts.duration - tc.start };
            if dur < 0.0 {
                dur = 0.0;
            }
            at[i] = out.duration;
            let mut tc = tc.clone();
            tc.start = out.duration;
            tc.cell.duration = dur;
            out.cells.push(tc);
            titles.push(t);
            out.duration += dur;
        }
        for &ct in &ts.chapters {
            let Some(mut k) = ts.cells.iter().rposition(|tc| tc.start <= ct + 0.01) else { continue };
            let mut into = ct - ts.cells[k].start;
            while k < at.len() && at[k] < 0.0 {
                // The chapter's own cell isn't played: it starts at the next that is.
                k += 1;
                into = 0.0;
            }
            if k >= at.len() {
                continue;
            }
            let when = at[k] + into;
            if out.chapters.last().is_none_or(|&l| when > l + 0.001) {
                out.chapters.push(when);
            }
        }
    }
    if out.cells.is_empty() {
        return None;
    }
    if pl.titles.len() == 1 && hs.path != "commands" && !dropped {
        return None; // the title's own chapter table already says all of it
    }
    Some(FeaturePlan { ts: Arc::new(out), titles: Arc::new(titles) })
}

/// The highest of a cut's parental `levels` that a player limited to `limit` may be set to; `None` when every one is
/// looser. A limit that isn't 1 to 8 is none.
pub fn level_within(levels: &[i64], limit: i64) -> Option<i64> {
    let most = if (1..=8).contains(&limit) { limit } else { 8 };
    levels.iter().copied().filter(|l| (1..=most).contains(l)).max()
}

impl Guide {
    /// The guide for a player limited to a parental level: a cut only looser levels choose is left out, since asking
    /// for it would play the stricter one.
    pub fn within(mut self, limit: i64) -> Guide {
        self.versions.retain_mut(|c| {
            if c.parental_level == 0 {
                return true;
            }
            let Some(level) = level_within(&c.levels, limit) else { return false };
            c.parental_level = level;
            c.id = format!("parental:{level}");
            true
        });
        self
    }
}

/// The most a guide lists of what a damaged or decoy-filled disc may have without end.
const MAX_EPISODES: usize = 64;
const MAX_NOTES: usize = 8;
const MAX_REPAIRS: usize = 12;

/// Puts the engine's ranking in a form for a window. The read counts are current.
pub fn guide(o: &Opened) -> Guide {
    build_guide(o, feature_plan(o).as_ref())
}

pub(crate) fn build_guide(o: &Opened, plan: Option<&FeaturePlan>) -> Guide {
    let r = o.analyze();
    let mut g = Guide { kind: "dvd".into(), confidence: r.confidence, level: r.level.clone(), ..Default::default() };
    if g.level.is_empty() {
        g.level = "low".into();
    }
    let mut in_feature: HashSet<i64> = HashSet::new();
    if let Some(main) = r.candidate(r.main) {
        let mut f = Choice {
            id: "feature".into(),
            kind: "feature".into(),
            label: format!("Title {}", main.title_num),
            title: main.title_num,
            duration: main.duration,
            chapters: main.chapters,
            source: main.path.clone(),
            ..Default::default()
        };
        in_feature.insert(main.title_num);
        if let Some(pl) = &r.feature {
            f.duration = pl.duration;
            f.source = pl.source.clone();
            if pl.titles.len() > 1 {
                f.titles = pl.titles.clone();
                f.label = format!("Titles {}", join_ints(&pl.titles));
                f.chapters = 0;
                for &t in &pl.titles {
                    in_feature.insert(t);
                    if let Some(c) = r.candidate(t) {
                        f.chapters += c.chapters;
                    }
                }
            }
        }
        if let Some(fp) = plan {
            f.chapters = fp.ts.chapters.len() as i64;
            f.one_stream = f.titles.len() > 1;
        }
        match f.source.as_str() {
            "chain" => f.detail = format!("one film in {} titles", f.titles.len()),
            "commands" => f.detail = "put together by the disc's commands".into(),
            _ => {}
        }
        g.feature = Some(f);
    }
    if let Some(w) = &r.why {
        g.why = first_sentence(&w.summary);
    }
    g.reasons = r.decisions.iter().filter(|d| d.kind != "main").take(MAX_NOTES).map(|d| d.summary.clone()).collect();
    for v in &r.versions {
        let mut c = Choice { kind: "version".into(), label: v.label.clone(), title: v.title, duration: v.duration, ..Default::default() };
        match v.kind.as_str() {
            "angle" => {
                c.id = format!("angle:{}", v.angle);
                c.angle = v.angle;
            }
            "parental" => {
                // The highest level of a cut is the one a player set to "no limit" is nearest to.
                let Some(top) = level_within(&v.levels, 0) else { continue };
                c.parental_level = top;
                c.id = format!("parental:{top}");
                c.levels = v.levels.clone();
            }
            "cut" => {
                c.id = format!("cut:{}", v.title);
                if v.shared > 0.0 {
                    c.detail = format!("shares {:.0}% of its video with the feature", 100.0 * v.shared);
                }
            }
            _ => continue,
        }
        g.versions.push(c);
    }
    for e in r.episodes.iter().take(MAX_EPISODES) {
        let mut c = Choice {
            id: format!("episode:{}", e.index),
            kind: "episode".into(),
            label: format!("Episode {}", e.index),
            title: e.title,
            duration: e.duration,
            start_sec: e.start_sec,
            ..Default::default()
        };
        if e.source == "titles" {
            c.detail = format!("title {}", e.title);
            if let Some(t) = r.candidate(e.title) {
                c.chapters = t.chapters;
            }
        } else {
            c.chapter = e.first_chapter;
            c.detail = format!("in title {}, from {}", e.title, clock(e.start_sec));
        }
        g.episodes.push(c);
    }
    if r.play_all != 0
        && let Some(c) = r.candidate(r.play_all)
    {
        {
            g.play_all = Some(Choice {
                id: "playall".into(),
                kind: "playAll".into(),
                label: "Play all".into(),
                detail: format!("title {}", c.title_num),
                title: c.title_num,
                duration: c.duration,
                chapters: c.chapters,
                ..Default::default()
            });
        }
    }
    g.decoys = r.decoys.len() as i64;
    for c in &r.candidates {
        if in_feature.contains(&c.title_num) {
            continue;
        }
        if c.class == CLASS_DECOY {
            g.hidden += 1;
            continue;
        }
        g.others.push(Choice {
            id: format!("title:{}", c.title_num),
            kind: "title".into(),
            label: format!("Title {}", c.title_num),
            detail: class_words(&c.class).into(),
            title: c.title_num,
            duration: c.duration,
            chapters: c.chapters,
            ..Default::default()
        });
    }
    g.warnings = r.warnings.iter().take(MAX_NOTES).cloned().collect();
    g.repair_count = o.disc.repairs.len() as i64;
    g.repairs = o.disc.repairs.iter().take(MAX_REPAIRS).map(|r| r.note.clone()).collect();
    let st = o.read_stats();
    g.padded_sectors = st.bad_sectors;
    g.read_retries = st.retries;
    g
}

/// Finds a choice in a guide by its ID and says what playing it asks of a session. A choice the disc
/// does not have is refused with `CODE_MISSING`.
pub fn choose(g: &Guide, id: &str) -> Result<Chosen, RefusalError> {
    let mut found: Option<&Choice> = None;
    if let Some(f) = g.feature.as_ref().filter(|f| f.id == id) {
        found = Some(f);
    }
    if let Some(p) = g.play_all.as_ref().filter(|p| p.id == id) {
        found = Some(p);
    }
    for list in [&g.versions, &g.episodes, &g.others] {
        if let Some(c) = list.iter().rev().find(|c| c.id == id) {
            found = Some(c);
        }
    }
    let Some(c) = found else {
        return Err(RefusalError::new(CODE_MISSING, "This disc has no such choice."));
    };
    let feature = c.kind == "feature" && c.angle == 0 && c.parental_level == 0;
    let chapter = c.chapter.max(1);
    let start =
        if c.start_sec > 0.0 { Start::From { ttn: c.title, chapter, sec: c.start_sec } } else { Start::Title { ttn: c.title, chapter } };
    Ok(Chosen { start, angle: if feature { 1 } else { c.angle.max(0) }, parental: c.parental_level.max(0), feature })
}
