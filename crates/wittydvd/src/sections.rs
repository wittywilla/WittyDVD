// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The rows of a DVD's sections on its page (port of `api/sources.go`): Feature Presentation, Scenes,
//! Episodes, Other versions, Bonus material, Disc menus, Why this title, Diagnosis, and the refusal of an
//! encrypted disc. The apps draw them; every row is a plain map the host checks (an `id`, a `kind` the source
//! yields, a `title`).

use crate::{
    host::Who,
    model::{Choice, DiscInfo, Labels, Rank},
};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use witty::module::{SourceAnswer, SourceRequest};
use witty_dvd::player::level_within;

/// What the sections are built from.
pub struct Rows<'a> {
    /// The source, as `wittydvd.<name>`.
    pub source: &'a str,
    /// The disc's item.
    pub item: &'a str,
    /// What the engine says.
    pub info: &'a DiscInfo,
    /// The names given to titles and chapters.
    pub labels: &'a Labels,
    /// The film chosen by an administrator.
    pub choice: Option<&'a Choice>,
    /// Who is looking.
    pub who: Who,
    /// What the source was asked.
    pub req: &'a SourceRequest,
    /// What every play address adds from the disc's own settings (`&fx=on`), or "".
    pub play_extra: &'a str,
    /// The parental level an administrator set for discs, 0 for none.
    pub parental: u8,
    /// The film's chapters that have a picture, with its version (`pictures.rs`); the others' rows go without one.
    pub pictures: &'a BTreeMap<i64, String>,
}

type Row = Map<String, Value>;

/// Where the disc player is: `/play/disc/wittydvd/{item}`, the module's player in every app.
pub const PLAY: &str = "/play/disc/wittydvd/";

/// A runner-up less than this many points behind (a quarter of an hour of video) is close.
const CLOSE_MARGIN: f64 = 15.0;

/// The resume point the source was asked with (`t`, in seconds), when there is one.
fn resume_sec(req: &SourceRequest) -> Option<i64> {
    let t = req.params.get("t")?;
    let sec = t.as_i64().or_else(|| t.as_f64().map(|f| f as i64)).or_else(|| t.as_str()?.trim().parse::<f64>().ok().map(|f| f as i64))?;
    (sec > 0).then_some(sec)
}

/// Gives every row that plays its `playRoute`, the address the host turns a play into: its own route,
/// and for the film, from the resume point (`t`) when there is one.
fn with_play_routes(from: &Rows<'_>) -> Vec<Row> {
    let t = resume_sec(from.req);
    from.rows()
        .into_iter()
        .map(|mut r| {
            let Some(route) = r.get("route").and_then(Value::as_str).filter(|x| x.starts_with(PLAY)).map(str::to_owned) else { return r };
            let play = match (r.get("id").and_then(Value::as_str), t) {
                // The player takes a place only in a title that is named.
                (Some("play"), Some(t)) if from.main() > 0 => from.play(&format!("title&ttn={}&t={t}", from.main())),
                _ => route,
            };
            r.insert("playRoute".into(), json!(play));
            r
        })
        .collect()
}

fn row(id: impl Into<String>, title: impl Into<String>) -> Row {
    let mut r = Row::new();
    r.insert("id".into(), json!(id.into()));
    r.insert("kind".into(), json!("view"));
    r.insert("title".into(), json!(title.into()));
    r
}

fn set(mut r: Row, k: &str, v: Value) -> Row {
    r.insert(k.into(), v);
    r
}

/// A running time as the boards write it: "1 hr 52 min", "9 min", "40 sec".
pub fn length_words(sec: f64) -> String {
    if sec <= 0.0 {
        return String::new();
    }
    if sec < 60.0 {
        return format!("{} sec", sec.round() as i64);
    }
    let m = (sec / 60.0).round() as i64;
    match (m / 60, m % 60) {
        (0, m) => format!("{m} min"),
        (h, 0) => format!("{h} hr"),
        (h, m) => format!("{h} hr {m} min"),
    }
}

/// Words joined with a middle dot, the empty ones left out.
pub fn join_words(parts: &[&str]) -> String {
    parts.iter().map(|p| p.trim()).filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" · ")
}

/// A place in a film: "1:04:00", "4:00".
pub fn clock(sec: f64) -> String {
    let t = sec as i64;
    if t >= 3600 { format!("{}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60) } else { format!("{}:{:02}", t / 60, t % 60) }
}

fn class_words(class: &str) -> &'static str {
    match class {
        "main" => "The film",
        "part" => "Part of the film",
        "alternate" => "Another cut",
        "featurette" => "A featurette",
        "trailer" => "A trailer",
        "intro" => "An intro",
        "episode" => "An episode",
        "playAll" => "Plays every episode",
        "duplicate" => "A copy of another title",
        "menu" => "A menu's background",
        "extra" => "An extra",
        "short" => "A short",
        "stub" => "Too short to matter",
        _ => "",
    }
}

impl Rows<'_> {
    fn play(&self, q: &str) -> String {
        format!("{PLAY}{}?mode={q}{}", self.item, self.play_extra)
    }

    /// What Play plays: the chosen title, or else the engine's pick.
    fn main(&self) -> i64 {
        self.choice.map_or(self.info.engine_main, |c| c.ttn)
    }

    fn title_name(&self, ttn: i64, labels: &Labels) -> String {
        match labels.titles.get(&ttn.to_string()).map(|l| l.trim()).filter(|l| !l.is_empty()) {
            Some(l) => l.to_owned(),
            None => format!("Title {ttn}"),
        }
    }

    /// How long a title plays: the whole film when it runs through several titles.
    fn feature_sec(&self, ttn: i64, own: f64) -> f64 {
        match &self.info.rank {
            Some(rk) if rk.main == ttn && self.info.feature_sec > 0.0 => self.info.feature_sec,
            _ => own,
        }
    }

    fn command(&self, op: &str, params: Option<Value>) -> Value {
        let mut a = json!({"type": "command", "op": format!("wittydvd:{op}"), "item": self.item});
        if let Some(p) = params {
            a["params"] = p;
        }
        a
    }

    /// The rows of the source.
    pub fn rows(&self) -> Vec<Row> {
        let page_ok = !self.info.scrambled && self.info.page.is_some();
        match self.source {
            "wittydvd.refusal" => self.refusal(),
            "wittydvd.why" => self.why(),
            "wittydvd.copy" => self.copy(),
            "wittydvd.episodes" => self.episodes(),
            "wittydvd.versions" => self.versions(),
            // The refusal says why there is nothing to play.
            _ if !page_ok => vec![],
            "wittydvd.feature" => self.feature(),
            "wittydvd.scenes" => self.scenes(),
            "wittydvd.bonus" => self.bonus(),
            "wittydvd.menus" => self.menus(),
            _ => vec![],
        }
    }

    fn feature(&self) -> Vec<Row> {
        let Some(m) = self.info.page.as_ref().and_then(|p| p.main.as_ref()) else { return vec![] };
        let mut out = vec![set(
            set(
                set(row("play", "Play the movie"), "subtitle", json!(length_words(self.feature_sec(m.ttn, m.duration_sec)))),
                "icon",
                json!("play"),
            ),
            "route",
            json!(self.play("title")),
        )];
        if m.chapters.len() > 1 {
            out.push(set(
                set(set(row("scenes", "Scenes"), "subtitle", json!(format!("{} chapters", m.chapters.len()))), "icon", json!("list")),
                "route",
                json!(self.play(&format!("title&ttn={}&chapter=1", m.ttn))),
            ));
        }
        out
    }

    fn scenes(&self) -> Vec<Row> {
        let Some(m) = self.info.page.as_ref().and_then(|p| p.main.as_ref()).filter(|m| m.chapters.len() >= 2) else { return vec![] };
        m.chapters
            .iter()
            .map(|c| {
                let name = if c.label.trim().is_empty() { format!("Scene {}", c.n) } else { c.label.trim().to_owned() };
                let r = set(row(format!("scene-{}", c.n), name), "subtitle", json!(clock(c.start)));
                let r = set(r, "route", json!(self.play(&format!("title&ttn={}&chapter={}", m.ttn, c.n))));
                // A chapter's picture once it is made; until then the card is drawn as any row without one.
                if let Some(v) = self.pictures.get(&c.n) {
                    set(r, "images", json!({"backdrop": crate::pictures::route(self.item, m.ttn, c.n, v)}))
                } else {
                    r
                }
            })
            .collect()
    }

    fn bonus(&self) -> Vec<Row> {
        let Some(p) = &self.info.page else { return vec![] };
        p.extras
            .iter()
            .enumerate()
            .map(|(i, x)| {
                let name = if x.label.trim().is_empty() { format!("Bonus feature {}", i + 1) } else { x.label.trim().to_owned() };
                let r = set(row(format!("bonus-{}", x.ttn), name), "icon", json!("video"));
                let r = set(r, "subtitle", json!(join_words(&[&length_words(x.duration_sec), &format!("title {}", x.ttn)])));
                set(r, "route", json!(self.play(&format!("title&ttn={}", x.ttn))))
            })
            .collect()
    }

    fn menus(&self) -> Vec<Row> {
        let Some(p) = &self.info.page else { return vec![] };
        p.menus
            .iter()
            .map(|m| {
                let mut q = format!("menu&menu={}", m.kind);
                if m.vts > 0 {
                    q += &format!("&menuVts={}", m.vts);
                }
                set(set(row(format!("menu-{}", m.kind), m.label.clone()), "icon", json!("disc")), "route", json!(self.play(&q)))
            })
            .collect()
    }

    fn episodes(&self) -> Vec<Row> {
        let Some(rk) = self.info.rank.as_ref().filter(|_| !self.info.scrambled) else { return vec![] };
        rk.episodes
            .iter()
            .map(|e| {
                let mut at = format!("title {}", e.ttn);
                if e.part {
                    at = format!("from {} of {at}", clock(e.start_sec));
                }
                let r = set(row(format!("episode-{}", e.index), format!("Episode {}", e.index)), "icon", json!("show"));
                let r = set(r, "subtitle", json!(join_words(&[&length_words(e.duration_sec), &at])));
                // One that is part of a longer title plays from where it starts in it.
                let from = if e.part { format!("&chapter={}&t={}", e.chapter.max(1), e.start_sec) } else { String::new() };
                set(r, "route", json!(self.play(&format!("title&ttn={}{from}", e.ttn))))
            })
            .collect()
    }

    /// Every other way to see the film than what Play plays now. With a chosen title, the engine's own pick
    /// is one of them.
    fn versions(&self) -> Vec<Row> {
        let Some(rk) = self.info.rank.as_ref().filter(|_| !self.info.scrambled) else { return vec![] };
        let main = self.main();
        let mut out = vec![];
        for (i, x) in rk.versions.iter().enumerate() {
            // The cuts parental levels choose are all in the one title: each is a way of its own to see it.
            if x.ttn == main && x.kind != "parental" && (x.kind != "angle" || x.main) {
                continue;
            }
            // A cut only looser levels choose isn't offered: it would play the stricter one.
            let level = if x.kind == "parental" {
                match level_within(&x.levels, i64::from(self.parental)) {
                    Some(level) => level,
                    None => continue,
                }
            } else {
                0
            };
            let mut label = if x.label.trim().is_empty() { format!("Title {}", x.ttn) } else { x.label.trim().to_owned() };
            if let Some(c) = label.chars().next() {
                label = c.to_uppercase().collect::<String>() + &label[c.len_utf8()..];
            }
            let mut q = format!("title&ttn={}", x.ttn);
            if x.kind == "angle" && x.angle > 0 {
                q += &format!("&angle={}", x.angle);
            }
            if level > 0 {
                q += &format!("&parental={level}");
            }
            let r = set(row(format!("version-{i}"), label), "icon", json!("movie"));
            out.push(set(set(r, "subtitle", json!(length_words(x.duration_sec))), "route", json!(self.play(&q))));
        }
        out
    }

    fn is_version(rk: &Rank, ttn: i64) -> bool {
        rk.versions.iter().any(|v| v.ttn == ttn && v.kind != "angle")
    }

    /// Why this title is the film, how sure the engine is, and the other candidates, each to play once.
    fn why(&self) -> Vec<Row> {
        let Some(rk) = &self.info.rank else { return vec![] };
        let main = self.main();
        let chosen = self.choice.is_some();
        let sure = format!("{}% sure", (rk.confidence * 100.0).round() as i64);
        let mut head = row("why", "");
        head.insert("icon".into(), json!("info"));
        if chosen {
            head.insert("title".into(), json!(format!("{} was chosen as the film", self.title_name(main, self.labels))));
            let mut sub = "An administrator chose it.".to_owned();
            if rk.main >= 0 && rk.main != main {
                sub = format!("An administrator chose it; the engine picks {} ({sure}).", self.title_name(rk.main, self.labels));
            }
            head.insert("subtitle".into(), json!(sub));
            head.insert("badges".into(), json!(["Chosen"]));
        } else {
            let title = if rk.main < 0 {
                "No title looks like the film".to_owned()
            } else {
                format!("{} is the film", self.title_name(rk.main, self.labels))
            };
            head.insert("title".into(), json!(title));
            head.insert("subtitle".into(), json!(join_words(&[&rk.why, &sure])));
            if let Some(w) = match rk.level.as_str() {
                "high" => Some("High"),
                "medium" => Some("Medium"),
                "low" => Some("Low"),
                _ => None,
            } {
                head.insert("badges".into(), json!([w]));
            }
        }
        if self.who.admin && chosen {
            let sub = join_words(&[head["subtitle"].as_str().unwrap_or(""), "Choose to use the engine's pick again."]);
            head.insert("subtitle".into(), json!(sub));
            head.insert("action".into(), self.command("clearChoice", None));
        }
        let mut out = vec![head];
        if let Some(r) = self.why_detail(rk, chosen) {
            out.push(r);
        }
        for c in &rk.candidates {
            let badge = if c.ttn == main {
                if chosen { "Chosen" } else { "Film" }
            } else if c.ttn == rk.main {
                "Pick"
            } else if c.class == "part" {
                "Part"
            } else if c.class == "alternate" || Self::is_version(rk, c.ttn) {
                "Cut"
            } else if c.class == "duplicate" {
                "Copy"
            } else {
                "Extra"
            };
            let chapters = if c.chapters > 0 { format!("{} chapters", c.chapters) } else { String::new() };
            let name = join_words(&[&self.title_name(c.ttn, self.labels), &length_words(self.feature_sec(c.ttn, c.duration_sec))]);
            let mut r = row(format!("candidate-{}", c.ttn), name);
            r.insert("subtitle".into(), json!(join_words(&[class_words(&c.class), &chapters])));
            r.insert("badges".into(), json!([badge]));
            if c.ttn == rk.main && c.ttn != main {
                r.insert("subtitle".into(), json!(join_words(&["The engine's pick", &chapters])));
            }
            if self.who.admin && c.ttn != main && !self.info.scrambled && badge != "Part" {
                // A part of the film is no film to choose. An administrator makes it the film, for everyone;
                // others play it once.
                let sub = join_words(&["Choose to make it the film", r["subtitle"].as_str().unwrap_or("")]);
                r.insert("subtitle".into(), json!(sub));
                r.insert("action".into(), self.command("choose", Some(json!({"ttn": c.ttn}))));
            } else if !self.info.scrambled {
                r.insert("route".into(), json!(self.play(&format!("title&ttn={}", c.ttn))));
            }
            out.push(r);
        }
        if self.who.admin {
            let r = set(row("rank", "Rank again"), "subtitle", json!("Work out which title is the film again"));
            out.push(set(set(r, "icon", json!("sparkles")), "action", self.command("rank", None)));
        }
        if rk.decoys > 0 {
            let r = set(row("decoys", format!("{} decoy titles left out", rk.decoys)), "icon", json!("warning"));
            let r = set(r, "badges", json!(["Decoy"]));
            out.push(set(r, "subtitle", json!("They repeat or scramble the film's scenes, or point at video that isn't there.")));
        }
        out
    }

    /// The pick explained in full, with the title that came second: shown under the film when the engine
    /// isn't sure or the next best is close behind.
    fn why_detail(&self, rk: &Rank, chosen: bool) -> Option<Row> {
        let close = rk.runner_up > 0 && rk.margin < CLOSE_MARGIN;
        if chosen || rk.main < 0 || rk.reason.is_empty() || (rk.level == "high" && !close) {
            return None;
        }
        let title = if rk.runner_up > 0 {
            format!("Next best: {}", self.title_name(rk.runner_up, self.labels))
        } else {
            "Why this title".to_owned()
        };
        let r = set(row("why-detail", title), "subtitle", json!(rk.reason));
        Some(set(r, "icon", json!("info")))
    }

    /// What was wrong with this copy of the disc and what was mended, and for an administrator the way to
    /// check it.
    fn copy(&self) -> Vec<Row> {
        let mut out = vec![];
        if let Some(rk) = &self.info.rank {
            for (i, r) in rk.repairs.iter().enumerate() {
                out.push(set(set(row(format!("repair-{i}"), r.clone()), "icon", json!("check")), "badges", json!(["Mended"])));
            }
            let more = rk.repair_count - rk.repairs.len() as i64;
            if more > 0 {
                out.push(set(row("repairs-more", format!("{more} more mended")), "icon", json!("check")));
            }
            for (i, w) in rk.warnings.iter().enumerate() {
                out.push(set(set(row(format!("issue-{i}"), w.clone()), "icon", json!("warning")), "badges", json!(["Note"])));
            }
            if rk.padded_sectors > 0 {
                let r =
                    set(row("padded", format!("{} unreadable sectors were read as blank", rk.padded_sectors)), "icon", json!("warning"));
                let r = set(r, "badges", json!(["Unreadable"]));
                out.push(set(r, "subtitle", json!("While reading the disc's index. The film may skip there.")));
            }
        }
        if self.who.admin {
            let r = set(row("diagnose", "Check this disc"), "subtitle", json!("Diagnose…"));
            out.push(set(set(r, "icon", json!("settings")), "route", json!(format!("/settings/diagnoser?item={}", self.item))));
        }
        out
    }

    /// An encrypted disc gets a plain message: what happened, why, and what is still known about it.
    fn refusal(&self) -> Vec<Row> {
        if !self.info.scrambled {
            return vec![];
        }
        let name = if self.info.label.trim().is_empty() { "" } else { self.info.label.trim() };
        let r = set(row("refused", "This disc can't be played"), "icon", json!("warning"));
        let r = set(r, "badges", json!(["Encrypted"]));
        let r = set(
            r,
            "subtitle",
            json!("It is copy-protected. Nothing was changed and nothing was copied: nothing here unlocks copy protection."),
        );
        let d = set(set(row("disc", join_words(&["Disc", name])), "icon", json!("disc")), "subtitle", json!("Result: Encrypted"));
        let mut out = vec![r, d];
        if let Some(rk) = self.info.rank.as_ref().filter(|r| r.main >= 0) {
            let title = join_words(&[
                &format!("{} looks like the film", self.title_name(rk.main, &Labels::default())),
                &length_words(self.info.feature_sec),
            ]);
            out.push(set(
                set(row("film", title), "icon", json!("info")),
                "subtitle",
                json!("Read from the disc's index, which is never encrypted."),
            ));
        }
        out
    }
}

/// Answers a source: the rows, paged as the request says (`limit` is the page's size, `cursor` where it
/// starts) and as the source's own `limit` parameter caps it.
pub fn answer(r: &Rows<'_>) -> SourceAnswer {
    let all = with_play_routes(r);
    let total = all.len();
    let start = r.req.cursor.as_deref().and_then(|c| c.parse::<usize>().ok()).unwrap_or(0).min(total);
    let cap = r.req.params.get("limit").and_then(Value::as_i64).filter(|l| *l > 0).map(|l| l as usize);
    let limit = [r.req.limit.filter(|l| *l > 0).map(|l| l as usize), cap].into_iter().flatten().min();
    let end = limit.map_or(total, |l| total.min(start + l));
    let items = all.into_iter().skip(start).take(end - start).map(|m| m.into_iter().collect()).collect();
    SourceAnswer { items, next: (end < total).then(|| end.to_string()), total: Some(total as i64), ..Default::default() }
}
