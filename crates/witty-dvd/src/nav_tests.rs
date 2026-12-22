// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::vm::SPRM_REGION;
use crate::vm::testing::cmd;

/// Builds a PGC of n ten-sector, five-second cells; `programs` lists the first cell of each program
/// (None: one program per cell).
fn mk_pgc(n: i64, programs: Option<&[i64]>) -> PGC {
    let mut p = PGC { programs: programs.map(|p| p.to_vec()).unwrap_or_default(), ..Default::default() };
    for i in 0..n {
        p.cells.push(Cell { first_sector: (i * 10) as u32, last_sector: (i * 10 + 9) as u32, duration: 5.0, ..Default::default() });
        if programs.is_none() {
            p.programs.push(i + 1);
        }
    }
    p.audio_control = [-1; 8];
    p
}

fn entry(p: PGC) -> PGCEntry {
    PGCEntry { pgc: Some(Arc::new(p)), ..Default::default() }
}

/// Wraps title PGCs in a one-title disc whose chapter table points at the first PGC.
fn mk_disc(mut pgcs: Vec<PGCEntry>) -> Disc {
    if let Some(e) = pgcs.first_mut() {
        e.entry = true;
        e.title_number = 1;
    }
    let v = VTS { number: 1, pgcs, ptt: vec![vec![PTT { pgcn: 1, pgn: 1 }]], ..Default::default() };
    let vmg =
        VMG { titles: vec![TitleSearch { number: 1, vts: 1, vts_title: 1, chapters: 1, ..Default::default() }], ..Default::default() };
    Disc { vmg: Some(vmg), vts: BTreeMap::from([(1, v)]), ..Default::default() }
}

fn opts_rand(vals: &'static [f64]) -> NavOptions {
    let i = Arc::new(AtomicUsize::new(0));
    let f: crate::vm::RandFn = Arc::new(move || vals[i.fetch_add(1, Ordering::Relaxed) % vals.len()]);
    NavOptions { register_options: RegisterOptions { rand: Some(f), ..Default::default() } }
}

/// Starts the disc and lets every cell end, returning the cells shown until the navigator stops
/// (or a limit is reached).
fn play_cells(n: &mut Nav) -> (Vec<i64>, Arc<Step>) {
    let mut cells = Vec::new();
    let mut st = n.start();
    let mut i = 0;
    while i < 50 && st.kind != StepKind::Stop {
        cells.push(st.cell_n);
        st = n.cell_ended();
        i += 1;
    }
    (cells, st)
}

#[test]
fn random_pgc() {
    // Random, two programs out of four (repeats allowed): draws 0.6 -> 3, 0.6 -> 3 again, then
    // the post command runs.
    let mut p = mk_pgc(4, None);
    p.playback_mode = 0x02;
    p.post = vec![cmd(&[0x71, 0, 0, 5, 0, 1])]; // g5 = 1
    let mut n = Nav::new(mk_disc(vec![entry(p)]), opts_rand(&[0.6]));
    let (cells, st) = play_cells(&mut n);
    assert!(
        cells == [3, 3] && n.registers().gprm[5] == 1 && st.reason.contains("ended"),
        "random: cells {cells:?} g5={} stop={:?}",
        n.registers().gprm[5],
        st.reason
    );

    // Shuffle, all four programs, each once even when the draws repeat; a program of two cells
    // plays both.
    let mut p = mk_pgc(5, Some(&[1, 2, 4, 5]));
    p.playback_mode = 0x84;
    let mut n = Nav::new(mk_disc(vec![entry(p)]), opts_rand(&[0.3]));
    let (cells, _) = play_cells(&mut n);
    assert_eq!(cells, [2, 3, 1, 4, 5], "shuffle");
}

#[test]
fn random_pgc_still() {
    // The PGC still follows whichever program ends the random run, even when that is not the PGC's
    // last cell.
    let mut p = mk_pgc(3, None);
    p.playback_mode = 0x01;
    p.still_time = 4;
    let mut n = Nav::new(mk_disc(vec![entry(p)]), opts_rand(&[0.0]));
    let st = n.start();
    assert!(st.cell_n == 1 && st.still_sec == 0.0, "first: {st:?}");
    let st = n.cell_ended();
    assert!(st.hold && st.still_sec == 4.0, "PGC still after the random program: {st:?}");
}

#[test]
fn parental_block() {
    // PGCs 1 and 2 are two versions of the same scene; PTL_MAIT gives title set 1 the parental ID
    // 0x0002 at level 8 and 0x0001 at level 1.
    let mut theatrical = entry(mk_pgc(1, None));
    theatrical.block_type = 1;
    theatrical.block_mode = 1;
    theatrical.parental_mask = 0x0001;
    let mut unrated = entry(mk_pgc(2, None));
    unrated.block_type = 1;
    unrated.block_mode = 3;
    unrated.parental_mask = 0x0002;
    unrated.entry = true;
    unrated.title_number = 1;
    let mut d = mk_disc(vec![theatrical, unrated]);
    let mut c = ParentalCountry { country: "US".into(), ..Default::default() };
    for m in c.masks.iter_mut().take(8) {
        *m = vec![0xffff, 0x0001];
    }
    c.masks[7] = vec![0xffff, 0x0002];
    d.vmg.as_mut().unwrap().parental = vec![c];

    // No parental control (SPRM13 = 15) acts at level 8.
    let st = Nav::new(d.clone(), NavOptions::default()).start();
    assert_eq!(st.pgcn, 2, "level 8");
    let mut n = Nav::new(d.clone(), NavOptions::default());
    n.st.regs.sprm[SPRM_PARENTAL] = 1;
    let (c, s) = n.split();
    let a = c.play_title(s, 1, 1);
    let st = c.settle(s, a, false);
    assert_eq!(st.pgcn, 1, "level 1");
    // Without a table the PGC plays as named.
    d.vmg.as_mut().unwrap().parental = Vec::new();
    let st = Nav::new(d, NavOptions::default()).start();
    assert_eq!(st.pgcn, 1, "no table");
}

#[test]
fn menu_language_fallback() {
    // The English unit has no root menu; the French one does. Pressing MENU in English uses the
    // French root menu, and its links stay in French.
    let en_chapter = Arc::new(mk_pgc(1, None));
    let mut fr_root = mk_pgc(1, None);
    let mut fr_sub = mk_pgc(1, None);
    fr_root.cells[0].still_time = 0xff;
    fr_sub.cells[0].still_time = 0xff;
    fr_sub.cells[0].first_sector = 100;
    fr_sub.cells[0].last_sector = 109;
    let (fr_root, fr_sub) = (Arc::new(fr_root), Arc::new(fr_sub));
    let mut d = mk_disc(vec![entry(mk_pgc(1, None))]);
    d.vts.get_mut(&1).unwrap().menus = vec![
        LangUnit {
            language: "en".into(),
            pgcs: vec![PGCEntry { entry: true, menu_type: 7, pgc: Some(en_chapter.clone()), ..Default::default() }],
            ..Default::default()
        },
        LangUnit {
            language: "fr".into(),
            pgcs: vec![
                PGCEntry { entry: true, menu_type: 3, pgc: Some(fr_root.clone()), ..Default::default() },
                PGCEntry { pgc: Some(fr_sub.clone()), ..Default::default() },
            ],
            ..Default::default()
        },
    ];
    let mut n = Nav::new(d, NavOptions { register_options: RegisterOptions { menu_language: "en".into(), ..Default::default() } });
    n.start();
    let st = n.menu_key("root");
    assert!(st.kind == StepKind::Menu && Arc::ptr_eq(&n.step_pgc(&st).unwrap(), &fr_root), "root menu: {st:?}");
    let st = n.press_button(1, Some(&cmd(&[0x20, 0x04, 0, 0, 0, 0, 0, 2]))); // LinkPGCN 2
    assert!(Arc::ptr_eq(&n.step_pgc(&st).unwrap(), &fr_sub) && st.first_sector == 100, "link inside the French unit: {st:?}");
    // The chapter menu exists in English, which wins again.
    n.resume();
    let st = n.menu_key("chapter");
    assert!(Arc::ptr_eq(&n.step_pgc(&st).unwrap(), &en_chapter), "chapter menu: {st:?}");
}

#[test]
fn junk_cells() {
    // Cell 1 points backwards, cell 2 starts past the end of the title VOB: both are skipped
    // (their cell commands still run).
    let mut p = mk_pgc(3, None);
    p.cells[0].first_sector = 50;
    p.cells[0].last_sector = 10;
    p.cells[1].first_sector = 900;
    p.cells[1].last_sector = 909;
    p.cells[1].command = 1;
    p.cell_cmds = vec![cmd(&[0x71, 0, 0, 4, 0, 7])]; // g4 = 7
    let mut d = mk_disc(vec![entry(p)]);
    d.vts.get_mut(&1).unwrap().title_vob_sectors = 500;
    let mut n = Nav::new(d, NavOptions::default());
    let st = n.start();
    assert!(st.cell_n == 3 && n.registers().gprm[4] == 7, "junk cells: {st:?} g4={}", n.registers().gprm[4]);

    // A PGC of nothing but junk that loops on itself stops instead of spinning forever.
    let mut q = mk_pgc(1, None);
    q.cells[0].first_sector = 9;
    q.cells[0].last_sector = 1;
    q.cells[0].command = 1;
    q.cell_cmds = vec![cmd(&[0x20, 0x01, 0, 0, 0, 0, 0, 0x09])]; // LinkTopPGC
    let st = Nav::new(mk_disc(vec![entry(q)]), NavOptions::default()).start();
    assert_eq!(st.kind, StepKind::Stop, "junk loop: {st:?}");
}

#[test]
fn chapter_table_names_missing_pgc() {
    let mut d = mk_disc(vec![entry(mk_pgc(2, None))]);
    d.vts.get_mut(&1).unwrap().ptt = vec![vec![PTT { pgcn: 7, pgn: 1 }]];
    let st = Nav::new(d, NavOptions::default()).start();
    assert!(st.kind == StepKind::Title && st.pgcn == 1, "fallback to the entry PGC: {st:?}");
}

#[test]
fn nav_timer() {
    // Pre-command SetNVTMR 10 s -> PGC 2. It fires in the title domain only.
    let mut p1 = mk_pgc(1, None);
    p1.cells[0].still_time = 0xff;
    p1.pre = vec![cmd(&[0x52, 0, 0, 10, 0, 2])];
    let mut n = Nav::new(mk_disc(vec![entry(p1), entry(mk_pgc(1, None))]), NavOptions::default());
    n.start();
    let st = n.tick(9.0);
    assert!(st.is_none(), "fired early: {st:?}");
    let st = n.tick(1.0);
    assert!(st.as_ref().is_some_and(|s| s.pgcn == 2), "timer: {st:?}");
}

#[test]
fn call_ss_resume_cell() {
    // A cell command calls the root menu with resume cell 3; RSM restarts cell 3 from its
    // beginning (not mid-cell).
    let mut p = mk_pgc(3, None);
    p.cells[0].command = 1;
    p.cell_cmds = vec![cmd(&[0x30, 0x08, 0, 0, 3, 0x83, 0, 0])]; // CallSS VTSM root, resume cell 3
    let mut root = mk_pgc(1, None);
    root.cells[0].still_time = 0xff;
    let mut d = mk_disc(vec![entry(p)]);
    d.vts.get_mut(&1).unwrap().menus = vec![LangUnit {
        language: "en".into(),
        pgcs: vec![PGCEntry { entry: true, menu_type: 3, pgc: Some(Arc::new(root)), ..Default::default() }],
        ..Default::default()
    }];
    let mut n = Nav::new(d, NavOptions::default());
    n.start();
    let st = n.cell_ended();
    assert_eq!(st.kind, StepKind::Menu, "CallSS: {st:?}");
    let rsm = cmd(&[0x20, 0x01, 0, 0, 0, 0, 0, 0x10]);
    let st = n.press_button(1, Some(&rsm));
    assert!(st.kind == StepKind::Title && st.cell_n == 3 && !st.resumed, "RSM: {st:?}");
    // RSM with nothing to resume leaves the menu as it is.
    n.menu_key("root");
    n.st.resume = None;
    let st = n.press_button(1, Some(&rsm));
    assert_eq!(st.kind, StepKind::Menu, "RSM without resume info: {st:?}");
}

#[test]
fn link_next_pg_at_last_program() {
    let mut p = mk_pgc(2, None);
    p.cells[1].command = 1;
    p.cell_cmds = vec![cmd(&[0x20, 0x01, 0, 0, 0, 0, 0, 0x06])]; // LinkNextPG
    p.post = vec![cmd(&[0x71, 0, 0, 6, 0, 1])]; // g6 = 1
    let mut n = Nav::new(mk_disc(vec![entry(p)]), NavOptions::default());
    n.start();
    n.cell_ended();
    let st = n.cell_ended();
    assert!(st.kind == StepKind::Stop && n.registers().gprm[6] == 1, "LinkNextPG past the last program runs the post commands: {st:?}");
}

#[test]
fn region_register() {
    // A disc for regions 2 and 4 only (bits set = prohibited).
    let mut d = mk_disc(vec![entry(mk_pgc(1, None))]);
    d.vmg.as_mut().unwrap().region_mask = 0xff & !(1 << 1 | 1 << 3);
    let r = Nav::new(d.clone(), NavOptions::default()).registers().sprm[SPRM_REGION];
    assert_eq!(r, 1 << 1, "SPRM20 = {r:#x}, want region 2");
    let r = Nav::new(d, NavOptions { register_options: RegisterOptions { region: 4, ..Default::default() } }).registers().sprm[SPRM_REGION];
    assert_eq!(r, 1 << 3, "SPRM20 = {r:#x}, want region 4");
}

#[test]
fn nav_is_send() {
    fn is_send<T: Send>() {}
    is_send::<Nav>();
    is_send::<Step>();
}

#[test]
fn clone_is_independent() {
    let mut n = Nav::new(mk_disc(vec![entry(mk_pgc(3, None))]), NavOptions::default());
    n.start();
    let mut c = n.clone();
    c.cell_ended();
    assert_eq!(n.current().unwrap().cell_n, 1);
    assert_eq!(c.current().unwrap().cell_n, 2);
}

// --- FuzzNav (seeds and a deterministic hostile-disc generator) ---

struct Xs(u64);

impl Xs {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
}

fn rand_cmd(x: &mut Xs) -> Command {
    let mut c = [0u8; 8];
    for b in c.iter_mut() {
        *b = x.next() as u8;
    }
    // Most random commands are links or jumps: bias the first byte.
    if x.below(2) == 0 {
        c[0] = [0x20, 0x30, 0x00, 0x40][x.below(4) as usize];
    }
    Command(c)
}

fn rand_pgc(x: &mut Xs, pgcs: i64) -> PGC {
    let n = x.below(6) as i64;
    let mut p = mk_pgc(n, None);
    for c in p.cells.iter_mut() {
        c.first_sector = x.below(50) as u32;
        c.last_sector = x.below(50) as u32;
        c.command = x.below(4) as i64;
        c.still_time = [0, 0, 3, 0xff][x.below(4) as usize];
        c.block_type = x.below(2) as i64;
        c.block_mode = x.below(4) as i64;
    }
    p.playback_mode = [0, 0, 0, 0x03, 0x82][x.below(5) as usize];
    p.still_time = x.below(3) as i64;
    p.next_pgcn = x.below(pgcs as u64 + 2) as i64;
    p.prev_pgcn = x.below(pgcs as u64 + 2) as i64;
    p.go_up_pgcn = x.below(pgcs as u64 + 2) as i64;
    p.uops = x.next() as u32 & 0xff;
    p.pre = (0..x.below(3)).map(|_| rand_cmd(x)).collect();
    p.post = (0..x.below(3)).map(|_| rand_cmd(x)).collect();
    p.cell_cmds = (0..x.below(4)).map(|_| rand_cmd(x)).collect();
    p
}

fn rand_disc(seed: u64) -> Disc {
    let mut x = Xs(seed | 1);
    let count = 1 + x.below(5) as i64;
    let pgcs: Vec<PGCEntry> = (0..count)
        .map(|_| {
            let mut e = entry(rand_pgc(&mut x, count));
            e.block_type = x.below(2) as i64;
            e.block_mode = x.below(4) as i64;
            e.parental_mask = x.below(4) as i64;
            e
        })
        .collect();
    let mut d = mk_disc(pgcs);
    let v = d.vts.get_mut(&1).unwrap();
    v.title_vob_sectors = x.below(60) as u32;
    v.ptt = vec![(0..x.below(4)).map(|_| PTT { pgcn: x.below(count as u64 + 2) as i64, pgn: x.below(4) as i64 }).collect()];
    let menu: Vec<PGCEntry> = (0..1 + x.below(3))
        .map(|_| {
            let mut e = entry(rand_pgc(&mut x, count));
            e.entry = x.below(3) != 0;
            e.menu_type = 2 + x.below(6) as i64;
            e
        })
        .collect();
    v.menus = vec![
        LangUnit { language: "en".into(), pgcs: menu.clone(), ..Default::default() },
        LangUnit { language: "fr".into(), pgcs: menu.clone(), ..Default::default() },
    ];
    let vmg = d.vmg.as_mut().unwrap();
    vmg.menus = vec![LangUnit { language: "en".into(), pgcs: menu, ..Default::default() }];
    if x.below(2) == 0 {
        vmg.first_play = Some(rand_pgc(&mut x, count));
    }
    d
}

fn run_script(d: Disc, script: u8) {
    let mut n = Nav::new(d, NavOptions::default());
    n.start();
    let s = script as i64;
    for _ in 0..script % 8 {
        n.cell_ended();
        n.press_button(s, None);
        n.press_button(s, Some(&cmd(&[0x20, 0x04, 0, 0, 0, 0, 0, script])));
        n.select_button(s);
        n.menu_key("title");
        n.go_up();
        n.open_menu("root", s);
        n.resume();
        n.play_title(s, 1);
        n.next_chapter();
        n.prev_chapter();
        n.nav_timer_fired();
        n.tick(1.0);
        n.menu_key("chapter");
        n.set_angle(s);
        let _ = n.set_audio(s);
        let _ = n.set_subpicture(s, true);
        let _ = n.sync_title_cell(s, s);
    }
}

#[test]
fn fuzz_nav() {
    // The seed of the Go fuzz target that needs only the parsers: a bare VMG and VTS header.
    let vmg_b = [b"DVDVIDEO-VMG".to_vec(), vec![0u8; 0x200]].concat();
    let vts_b = [b"DVDVIDEO-VTS".to_vec(), vec![0u8; 0x200]].concat();
    if let Ok(vmg) = parse_vmg(&vmg_b) {
        let mut d = Disc { vmg: Some(vmg), ..Default::default() };
        if let Ok(v) = parse_vts(&vts_b, 1) {
            d.vts.insert(1, v);
        }
        for script in 0..8 {
            run_script(d.clone(), script);
        }
    }
    // Hostile discs built in memory: whatever their programs say, every call comes back.
    for seed in 1..300u64 {
        run_script(rand_disc(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15)), (seed % 8) as u8 + 1);
    }
    // No VMG at all.
    run_script(Disc::default(), 7);
}
