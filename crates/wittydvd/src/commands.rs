// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! A disc page's commands (`wittydvd:<op>` in screens.json). The server strips `wittydvd:` and calls
//! the module's `uiCommand` with the name. Each command answers an SDUI Answer: `{"refresh": true}` when it
//! is done, and `errors` (a field to a message) when a param is wrong, which keeps the form open. A
//! `Problem` is only for a failure: no item, someone who isn't an administrator, or a disc that can't be
//! read.

use serde_json::{Value, json};
use witty::{
    Problem,
    module::{CommandAnswer, CommandRequest},
};

use crate::{
    engine_glue::Engine,
    host::Server,
    routes::{self, ChooseBody, RankBody},
};

/// The commands, by the name the server calls them with.
pub const NAMES: [&str; 3] = ["choose", "clearChoice", "rank"];

/// Nothing more to say: the app reloads the page's sections.
fn refresh() -> CommandAnswer {
    CommandAnswer::from([("refresh".to_owned(), Value::Bool(true))])
}

/// A wrong field: the app keeps the form open and shows the message by it.
fn field_error(field: &str, message: &str) -> CommandAnswer {
    CommandAnswer::from([("errors".to_owned(), json!({ field: message }))])
}

/// The title a command names, as a number or as the digits a form sends.
fn ttn_of(v: Option<&Value>) -> Option<i64> {
    match v? {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
    .filter(|t| *t >= 0)
}

/// Runs one command for the person asking.
pub async fn run<S: Server, E: Engine>(s: &S, e: &E, name: &str, req: &CommandRequest) -> Result<CommandAnswer, Problem> {
    if !NAMES.contains(&name) {
        return Err(Problem::new(404, "WM4001", "No such command", format!("WittyDVD has no command {name}.")));
    }
    let item = req.item.as_deref().filter(|i| !i.is_empty()).ok_or_else(|| Problem::mismatch("Say which disc: item."))?;
    match name {
        "choose" => {
            let Some(ttn) = ttn_of(req.params.get("ttn")) else {
                return Ok(field_error("ttn", "Say which title."));
            };
            match routes::do_choose(s, e, item, ChooseBody { ttn: Some(ttn) }).await {
                Ok(_) => Ok(refresh()),
                // A title the disc doesn't have is the form's to fix.
                Err(p) if p.status == 400 => Ok(field_error("ttn", &p.detail)),
                Err(p) => Err(p),
            }
        }
        "clearChoice" => routes::do_clear_choice(s, e, item).await.map(|_| refresh()),
        _ => routes::do_rank(s, e, item, RankBody::default()).await.map(|_| refresh()),
    }
}
