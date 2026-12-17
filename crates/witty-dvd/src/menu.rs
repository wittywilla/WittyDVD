// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! Menus: reading a cell's highlight information and button artwork (Go: `menu.go`).

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::ifo::*;
use crate::navpack::{MAX_BUTTONS, PCI, SPUUnit, StreamScan, pack_scrambled, scan_sectors};
use crate::open::DvdError;
use crate::spu::{RGBA, SPU, decode_spu};
use crate::vm::{Command, decode};

/// SectorReader reads sectors of a VOB address space (menu VOB or the concatenated title VOBs of a
/// title set).
pub trait SectorReader: Send + Sync {
    /// Reads `count` sectors from `first`; a read past the end gives what there is.
    fn read_sectors(&self, first: u32, count: i64) -> Result<Vec<u8>, DvdError>;
}

/// MenuButton is a button in frame coordinates with its highlight artwork.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MenuButton {
    /// The button number.
    pub n: i64,
    /// Left edge.
    pub x0: i64,
    /// Top edge.
    pub y0: i64,
    /// Right edge.
    pub x1: i64,
    /// Bottom edge.
    pub y1: i64,
    /// The button the up key reaches.
    pub up: i64,
    /// The button the down key reaches.
    pub down: i64,
    /// The button the left key reaches.
    pub left: i64,
    /// The button the right key reaches.
    pub right: i64,
    /// Activated as soon as it is selected.
    pub auto: bool,
    /// The button's command.
    #[serde(skip)]
    pub cmd: Command,
    /// The command in words.
    #[serde(rename = "cmd")]
    pub cmd_text: String,
    /// The artwork when selected (shared between copies of a picture).
    #[serde(skip)]
    pub select: Option<Arc<RGBA>>,
    /// The artwork when activated.
    #[serde(skip)]
    pub action: Option<Arc<RGBA>>,
    /// No visible highlight and no command.
    #[serde(default, skip_serializing_if = "is_false")]
    pub inert: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// MenuPicture is everything a client needs to draw and operate a menu.
#[derive(Clone, Debug, PartialEq)]
pub struct MenuPicture {
    /// The frame width.
    pub frame_w: i64,
    /// The frame height.
    pub frame_h: i64,
    /// 4/3 or 16/9
    pub aspect: f64,
    /// The buttons.
    pub buttons: Vec<MenuButton>,
    /// The button highlighted first.
    pub default_button: i64,
    /// Sub-picture as shown with nothing selected.
    pub normal: Option<Arc<RGBA>>,
    /// When the buttons start working, in seconds into the cell.
    pub buttons_from_sec: f64,
    /// ButtonsUntilSec is when the buttons stop working, measured like `buttons_from_sec`: the earlier
    /// of the highlight end (HLI_E_PTM) and the end of button selection (BTN_SL_E_PTM). 0 = until the
    /// cell ends.
    pub buttons_until_sec: f64,
    /// Some button has a visible highlight.
    pub has_highlights: bool,
    /// The cell is scrambled.
    pub scrambled: bool,
    /// The cell has no buttons.
    pub no_buttons: bool,
    /// ForcedSelect is the button the disc highlights when the menu appears (FOSL_BTNN); it wins over
    /// SPRM8. 0 = none.
    pub forced_select: i64,
    /// ForcedAction is the button the disc activates by itself when button selection ends (FOAC_BTNN)
    /// at `action_at_sec` into the cell. 0 = none.
    pub forced_action: i64,
    /// When the forced action happens.
    pub action_at_sec: f64,
}

impl MenuPicture {
    /// WithDefault returns a copy whose DefaultButton follows the DVD rules: a forced selection first,
    /// then the navigator's SPRM8 highlight, then the first usable button.
    pub fn with_default(&self, nav_button: i64) -> MenuPicture {
        let mut c = self.clone();
        let has = |n: i64| self.buttons.iter().any(|b| b.n == n && !b.inert);
        if self.forced_select != 0 && has(self.forced_select) {
            c.default_button = self.forced_select;
        } else if has(nav_button) {
            c.default_button = nav_button;
        } else {
            c.default_button = self.buttons.iter().find(|b| !b.inert).map_or(0, |b| b.n);
            if c.default_button == 0 && !self.buttons.is_empty() {
                c.default_button = self.buttons[0].n;
            }
        }
        c
    }
}

impl Default for MenuPicture {
    fn default() -> MenuPicture {
        MenuPicture {
            frame_w: 0,
            frame_h: 0,
            aspect: 4.0 / 3.0,
            buttons: Vec::new(),
            default_button: 0,
            normal: None,
            buttons_from_sec: 0.0,
            buttons_until_sec: 0.0,
            has_highlights: false,
            scrambled: false,
            no_buttons: false,
            forced_select: 0,
            forced_action: 0,
            action_at_sec: 0.0,
        }
    }
}

/// MenuScanOptions tune `scan_menu`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MenuScanOptions {
    /// The PGC's colour palette.
    pub palette: [u32; 16],
    /// The menu's video.
    pub video: VideoAttr,
    /// From the PGC, picks the SPU stream per display mode.
    pub subp_control: Option<SubpControl>,
    /// Viewer wants 16:9 presentation.
    pub wide: bool,
    /// SPRM8 highlight to prefer as default.
    pub nav_button: i64,
    /// How many VOBUs are followed at most (0: 20000).
    pub max_hops: i64,
    /// Sectors to read once buttons are found (0: 3072).
    pub read_ahead: i64,
}

/// ScanMenu finds the highlight information for the cell [first,last] by hopping NAV pack to NAV
/// pack, then reads the surrounding VOBUs for the sub-picture that carries the button artwork.
pub fn scan_menu(rd: &dyn SectorReader, first: u32, last: u32, o: &MenuScanOptions) -> Result<MenuPicture, DvdError> {
    let max_hops = if o.max_hops == 0 { 20000 } else { o.max_hops };
    let read_ahead = if o.read_ahead == 0 { 3072 } else { o.read_ahead };
    let mut pic = MenuPicture::default();
    (pic.frame_w, pic.frame_h) = o.video.size();
    if o.video.wide {
        pic.aspect = 16.0 / 9.0;
    }

    let mut start_ptm = 0u32;
    let mut have_ptm = false;
    let mut hli_sector = 0u32;
    let mut hli_pci: Option<PCI> = None;
    let mut prev_vobus: Vec<u32> = Vec::new();
    let mut sector = first;
    let mut hop = 0;
    while hop < max_hops && sector <= last {
        hop += 1;
        let buf = rd.read_sectors(sector, 1)?;
        if buf.len() < SECTOR {
            // Go answered (nil, nil) here.
            return Err(DvdError::ShortRead);
        }
        if pack_scrambled(&buf) {
            pic.scrambled = true;
            return Ok(pic);
        }
        let sc = scan_sectors(&buf, sector);
        let Some(nav) = sc.navs.into_iter().next() else {
            if hop == 1 {
                return Err(DvdError::NoNav);
            }
            break;
        };
        if let Some(p) = &nav.pci {
            if !have_ptm {
                start_ptm = p.vobu_start_ptm;
                have_ptm = true;
            }
            if p.hl_status != 0 && !p.buttons.is_empty() {
                hli_sector = sector;
                hli_pci = nav.pci;
                break;
            }
        }
        prev_vobus.push(sector);
        if prev_vobus.len() > 3 {
            prev_vobus.remove(0);
        }
        match &nav.dsi {
            Some(d) if d.vobu_end != 0 => sector = sector.wrapping_add(d.vobu_end).wrapping_add(1),
            _ => break,
        }
    }
    let Some(hli) = hli_pci else {
        pic.no_buttons = true;
        return Ok(pic);
    };
    if have_ptm && hli.hl_start_ptm > start_ptm {
        pic.buttons_from_sec = f64::from(hli.hl_start_ptm - start_ptm) / 90000.0;
    }
    if have_ptm {
        // After the highlight ends the buttons are gone; after selection ends the player ignores the
        // viewer (0xffffffff: never).
        let mut until = 0u32;
        for v in [hli.hl_end_ptm, hli.select_end_ptm] {
            if v != 0 && v != 0xffff_ffff && v > start_ptm && (until == 0 || v < until) {
                until = v;
            }
        }
        if until != 0 {
            pic.buttons_until_sec = f64::from(until - start_ptm) / 90000.0;
        }
    }

    // Read from a couple of VOBUs before the highlight VOBU so we catch the sub-picture unit that was
    // sent ahead of its display time.
    let read_from = prev_vobus.first().copied().unwrap_or(hli_sector);
    let mut limit = i64::from(hli_sector.wrapping_sub(read_from)) + read_ahead;
    if read_from.wrapping_add(limit as u32).wrapping_sub(1) > last {
        limit = i64::from(last.wrapping_sub(read_from).wrapping_add(1));
    }
    let mut stream = 0i64;
    if let Some(sc) = &o.subp_control {
        stream = if o.wide && o.video.wide {
            sc.wide
        } else if o.video.wide {
            sc.letterbox
        } else {
            sc.narrow
        };
    }
    // Read in chunks and stop as soon as the sub-picture unit is settled: most menus carry it right
    // after the highlight NAV pack, so this avoids pulling megabytes off slow disks for every menu.
    const CHUNK: i64 = 128;
    let mut buf: Vec<u8> = Vec::new();
    let mut sc: Option<StreamScan> = None;
    let mut best: Option<usize> = None;
    let mut got: i64 = 0;
    while got < limit {
        let n = CHUNK.min(limit - got);
        let part = rd.read_sectors(read_from.wrapping_add(got as u32), n)?;
        if part.len() < SECTOR {
            break;
        }
        buf.extend_from_slice(&part);
        got += (part.len() / SECTOR) as i64;
        let scan = scan_sectors(&buf, read_from);
        if scan.scrambled {
            pic.scrambled = true;
            return Ok(pic);
        }
        best = None;
        let mut settled = false;
        for (i, u) in scan.spus.iter().enumerate() {
            if i64::from(u.stream) != stream {
                continue;
            }
            // Prefer the latest unit whose PTS is at or before the highlight start.
            if u.pts >= 0 && (u.pts as u32) <= hli.hl_start_ptm {
                best = Some(i);
            } else if best.is_none() {
                best = Some(i);
                settled = true;
            } else {
                settled = true; // a later unit: the earlier choice is final
            }
        }
        let past = i64::from(read_from) + got - i64::from(hli_sector);
        let at_start = best.is_some_and(|b| scan.spus[b].pts as u32 == hli.hl_start_ptm);
        sc = Some(scan);
        if settled || (best.is_some() && (at_start || past >= 1024)) {
            break;
        }
    }
    let sc = sc.unwrap_or_default();
    if best.is_none() && !sc.spus.is_empty() {
        best = Some(0);
    }
    let best: Option<&SPUUnit> = best.map(|i| &sc.spus[i]);
    let spu: Option<SPU> = best.and_then(|u| decode_spu(&u.bytes).ok());

    if hli.hl_status == 1 && hli.forced_select >= 1 && hli.forced_select <= MAX_BUTTONS as i32 {
        pic.forced_select = i64::from(hli.forced_select);
    }
    let fa = hli.forced_action;
    if fa >= 1 && fa <= MAX_BUTTONS as i32 && have_ptm {
        let se = hli.select_end_ptm;
        if se != 0 && se != 0xffff_ffff && se > start_ptm {
            pic.forced_action = i64::from(fa);
            pic.action_at_sec = f64::from(se - start_ptm) / 90000.0;
        }
    }
    // Button group for the viewer's display mode.
    let mut group = 1;
    if hli.groups.len() > 1 {
        let want = if o.video.wide && !o.wide { "letterbox" } else { "normal" };
        for g in &hli.groups {
            if g.mode == want {
                group = g.n;
            }
        }
    }
    for b in &hli.buttons {
        if b.group != group {
            continue;
        }
        let ins = decode(b.cmd);
        let mut mb = MenuButton {
            n: i64::from(b.n),
            x0: i64::from(b.x0),
            y0: i64::from(b.y0),
            x1: i64::from(b.x1),
            y1: i64::from(b.y1),
            up: i64::from(b.up),
            down: i64::from(b.down),
            left: i64::from(b.left),
            right: i64::from(b.right),
            auto: b.auto,
            cmd: b.cmd,
            cmd_text: ins.to_string(),
            ..Default::default()
        };
        if let Some(spu) = &spu {
            let sel = spu.render_rect(&o.palette, Some(&b.select), b.x0, b.y0, b.x1, b.y1);
            let act = spu.render_rect(&o.palette, Some(&b.action), b.x0, b.y0, b.x1, b.y1);
            if sel.opaque() {
                pic.has_highlights = true;
            }
            mb.select = Some(Arc::new(sel));
            mb.action = Some(Arc::new(act));
        }
        let visible = mb.select.as_ref().is_some_and(|s| s.opaque());
        if !visible && (!ins.invalid.is_empty() || ins.to_string() == "NOP") {
            mb.inert = true;
        }
        pic.buttons.push(mb);
    }
    pic.default_button = pic.with_default(o.nav_button).default_button;
    if let Some(spu) = &spu {
        let normal = spu.render(&o.palette, None);
        if normal.opaque() {
            pic.normal = Some(Arc::new(normal));
        }
    }
    Ok(pic)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::navpack::{
        BTN_SIZE, PCI_BTNIT, PCI_BTNMD, PCI_BTNNS, PCI_BTNSEPTM, PCI_FOACBTNN, PCI_HLIEPTM, PCI_HLISPTM, PCI_HLISS, PCI_MIN,
    };
    use crate::testkit::nav_sector;

    /// The sectors of a VOB held in a list (Go: `sectors`).
    struct Sectors(Vec<Vec<u8>>);

    impl SectorReader for Sectors {
        fn read_sectors(&self, first: u32, count: i64) -> Result<Vec<u8>, DvdError> {
            let mut out = Vec::new();
            let mut i = 0;
            while i < count && (first as usize + i as usize) < self.0.len() {
                out.extend_from_slice(&self.0[first as usize + i as usize]);
                i += 1;
            }
            Ok(out)
        }
    }

    fn put32(b: &mut [u8], at: usize, v: u32) {
        b[at..at + 4].copy_from_slice(&v.to_be_bytes());
    }

    #[test]
    fn highlight_timing() {
        // One VOBU of a menu cell: buttons from 0.5 s, selection ends at 8 s with button 2 forced,
        // highlight ends at 10 s.
        const START: u32 = 90000;
        let mut pci = vec![0u8; PCI_MIN];
        put32(&mut pci, 0x0c, START);
        put32(&mut pci, 0x10, START + 90000);
        pci[PCI_HLISS + 1] = 1;
        put32(&mut pci, PCI_HLISPTM, START + 45000);
        put32(&mut pci, PCI_HLIEPTM, START + 10 * 90000);
        put32(&mut pci, PCI_BTNSEPTM, START + 8 * 90000);
        pci[PCI_BTNMD] = 0x10;
        pci[PCI_BTNNS] = 2;
        pci[PCI_FOACBTNN] = 2;
        for i in 0..2 {
            let o = PCI_BTNIT + i * BTN_SIZE;
            pci[o + 2] = 100;
            pci[o + 5] = 100; // x 0..100, y 0..100
            pci[o + 10..o + 16].copy_from_slice(&[0x30, 0x02, 0, 0, 0, 1]); // JumpTT 1
        }
        let dsi = vec![0u8; 0x3fa];
        let rd = Sectors(vec![nav_sector(&pci, &dsi)]);
        let pic = scan_menu(&rd, 0, 0, &MenuScanOptions::default()).unwrap();
        assert!(
            pic.buttons.len() == 2
                && pic.buttons_from_sec == 0.5
                && pic.buttons_until_sec == 8.0
                && pic.forced_action == 2
                && pic.action_at_sec == 8.0,
            "timing: from {:.2} until {:.2} forced {} at {:.2} ({} buttons)",
            pic.buttons_from_sec,
            pic.buttons_until_sec,
            pic.forced_action,
            pic.action_at_sec,
            pic.buttons.len()
        );

        // "Until the end" (0xffffffff) leaves the buttons up for the whole cell.
        put32(&mut pci, PCI_HLIEPTM, 0xffff_ffff);
        put32(&mut pci, PCI_BTNSEPTM, 0xffff_ffff);
        let rd = Sectors(vec![nav_sector(&pci, &dsi)]);
        let pic = scan_menu(&rd, 0, 0, &MenuScanOptions::default()).unwrap();
        assert!(
            pic.buttons_until_sec == 0.0 && pic.forced_action == 0,
            "open-ended: until {:.2} forced {}",
            pic.buttons_until_sec,
            pic.forced_action
        );
    }

    #[test]
    fn button_groups() {
        // Two groups: 16:9 (type 1) and letterbox (type 2), 18 buttons each. The player shows the
        // whole 16:9 frame, so it uses the first group.
        let mut pci = vec![0u8; PCI_MIN];
        pci[PCI_HLISS + 1] = 1;
        pci[PCI_BTNMD..PCI_BTNMD + 2].copy_from_slice(&(2u16 << 12 | 1 << 8 | 2 << 4).to_be_bytes());
        pci[PCI_BTNNS] = 1;
        pci[PCI_BTNIT + 2] = 200; // group 1: x 0..200
        pci[PCI_BTNIT + 18 * BTN_SIZE + 2] = 150; // group 2: x 0..150
        pci[PCI_BTNIT + 10..PCI_BTNIT + 12].copy_from_slice(&[0x30, 2]); // a command, so the button is not inert
        pci[PCI_BTNIT + 18 * BTN_SIZE + 10..PCI_BTNIT + 18 * BTN_SIZE + 12].copy_from_slice(&[0x30, 2]);
        let p = crate::navpack::parse_pci(&pci).unwrap();
        assert!(
            p.groups.len() == 2 && p.groups[0].mode == "normal" && p.groups[1].mode == "letterbox" && p.buttons.len() == 2,
            "groups {:?}",
            p.groups
        );
        let wide = VideoAttr { wide: true, ..Default::default() };
        let rd = Sectors(vec![nav_sector(&pci, &vec![0u8; 0x3fa])]);
        let pic = scan_menu(&rd, 0, 0, &MenuScanOptions { video: wide.clone(), wide: true, ..Default::default() }).unwrap();
        assert!(pic.buttons.len() == 1 && pic.buttons[0].x1 == 200, "16:9 group: {:?}", pic.buttons);
        let pic = scan_menu(&rd, 0, 0, &MenuScanOptions { video: wide, ..Default::default() }).unwrap();
        assert!(pic.buttons.len() == 1 && pic.buttons[0].x1 == 150, "letterbox group: {:?}", pic.buttons);
    }

    #[test]
    fn scan_menu_errors() {
        // A cell that starts with something that is no NAV pack.
        let rd = Sectors(vec![vec![0u8; SECTOR]]);
        assert!(matches!(scan_menu(&rd, 0, 0, &MenuScanOptions::default()), Err(DvdError::NoNav)));
        // A cell that can't be read at all.
        let rd = Sectors(vec![]);
        assert!(matches!(scan_menu(&rd, 0, 0, &MenuScanOptions::default()), Err(DvdError::ShortRead)));
        // A NAV pack with no buttons.
        let rd = Sectors(vec![nav_sector(&vec![0u8; PCI_MIN], &vec![0u8; 0x3fa])]);
        assert!(scan_menu(&rd, 0, 0, &MenuScanOptions::default()).unwrap().no_buttons);
    }

    #[test]
    fn with_default_rules() {
        let b = |n, inert| MenuButton { n, inert, ..Default::default() };
        let p = MenuPicture { buttons: vec![b(1, true), b(2, false), b(3, false)], forced_select: 3, ..Default::default() };
        assert_eq!(p.with_default(2).default_button, 3, "forced selection first");
        let p = MenuPicture { forced_select: 0, ..p };
        assert_eq!(p.with_default(3).default_button, 3, "then SPRM8");
        assert_eq!(p.with_default(1).default_button, 2, "an inert SPRM8 button is skipped");
        assert_eq!(p.with_default(0).default_button, 2, "else the first usable");
        let all_inert = MenuPicture { buttons: vec![b(4, true)], ..Default::default() };
        assert_eq!(all_inert.with_default(0).default_button, 4);
        assert_eq!(MenuPicture::default().with_default(5).default_button, 0);
    }
}
