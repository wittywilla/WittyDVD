// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! A disc's titles as everyone lists them: each with its name, class, whether it is a bonus feature, and its sound
//! and subtitles. The session's `info`, the `disc.playback` feature and the module's page all read it.

use crate::heuristics::{CLASS_ALTERNATE, CLASS_DUPLICATE, CLASS_PART, Ranking};
use crate::open::TitleSummary;
use std::collections::BTreeSet;
use witty_disc_session::{AudioTrack, SubtitleTrack, TitleInfo, is_bonus, length_class, number_titles};

/// Every title of the disc (`all` is [`crate::open::Disc::titles`]), in the disc's order.
pub fn titles(all: &[TitleSummary], r: &Ranking) -> Vec<TitleInfo> {
    // Another cut of the film is under the page's other versions, and a part of it is the film.
    let cuts: BTreeSet<i64> = r.versions.iter().filter(|v| v.kind != "angle").map(|v| v.title).collect();
    let parts: BTreeSet<i64> = r.feature.iter().flat_map(|p| p.titles.iter().copied()).collect();
    // Two numbers for one title of a title set are the same thing twice: the film's own, then the first, counts.
    let mut seen: BTreeSet<(i64, i64)> = all.iter().filter(|t| t.number == r.main).map(|t| (t.vts, t.vts_title)).collect();
    let mut out = Vec::with_capacity(all.len());
    for t in all {
        let main = t.number == r.main;
        let mut ti = TitleInfo {
            n: t.number,
            duration: t.duration,
            chapters: t.chapters.len() as i64,
            main,
            ..TitleInfo::default()
        };
        let candidate = r.candidate(t.number);
        // A title its commands put together is as long as the ranking read it.
        if let Some(c) = candidate
            && c.path == "commands"
        {
            ti.duration = c.duration;
            ti.chapters = c.chapters;
        }
        let mut class = candidate.map_or_else(|| length_class(ti.duration), |c| c.class.as_str());
        if !main && is_bonus(class, ti.duration) {
            if parts.contains(&t.number) {
                class = CLASS_PART;
            } else if cuts.contains(&t.number) {
                class = CLASS_ALTERNATE;
            } else if !seen.insert((t.vts, t.vts_title)) {
                class = CLASS_DUPLICATE;
            }
        }
        // A title the ranking couldn't read is never offered.
        ti.bonus = !main && candidate.is_some() && is_bonus(class, ti.duration);
        ti.class = class.to_owned();
        if let Some(e) = r.episodes.iter().find(|e| e.title == t.number && e.source == "titles") {
            ti.name = format!("Episode {}", e.index);
        }
        ti.audio = t
            .audio
            .iter()
            .map(|a| AudioTrack {
                language: a.language.clone(),
                codec: if a.codec == "unknown" { String::new() } else { a.codec.clone() },
                channels: a.channels,
            })
            .collect();
        ti.subtitles = t.subp.iter().map(|s| SubtitleTrack { language: s.language.clone() }).collect();
        out.push(ti);
    }
    number_titles("dvd", &mut out);
    out
}
