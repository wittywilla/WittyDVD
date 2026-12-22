// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! A DVD's sections on its page in every app (`screens.json`: `inserts` into the built-in `detail` page):
//! feature, scenes, episodes, other versions, bonus material, disc menus, why this title, diagnosis, and the
//! refusal of an encrypted disc. Each section is an SDUI source the host asks for with `uiSource`. A source
//! answers for DVDs only: for anything else, or a disc the person may not see, it answers nothing.

use crate::{
    engine_glue::{Engine, Want},
    host::Server,
    prefs::Prefs,
    routes::{disc, is_dvd},
    sections::{self, Rows},
    store,
};
use serde_json::Value;
use std::collections::BTreeMap;
use witty::{
    Problem,
    module::{SourceAnswer, SourceRequest},
};

/// The source names, as `screens.json` has them (`wittydvd.<name>`).
pub const NAMES: [&str; 9] = [
    "wittydvd.refusal",
    "wittydvd.feature",
    "wittydvd.scenes",
    "wittydvd.episodes",
    "wittydvd.versions",
    "wittydvd.bonus",
    "wittydvd.menus",
    "wittydvd.why",
    "wittydvd.copy",
];

/// The sources that need the disc's page, not only its ranking.
fn wants_page(source: &str) -> bool {
    ["wittydvd.feature", "wittydvd.scenes", "wittydvd.bonus", "wittydvd.menus"].contains(&source)
}

/// The disc a source is about: its `item` parameter, as text.
pub fn item_param(req: &SourceRequest) -> Option<String> {
    match req.params.get("item") {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    }
}

/// Answers one source for the person asking.
pub async fn answer<S: Server, E: Engine>(s: &S, e: &E, source: &str, req: &SourceRequest) -> Result<SourceAnswer, Problem> {
    let nothing = || Ok(SourceAnswer::default());
    let (Some(who), Some(id)) = (s.who().filter(|w| !w.id.is_empty()), item_param(req)) else { return nothing() };
    let item = match disc(s, &id).await {
        Ok(i) if is_dvd(&i) => i,
        // Another module's disc, or not this person's: no section.
        Err(p) if matches!(p.status, 400 | 403 | 404) => return nothing(),
        Err(p) => return Err(p),
        Ok(_) => return nothing(),
    };
    let choice = store::choice(s, &id).await?;
    let mut info = e.disc(&item, Want { page: wants_page(source) }).await?;
    if let Some(c) = &choice {
        info = info.with_main(c.ttn);
    }
    let extra = play_extra(s, &id).await?;
    let labels = store::labels(s, &id).await?;
    if let Some(p) = info.page.as_mut() {
        labels.apply(p);
    }
    let parental = if source == "wittydvd.versions" { Prefs::from_values(&s.settings().await?).parental } else { 0 };
    // The Scenes shelf shows the pictures made so far and has the rest made in the background.
    let pictures = match info.page.as_ref().and_then(|p| p.main.as_ref()) {
        Some(m) if source == "wittydvd.scenes" && !info.scrambled && m.chapters.len() >= 2 => e.scene_pictures(&item, m).await,
        _ => BTreeMap::new(),
    };
    Ok(sections::answer(&Rows {
        source,
        item: &id,
        info: &info,
        labels: &labels,
        choice: choice.as_ref(),
        who,
        req,
        play_extra: &extra,
        parental,
        pictures: &pictures,
    }))
}

/// What a disc's play addresses add for the insert animation: `&fx=on` or `&fx=off` when it was set for this
/// disc (WittyDisc's per-disc dialog), else `&fx=off` when the module's `insertFx` is off. Each row keeps its own
/// `mode` (the film, a chapter, a menu), so the disc's start mode is not taken from here.
pub async fn play_extra<S: Server>(s: &S, item: &str) -> Result<String, Problem> {
    let mut settings: witty_disc_routes::DiscSettings = match s.stored(&witty_disc_routes::settings_key(item)).await? {
        Some(v) => serde_json::from_value(v).unwrap_or_default(),
        None => Default::default(),
    };
    // The module's setting is read only when the disc has none of its own.
    if settings.insert_fx.is_empty() && !crate::prefs::defaults(s).await?.insert_fx {
        settings.insert_fx = "off".into();
    }
    let q = witty_disc_routes::play_query(&settings);
    Ok(q.split('&').filter(|p| p.starts_with("fx=")).map(|p| format!("&{p}")).collect())
}
