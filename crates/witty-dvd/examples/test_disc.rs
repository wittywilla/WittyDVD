// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! Writes the test kit's plain film as a UDF/ISO 9660 image, for CI to play where the module is installed
//! with nothing else (`.github/workflows/ci.yml`, `clean-install`):
//! `cargo run -p witty-dvd --features testkit --example test_disc -- <out.iso>`.

use std::path::Path;

use witty_dvd::testkit::{ImageOptions, simple_movie};

fn main() {
    let Some(out) = std::env::args().nth(1) else {
        eprintln!("usage: test_disc <out.iso>");
        std::process::exit(2);
    };
    simple_movie()
        .write_image_at(ImageOptions { udf: true, iso: true, ..Default::default() }, Path::new(&out))
        .expect("the image is written");
}
