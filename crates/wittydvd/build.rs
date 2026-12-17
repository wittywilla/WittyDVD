// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! Writes WittyDisc's per-disc dialogs ("Disc settings", "Name titles and scenes") into `views/` at the top of
//! the repository, where `witty.json`'s views point, so `witty check` and `witty pack` find them. Files whose
//! contents are already right are left alone. `views/` is not kept in git: it comes from the WittyDisc pin.

fn main() {
    let dir = std::env::var("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR");
    let root = std::path::Path::new(&dir).join("../../views");
    if let Err(e) = witty_disc_routes::views::write_to(&root) {
        panic!("can't write the disc dialogs into {}: {e}", root.display());
    }
    println!("cargo:rerun-if-changed=build.rs");
}
