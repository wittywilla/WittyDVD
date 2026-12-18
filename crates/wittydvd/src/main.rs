// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! WittyDVD, a module for WittyMediaServer (module API 7): DVD images with their real menus, chapters,
//! angles and subtitles. The module owns a disc's page and its analysis, which title is the film (and an
//! administrator's choice of another), the names given to titles and chapters, and, through
//! `witty-disc-routes`, the disc sessions. Video goes out through the host's `transcode`.

mod check;
mod cli;
mod disckey;
mod engine_glue;
mod host;
mod model;
mod prefs;
mod reader;
mod routes;
mod scan;
mod sections;
mod sources;
mod store;
#[cfg(test)]
mod tests;

use host::CxServer;
use witty::{
    Cx, Problem, events,
    module::{Event, Uninstall},
};

/// A disc's item went: what was kept about it goes too.
async fn item_removed(cx: Cx, event: Event) -> Result<(), Problem> {
    let item = event.data.get("item").and_then(|v| v.as_str()).unwrap_or_default();
    if store::valid_id(item) {
        store::forget_item(&CxServer(&cx), item).await?;
    }
    Ok(())
}

/// The module is removed: its names and choices go unless the administrator keeps the data.
async fn uninstall(cx: Cx, u: Uninstall) -> Result<(), Problem> {
    if u.remove_data { store::forget_all(&CxServer(&cx)).await } else { Ok(()) }
}

// One thread is enough for work that is mostly waiting, and it keeps the module small.
#[tokio::main(flavor = "current_thread")]
async fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(cmd) = args.first().filter(|a| cli::is_command(a)) {
        return cli::run(cmd, &args[1..]);
    }
    let mut module = witty::Module::new()
        .routes(routes::router())
        .event(events::LIBRARY_ITEM_REMOVED, item_removed)
        .uninstall(uninstall)
        .check("disc", check::run_library_check)
        .describe(|cx, d| async move { scan::describe(&CxServer(&cx), &d).await });
    // `disc.playback`: other modules (TV channels, clip previews) play a disc's titles without its menus.
    module = witty_disc_routes::playback::playback(module, &engine_glue::disc_config());
    for name in sources::NAMES {
        module =
            module.source(name, move |cx, req| async move { sources::answer(&CxServer(&cx), &engine_glue::Real(&cx), name, &req).await });
    }
    module.run().await
}
