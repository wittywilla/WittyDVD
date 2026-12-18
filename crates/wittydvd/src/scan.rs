// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The scan hook (`extends.scan`, `describe` only): when the host describes a DVD it found, the module sets the
//! item's play route to its own disc player, so every card, row and page of the server plays the disc with its
//! menus (DSC-026). The host still identifies the files; the module claims nothing.
//!
//! The route says how the disc starts (`dvdStart`, SET-105): the disc's own settings first, then the module's
//! setting. When an administrator changes `dvdStart`, every DVD's route is set again.

use crate::{engine_glue::KINDS, host::Server, sections::PLAY};
use witty::{
    Problem,
    module::{Describe, Described},
};
use witty_disc_routes::{DiscSettings, play_query, settings_key};

/// The play route of a disc: `/play/disc/wittydvd/{item}`, and after a `?` how it starts and whether the insert
/// animation shows, when those aren't the player's defaults. `start_title` is the module's `dvdStart`; the disc's
/// own settings come first.
pub fn play_route(item: &str, own: &DiscSettings, start_title: bool) -> String {
    let mut s = own.clone();
    if s.play_mode.is_empty() && start_title {
        s.play_mode = "title".into();
    }
    match play_query(&s) {
        q if q.is_empty() => format!("{PLAY}{item}"),
        q => format!("{PLAY}{item}?{q}"),
    }
}

/// Sets a DVD's play route. A refusal means another module owns the item's link, which is fine and is not
/// tried again; only the server failing is an error.
pub async fn set_route<S: Server>(s: &S, item: &str, start_title: bool) -> Result<(), Problem> {
    let own: DiscSettings = s.stored(&settings_key(item)).await?.and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default();
    set_route_with(s, item, &own, start_title).await
}

/// Sets a DVD's play route from its own settings as given (the dialog's save, which already wrote them). Only
/// a DVD's route; anything else is left alone.
pub async fn set_route_with<S: Server>(s: &S, item: &str, own: &DiscSettings, start_title: bool) -> Result<(), Problem> {
    if !crate::store::valid_id(item) {
        return Ok(());
    }
    match s.set_play_route(item, &play_route(item, own, start_title)).await {
        Err(p) if p.status >= 500 => Err(p),
        _ => Ok(()),
    }
}

/// Describes an item: for a DVD, sets its play route. It adds nothing to the description.
pub async fn describe<S: Server>(s: &S, d: &Describe, start_title: bool) -> Result<Described, Problem> {
    if KINDS.contains(&d.kind.as_str()) && crate::store::valid_id(&d.item) {
        set_route(s, &d.item, start_title).await?;
    }
    Ok(Described::default())
}

/// `settings.changed`: when `dvdStart` is among the keys, sets the route of every DVD again.
pub async fn settings_changed<S: Server>(s: &S, keys: &[String], discs: &[String], start_title: bool) -> Result<(), Problem> {
    if !keys.iter().any(|k| k == "dvdStart") {
        return Ok(());
    }
    for item in discs.iter().filter(|i| crate::store::valid_id(i)) {
        set_route(s, item, start_title).await?;
    }
    Ok(())
}
