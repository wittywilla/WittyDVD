// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The scan hook (`extends.scan`, `describe` only): when the host describes a DVD it found, the module sets the
//! item's play route to its own disc player, so every card, row and page of the server plays the disc with its
//! menus (DSC-026). The host still identifies the files; the module claims nothing.

use crate::{engine_glue::KINDS, host::Server, sections::PLAY};
use witty::{
    Problem,
    module::{Describe, Described},
};

/// The play route of a disc: `/play/disc/wittydvd/{item}`.
pub fn play_route(item: &str) -> String {
    format!("{PLAY}{item}")
}

/// Describes an item: for a DVD, sets its play route. It adds nothing to the description. A refusal means
/// another module owns the item's link, which is fine and is not tried again.
pub async fn describe<S: Server>(s: &S, d: &Describe) -> Result<Described, Problem> {
    if KINDS.contains(&d.kind.as_str()) && crate::store::valid_id(&d.item) {
        match s.set_play_route(&d.item, &play_route(&d.item)).await {
            Err(p) if p.status >= 500 => return Err(p),
            _ => {}
        }
    }
    Ok(Described::default())
}
