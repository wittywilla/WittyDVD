// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! Ranking an opened disc (Go: `analyze_open.go`). On top of what the IFOs say (`Disc::analyze`),
//! it reads the real sizes of the VOB files and the menus' buttons from their NAV packs, which are
//! never scrambled, and dry-runs the first menu's buttons in the disc's own VM. No video is
//! decrypted: on a disc whose menus are scrambled the menu signals are simply missing.

use std::collections::{HashMap, HashSet};
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::sync::atomic::AtomicI64;

use crate::consistency::bad_range;
use crate::heuristics::*;
use crate::ifo::*;
use crate::menu::{MenuScanOptions, SectorReader};
use crate::nav::{Nav, NavOptions, StepKind};
use crate::navpack::{pack_scrambled, scan_sectors};
use crate::open::{Opened, Space, space_for};
use crate::paths::deterministic_rand;
use crate::reach::ButtonCommand;
use crate::vm::{Domain, RegisterOptions};

/// How many menu cells are read for their buttons.
pub const MAX_BUTTON_CELLS: i64 = 512;
/// How many NAV packs of one cell are followed.
pub const MAX_BUTTON_HOPS: i64 = 256;
/// How many NAV packs of all cells together are followed.
pub const MAX_BUTTON_HOPS_TOTAL: i64 = 8192;

impl Opened {
    /// Ranks the titles of an opened disc. The answer is worked out once and kept: an opened disc
    /// doesn't change.
    pub fn analyze(&self) -> &Ranking {
        self.rank.get_or_init(|| analyze_shared(&self.disc, &self.rank_options()))
    }

    /// Gathers what an opened disc can add to the ranking: the sizes of the VOB files, the commands
    /// of the menus' buttons, and what the first menu's buttons play.
    pub fn rank_options(&self) -> RankOptions {
        let mut opt = RankOptions::default();
        for &n in self.disc.vts.keys() {
            if let Ok(ext) = self.extents(Space { domain: Domain::Vts, vts: n }) {
                let size: i64 = ext.iter().map(|e| e.length).sum();
                if size > 0 {
                    opt.file_sectors.insert(n, (size / SECTOR as i64).min(i64::from(u32::MAX)) as u32);
                }
            }
        }
        // A copy of the index files alone has no VOBs at all: then nothing can be said about which
        // title sets have video.
        opt.files_known = !opt.file_sectors.is_empty();
        (opt.buttons, opt.buttons_complete) = self.menu_buttons();
        (opt.menu_play, opt.menu_targets) = self.menu_targets();
        opt
    }

    /// Reads the button commands of every menu cell from the menu VOBs' NAV packs: one sector per
    /// VOBU, never the video. `complete` is false when some menu could not be read to its end
    /// (missing or scrambled VOB, a sector that isn't a NAV pack, more cells or VOBUs than the
    /// limits), since a button that wasn't seen may lead anywhere.
    pub(crate) fn menu_buttons(&self) -> (Vec<ButtonCommand>, bool) {
        let mut out: Vec<ButtonCommand> = Vec::new();
        let mut complete = true;
        let run = AssertUnwindSafe(|| {
            let d: &Disc = &self.disc;
            let Some(vmg) = d.vmg.as_ref() else { return };
            let mut cells = 0i64;
            let mut hops = 0i64;
            // (space, first, last) -> (commands, ok)
            let mut known: HashMap<(Space, u32, u32), (Vec<crate::vm::Command>, bool)> = HashMap::new();
            let mut scan = |dom: Domain, vts: i64, units: &[LangUnit], out: &mut Vec<ButtonCommand>, complete: &mut bool| {
                let sp = space_for(dom, vts);
                let mut rd: Option<Arc<dyn SectorReader>> = None;
                let size = d.vob_sectors(dom, vts);
                for (u, lu) in units.iter().enumerate() {
                    for (i, e) in lu.pgcs.iter().enumerate() {
                        let Some(p) = e.pgc.as_ref() else { continue };
                        for c in &p.cells {
                            if bad_range(c, size) {
                                continue;
                            }
                            let k = (sp, c.first_sector, c.last_sector);
                            #[allow(clippy::map_entry)] // the early returns sit between the lookup and the insert
                            if !known.contains_key(&k) {
                                if cells >= MAX_BUTTON_CELLS || hops >= MAX_BUTTON_HOPS_TOTAL {
                                    *complete = false;
                                    return;
                                }
                                cells += 1;
                                if rd.is_none() {
                                    match self.reader(sp) {
                                        Ok(r) => rd = Some(r),
                                        Err(_) => {
                                            *complete = false;
                                            return;
                                        }
                                    }
                                }
                                let Some(r) = rd.as_ref() else { return };
                                let (cmds, n, ok) = cell_buttons(r.as_ref(), c.first_sector, c.last_sector, MAX_BUTTON_HOPS);
                                hops += n;
                                known.insert(k, (cmds, ok));
                            }
                            let Some((cmds, ok)) = known.get(&k) else { continue };
                            if !ok {
                                *complete = false;
                            }
                            for &cmd in cmds {
                                out.push(ButtonCommand { domain: dom, vts, unit: u as i64, pgcn: i as i64 + 1, cmd });
                            }
                        }
                    }
                }
            };
            scan(Domain::Vmgm, 0, &vmg.menus, &mut out, &mut complete);
            for n in 1..=MAX_TITLE_SETS {
                if let Some(v) = d.vts.get(&n)
                    && !v.menus.is_empty()
                {
                    scan(Domain::Vtsm, n, &v.menus, &mut out, &mut complete);
                }
            }
        });
        if std::panic::catch_unwind(run).is_err() {
            return (Vec::new(), false);
        }
        (out, complete)
    }

    /// Finds the first menu with buttons that first play reaches and returns the title its default
    /// button plays and the titles any of its buttons play.
    pub(crate) fn menu_targets(&self) -> (i64, Vec<i64>) {
        std::panic::catch_unwind(AssertUnwindSafe(|| self.menu_targets_inner())).unwrap_or((0, Vec::new()))
    }

    fn menu_targets_inner(&self) -> (i64, Vec<i64>) {
        let d: &Disc = &self.disc;
        let Some(vmg) = d.vmg.as_ref() else { return (0, Vec::new()) };
        let fuel = Arc::new(AtomicI64::new(ANALYSIS_FUEL));
        let mut length = d.title_length();
        let mut nav = Nav::new(
            self.disc.clone(),
            NavOptions { register_options: RegisterOptions { rand: Some(deterministic_rand()), ..Default::default() } },
        );
        let mut st = nav.start();
        nav.set_fuel(Some(fuel));
        let mut pic = None;
        for _ in 0..200 {
            if st.kind == StepKind::Stop {
                break;
            }
            if st.kind == StepKind::Title && st.title.as_ref().is_some_and(|t| length(t.ttn) >= MIN_FEATURE_SEC) {
                return (0, Vec::new()); // the disc plays the film before any menu
            }
            if st.kind == StepKind::Menu {
                let opts = MenuScanOptions {
                    palette: st.palette,
                    video: vmg.menu_video.clone(),
                    nav_button: st.default_button,
                    max_hops: 2000,
                    ..Default::default()
                };
                let p = self.menu(space_for(st.domain, st.vts), st.first_sector, st.last_sector, &opts);
                if let Ok(p) = &p
                    && p.scrambled
                {
                    return (0, Vec::new());
                }
                if let Ok(p) = p
                    && !p.buttons.is_empty()
                {
                    pic = Some(p);
                    break;
                }
                if st.still_sec == f64::INFINITY {
                    break;
                }
            }
            st = nav.cell_ended();
        }
        let Some(pic) = pic else { return (0, Vec::new()) };
        let mut play = 0;
        let mut targets: Vec<i64> = Vec::new();
        let mut seen: HashSet<i64> = HashSet::new();
        for b in &pic.buttons {
            if b.inert {
                continue;
            }
            let mut c = nav.clone();
            let cmd = b.cmd;
            let step = c.press_button(b.n, Some(&cmd));
            let (ttn, _) = follow_to_title(&mut length, &mut c, step, MIN_FEATURE_SEC / 4.0);
            if ttn == 0 {
                continue;
            }
            if b.n == pic.default_button {
                play = ttn;
            }
            if seen.insert(ttn) {
                targets.push(ttn);
            }
        }
        (play, targets)
    }
}

/// Hops through a cell's NAV packs and collects the distinct commands of its buttons. The flag is
/// false when the cell could not be followed to its end.
pub fn cell_buttons(rd: &dyn SectorReader, first: u32, last: u32, max_hops: i64) -> (Vec<crate::vm::Command>, i64, bool) {
    let mut seen: HashSet<crate::vm::Command> = HashSet::new();
    let mut cmds = Vec::new();
    let mut hops = 0i64;
    let mut sector = first;
    while sector <= last {
        if hops >= max_hops {
            return (cmds, hops, false);
        }
        hops += 1;
        let buf = match rd.read_sectors(sector, 1) {
            Ok(b) if b.len() >= SECTOR && !pack_scrambled(&b) => b,
            _ => return (cmds, hops - 1, false),
        };
        let sc = scan_sectors(&buf, sector);
        let Some(nav) = sc.navs.first() else { return (cmds, hops - 1, false) };
        let Some(dsi) = nav.dsi.as_ref() else { return (cmds, hops - 1, false) };
        if let Some(pci) = &nav.pci
            && pci.hl_status != 0
        {
            for b in &pci.buttons {
                if b.cmd != crate::vm::Command::default() && seen.insert(b.cmd) {
                    cmds.push(b.cmd);
                }
            }
        }
        let end = dsi.vobu_end;
        if end >= last - sector {
            hops -= 1; // Go's loop leaves before its step
            break;
        }
        sector = sector.saturating_add(end).saturating_add(1);
    }
    (cmds, hops, true)
}
