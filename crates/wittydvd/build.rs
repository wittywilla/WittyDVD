// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! Writes WittyDisc's per-disc dialogs ("Disc settings", "Name titles and scenes") into `views/` at the top of
//! the repository, where `witty.json`'s views point, so `witty check` and `witty pack` find them. Files whose
//! contents are already right are left alone. The setup step's view (`views/disc-setup`, kept in git) gets the
//! dialogs' shared files (`style.css`, `dialog.js`, `witty.js`) beside its own. It also writes the `disc.playback.dvd` contract
//! (`disc.playback.dvd.json`). Neither is kept in git: both come from the WittyDisc pin.

/// The dialogs' files the setup step shares.
const SHARED: [&str; 3] = ["style.css", "dialog.js", "witty.js"];

fn main() {
    let dir = std::env::var("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR");
    let root = std::path::Path::new(&dir).join("../../views");
    if let Err(e) = witty_disc_routes::views::write_to(&root) {
        panic!("can't write the disc dialogs into {}: {e}", root.display());
    }
    // The setup step uses the disc dialogs' look, theme and bridge, as they are in the pin.
    for (name, text) in witty_disc_routes::views::files() {
        let Some(shared) = name.strip_prefix("disc-settings/").filter(|n| SHARED.contains(n)) else { continue };
        let to = root.join("disc-setup").join(shared);
        if std::fs::read_to_string(&to).is_ok_and(|have| have == text) {
            continue;
        }
        if let Err(e) = std::fs::write(&to, text) {
            panic!("can't write {}: {e}", to.display());
        }
    }
    // The `disc.playback.dvd` contract, where witty.json's `provides` says it is.
    let package = std::path::Path::new(&dir).join("../..");
    if let Err(e) = witty_disc_routes::playback::write_contract(&package, witty_disc_routes::playback::DVD) {
        panic!("can't write the disc.playback.dvd contract into {}: {e}", package.display());
    }
    println!("cargo:rerun-if-changed=build.rs");
    // Written files are watched too: a fresh checkout that keeps an old target folder (`git clean`, a CI
    // cache) has none of them, and a missing one makes cargo run this again.
    for (name, _) in witty_disc_routes::views::files() {
        println!("cargo:rerun-if-changed={}", root.join(name).display());
    }
    for name in SHARED {
        println!("cargo:rerun-if-changed={}", root.join("disc-setup").join(name).display());
    }
    println!(
        "cargo:rerun-if-changed={}",
        package.join(witty_disc_routes::playback::contract_file(witty_disc_routes::playback::DVD)).display()
    );
}
