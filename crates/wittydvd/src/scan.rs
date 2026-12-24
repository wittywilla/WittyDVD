// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The scan hook (`extends.scan`, `describe` only): when the host describes a DVD it found, the module sets the
//! item's play route to its own disc player, so every card, row and page of the server plays the disc with its
//! menus (DSC-026). The host still identifies the files; the module claims nothing.
//!
//! The route says how the disc starts (`dvdStart`, SET-105) and whether the insert animation shows (`insertFx`):
//! the disc's own settings first, then the module's. When an administrator changes either, every DVD's route is
//! set again.

use crate::{
    engine_glue::KINDS,
    host::Server,
    prefs::{Defaults, ROUTE_KEYS},
    sections::PLAY,
};
use witty::{
    Problem,
    module::{Describe, Described},
};
use witty_disc_routes::{CONTENT_FIELD, DiscSettings, play_query, settings_key};

/// The play route of a disc: `/play/disc/wittydvd/{item}`, and after a `?` how it starts and whether the insert
/// animation shows, when those aren't the player's defaults. The disc's own settings come first, then the
/// module's (`d`).
pub fn play_route(item: &str, own: &DiscSettings, d: Defaults) -> String {
    let mut s = own.clone();
    if s.play_mode.is_empty() && d.start_title {
        s.play_mode = "title".into();
    }
    if s.insert_fx.is_empty() && !d.insert_fx {
        s.insert_fx = "off".into();
    }
    match play_query(&s) {
        q if q.is_empty() => format!("{PLAY}{item}"),
        q => format!("{PLAY}{item}?{q}"),
    }
}

/// A DVD's own settings, as an administrator saved them.
async fn own<S: Server>(s: &S, item: &str) -> Result<DiscSettings, Problem> {
    Ok(s.stored(&settings_key(item)).await?.and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default())
}

/// Sets a DVD's play route. A refusal means another module owns the item's link, which is fine and is not
/// tried again; only the server failing is an error.
pub async fn set_route<S: Server>(s: &S, item: &str, d: Defaults) -> Result<(), Problem> {
    set_route_with(s, item, &own(s, item).await?, d).await
}

/// Sets a DVD's play route from its own settings as given (the dialog's save, which already wrote them). Only
/// a DVD's route; anything else is left alone.
pub async fn set_route_with<S: Server>(s: &S, item: &str, own: &DiscSettings, d: Defaults) -> Result<(), Problem> {
    if !crate::store::valid_id(item) {
        return Ok(());
    }
    match s.set_play_route(item, &play_route(item, own, d)).await {
        Err(p) if p.status >= 500 => Err(p),
        _ => Ok(()),
    }
}

/// Whether a described item is a DVD: by its kind or this module's word for it, or, for a disc the server
/// named itself, the disc's format as its kind.
pub fn ours(d: &Describe) -> bool {
    let known = |k: &str| k == "dvd" || KINDS.contains(&k);
    known(&d.kind) || d.module_kind.as_deref().is_some_and(known)
}

/// Describes an item: for a DVD, sets its play route, and says what is on it when an administrator said so
/// (DSC-024). It adds nothing else to the description.
pub async fn describe<S: Server>(s: &S, d: &Describe, defaults: Defaults) -> Result<Described, Problem> {
    if ours(d) && crate::store::valid_id(&d.item) {
        let own = own(s, &d.item).await?;
        set_route_with(s, &d.item, &own, defaults).await?;
        if let Some(content) = own.content_words() {
            return Ok(Described { fields: [(CONTENT_FIELD.to_owned(), content.into())].into(), ..Default::default() });
        }
    }
    Ok(Described::default())
}

/// `settings.changed`: when `dvdStart` or `insertFx` is among the keys, sets the route of every DVD again.
pub async fn settings_changed<S: Server>(s: &S, keys: &[String], discs: &[String], d: Defaults) -> Result<(), Problem> {
    if !changes_routes(keys) {
        return Ok(());
    }
    for item in discs.iter().filter(|i| crate::store::valid_id(i)) {
        set_route(s, item, d).await?;
    }
    Ok(())
}

/// Whether a change of these settings changes the DVDs' play routes.
pub fn changes_routes(keys: &[String]) -> bool {
    keys.iter().any(|k| ROUTE_KEYS.contains(&k.as_str()))
}
