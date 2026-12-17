// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! What the module keeps, in the host's store (capability `store`), as the module itself: an administrator's
//! names for a disc's titles and chapters (`labels/<item>`), and the film an administrator chose
//! (`choice/<item>`). In 0.9 the first was a database in the module's data folder and the second a column of
//! the server's item; both are the module's own now.

use crate::{
    host::Server,
    model::{Choice, Labels},
};
use serde_json::{Value, json};
use witty::Problem;

/// Where the names of a disc's titles and chapters are kept.
pub const LABELS: &str = "labels/";
/// Where an administrator's choice of film is kept.
pub const CHOICE: &str = "choice/";

/// An item's id, as far as it may be part of a key: letters, digits, `-` and `_`, at most 64.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// A disc's names (never missing: a disc with none has empty maps).
pub async fn labels<S: Server>(s: &S, item: &str) -> Result<Labels, Problem> {
    Ok(s.stored(&format!("{LABELS}{item}")).await?.and_then(|v| serde_json::from_value::<Labels>(v).ok()).unwrap_or_default().clean())
}

/// Replaces a disc's names with the cleaned ones; with none left the disc is forgotten.
pub async fn set_labels<S: Server>(s: &S, item: &str, l: &Labels) -> Result<Labels, Problem> {
    let l = l.clean();
    let key = format!("{LABELS}{item}");
    if l == Labels::default() {
        s.forget(&key).await?;
    } else {
        s.store(&key, json!({"titles": l.titles, "chapters": l.chapters})).await?;
    }
    Ok(l)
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
    s.forget(&format!("{LABELS}{item}")).await?;
    s.forget(&format!("{CHOICE}{item}")).await
}

/// Drops everything the module keeps, when it is removed and its data is not kept.
pub async fn forget_all<S: Server>(s: &S) -> Result<(), Problem> {
    for prefix in [LABELS, CHOICE] {
        for key in s.keys(prefix).await? {
            s.forget(&key).await?;
        }
    }
    Ok(())
}
