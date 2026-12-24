// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! What the module keeps, in the host's store (capability `store`), as the module itself: the film an
//! administrator chose (`choice/<item>`). An administrator's names for a disc's titles and chapters, and the
//! disc's own settings, are WittyDisc's per-disc dialogs' (`disc.<item>.names`, `disc.<item>.settings`): the
//! same store, read here and written by those dialogs, the same for every disc module. Each person's sound,
//! subtitles and angle (`disc.<item>.memory.<person>`) are WittyDisc's too.

use crate::{
    host::Server,
    model::{Choice, Labels},
};
use serde_json::Value;
use witty::Problem;

/// Where an administrator's choice of film is kept.
pub const CHOICE: &str = "choice/";

/// An item's id, as far as it may be part of a key: letters, digits, `-` and `_`, at most 64.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// A disc's names (never missing: a disc with none has empty maps).
pub async fn labels<S: Server>(s: &S, item: &str) -> Result<Labels, Problem> {
    Ok(s.stored(&witty_disc_routes::names_key(item))
        .await?
        .and_then(|v| serde_json::from_value::<Labels>(v).ok())
        .unwrap_or_default()
        .clean())
}

/// The film an administrator chose for a disc, if one did.
pub async fn choice<S: Server>(s: &S, item: &str) -> Result<Option<Choice>, Problem> {
    Ok(s.stored(&format!("{CHOICE}{item}")).await?.and_then(|v| serde_json::from_value(v).ok()))
}

/// Makes a title the disc's film.
pub async fn set_choice<S: Server>(s: &S, item: &str, c: &Choice) -> Result<(), Problem> {
    s.store(&format!("{CHOICE}{item}"), serde_json::to_value(c).unwrap_or(Value::Null)).await
}

/// Forgets the choice: the engine's pick is the film again.
pub async fn clear_choice<S: Server>(s: &S, item: &str) -> Result<(), Problem> {
    s.forget(&format!("{CHOICE}{item}")).await
}

/// Drops everything kept about a disc, when its item is gone.
pub async fn forget_item<S: Server>(s: &S, item: &str) -> Result<(), Problem> {
    s.forget(&witty_disc_routes::names_key(item)).await?;
    s.forget(&witty_disc_routes::settings_key(item)).await?;
    // Each person's sound, subtitles and angle for it.
    for key in s.keys(&witty_disc_routes::memory_prefix(item)).await? {
        s.forget(&key).await?;
    }
    s.forget(&format!("{CHOICE}{item}")).await
}

/// Drops everything the module keeps, when it is removed and its data is not kept.
pub async fn forget_all<S: Server>(s: &S) -> Result<(), Problem> {
    // `disc.` holds the per-disc dialogs' names and settings.
    for prefix in [CHOICE, "disc."] {
        for key in s.keys(prefix).await? {
            s.forget(&key).await?;
        }
    }
    Ok(())
}
