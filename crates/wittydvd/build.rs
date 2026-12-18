// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! Writes WittyDisc's per-disc dialogs ("Disc settings", "Name titles and scenes") into `views/` at the top of
//! the repository, where `witty.json`'s views point, so `witty check` and `witty pack` find them. Files whose
//! contents are already right are left alone. It also writes the `disc.playback` contract
//! (`disc.playback.json`). Neither is kept in git: both come from the WittyDisc pin.

fn main() {
    let dir = std::env::var("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR");
    let root = std::path::Path::new(&dir).join("../../views");
    if let Err(e) = witty_disc_routes::views::write_to(&root) {
        panic!("can't write the disc dialogs into {}: {e}", root.display());
    }
    // The `disc.playback` contract, where witty.json's `provides` says it is.
    let package = std::path::Path::new(&dir).join("../..");
    if let Err(e) = witty_disc_routes::playback::write_contract(&package) {
        panic!("can't write the disc.playback contract into {}: {e}", package.display());
    }
    println!("cargo:rerun-if-changed=build.rs");
    // Written files are watched too: a fresh checkout that keeps an old target folder (`git clean`, a CI
    // cache) has none of them, and a missing one makes cargo run this again.
    for (name, _) in witty_disc_routes::views::files() {
        println!("cargo:rerun-if-changed={}", root.join(name).display());
    }
    println!("cargo:rerun-if-changed={}", package.join(witty_disc_routes::playback::CONTRACT_FILE).display());
}
