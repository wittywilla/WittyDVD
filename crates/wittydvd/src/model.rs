// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! What the module says about a disc: its page, a ranking, a guide, and the names and choices kept for it.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// The longest name kept for a title or chapter, in characters.
pub const MAX_LABEL: usize = 200;

/// Names given to a disc's titles and chapters, keyed by title number and chapter number (as text, for JSON).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Labels {
    /// Title number to name.
    #[serde(default)]
    pub titles: BTreeMap<String, String>,
    /// Title number to chapter number to name.
    #[serde(default)]
    pub chapters: BTreeMap<String, BTreeMap<String, String>>,
}

fn number(k: &str) -> bool {
    k.parse::<u32>().is_ok_and(|n| n < 100_000) && !k.starts_with('+')
}

fn clip(v: &str) -> String {
    v.trim().chars().take(MAX_LABEL).collect()
}

impl Labels {
    /// Drops empty names and names of nothing numbered, and trims and shortens the rest.
    pub fn clean(&self) -> Labels {
        let mut out = Labels::default();
        for (k, v) in &self.titles {
            let v = clip(v);
            if !v.is_empty() && number(k) {
                out.titles.insert(k.clone(), v);
            }
        }
        for (t, names) in &self.chapters {
            if !number(t) {
                continue;
            }
            for (k, v) in names {
                let v = clip(v);
                if !v.is_empty() && number(k) {
                    out.chapters.entry(t.clone()).or_default().insert(k.clone(), v);
                }
            }
        }
        out
    }

    /// Puts the names on a disc's page.
    pub fn apply(&self, p: &mut Page) {
        let one = |t: &mut Title| {
            t.label = self.titles.get(&t.ttn.to_string()).cloned().unwrap_or_default();
            let names = self.chapters.get(&t.ttn.to_string());
            for c in &mut t.chapters {
                c.label = names.and_then(|n| n.get(&c.n.to_string())).cloned().unwrap_or_default();
            }
        };
        if let Some(m) = p.main.as_mut() {
            one(m);
        }
        p.extras.iter_mut().for_each(one);
    }
}

/// A disc's page: the film, the other titles worth watching, the menus to jump into.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Page {
    /// The film.
    pub main: Option<Title>,
    /// The other titles worth watching.
    #[serde(default)]
    pub extras: Vec<Title>,
    /// The menus a viewer can jump into.
    #[serde(default)]
    pub menus: Vec<Menu>,
    /// How many titles were left out as decoys; negative when not known.
    #[serde(default)]
    pub hidden: i64,
}

/// One title of a DVD.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Title {
    /// The title number.
    pub ttn: i64,
    /// The name someone gave it; empty for none.
    #[serde(default)]
    pub label: String,
    /// How long it is.
    #[serde(default)]
    pub duration_sec: f64,
    /// Its chapters.
    #[serde(default)]
    pub chapters: Vec<Chapter>,
    /// Its sound tracks, by name.
    #[serde(default)]
    pub audio: Vec<String>,
    /// Its subtitles, by name.
    #[serde(default)]
    pub subtitles: Vec<String>,
    /// How many camera angles.
    #[serde(default)]
    pub angles: i64,
    /// Whether it is wide-screen.
    #[serde(default)]
    pub wide: bool,
}

/// One chapter of a title.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Chapter {
    /// Its number.
    pub n: i64,
    /// Where it starts, in seconds.
    #[serde(default)]
    pub start: f64,
    /// The name someone gave it.
    #[serde(default)]
    pub label: String,
}

/// One of the disc's menus.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Menu {
    /// root, title, audio, subpicture, angle or chapter.
    pub kind: String,
    /// The title set it belongs to.
    #[serde(default)]
    pub vts: i64,
    /// What to call it.
    #[serde(default)]
    pub label: String,
}

/// The parts of a kept ranking the pages show. Anything else the engine says is kept in `more`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Rank {
    /// The engine's own pick.
    #[serde(default)]
    pub main: i64,
    /// How sure it is, 0 to 1.
    #[serde(default)]
    pub confidence: f64,
    /// low, medium or high.
    #[serde(default)]
    pub level: String,
    /// In words, why.
    #[serde(default)]
    pub why: String,
    /// Why, in full: what spoke for the pick and who came second.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
    /// The title that came second (0: none).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub runner_up: i64,
    /// How far behind it is, in points.
    #[serde(default, skip_serializing_if = "is_zero_f")]
    pub margin: f64,
    /// Other cuts and angles of the film.
    #[serde(default)]
    pub versions: Vec<Version>,
    /// A TV disc's episodes.
    #[serde(default)]
    pub episodes: Vec<Episode>,
    /// Every title that was weighed.
    #[serde(default)]
    pub candidates: Vec<Candidate>,
    /// How many titles are decoys.
    #[serde(default)]
    pub decoys: i64,
    /// How many titles are not listed at all.
    #[serde(default)]
    pub hidden: i64,
    /// Where the disc's tables disagreed, and what was mended (the first few).
    #[serde(default)]
    pub repairs: Vec<String>,
    /// How many such places there were in all.
    #[serde(default)]
    pub repair_count: i64,
    /// How many unreadable sectors were read as blank.
    #[serde(default)]
    pub padded_sectors: i64,
    /// What the engine says about the disc as a whole.
    #[serde(default)]
    pub warnings: Vec<String>,
    /// What else the ranking holds, passed on as it is.
    #[serde(flatten)]
    pub more: BTreeMap<String, Value>,
}

/// A cut or angle of the film.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Version {
    /// cut, angle or parental.
    pub kind: String,
    /// Its title.
    pub ttn: i64,
    /// Its angle.
    #[serde(default)]
    pub angle: i64,
    /// How long.
    #[serde(default)]
    pub duration_sec: f64,
    /// The parental levels, 1 to 8, that choose it, when a parental level does.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub levels: Vec<i64>,
    /// What to call it.
    #[serde(default)]
    pub label: String,
    /// Whether it is the one Play plays.
    #[serde(default)]
    pub main: bool,
}

/// One episode of a TV disc.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Episode {
    /// Its place in viewing order, from 1.
    pub index: i64,
    /// Its title.
    pub ttn: i64,
    /// How long.
    #[serde(default)]
    pub duration_sec: f64,
    /// Where it starts in its title.
    #[serde(default)]
    pub start_sec: f64,
    /// The chapter it starts in, when it is part of a longer title.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub chapter: i64,
    /// Whether it is part of a longer title.
    #[serde(default)]
    pub part: bool,
}

/// A title the engine weighed as the film.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Candidate {
    /// The title.
    pub ttn: i64,
    /// How long.
    #[serde(default)]
    pub duration_sec: f64,
    /// main, extra, decoy and so on.
    #[serde(default)]
    pub class: String,
    /// How many chapters.
    #[serde(default)]
    pub chapters: i64,
}

/// The film an administrator chose.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choice {
    /// The title.
    pub ttn: i64,
    /// The account that chose.
    #[serde(default)]
    pub by: String,
}

/// What the engine says of a disc. Which title is the film is the module's to decide from this and the choice.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscInfo {
    /// dvd.
    pub kind: String,
    /// The volume's name.
    #[serde(default)]
    pub label: String,
    /// How long the film plays (the whole of it when it runs through several titles); 0 when not known.
    #[serde(default)]
    pub feature_sec: f64,
    /// The engine's pick, or -1.
    pub engine_main: i64,
    /// The kept ranking, when there is one.
    pub rank: Option<Rank>,
    /// Scrambled: the engine refuses it.
    #[serde(default)]
    pub scrambled: bool,
    /// The ranking is still being worked out.
    #[serde(default)]
    pub pending: bool,
    /// Why there is no ranking.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub rank_error: String,
    /// The page, when asked for.
    pub page: Option<Page>,
    /// What the page is made of, so that an administrator's choice of film can lay it out again.
    #[serde(skip)]
    pub kit: Option<std::sync::Arc<PageKit>>,
}

/// Everything a disc's page is made of, whichever title is the film.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PageKit {
    /// Every title, with its chapters and streams.
    pub titles: Vec<Title>,
    /// The titles worth watching besides the film.
    pub listed: Vec<i64>,
    /// The title set each title is in.
    pub vts: BTreeMap<i64, i64>,
    /// The menus of each title set, in the order the page shows them.
    pub menus: BTreeMap<i64, Vec<Menu>>,
    /// The disc's own title menu.
    pub title_menu: Option<Menu>,
    /// The engine's pick, or -1.
    pub engine_main: i64,
    /// How many titles are left out.
    pub hidden: i64,
}

impl PageKit {
    /// The page with `main` as the film: the film first, the others worth watching longest first, and the menus
    /// of the film's title set.
    pub fn page(&self, main: i64) -> Page {
        let find = |n: i64| self.titles.iter().find(|t| t.ttn == n).cloned();
        let mut extras: Vec<Title> = self.listed.iter().filter(|&&n| n != main).filter_map(|&n| find(n)).collect();
        // The engine's pick is one of the others when someone chose another film.
        if main != self.engine_main && !self.listed.contains(&self.engine_main) {
            extras.extend(find(self.engine_main));
        }
        // Longest first, as `witty_disc_session::number_titles` counts them.
        extras.sort_by(|a, b| b.duration_sec.total_cmp(&a.duration_sec).then(a.ttn.cmp(&b.ttn)));
        let mut menus = vec![];
        if let Some(v) = self.vts.get(&main) {
            menus.extend(self.menus.get(v).cloned().unwrap_or_default());
        }
        menus.extend(self.title_menu.clone());
        Page { main: find(main), extras, menus, hidden: self.hidden }
    }
}

impl DiscInfo {
    /// Lays the page out with `ttn` as the film, as an administrator chose.
    pub fn with_main(mut self, ttn: i64) -> Self {
        if let Some(k) = &self.kit {
            self.page = Some(k.page(ttn));
        }
        self
    }
}

/// Which title is the film and why (`GET /discs/{id}/analysis`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Analysis {
    /// dvd.
    pub kind: String,
    /// The engine gave a ranking.
    pub ranked: bool,
    /// The ranking is still being worked out.
    pub pending: bool,
    /// What Play plays.
    pub main: i64,
    /// The engine's own pick; -1 when there is none.
    pub engine_main: i64,
    /// The administrator's choice, or null.
    pub chosen: Option<Choice>,
    /// "admin" when an administrator chose, told to administrators only.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub chosen_by: String,
    /// The kept ranking, or null.
    pub rank: Option<Rank>,
    /// Whether this person may choose.
    pub can_choose: bool,
    /// Why there is no ranking.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub rank_error: String,
    /// A scrambled disc.
    pub protected: bool,
}

fn is_zero(n: &i64) -> bool {
    *n == 0
}

fn is_zero_f(n: &f64) -> bool {
    *n == 0.0
}
