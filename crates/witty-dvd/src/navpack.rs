// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! NAV packs: the presentation control information (PCI) with its buttons, the data search
//! information (DSI), and a scanner that walks MPEG program stream packs and pulls out NAV packs
//! and complete sub-picture units.

use crate::{ifo::SECTOR, vm::Command};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

const PACK_START: u32 = 0x0000_01ba;

/// One byte of `b`, 0 when `b` is too short (Go would panic; hostile input must not).
fn byte_at(b: &[u8], at: usize) -> u8 {
    b.get(at).copied().unwrap_or(0)
}

/// Big-endian u16 at `at`, 0 when out of range.
pub(crate) fn be16(b: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([byte_at(b, at), byte_at(b, at + 1)])
}

/// Big-endian u32 at `at`, 0 when out of range.
pub(crate) fn be32(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([byte_at(b, at), byte_at(b, at + 1), byte_at(b, at + 2), byte_at(b, at + 3)])
}

/// One highlight button from a PCI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Button {
    /// The button's number within its group, from 1.
    #[serde(rename = "n")]
    pub n: i32,
    /// The button group it belongs to, from 1.
    #[serde(rename = "group")]
    pub group: i32,
    /// Left edge.
    #[serde(skip)]
    pub x0: i32,
    /// Top edge.
    #[serde(skip)]
    pub y0: i32,
    /// Right edge.
    #[serde(skip)]
    pub x1: i32,
    /// Bottom edge.
    #[serde(skip)]
    pub y1: i32,
    /// Button reached by the up key.
    #[serde(skip)]
    pub up: i32,
    /// Button reached by the down key.
    #[serde(skip)]
    pub down: i32,
    /// Button reached by the left key.
    #[serde(skip)]
    pub left: i32,
    /// Button reached by the right key.
    #[serde(skip)]
    pub right: i32,
    /// Activated as soon as it is selected.
    #[serde(rename = "auto")]
    pub auto: bool,
    /// The command run when the button is activated.
    #[serde(skip)]
    pub cmd: Command,
    /// Which of the three colour schemes the button uses (0 = none).
    #[serde(skip)]
    pub color_scheme: i32,
    /// The look while selected.
    #[serde(skip)]
    pub select: Look,
    /// The look while activated.
    #[serde(skip)]
    pub action: Look,
}

/// Look is a color+contrast table for pixel codes 0..3.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Look {
    /// Palette index for each pixel code.
    pub color: [i32; 4],
    /// Contrast (0..15) for each pixel code.
    pub contrast: [i32; 4],
}

/// ButtonGroup describes one of up to three button groups (per display mode).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ButtonGroup {
    /// The group number, from 1.
    #[serde(rename = "n")]
    pub n: i32,
    /// The raw group type bits.
    #[serde(rename = "type")]
    pub r#type: i32,
    /// normal | letterbox | panscan
    #[serde(rename = "mode")]
    pub mode: String,
}

/// The select and action looks of one colour scheme (the anonymous struct in Go's `PCI.Schemes`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Scheme {
    /// The look while selected.
    pub select: Look,
    /// The look while activated.
    pub action: Look,
}

/// PCI is the parsed presentation control information of a NAV pack.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PCI {
    /// Logical block number of the NAV pack.
    pub nav_lbn: u32,
    /// Presentation start time of the VOBU.
    pub vobu_start_ptm: u32,
    /// Presentation end time of the VOBU.
    pub vobu_end_ptm: u32,
    /// SeqEndPTM is the end of the video when this VOBU ends a video
    /// sequence (sequence_end_code): a still picture the player holds.
    pub seq_end_ptm: u32,
    /// 0 none, 1 new, 2 same, 3 same but commands differ
    pub hl_status: i32,
    /// Highlight start time.
    pub hl_start_ptm: u32,
    /// Highlight end time.
    pub hl_end_ptm: u32,
    /// End of the selection time.
    pub select_end_ptm: u32,
    /// The button groups (one per display mode).
    pub groups: Vec<ButtonGroup>,
    /// How many buttons the PCI declares (at most 36).
    pub button_count: i32,
    /// Button offset number.
    pub first_button: i32,
    /// Number of numerically selectable buttons.
    pub numeric_buttons: i32,
    /// Button forcibly selected.
    pub forced_select: i32,
    /// Button forcibly activated.
    pub forced_action: i32,
    /// The parsed buttons of all groups.
    pub buttons: Vec<Button>,
    /// The three colour schemes.
    pub schemes: [Scheme; 3],
}

/// DSI is the parsed data search information of a NAV pack.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DSI {
    /// System clock reference.
    pub scr: u32,
    /// Logical block number of the NAV pack.
    pub lbn: u32,
    /// relative end address: VOBU spans LBN..LBN+VOBUEnd
    pub vobu_end: u32,
    /// FirstRefEnd is the relative end of the VOBU's first reference
    /// picture; 0 when the VOBU carries no video at all (audio-only VOBUs
    /// after a cell's picture has ended).
    pub first_ref_end: u32,
    /// The VOB id.
    pub vob_id: i32,
    /// The cell id.
    pub cell_id: i32,
    /// NoVideoAhead is set when the VOBU search information says no later
    /// VOBU of the cell carries video (sri_nvwv = 0xbfffffff).
    pub no_video_ahead: bool,
}

pub(crate) const DSI_NEXT_VIDEO: usize = 0xea; // VOBU_SRI: next VOBU with video

/// A PES packet pulled out of a pack.
pub(crate) struct Packet<'a> {
    pub(crate) id: u8,
    /// substream id for 0xbd/0xbf, else -1
    pub(crate) sub: i32,
    pub(crate) data: &'a [u8],
    /// -1 when absent
    pub(crate) pts: i64,
}

/// Reads a 33-bit presentation time stamp from its five-byte PES form.
pub(crate) fn read_pts(b: &[u8]) -> i64 {
    i64::from(byte_at(b, 0) >> 1 & 7) << 30 | i64::from(be16(b, 1) >> 1) << 15 | i64::from(be16(b, 3) >> 1)
}

/// PackScrambled reports CSS scrambling on the first PES of a pack.
pub fn pack_scrambled(pack: &[u8]) -> bool {
    if pack.len() < 20 || be32(pack, 0) != PACK_START || pack[4] & 0xc0 != 0x40 {
        return false;
    }
    let mut p = 14 + usize::from(pack[13] & 7);
    while p + 9 <= pack.len() {
        if pack[p] != 0 || pack[p + 1] != 0 || pack[p + 2] != 1 {
            return false;
        }
        let id = pack[p + 3];
        let l = usize::from(be16(pack, p + 4));
        if id == 0xbb || id == 0xbe || id == 0xbf {
            // system header, padding, nav: no scrambling flag
            p += 6 + l;
            continue;
        }
        return pack[p + 6] & 0x30 != 0;
    }
    false
}

pub(crate) fn pack_packets(pack: &[u8]) -> Vec<Packet<'_>> {
    let mut out = Vec::new();
    if pack.len() < 14 || be32(pack, 0) != PACK_START || pack[4] & 0xc0 != 0x40 {
        return out;
    }
    let mut p = 14 + usize::from(pack[13] & 7);
    while p + 6 <= pack.len() {
        if pack[p] != 0 || pack[p + 1] != 0 || pack[p + 2] != 1 {
            break;
        }
        let id = pack[p + 3];
        if id == 0xb9 || id == 0xba {
            break;
        }
        let end = (p + 6 + usize::from(be16(pack, p + 4))).min(pack.len());
        if id == 0xbf {
            if p + 7 <= end {
                out.push(Packet { id, sub: i32::from(pack[p + 6]), data: &pack[p + 7..end], pts: -1 });
            }
        } else if (id == 0xbd || (0xc0..=0xef).contains(&id)) && p + 9 <= end {
            let flags = pack[p + 7];
            let start = p + 9 + usize::from(pack[p + 8]);
            let mut pts = -1;
            if flags & 0x80 != 0 && p + 14 <= end {
                pts = read_pts(&pack[p + 9..]);
            }
            if start < end {
                if id == 0xbd {
                    out.push(Packet { id, sub: i32::from(pack[start]), data: &pack[start + 1..end], pts });
                } else {
                    out.push(Packet { id, sub: -1, data: &pack[start..end], pts });
                }
            }
        }
        p = end;
    }
    out
}

/// Four 4-bit values from two bytes: the hi byte holds codes 3 and 2, the lo byte codes 1 and 0.
pub(crate) fn nibbles(b: &[u8]) -> [i32; 4] {
    // Byte layout: hi byte = codes 3,2 ; lo byte = codes 1,0 (each a nibble, high nibble first).
    let (b0, b1) = (byte_at(b, 0), byte_at(b, 1));
    [i32::from(b1 & 0x0f), i32::from(b1 >> 4), i32::from(b0 & 0x0f), i32::from(b0 >> 4)]
}

fn parse_look(b: &[u8]) -> Look {
    Look { color: nibbles(b.get(0..2).unwrap_or(&[])), contrast: nibbles(b.get(2..4).unwrap_or(&[])) }
}

pub(crate) const PCI_HLISS: usize = 0x60;
pub(crate) const PCI_HLISPTM: usize = 0x62;
pub(crate) const PCI_HLIEPTM: usize = 0x66;
pub(crate) const PCI_BTNSEPTM: usize = 0x6a;
pub(crate) const PCI_BTNMD: usize = 0x6e;
pub(crate) const PCI_BTNOFN: usize = 0x70;
pub(crate) const PCI_BTNNS: usize = 0x71;
pub(crate) const PCI_NSLBTNNS: usize = 0x72;
pub(crate) const PCI_FOSLBTNN: usize = 0x74;
pub(crate) const PCI_FOACBTNN: usize = 0x75;
pub(crate) const PCI_BTNCOLIT: usize = 0x76;
pub(crate) const PCI_BTNIT: usize = 0x8e;
pub(crate) const BTN_SIZE: usize = 18;
pub(crate) const MAX_BUTTONS: usize = 36;
pub(crate) const PCI_MIN: usize = PCI_BTNIT + MAX_BUTTONS * BTN_SIZE;

/// ParsePCI parses a PCI substream payload.
pub fn parse_pci(b: &[u8]) -> Option<PCI> {
    if b.len() < PCI_MIN {
        return None;
    }
    let mut p = PCI {
        nav_lbn: be32(b, 0),
        vobu_start_ptm: be32(b, 0x0c),
        vobu_end_ptm: be32(b, 0x10),
        seq_end_ptm: be32(b, 0x14),
        hl_status: i32::from(be16(b, PCI_HLISS) & 3),
        hl_start_ptm: be32(b, PCI_HLISPTM),
        hl_end_ptm: be32(b, PCI_HLIEPTM),
        select_end_ptm: be32(b, PCI_BTNSEPTM),
        first_button: i32::from(b[PCI_BTNOFN]),
        numeric_buttons: i32::from(b[PCI_NSLBTNNS]),
        forced_select: i32::from(b[PCI_FOSLBTNN]),
        forced_action: i32::from(b[PCI_FOACBTNN]),
        ..PCI::default()
    };
    let md = be16(b, PCI_BTNMD);
    let group_count = usize::from(md >> 12) & 3;
    for g in 0..group_count {
        let typ = i32::from(md >> (8 - 4 * g)) & 7;
        let mode = if typ & 4 != 0 {
            "panscan"
        } else if typ & 2 != 0 {
            "letterbox"
        } else {
            "normal"
        };
        p.groups.push(ButtonGroup { n: g as i32 + 1, r#type: typ, mode: mode.to_string() });
    }
    for (i, scheme) in p.schemes.iter_mut().enumerate().take(3) {
        let o = PCI_BTNCOLIT + i * 8;
        scheme.select = parse_look(&b[o..o + 4]);
        scheme.action = parse_look(&b[o + 4..o + 8]);
    }
    p.button_count = i32::from(b[PCI_BTNNS]).min(MAX_BUTTONS as i32);
    // Status 2 ("same as the previous VOBU") still carries a full copy of the
    // button table, and a cell that loops or starts mid-menu may never see a
    // status 1 pack, so parse the buttons whenever highlights are active.
    if p.hl_status != 0 {
        let per_group = if group_count > 1 { MAX_BUTTONS / group_count } else { MAX_BUTTONS };
        let groups = group_count.max(1);
        for g in 0..groups {
            let mut i = 0;
            while i < p.button_count as usize && i < per_group {
                let o = PCI_BTNIT + (g * per_group + i) * BTN_SIZE;
                let Some(bb) = b.get(o..o + BTN_SIZE) else {
                    i += 1;
                    continue;
                };
                let mut btn = Button {
                    n: i as i32 + 1,
                    group: g as i32 + 1,
                    x0: i32::from(bb[0] & 0x3f) << 4 | i32::from(bb[1] >> 4),
                    x1: i32::from(bb[1] & 3) << 8 | i32::from(bb[2]),
                    y0: i32::from(bb[3] & 0x3f) << 4 | i32::from(bb[4] >> 4),
                    y1: i32::from(bb[4] & 3) << 8 | i32::from(bb[5]),
                    up: i32::from(bb[6] & 0x3f),
                    down: i32::from(bb[7] & 0x3f),
                    left: i32::from(bb[8] & 0x3f),
                    right: i32::from(bb[9] & 0x3f),
                    auto: bb[3] >> 6 != 0,
                    color_scheme: i32::from(bb[0] >> 6),
                    ..Button::default()
                };
                btn.cmd.0.copy_from_slice(&bb[10..18]);
                if btn.color_scheme >= 1 {
                    let s = p.schemes[btn.color_scheme as usize - 1];
                    btn.select = s.select;
                    btn.action = s.action;
                }
                p.buttons.push(btn);
                i += 1;
            }
        }
    }
    Some(p)
}

/// ParseDSI parses a DSI substream payload.
pub fn parse_dsi(b: &[u8]) -> Option<DSI> {
    if b.len() < 0x20 {
        return None;
    }
    let mut d = DSI {
        scr: be32(b, 0),
        lbn: be32(b, 4),
        vobu_end: be32(b, 8),
        first_ref_end: be32(b, 0x0c),
        vob_id: i32::from(be16(b, 0x18)),
        cell_id: i32::from(b[0x1b]),
        no_video_ahead: false,
    };
    if b.len() >= DSI_NEXT_VIDEO + 4 {
        d.no_video_ahead = be32(b, DSI_NEXT_VIDEO) == 0xbfff_ffff;
    }
    Some(d)
}

/// NavPack is the PCI+DSI found at the start of a VOBU.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NavPack {
    /// relative to the scan start
    pub sector: u32,
    /// The presentation control information, when the pack had one.
    pub pci: Option<PCI>,
    /// The data search information, when the pack had one.
    pub dsi: Option<DSI>,
}

/// SPUUnit is a complete sub-picture unit with its presentation time.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SPUUnit {
    /// The sub-picture stream number (0..31).
    pub stream: i32,
    /// The sector the unit starts in.
    pub sector: u32,
    /// Presentation time stamp, -1 when the unit had none.
    pub pts: i64,
    /// The unit's bytes.
    pub bytes: Vec<u8>,
}

/// StreamScan is the result of scanning a run of VOB sectors.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StreamScan {
    /// The NAV packs found.
    pub navs: Vec<NavPack>,
    /// The complete sub-picture units found.
    pub spus: Vec<SPUUnit>,
    /// Set when a pack was CSS scrambled.
    pub scrambled: bool,
}

/// The most bytes of sub-picture units one scan holds: every stream of a long film in one cell has about
/// half of this. Past it the later units are left out, so a cell made of nothing else can't fill the
/// memory with itself.
pub const MAX_SCAN_BYTES: usize = 64 << 20;

/// What a unit costs beside its bytes.
const UNIT_COST: usize = size_of::<SPUUnit>();

struct OpenUnit {
    sector: u32,
    pts: i64,
    size: usize,
    parts: Vec<Vec<u8>>,
    have: usize,
}

/// PackScanner walks MPEG-PS packs incrementally and pulls out NAV packs and
/// complete SPU units. Units may span calls to Feed, so a long cell can be
/// read in chunks without holding it all in memory.
#[derive(Default)]
pub struct PackScanner {
    /// The result so far.
    pub out: StreamScan,
    /// Streams limits SPU collection to these sub-picture stream numbers
    /// (bit n = stream n); 0 collects every stream.
    pub streams: u32,
    /// NoNav skips PCI/DSI parsing except for the first NAV pack.
    pub no_nav: bool,
    open: HashMap<i32, OpenUnit>,
    /// What the units in `out` take.
    held: usize,
}

impl PackScanner {
    /// NewPackScanner returns a scanner with an empty result.
    pub fn new() -> PackScanner {
        PackScanner::default()
    }

    fn begin(&mut self, stream: i32, sector: u32, pts: i64, data: &[u8]) {
        if data.len() < 2 {
            return;
        }
        let size = usize::from(be16(data, 0));
        if size < 4 {
            return;
        }
        self.open.insert(stream, OpenUnit { sector, pts, size, parts: Vec::new(), have: 0 });
        self.finish(stream, data, sector);
    }

    fn finish(&mut self, stream: i32, data: &[u8], sector: u32) {
        let Some(u) = self.open.get_mut(&stream) else {
            return;
        };
        let want = u.size - u.have;
        let take = &data[..data.len().min(want)];
        // Copy: the caller's buffer is reused between chunks.
        u.parts.push(take.to_vec());
        u.have += take.len();
        if u.have < u.size {
            return;
        }
        let Some(u) = self.open.remove(&stream) else {
            return;
        };
        if self.held + u.size + UNIT_COST > MAX_SCAN_BYTES {
            return;
        }
        self.held += u.size + UNIT_COST;
        let mut all = Vec::with_capacity(u.size);
        for p in &u.parts {
            all.extend_from_slice(p);
        }
        self.out.spus.push(SPUUnit { stream, sector: u.sector, pts: u.pts, bytes: all });
        let rest = &data[take.len()..];
        if !rest.is_empty() {
            self.begin(stream, sector, -1, rest);
        }
    }

    /// Feed scans whole sectors of buf; firstSector labels the results.
    pub fn feed(&mut self, buf: &[u8], first_sector: u32) {
        for (s, pack) in buf.as_chunks::<SECTOR>().0.iter().enumerate() {
            let sector = first_sector.wrapping_add(s as u32);
            if pack_scrambled(pack) {
                self.out.scrambled = true;
                self.open.clear();
                continue;
            }
            let mut pci = None;
            let mut dsi = None;
            for pk in pack_packets(pack) {
                if pk.id == 0xbf && pk.sub == 0 {
                    if !self.no_nav || self.out.navs.is_empty() {
                        pci = parse_pci(pk.data);
                    }
                } else if pk.id == 0xbf && pk.sub == 1 {
                    if !self.no_nav || self.out.navs.is_empty() {
                        dsi = parse_dsi(pk.data);
                    }
                } else if pk.id == 0xbd && (0x20..=0x3f).contains(&pk.sub) {
                    let stream = pk.sub & 0x1f;
                    if self.streams != 0 && self.streams & (1 << stream) == 0 {
                        continue;
                    }
                    let is_open = self.open.contains_key(&stream);
                    if is_open && pk.pts >= 0 {
                        self.open.remove(&stream);
                        self.begin(stream, sector, pk.pts, pk.data);
                    } else if is_open {
                        self.finish(stream, pk.data, sector);
                    } else if pk.pts >= 0 {
                        self.begin(stream, sector, pk.pts, pk.data);
                    }
                }
            }
            if pci.is_some() || dsi.is_some() {
                self.out.navs.push(NavPack { sector, pci, dsi });
            }
        }
    }
}

/// ScanSectors walks MPEG-PS packs and pulls out NAV packs and SPU units.
/// firstSector is only used to label results.
pub fn scan_sectors(buf: &[u8], first_sector: u32) -> StreamScan {
    let mut ps = PackScanner::new();
    ps.feed(buf, first_sector);
    ps.out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spu::test_support::{spu_pix, spu_setup, spu_unit};

    /// A cell of nothing but sub-pictures is as large as the disc: what is kept of it has an end.
    #[test]
    fn a_cell_of_sub_pictures_is_not_kept_whole() {
        // One pack: a unit of 2,000 bytes with a time stamp of its own.
        let mut pack = vec![0u8; SECTOR];
        pack[..5].copy_from_slice(&[0, 0, 1, 0xba, 0x44]);
        pack[14..18].copy_from_slice(&[0, 0, 1, 0xbd]);
        pack[18..20].copy_from_slice(&2009u16.to_be_bytes());
        pack[20..23].copy_from_slice(&[0x80, 0x80, 5]);
        pack[23..28].copy_from_slice(&[0x21, 0, 1, 0, 1]);
        pack[28] = 0x20;
        pack[29..31].copy_from_slice(&2000u16.to_be_bytes());
        let mebibyte = pack.repeat(512);
        let mut ps = PackScanner::new();
        for n in 0..80 {
            ps.feed(&mebibyte, n * 512);
        }
        let kept: usize = ps.out.spus.iter().map(|u| u.bytes.len()).sum();
        assert!(kept > MAX_SCAN_BYTES * 9 / 10 && kept <= MAX_SCAN_BYTES, "{kept} bytes kept");
    }

    /// A NAV pack: pack header, then the PCI and DSI private stream 2 packets.
    pub(crate) fn nav_sector(pci: &[u8], dsi: &[u8]) -> Vec<u8> {
        let mut b = vec![0u8; SECTOR];
        b[..5].copy_from_slice(&[0, 0, 1, 0xba, 0x44]);
        let mut p = 14;
        let mut put = |sub: u8, data: &[u8]| {
            b[p..p + 4].copy_from_slice(&[0, 0, 1, 0xbf]);
            let l = (data.len() + 1) as u16;
            b[p + 4..p + 6].copy_from_slice(&l.to_be_bytes());
            b[p + 6] = sub;
            b[p + 7..p + 7 + data.len()].copy_from_slice(data);
            p += 7 + data.len();
        };
        put(0, pci);
        put(1, dsi);
        b
    }

    fn put32(b: &mut [u8], at: usize, v: u32) {
        b[at..at + 4].copy_from_slice(&v.to_be_bytes());
    }

    #[test]
    fn nav_pack_fields() {
        let mut pci = vec![0u8; PCI_MIN];
        put32(&mut pci, 0x0c, 1000);
        put32(&mut pci, 0x10, 46000);
        put32(&mut pci, 0x14, 4600); // a still picture ends the sequence
        let mut dsi = vec![0u8; 0x3fa];
        put32(&mut dsi, 8, 40);
        put32(&mut dsi, DSI_NEXT_VIDEO, 0xbfff_ffff);
        let sc = scan_sectors(&nav_sector(&pci, &dsi), 0);
        assert_eq!(sc.navs.len(), 1, "navs: {:?}", sc.navs);
        let n = &sc.navs[0];
        let (p, d) = (n.pci.as_ref().unwrap(), n.dsi.as_ref().unwrap());
        assert!(p.seq_end_ptm == 4600 && d.vobu_end == 40 && d.first_ref_end == 0 && d.no_video_ahead, "PCI {p:?} DSI {d:?}");
    }

    /// The part of Go's TestButtonGroups that needs only ParsePCI (the rest needs ScanMenu).
    #[test]
    fn button_groups_parse_pci() {
        let mut pci = vec![0u8; PCI_MIN];
        pci[PCI_HLISS + 1] = 1;
        pci[PCI_BTNMD..PCI_BTNMD + 2].copy_from_slice(&(2u16 << 12 | 1 << 8 | 2 << 4).to_be_bytes());
        pci[PCI_BTNNS] = 1;
        pci[PCI_BTNIT + 2] = 200; // group 1: x 0..200
        pci[PCI_BTNIT + 18 * BTN_SIZE + 2] = 150; // group 2: x 0..150
        pci[PCI_BTNIT + 10..PCI_BTNIT + 12].copy_from_slice(&[0x30, 2]);
        pci[PCI_BTNIT + 18 * BTN_SIZE + 10..PCI_BTNIT + 18 * BTN_SIZE + 12].copy_from_slice(&[0x30, 2]);
        let p = parse_pci(&pci).unwrap();
        assert!(p.groups.len() == 2 && p.groups[0].mode == "normal" && p.groups[1].mode == "letterbox" && p.buttons.len() == 2);
        assert_eq!((p.buttons[0].x1, p.buttons[1].x1), (200, 150));
    }

    #[test]
    fn pci_button_layout() {
        let mut b = vec![0u8; PCI_MIN];
        b[PCI_HLISS + 1] = 1; // new highlight
        b[PCI_BTNNS] = 1;
        b[PCI_BTNMD] = 0x10; // one group
        let o = PCI_BTNIT;
        // x0=100 x1=200 y0=50 y1=80, colour scheme 1, links all to 1, cmd JumpTT 1
        b[o] = 1 << 6 | (100 >> 4) as u8;
        b[o + 1] = ((100 & 0x0f) as u8) << 4 | (200 >> 8) as u8;
        b[o + 2] = (200 & 0xff) as u8;
        b[o + 3] = (50 >> 4) as u8;
        b[o + 4] = ((50 & 0x0f) as u8) << 4 | (80 >> 8) as u8;
        b[o + 5] = (80 & 0xff) as u8;
        b[o + 6..o + 10].copy_from_slice(&[1, 1, 1, 1]);
        b[o + 10..o + 18].copy_from_slice(&[0x30, 0x02, 0, 0, 0, 1, 0, 0]);
        let p = parse_pci(&b).expect("a PCI");
        assert_eq!(p.buttons.len(), 1, "buttons: {p:?}");
        let bt = p.buttons[0];
        assert!(bt.x0 == 100 && bt.x1 == 200 && bt.y0 == 50 && bt.y1 == 80 && bt.color_scheme == 1, "geometry {bt:?}");
        // Go also checks Decode(bt.Cmd).String() == "JumpTT 1"; the decoder is not in this crate part yet.
        assert_eq!(bt.cmd, Command([0x30, 0x02, 0, 0, 0, 1, 0, 0]));
    }

    /// The PCI/DSI/SPU arms of Go's FuzzParsers seeds (`which` 2, 3 and 4).
    #[test]
    fn fuzz_parsers() {
        let spu_seed = spu_unit(
            &spu_pix(),
            &[
                [
                    &[0u8, 0][..],
                    &spu_setup(&[
                        0x07, 0x00, 16, 0x00, 0x14, 0x10, 0x15, 0x00, 0x0c, 0x00, 0x30, 0x00, 0x80, 0x0f, 0xff, 0xff, 0xff, 0x01, 0xff,
                    ]),
                ]
                .concat(),
                vec![0, 9, 0x02, 0xff],
            ],
        );
        for (b, which) in [(vec![0u8; 0x3d4], 2u8), (vec![0x00, 0x20, 0x00, 0x10, 0x00, 0x00, 0x00, 0x10, 0x01, 0xff], 4), (spu_seed, 4)] {
            match which % 5 {
                2 => {
                    let _ = parse_pci(&b);
                }
                3 => {
                    let _ = parse_dsi(&b);
                    let _ = scan_sectors(&b, 0);
                }
                _ => {
                    let pal = [0u32; 16];
                    if let Ok(s) = crate::spu::decode_spu(&b) {
                        let _ = s.render(&pal, None);
                    }
                    for s in crate::spu::decode_spu_frames(&b).unwrap_or_default() {
                        let _ = s.render(&pal, None);
                    }
                }
            }
        }
    }

    fn fuzz_nav_pack_one(b: &[u8]) {
        let _ = parse_pci(b);
        let _ = parse_dsi(b);
        let _ = pack_scrambled(b);
        let sc = scan_sectors(b, 7);
        for n in &sc.navs {
            if let Some(p) = &n.pci {
                assert!(p.buttons.len() <= 3 * MAX_BUTTONS, "{} buttons from one NAV pack", p.buttons.len());
            }
        }
        // The same bytes fed in pieces must not crash the scanner either.
        let mut ps = PackScanner::new();
        for (i, chunk) in b.chunks(3 * SECTOR).enumerate() {
            ps.feed(chunk, (i * 3) as u32);
        }
    }

    /// Seeds of Go's FuzzNavPack that do not need the synthetic disc generator, plus hostile packs.
    #[test]
    fn fuzz_nav_pack() {
        fuzz_nav_pack_one(&vec![0u8; SECTOR]);
        fuzz_nav_pack_one(&vec![0u8; 0x3d4]);
        fuzz_nav_pack_one(&[]);
        // A pack whose NAV packets claim far more than the sector holds, and a scrambled one.
        let mut hostile = nav_sector(&vec![0xffu8; PCI_MIN], &vec![0xffu8; 0x3fa]);
        hostile[13] = 0xff;
        fuzz_nav_pack_one(&hostile);
        let mut scrambled = vec![0u8; SECTOR];
        scrambled[..5].copy_from_slice(&[0, 0, 1, 0xba, 0x44]);
        scrambled[14..20].copy_from_slice(&[0, 0, 1, 0xe0, 0, 10]);
        scrambled[20] = 0x30;
        assert!(pack_scrambled(&scrambled));
        fuzz_nav_pack_one(&scrambled);
    }
}
