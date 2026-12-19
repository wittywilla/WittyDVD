// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! Tests of the engine as a whole: what it may not contain, and what it needs to start.

use std::path::{Path, PathBuf};

use super::*;

fn engine_sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            engine_sources(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

/// DVD-067. The engine has no network code: the player links it in-process and it must not contain
/// any. The module is what talks to the server. This reads every source file of the engine for the
/// network's names, and its manifest for a crate that has them.
#[test]
fn engine_has_no_network_code() {
    const BANNED: &[&str] = &[
        "std::net",
        "TcpStream",
        "TcpListener",
        "UdpSocket",
        "ToSocketAddrs",
        "reqwest",
        "hyper",
        "tokio::net",
        "tokio_tungstenite",
        "tungstenite",
        "ureq",
        "isahc",
        "surf",
        "attohttpc",
        "curl",
        "native_tls",
        "rustls",
        "openssl",
        "socket2",
        "mio::net",
        "async_std::net",
        "smol::net",
        "libloading",
    ];
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    engine_sources(&root.join("src"), &mut files);
    assert!(files.len() > 20, "the engine's sources were not found");
    for f in files {
        // This file names the banned words to look for them.
        if f.ends_with("engine_tests.rs") {
            continue;
        }
        let text = std::fs::read_to_string(&f).unwrap();
        for (i, line) in text.lines().enumerate() {
            let code = line.split("//").next().unwrap_or("");
            for w in BANNED {
                assert!(!code.contains(w), "{}:{}: the engine uses {w}", f.display(), i + 1);
            }
        }
    }
    let manifest = std::fs::read_to_string(root.join("Cargo.toml")).unwrap();
    for line in manifest.lines().map(str::trim).filter(|l| !l.starts_with('#')) {
        let name = line.split(['=', ' ', '.']).next().unwrap_or("");
        for w in [
            "reqwest",
            "hyper",
            "tokio",
            "ureq",
            "isahc",
            "surf",
            "attohttpc",
            "curl",
            "native-tls",
            "rustls",
            "openssl",
            "socket2",
            "mio",
            "tungstenite",
            "axum",
            "warp",
            "actix-web",
            "async-std",
            "smol",
        ] {
            assert_ne!(name, w, "Cargo.toml has the network crate {w}");
        }
    }
}

/// DVD-060: an engine call needs a disc. Nothing named, or nothing that is a disc, is refused: the
/// player's `open` says so, and so does the engine for a folder with no VIDEO_TS.
#[test]
fn an_engine_call_needs_a_disc() {
    use crate::testkit::*;
    let dir = TempDir::new().unwrap();
    let fs = witty_disc_fs::open_path(dir.path());
    match fs {
        Err(_) => {}
        Ok(fs) => assert!(player::open(fs, false, Default::default()).is_err(), "a folder with no disc in it opened"),
    }
    assert!(Opened::open(dir.path().join("nothing-here").to_str().unwrap()).is_err(), "a path that is no disc opened");
}
