// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! Where the module meets the disc engine (`witty-dvd`): the disc's item read through the host, the engine's
//! guide and ranking turned into what the page and sources show, the opener, the transcode of a title and the
//! picture of a chapter. The routes call the engine through the [`Engine`] trait, so they are tested with a
//! stand-in as well as with the real thing.

use crate::{
    disckey::{self, Cache},
    model::*,
    reader,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    future::Future,
    pin::Pin,
    sync::{Arc, LazyLock},
};
use witty::{Cx, Problem, host::Item};
use witty_dvd::{Opened, player};

/// What the page needs asked of the engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Want {
    /// The disc's page: titles with chapters, menus.
    pub page: bool,
}

/// The disc engine, as the module uses it.
pub trait Engine: Send + Sync {
    /// What the engine says of a DVD item: kept in the analysis cache by the disc's key.
    fn disc(&self, item: &Item, want: Want) -> impl Future<Output = Result<DiscInfo, Problem>> + Send;
    /// Has the ranking worked out again, for an administrator.
    fn rank_again(&self, item: &Item) -> impl Future<Output = Result<DiscInfo, Problem>> + Send;
    /// The engine's guide of the disc (what a viewer can ask to play), as JSON.
    fn guide(&self, item: &Item) -> impl Future<Output = Result<witty_dvd::player::Guide, Problem>> + Send;
    /// The chapters of a title that have a picture for the Scenes shelf, with each picture's version; the rest
    /// are made in the background (`pictures.rs`). An engine with nowhere to keep pictures has none, and the rows
    /// go without.
    fn scene_pictures(&self, _item: &Item, _title: &Title) -> impl Future<Output = BTreeMap<i64, String>> + Send {
        async { BTreeMap::new() }
    }
}

/// How many analyses are kept: the same few discs are looked at in runs.
const KEPT: usize = 32;

static ANALYSES: LazyLock<Cache<(DiscInfo, witty_dvd::player::Guide)>> = LazyLock::new(|| Cache::new(KEPT));

/// The engine of this process.
pub struct Real<'a>(pub &'a Cx);

/// The disc's key: what it is made of and when the host says it changed.
pub fn key(item: &Item) -> String {
    let files: Vec<(i64, &str, i64)> =
        item.files.iter().map(|f| (f.index, if f.path.is_empty() { f.name.as_str() } else { f.path.as_str() }, f.size)).collect();
    disckey::of_item(&item.id, &files, &format!("{:?}", item.added), "dvd1")
}

fn refused(e: impl std::fmt::Display) -> Problem {
    Problem::new(422, "WD0422", "This disc can't be read", e.to_string())
}

impl Real<'_> {
    /// Reads and analyzes the disc (blocking: the files are read through the host as the engine asks).
    async fn read(&self, item: &Item) -> Result<(DiscInfo, witty_dvd::player::Guide), Problem> {
        let k = key(item);
        if let Some(a) = ANALYSES.get(&k) {
            return Ok(a);
        }
        let host = self.0.host().clone();
        let rt = tokio::runtime::Handle::current();
        let it = item.clone();
        let done = tokio::task::spawn_blocking(move || -> Result<(DiscInfo, witty_dvd::player::Guide), String> {
            let fs = reader::open_item(&host, &rt, &it).map_err(|e| e.to_string())?;
            let o = Opened::from_fs(fs, &it.title).map_err(|e| e.to_string())?;
            Ok(analyze(&o))
        })
        .await
        .map_err(|e| refused(format!("the analysis stopped: {e}")))?
        .map_err(refused)?;
        ANALYSES.put(&k, done.clone());
        Ok(done)
    }
}

impl Engine for Real<'_> {
    async fn disc(&self, item: &Item, want: Want) -> Result<DiscInfo, Problem> {
        let (mut info, _) = self.read(item).await?;
        if !want.page {
            info.page = None;
        }
        Ok(info)
    }

    async fn rank_again(&self, item: &Item) -> Result<DiscInfo, Problem> {
        ANALYSES.forget(&key(item));
        self.disc(item, Want::default()).await
    }

    async fn guide(&self, item: &Item) -> Result<witty_dvd::player::Guide, Problem> {
        Ok(self.read(item).await?.1)
    }

    async fn scene_pictures(&self, item: &Item, title: &Title) -> BTreeMap<i64, String> {
        // Made as the module, which reads the disc and keeps the pictures for everyone who may see it.
        witty::data().map(|dir| crate::pictures::shelf(self.0.host_as_module(), &dir, item, title)).unwrap_or_default()
    }
}

fn names(attrs: impl Iterator<Item = (String, &'static str)>) -> Vec<String> {
    attrs.map(|(l, p)| format!("{l} {p}").trim().to_owned()).collect()
}

/// A title as the page shows it.
pub fn title_of(t: &witty_dvd::TitleSummary) -> Title {
    Title {
        ttn: t.number,
        label: String::new(),
        duration_sec: t.duration,
        chapters: t.chapters.iter().enumerate().map(|(i, &start)| Chapter { n: i as i64 + 1, start, label: String::new() }).collect(),
        audio: names(t.audio.iter().map(|a| (a.language.clone(), a.purpose()))),
        subtitles: names(t.subp.iter().map(|a| (a.language.clone(), a.purpose()))),
        angles: t.angles,
        wide: t.video.wide,
    }
}

fn has_menu(units: &[witty_dvd::LangUnit], typ: i64) -> bool {
    units.iter().any(|lu| {
        lu.pgcs.iter().any(|e| e.entry && e.menu_type == typ && e.pgc.as_ref().is_some_and(|p| !p.cells.is_empty() || !p.pre.is_empty()))
    })
}

fn menu_label(kind: &str) -> &'static str {
    match kind {
        "title" => "Title menu",
        "root" => "Main menu",
        "chapter" => "Scene selection",
        "audio" => "Audio & languages",
        "subpicture" => "Subtitles",
        _ => "Angles",
    }
}

/// What the engine says of an opened disc: the ranking, the guide, and the page's parts.
pub fn analyze(o: &Opened) -> (DiscInfo, witty_dvd::player::Guide) {
    let r = o.analyze();
    let g = player::guide(o);
    let scrambled = player::check_protection(o, false).is_err();
    let main = if r.main > 0 { r.main } else { -1 };
    let mut rank = Rank {
        main,
        confidence: r.confidence,
        level: g.level.clone(),
        why: g.why.clone(),
        reason: r.why.as_ref().map(|w| w.summary.clone()).unwrap_or_default(),
        runner_up: r.why.as_ref().map_or(0, |w| w.runner_up),
        margin: r.why.as_ref().map_or(0.0, |w| w.margin),
        versions: r
            .versions
            .iter()
            .map(|v| Version {
                kind: v.kind.clone(),
                ttn: v.title,
                angle: v.angle,
                levels: v.levels.clone(),
                duration_sec: v.duration,
                label: v.label.clone(),
                main: v.kind == "angle" && v.angle == 1,
            })
            .collect(),
        episodes: r
            .episodes
            .iter()
            .map(|e| {
                let part = e.source != "titles";
                let chapter = if part { e.first_chapter.max(1) } else { 0 };
                Episode { index: e.index, ttn: e.title, duration_sec: e.duration, start_sec: e.start_sec, chapter, part }
            })
            .collect(),
        candidates: r
            .candidates
            .iter()
            .map(|c| Candidate { ttn: c.title_num, duration_sec: c.duration, class: c.class.clone(), chapters: c.chapters })
            .collect(),
        decoys: g.decoys,
        hidden: g.hidden,
        repairs: g.repairs.clone(),
        repair_count: g.repair_count,
        padded_sectors: g.padded_sectors,
        warnings: g.warnings.clone(),
        more: BTreeMap::new(),
    };
    if r.candidates.is_empty() {
        rank.main = -1;
    }
    let feature_sec = r.feature.as_ref().map_or(0.0, |p| p.duration);
    let mut info = DiscInfo {
        kind: "dvd".into(),
        label: o.label.clone(),
        feature_sec,
        engine_main: main,
        rank: Some(rank),
        scrambled,
        ..Default::default()
    };
    if scrambled {
        return (info, g);
    }
    // The page: every title, which of them are worth watching besides the film, and the menus.
    let all = o.disc.titles();
    let mut listed: BTreeSet<i64> =
        r.candidates.iter().filter(|c| !matches!(c.class.as_str(), "duplicate" | "stub" | "part")).map(|c| c.title_num).collect();
    for v in r.versions.iter().filter(|v| v.kind != "angle") {
        listed.remove(&v.title);
    }
    if let Some(p) = &r.feature {
        for t in &p.titles {
            listed.remove(t);
        }
    }
    let mut seen = BTreeSet::new();
    let mut kit = PageKit { engine_main: main, hidden: g.hidden + g.decoys, ..Default::default() };
    if let Some(t) = all.iter().find(|t| t.number == main) {
        seen.insert((t.vts, t.vts_title));
    }
    for t in &all {
        kit.vts.insert(t.number, t.vts);
        kit.titles.push(title_of(t));
        if t.number != main && listed.contains(&t.number) && t.duration >= 10.0 && seen.insert((t.vts, t.vts_title)) {
            kit.listed.push(t.number);
        }
    }
    for (n, v) in &o.disc.vts {
        let mut menus = vec![];
        for kind in ["root", "chapter", "audio", "subpicture", "angle"] {
            let typ = witty_dvd::menu_type(kind).unwrap_or(0);
            if has_menu(&v.menus, typ) {
                menus.push(Menu { kind: kind.into(), vts: *n, label: menu_label(kind).into() });
            }
        }
        kit.menus.insert(*n, menus);
    }
    if let Some(vmg) = &o.disc.vmg
        && has_menu(&vmg.menus, witty_dvd::menu_type("title").unwrap_or(0))
    {
        kit.title_menu = Some(Menu { kind: "title".into(), vts: 0, label: menu_label("title").into() });
    }
    let kit = Arc::new(kit);
    info.page = Some(kit.page(main));
    info.kit = Some(kit);
    (info, g)
}

/// The media kinds that are this module's discs.
pub const KINDS: [&str; 2] = ["dvd-iso", "dvd-folder"];

/// What the module tells `witty-disc-routes`: its discs, its engine's opener, how its settings become a
/// session's preferences, how a title's bytes become a stream, and the limits (16 open, 4 per account, a disc
/// left alone for 30 minutes is closed). The routes and the `disc.playback` feature share it.
pub fn disc_config() -> witty_disc_routes::Config {
    witty_disc_routes::Config {
        module: "wittydvd",
        kinds: &KINDS,
        opener: player::opener(),
        prefs: Arc::new(session_prefs),
        streamer: Arc::new(HostStream),
        // The per-disc "Name titles and scenes" dialog's names, shared by every disc module.
        labels: witty_disc_routes::StoredLabels::shared(),
        limits: witty_disc_routes::Limits::default(),
        // A disc's own start and insert animation, saved in its "Disc settings" dialog, go into its play route, over
        // the module's. What an administrator says is on it goes on the item.
        settings_saved: Some(Arc::new(|cx, item, saved| {
            Box::pin(async move {
                let s = crate::host::CxServer(&cx);
                let defaults = crate::prefs::defaults(&s).await?;
                crate::scan::set_route_with(&s, &item, &saved, defaults).await?;
                witty_disc_routes::say_content(&cx, &item, &saved).await
            })
        })),
        // The film an administrator chose is the main title everywhere a disc plays.
        main_title: Some(Arc::new(|cx, item| {
            Box::pin(async move { Ok(crate::store::choice(&crate::host::CxServer(&cx), &item).await?.map(|c| c.ttn)) })
        })),
        open_files: Some(Arc::new(crate::reader::open_session)),
    }
}

/// The disc sessions' routes (open, presentation, action, close, pictures, sounds, subtitles, dialogs).
pub fn disc_routes() -> witty::web::Router {
    witty_disc_routes::routes_of(disc_config(), DISCS.clone())
}

/// The discs people have open, which the routes serve and a change of someone's limits may close.
static DISCS: std::sync::LazyLock<Arc<witty_disc_routes::Discs>> =
    std::sync::LazyLock::new(|| Arc::new(witty_disc_routes::Discs::new(witty_disc_routes::Limits::default())));

/// `user.limits.changed`: a person's open discs that they may no longer see are closed, and their streams ended.
pub async fn limits_changed(cx: Cx, event: witty::module::Event) -> Result<(), Problem> {
    let person = event.data.get("user").and_then(|v| v.as_str()).unwrap_or_default();
    DISCS.limits_changed(&cx, person).await
}

/// The module's settings as a session's preferences (the viewer's own choices of language and screen are
/// laid over them by the routes).
pub fn session_prefs(s: &witty::host::Settings) -> witty_disc_session::Prefs {
    let p = crate::prefs::Prefs::from_values(&s.values);
    witty_disc_session::Prefs {
        menu_language: p.menu_language,
        audio_language: p.audio_language,
        subtitle_language: p.subtitle_language,
        low_power: p.low_power,
        wide: true,
        dvd_region: i64::from(p.region),
        dvd_parental: i64::from(p.parental),
        country: p.country,
        ..Default::default()
    }
}

/// What the host's `transcode` is asked for (its JSON, as the host's API has it; `media` is the session's own).
pub fn transcode_body(item: &str, media: &witty_disc_session::Media, o: &witty_disc_routes::StreamOptions) -> serde_json::Value {
    let mut body = serde_json::json!({
        "item": item,
        "profile": "video-hls",
        "media": media,
        "output": {"format": "hls", "to": "stream"},
    });
    crate::image_route::name_source(item, &mut body["media"]);
    if o.start > 0.0 {
        body["start"] = o.start.into();
    }
    if o.audio != 0 {
        body["audio"] = format!("{}", o.audio).into();
    }
    if !o.aspect.is_empty() {
        body["aspect"] = o.aspect.clone().into();
    }
    if o.angle > 0 {
        body["angle"] = o.angle.into();
    }
    if o.deinterlace {
        body["deinterlace"] = true.into();
    }
    if o.low_power {
        body["lowPower"] = true.into();
    }
    if o.audio_first {
        body["media"]["audioFirst"] = true.into();
    }
    if o.front_only {
        body["media"]["frontOnly"] = true.into();
    }
    if o.max_height > 0 {
        body["maxHeight"] = o.max_height.into();
    }
    // disc.playback 1.2's `to`: a cut that ends by itself.
    if o.length > 0.0 {
        body["length"] = o.length.into();
    }
    body
}

/// The still of a title at `at`: the file it is kept under in the module's data folder.
pub fn still_body(item: &str, media: &witty_disc_session::Media, at: f64, file: &str) -> serde_json::Value {
    let mut body = serde_json::json!({
        "item": item,
        "profile": "video-hls",
        "media": media,
        "start": at,
        "still": true,
        "maxHeight": 360,
        "output": {"format": "jpeg", "to": format!("data:{file}")},
    });
    crate::image_route::name_source(item, &mut body["media"]);
    body
}

/// The body as the SDK's typed request: a field the host's schema doesn't have is caught here, not by
/// the host.
pub fn typed(body: serde_json::Value) -> Result<witty::host::TranscodeRequest, Problem> {
    serde_json::from_value(body).map_err(|e| Problem::new(500, "WD0505", "A transcode request the SDK doesn't know", e.to_string()))
}

/// Makes a title's bytes into a stream through the host's `transcode`.
struct HostStream;

impl witty_disc_routes::Streamer for HostStream {
    fn stream<'a>(
        &'a self,
        cx: &'a Cx,
        item: &'a str,
        media: &'a witty_disc_session::Media,
        opts: witty_disc_routes::StreamOptions,
    ) -> Pin<Box<dyn Future<Output = Result<witty_disc_routes::Stream, Problem>> + Send + 'a>> {
        Box::pin(async move { witty_disc_routes::transcode(cx, media, &opts, |m, o| typed(transcode_body(item, m, o))).await })
    }

    fn still<'a>(&'a self, cx: &'a Cx, item: &'a str, media: &'a witty_disc_session::Media, at: f64) -> witty_disc_routes::Picture<'a> {
        Box::pin(async move {
            let Some(dir) = witty::data() else {
                return Err(Problem::new(501, "WD0503", "No place to keep pictures", "the module has no data folder"));
            };
            // The same picture is the same file: a disc's chapter is asked for again and again.
            let name = format!("thumbs/{item}/{}-{}.jpg", media.token.replace(['/', '\\', ':'], "_"), (at * 1000.0) as i64);
            let path = dir.join(&name);
            if let Ok(b) = tokio::fs::read(&path).await {
                return Ok(b);
            }
            cx.host().transcode(&typed(still_body(item, media, at, &name))?).await?;
            tokio::fs::read(&path).await.map_err(|e| Problem::new(502, "WD0504", "The picture wasn't made", e.to_string()))
        })
    }
}
