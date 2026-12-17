// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The tests of `wire` (Go: `wire/wire_test.go`, `nonetwork_test.go`). The helper's own tests became the
//! module's (see `docs/port-notes/tools.md`); what is here is the shapes.

use std::path::{Path, PathBuf};

use super::wire::*;
use super::*;

fn test_pgc() -> PGC {
    let mut p = PGC {
        duration: 12.5,
        programs: vec![1, 2],
        cells: vec![Cell { first_sector: 5, last_sector: 9, duration: 12.5, ..Default::default() }],
        pre: vec![Command([1, 2, 3, 0, 0, 0, 0, 0])],
        ..Default::default()
    };
    p.subp_control[3] = Some(SubpControl { narrow: 3, wide: 4, ..Default::default() });
    p.subp_control[4] = Some(SubpControl::default()); // stream 0 in every mode: not the same as absent
    p.audio_control[0] = -1;
    p
}

fn entry(entry: bool) -> PGCEntry {
    PGCEntry { entry, pgc: Some(Arc::new(test_pgc())), ..Default::default() }
}

use std::sync::Arc;

/// A missing sub-picture stream arrives missing, a stream 0 does not, and nothing is lost on the way.
#[test]
fn disc_round_trip() {
    let mut vts = std::collections::BTreeMap::new();
    vts.insert(
        1,
        VTS {
            number: 1,
            pgcs: vec![entry(true)],
            menus: vec![LangUnit { pgcs: vec![entry(false)], ..Default::default() }],
            ptt: vec![vec![PTT { pgcn: 1, pgn: 1 }]],
            time_maps: vec![TimeMap { unit: 1, entries: vec![3, 4] }],
            ..Default::default()
        },
    );
    let d = Disc {
        vmg: Some(VMG {
            first_play: Some(test_pgc()),
            titles: vec![TitleSearch { number: 1, vts: 1, vts_title: 1, vts_sector: 7, ..Default::default() }],
            menus: vec![LangUnit { language: "en".into(), pgcs: vec![entry(false)], ..Default::default() }],
            ..Default::default()
        }),
        vts,
        ..Default::default()
    };
    let b = encode_disc(&d).unwrap();
    assert!(d.vmg.as_ref().unwrap().first_play.as_ref().unwrap().subp_control[0].is_none(), "the disc was left marked");
    let got = decode_disc(&b).unwrap();
    let vmg = got.vmg.as_ref().unwrap();
    let v1 = &got.vts[&1];
    let pgcs = [
        vmg.first_play.clone().unwrap(),
        (*vmg.menus[0].pgcs[0].pgc.clone().unwrap()).clone(),
        (*v1.pgcs[0].pgc.clone().unwrap()).clone(),
        (*v1.menus[0].pgcs[0].pgc.clone().unwrap()).clone(),
    ];
    for p in pgcs {
        assert!(p.subp_control[0].is_none() && p.subp_control[31].is_none(), "an absent stream arrived: {:?}", p.subp_control[0]);
        assert!(p.subp_control[3].is_some_and(|s| s.wide == 4) && p.subp_control[4].is_some(), "a stream was lost");
        assert!(p.audio_control[0] == -1 && p.cells.len() == 1 && p.pre[0].0[2] == 3, "{p:?}");
    }
    assert_eq!(vmg.titles[0].vts_sector, 7, "fields the plain JSON form leaves out must survive");
    assert_eq!(v1.ptt[0][0].pgcn, 1);
    assert_eq!(v1.time_maps[0].entries, vec![3, 4]);
    // Not the right number of streams is a lie, not a panic.
    let mut w = WireDisc::from_disc(&d);
    w.vmg.as_mut().unwrap().first_play.as_mut().unwrap().subp_control.pop();
    assert!(decode_disc(&serde_json::to_vec(&w).unwrap()).is_err());
}

#[test]
fn step_round_trip() {
    let st = Step {
        kind: StepKind::Menu,
        domain: Domain::Vtsm,
        domain_name: "vtsm".into(),
        still_sec: f64::INFINITY,
        serial: 9,
        title: Some(TitleInfo { cells: vec![Cell { last_sector: 4, ..Default::default() }], ..Default::default() }),
        ..Default::default()
    };
    let mut regs = Registers::new(&RegisterOptions::default());
    regs.gprm[3] = 77;
    let b = encode_nav(Some(&st), &regs, true).unwrap();
    let a = decode_nav(&b).unwrap();
    let step = a.step.unwrap().into_step().unwrap();
    assert!(step.still_sec.is_infinite() && step.still_sec > 0.0);
    assert_eq!(step.domain, Domain::Vtsm);
    assert_eq!(step.title.unwrap().cells[0].last_sector, 4);
    assert!(a.synced);
    assert_eq!(a.regs.into_registers().unwrap().gprm[3], 77);
    // A navigator with nothing to say says so.
    let b = encode_nav(None, &regs, false).unwrap();
    assert!(decode_nav(&b).unwrap().step.is_none());
    // A domain that does not exist is a lie.
    let mut w = WireStep::from_step(&st);
    w.domain = 9;
    assert!(w.into_step().is_err());
}

fn pix(w: usize, h: usize, v: u8) -> Vec<u8> {
    vec![v; w * h * 4]
}

fn rgba(x: i32, y: i32, w: i32, h: i32, v: u8) -> Option<Arc<RGBA>> {
    Some(Arc::new(RGBA { x, y, width: w, height: h, pix: pix(w as usize, h as usize, v) }))
}

fn test_menu() -> MenuPicture {
    MenuPicture {
        frame_w: 720,
        frame_h: 480,
        aspect: 4.0 / 3.0,
        default_button: 2,
        normal: rgba(1, 2, 3, 2, 7),
        buttons: vec![
            MenuButton {
                n: 1,
                cmd: Command([9, 0, 0, 0, 0, 0, 0, 0]),
                cmd_text: "x".into(),
                select: rgba(0, 0, 1, 1, 8),
                action: Some(Arc::new(RGBA { x: 5, ..Default::default() })),
                ..Default::default()
            },
            MenuButton { n: 2, ..Default::default() },
        ],
        ..Default::default()
    }
}

#[test]
fn menu_round_trip() {
    let p = test_menu();
    let b = encode_menu(&p).unwrap();
    let got = decode_menu(&b).unwrap();
    let normal = got.normal.as_ref().unwrap();
    assert!(normal.x == 1 && normal.pix[23] == 7 && normal.pix.len() == 24);
    assert!(got.buttons[0].select.as_ref().unwrap().pix[3] == 8 && got.buttons[0].cmd.0[0] == 9);
    assert!(got.buttons[0].action.as_ref().unwrap().x == 5 && got.buttons[1].select.is_none() && got.default_button == 2);
    assert_eq!(got, p);
}

/// What a fork might send: every one is an error, not a panic or a large allocation.
#[test]
fn menu_lies() {
    let p = MenuPicture { normal: rgba(0, 0, 2, 2, 0), ..Default::default() };
    let good = encode_menu(&p).unwrap();
    let head =
        serde_json::to_vec(&MenuHead { normal: Some(PicHead { x: 0, y: 0, width: 1 << 30, height: 1 << 30 }), ..Default::default() })
            .unwrap();
    let mut huge = (head.len() as u32).to_be_bytes().to_vec();
    huge.extend_from_slice(&head);
    let mut long = good.clone();
    long.push(1);
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("empty", vec![]),
        ("short", good[..2].to_vec()),
        ("cut", good[..good.len() - 1].to_vec()),
        ("left over", long),
        ("huge picture", huge),
        ("huge header", vec![0xff, 0xff, 0xff, 0xff, 1, 2, 3]),
        ("not json", vec![0, 0, 0, 3, 1, 2, 3]),
        ("past the bytes", vec![0, 0, 1, 0, 1, 2, 3]),
    ];
    for (name, b) in cases {
        assert!(decode_menu(&b).is_err(), "{name}: accepted");
    }
    // A size that doesn't match the pixels isn't sent at all.
    let bad =
        MenuPicture { normal: Some(Arc::new(RGBA { width: 2, height: 2, pix: vec![0; 3], ..Default::default() })), ..Default::default() };
    assert!(encode_menu(&bad).is_err(), "a broken picture was sent");

    // A menu that lies about its buttons: a number no disc has, a number twice, a way to a button that
    // can't exist, a default button it doesn't have, a place outside any picture.
    let button = |n: i64| MenuButton { n, ..Default::default() };
    let menus: Vec<(&str, MenuPicture)> = vec![
        ("button 0", MenuPicture { buttons: vec![button(0)], ..Default::default() }),
        ("button 64", MenuPicture { buttons: vec![button(64)], ..Default::default() }),
        ("twice", MenuPicture { buttons: vec![button(1), button(1)], ..Default::default() }),
        ("way out", MenuPicture { buttons: vec![MenuButton { n: 1, up: 70, ..Default::default() }], ..Default::default() }),
        ("no such default", MenuPicture { buttons: vec![button(1)], default_button: 5, ..Default::default() }),
        ("no such forced select", MenuPicture { buttons: vec![button(1)], forced_select: 2, ..Default::default() }),
        ("outside", MenuPicture { buttons: vec![MenuButton { n: 1, x1: 1 << 20, ..Default::default() }], ..Default::default() }),
    ];
    for (name, m) in menus {
        let b = encode_menu(&m).unwrap();
        assert!(decode_menu(&b).is_err(), "{name}: accepted");
    }
}

#[test]
fn subs_round_trip_and_lies() {
    let c = CellSubs {
        base_ptm: 90000,
        units: vec![
            SPUUnit { stream: 2, sector: 5, pts: -1, bytes: vec![1, 2] },
            SPUUnit { stream: 31, sector: 6, pts: 1 << 40, bytes: vec![3] },
        ],
    };
    let b = encode_subs(&c);
    assert_eq!(decode_subs(&b).unwrap(), c);
    assert!(decode_subs(&encode_subs(&CellSubs::default())).unwrap().units.is_empty());
    let many = [0u32.to_be_bytes(), 0xffff_ffffu32.to_be_bytes()].concat();
    let mut big_unit = b.clone();
    big_unit[SUBS_HEAD + 16..SUBS_HEAD + 20].copy_from_slice(&0xffff_ffffu32.to_be_bytes());
    let mut left = b.clone();
    left.push(1);
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("empty", vec![]),
        ("short", b[..4].to_vec()),
        ("cut", b[..b.len() - 1].to_vec()),
        ("left over", left),
        ("too many units", many),
        ("huge unit", big_unit),
    ];
    for (name, x) in cases {
        assert!(decode_subs(&x).is_err(), "{name}: accepted");
    }
}

#[test]
fn decode_limits() {
    assert!(matches!(decode_disc(&vec![b' '; MAX_DISC_ANSWER + 1]), Err(WireError::TooLarge { .. })), "an oversized disc was read");
    assert!(matches!(decode_nav(&vec![b' '; MAX_STEP_ANSWER + 1]), Err(WireError::TooLarge { .. })), "an oversized step was read");
    assert!(matches!(decode_pgc(&vec![b' '; MAX_PGC_ANSWER + 1]), Err(WireError::TooLarge { .. })), "an oversized program chain was read");
    assert!(matches!(decode_extents(&vec![b' '; MAX_EXTENTS_ANSWER + 1]), Err(WireError::TooLarge { .. })), "an oversized list was read");
    assert!(
        matches!(decode_runs(&vec![b' '; MAX_EXTENTS_ANSWER + 1]), Err(WireError::TooLarge { .. })),
        "an oversized list of runs was read"
    );
    assert!(
        matches!(decode_ranking(&vec![b' '; MAX_RANKING_ANSWER + 1]), Err(WireError::TooLarge { .. })),
        "a ranking over the limit was read"
    );
    assert!(
        matches!(decode_read_stats(&vec![b' '; MAX_READ_STATS_ANSWER + 1]), Err(WireError::TooLarge { .. })),
        "oversized statistics were read"
    );
    assert!(decode_nav(b"this is not json at all").is_err(), "garbage was read");
    // Nesting deeper than a disc is is refused by the reader, not by a stack overflow.
    let deep = format!("{}{}", "[".repeat(100_000), "]".repeat(100_000));
    assert!(decode_disc(deep.as_bytes()).is_err());
}

#[test]
fn extents_runs_and_statistics_round_trip() {
    let e = vec![FileExtent { file: "VIDEO_TS/VTS_01_1.VOB".into(), offset: 4096, length: 2048 }];
    assert_eq!(decode_extents(&encode_extents(&e).unwrap()).unwrap(), e);
    let r = vec![TitleRun { extents: e, duration: 3.5, start_pts: 90, lead: 0.25, first_cell: 1, cells: 2 }];
    assert_eq!(decode_runs(&encode_runs(&r).unwrap()).unwrap(), r);
    let s = ReadStats { bad_sectors: 3, retries: 9 };
    assert_eq!(decode_read_stats(&encode_read_stats(&s).unwrap()).unwrap(), s);
    let pgc = test_pgc();
    assert_eq!(decode_pgc(&encode_pgc(Some(&pgc)).unwrap()).unwrap().unwrap(), pgc);
    assert!(decode_pgc(&encode_pgc(None).unwrap()).unwrap().is_none());
}

/// The engine's own answers, from a synthetic disc, travel without change.
#[test]
fn a_synthetic_discs_answers_travel() {
    use crate::testkit::*;
    let disc = discs::simple_movie();
    let o = open_fs(disc.files());
    let back = decode_disc(&encode_disc(&o.disc).unwrap()).unwrap();
    assert_eq!(back.titles(), o.disc.titles());
    assert_eq!(back.main_title(), o.disc.main_title());
    let r = o.analyze();
    // A candidate's full summary is the engine's own and has no JSON form, as in Go.
    let mut plain = (*r).clone();
    plain.candidates.iter_mut().for_each(|c| c.summary = None);
    assert_eq!(decode_ranking(&encode_ranking(r).unwrap()).unwrap(), plain);
    // A navigator's first step, with the registers that came with it.
    let mut nav = Nav::new(o.disc.clone(), NavOptions::default());
    let step = nav.start();
    let a = decode_nav(&encode_nav(Some(&step), nav.registers(), false).unwrap()).unwrap();
    assert_eq!(a.step.unwrap().into_step().unwrap(), *step);
    assert_eq!(a.regs.into_registers().unwrap().sprm, nav.registers().sprm);
}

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
        if f.ends_with("wire_tests.rs") {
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
