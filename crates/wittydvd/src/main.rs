// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! WittyDVD, a module for WittyMediaServer (module API 7): DVD images with their real menus, chapters,
//! angles and subtitles. The module owns a disc's page and its analysis, which title is the film (and an
//! administrator's choice of another), the names given to titles and chapters, and, through
//! `witty-disc-routes`, the disc sessions. Video goes out through the host's `transcode`.

mod check;
mod cli;
mod commands;
mod disckey;
mod engine_glue;
mod host;
mod identify;
mod image_route;
#[cfg(test)]
mod image_tests;
mod images;
mod model;
mod pictures;
mod prefs;
mod reader;
mod routes;
mod scan;
mod sections;
mod sources;
#[cfg(test)]
mod speed_tests;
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
        if let Some(dir) = witty::data() {
            pictures::forget(&dir, item);
        }
        store::forget_item(&CxServer(&cx), item).await?;
    }
    Ok(())
}

/// An administrator changed the module's settings: a new `dvdStart` or `insertFx` goes into every DVD's play route.
async fn settings_changed(cx: Cx, event: Event) -> Result<(), Problem> {
    let keys: Vec<String> = event.data.get("keys").and_then(|k| serde_json::from_value(k.clone()).ok()).unwrap_or_default();
    if !scan::changes_routes(&keys) {
        return Ok(());
    }
    use check::Checks as _;
    let discs: Vec<String> = check::Real(&cx).discs().await?.into_iter().map(|i| i.id).collect();
    let s = CxServer(&cx);
    scan::settings_changed(&s, &keys, &discs, prefs::defaults(&s).await?).await
}

/// Someone started or stopped playing: a running check rests while anyone is watching.
async fn activity_changed(_: Cx, event: Event) -> Result<(), Problem> {
    check::activity_changed(&check::LINE, &event.data);
    Ok(())
}

/// The module starts: it learns whether anyone is watching now. A host that can't say leaves the checks at
/// full speed until the next change is told.
async fn start(cx: Cx) -> Result<(), Problem> {
    let _ = check::read_activity(cx.host_as_module(), &check::LINE).await;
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
    module().run().await
}

/// The module: every route, event, check and call it answers. The tests run it too, as the made-up host's
/// process.
fn module() -> witty::Module {
    let mut module = witty::Module::new()
        .routes(routes::router())
        .event(events::LIBRARY_ITEM_REMOVED, item_removed)
        .event(events::SETTINGS_CHANGED, settings_changed)
        .event(events::ACTIVITY_CHANGED, activity_changed)
        .event(events::USER_LIMITS_CHANGED, engine_glue::limits_changed)
        .start(start)
        .uninstall(uninstall)
        .check("disc", check::run_library_check)
        .diagnose(check::run_diagnose)
        .identify(identify::on_host)
        .describe(|cx, d| async move {
            // Only a DVD's route needs the setting; other items cost no call.
            let s = CxServer(&cx);
            let defaults = if scan::ours(&d) { prefs::defaults(&s).await? } else { Default::default() };
            scan::describe(&s, &d, defaults).await
        });
    // `disc.playback.dvd`: other modules (TV channels, clip previews) play a disc's titles without its menus.
    module = witty_disc_routes::playback::playback(module, &engine_glue::disc_config(), witty_disc_routes::playback::DVD);
    for name in sources::NAMES {
        // The server strips the module's own name before it calls a source.
        let short = name.strip_prefix("wittydvd.").unwrap_or(name);
        module =
            module.source(short, move |cx, req| async move { sources::answer(&CxServer(&cx), &engine_glue::Real(&cx), name, &req).await });
    }
    for name in commands::NAMES {
        module =
            module.command(name, move |cx, req| async move { commands::run(&CxServer(&cx), &engine_glue::Real(&cx), name, &req).await });
    }
    module
}
