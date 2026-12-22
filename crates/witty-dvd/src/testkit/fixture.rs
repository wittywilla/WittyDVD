// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! A synthetic disc generator (Go: `fixture_test.go`). It writes real VIDEO_TS.IFO and VTS_nn_0.IFO
//! byte layouts (TT_SRPT, PTL_MAIT, VMGM and VTSM PGCI_UT, the first-play PGC, VTS_PTT_SRPT, PGCIT
//! with program maps, cell playback and cell position tables and commands, VTS_TMAPTI, C_ADT and
//! VOBU_ADMAP) so the engine is tested through the same parsers a real disc goes through, without any
//! physical media. `synth.rs` adds the VOBs (sparse files that hold only NAV packs) and lays the whole
//! thing out as a folder or a disc image.

use std::collections::{BTreeMap, HashMap};

use super::MemFiles;
use crate::ifo::{PTT, SECTOR};
use crate::tables::CellRange;
use crate::vm::Command;

/// One cell of a synthetic program chain.
#[derive(Clone, Debug, Default)]
pub struct FxCell {
    /// The first sector.
    pub first: u32,
    /// The last sector.
    pub last: u32,
    /// The play time in seconds.
    pub dur: f64,
    /// The still time.
    pub still: i64,
    /// VOB id (0: given by the generator).
    pub vob: i64,
    /// Cell id (0: given by the generator).
    pub id: i64,
    /// Angle block: mode 1 first, 2 middle, 3 last.
    pub mode: i64,
    /// Angle block: type 1.
    pub typ: i64,
    /// Stored interleaved with other cells.
    pub interleaved: bool,
    /// Seamless playback.
    pub seamless: bool,
    /// 1-based cell command.
    pub cmd: i64,
    /// Kept out of the cell address table.
    pub unlisted: bool,
    /// Interleaved units; `None`: the cell is one piece.
    pub pieces: Option<Vec<CellRange>>,
}

/// One synthetic program chain.
#[derive(Clone, Debug, Default)]
pub struct FxPgc {
    /// VTS title number in the category.
    pub title: i64,
    /// Belongs to the title without being its entry PGC.
    pub no_entry: bool,
    /// Menu type of a menu PGC (3 root).
    pub menu: i64,
    /// The cells.
    pub cells: Vec<FxCell>,
    /// Entry cell per program; `None` = one per cell.
    pub programs: Option<Vec<i64>>,
    /// The next PGC number.
    pub next: i64,
    /// The previous PGC number.
    pub prev: i64,
    /// The go-up PGC number.
    pub up: i64,
    /// The pre-commands.
    pub pre: Vec<Command>,
    /// The post-commands.
    pub post: Vec<Command>,
    /// The cell commands.
    pub cell_cmds: Vec<Command>,
    /// A menu's button commands, the default first.
    pub buttons: Vec<Command>,
    /// Parental block mode (alternative versions of a stretch of a title).
    pub block_mode: i64,
    /// Parental block type.
    pub block_type: i64,
    /// Parental mask.
    pub mask: i64,
    /// Play time, when it isn't the sum of the cells'.
    pub dur: Option<f64>,
    /// The playback mode byte.
    pub playback: i64,
    /// Turns on no audio stream.
    pub silent: bool,
    /// The streams the chain turns on, as (soundtracks, subtitle streams), each numbered from 0; `None` turns
    /// on the first soundtrack only (none when `silent`) and no subtitles.
    pub streams_on: Option<(i64, i64)>,
}

/// One synthetic title set.
#[derive(Clone, Debug, Default)]
pub struct FxVts {
    /// How many sectors the title VOBs hold.
    pub title_sectors: u32,
    /// How many audio streams.
    pub audio: i64,
    /// How many sub-picture streams.
    pub subp: i64,
    /// The chains of the titles.
    pub pgcs: Vec<FxPgc>,
    /// VTSM menus, language "en".
    pub menus: Vec<FxPgc>,
    /// Chapter lists that aren't the PGCs' programs.
    pub ptt: BTreeMap<i64, Vec<PTT>>,
    /// Leave out the cell address table.
    pub no_cadt: bool,
    /// Leave out the VOBU address map.
    pub no_admap: bool,
    /// Leave out the time maps.
    pub no_tmap: bool,
    /// An index with no video files.
    pub no_vob: bool,
    /// Cuts every title cell into VOBUs of this many sectors, as a real disc is, each with its NAV pack and its
    /// start time, and lists them all in the VOBU address map (0: a cell is one VOBU).
    pub vobu_sectors: u32,
}

/// A title of the video manager.
#[derive(Clone, Copy, Debug, Default)]
pub struct FxTitle {
    /// The title set.
    pub vts: i64,
    /// The title inside it.
    pub vts_title: i64,
}

/// A synthetic disc.
#[derive(Clone, Debug, Default)]
pub struct FxDisc {
    /// The titles.
    pub titles: Vec<FxTitle>,
    /// Index 0 is VTS 1.
    pub vts: Vec<FxVts>,
    /// The first-play commands (`None`: no first-play PGC).
    pub first_play: Option<Vec<Command>>,
    /// VMGM menus, language "en".
    pub menus: Vec<FxPgc>,
    /// Per level 1 to 8, the parental ID mask every title set gets (PTL_MAIT, country US).
    pub parental: Option<Vec<u16>>,
    /// How many sectors one title VOB file holds (0: the usual gigabyte).
    pub split: u32,
}

/// Makes n cells of dur seconds, stride sectors each, from sector at.
pub fn cells_at(at: u32, n: usize, dur: f64, stride: u32) -> Vec<FxCell> {
    (0..n)
        .map(|i| {
            let f = at + i as u32 * stride;
            FxCell { first: f, last: f + stride - 1, dur, ..Default::default() }
        })
        .collect()
}

fn to_bcd(v: i64) -> u8 {
    (((v / 10) << 4) | (v % 10)) as u8
}

/// Encodes seconds as a DVD time at 25 fps.
pub fn bcd_time(sec: f64) -> [u8; 4] {
    let mut whole = sec as i64;
    let mut frames = ((sec - whole as f64) * 25.0).round() as i64;
    if frames >= 25 {
        whole += 1;
        frames = 0;
    }
    let h = (whole / 3600).min(99);
    [to_bcd(h), to_bcd(whole / 60 % 60), to_bcd(whole % 60), 0x40 | to_bcd(frames)]
}

/// Writes a big-endian 16-bit number (Go: `buf.u16`).
pub fn put16(b: &mut [u8], off: usize, v: i64) {
    b[off..off + 2].copy_from_slice(&(v as u16).to_be_bytes());
}

/// Writes a big-endian 32-bit number (Go: `buf.u32`).
pub fn put32(b: &mut [u8], off: usize, v: i64) {
    b[off..off + 4].copy_from_slice(&(v as u32).to_be_bytes());
}

impl FxPgc {
    /// The entry cell of each program.
    pub fn progs(&self) -> Vec<i64> {
        match &self.programs {
            Some(p) => p.clone(),
            None => (1..=self.cells.len() as i64).collect(),
        }
    }
}

/// cellIDs gives every cell of a VOB its VOB and cell id. Cells that share a sector range share an
/// id, as the cells of real program chains do.
pub type CellIds = HashMap<(u32, u32), (i64, i64)>;

impl FxCell {
    /// Whether the cell is in the cell address table.
    pub fn listed(&self, size: u32) -> bool {
        !self.unlisted && self.last >= self.first && (size == 0 || self.first < size)
    }
}

/// The ids of the cells of a VOB.
pub fn ids_for(pgcs: &[FxPgc], size: u32) -> CellIds {
    let mut ids = CellIds::new();
    let mut auto: Vec<(u32, u32)> = Vec::new();
    let mut max_vob = 0;
    for p in pgcs {
        for c in &p.cells {
            let k = (c.first, c.last);
            if c.vob != 0 {
                ids.insert(k, (c.vob, c.id));
                max_vob = max_vob.max(c.vob);
            } else if !ids.contains_key(&k) && c.listed(size) {
                ids.insert(k, (0, 0));
                auto.push(k);
            }
        }
    }
    auto.sort_by_key(|k| k.0);
    let mut n = 0;
    for k in auto {
        if ids[&k] != (0, 0) {
            continue;
        }
        ids.insert(k, (max_vob + 1 + n / 255, n % 255 + 1));
        n += 1;
    }
    ids
}

/// The id of a cell: the table's, or a made-up one for cells the table leaves out.
pub fn id_of(ids: &CellIds, c: &FxCell, n: usize) -> (i64, i64) {
    if c.vob != 0 {
        return (c.vob, c.id);
    }
    if let Some(v) = ids.get(&(c.first, c.last))
        && !c.unlisted
    {
        return *v;
    }
    (200, n as i64 % 255 + 1)
}

/// Lays out one program chain.
pub fn encode_pgc(p: &FxPgc, ids: Option<&CellIds>) -> Vec<u8> {
    let empty = CellIds::new();
    let ids = ids.unwrap_or(&empty);
    let progs = p.progs();
    let (n, np) = (p.cells.len(), progs.len());
    let prog_off = 0xec;
    let cell_pb = prog_off + ((np + 1) & !1);
    let cell_pos = cell_pb + 24 * n;
    let cmd_off = cell_pos + 4 * n;
    let mut size = cmd_off;
    let n_cmd = p.pre.len() + p.post.len() + p.cell_cmds.len();
    if n_cmd > 0 {
        size += 8 + 8 * n_cmd;
    }
    let mut b = vec![0u8; size];
    b[2] = np as u8;
    b[3] = n as u8;
    let mut total = 0.0;
    let mut block = false;
    for c in &p.cells {
        // One angle's worth: the other cells of an angle block play instead.
        if c.typ == 1 && c.mode != 1 && block {
            continue;
        }
        block = c.typ == 1;
        total += c.dur;
    }
    if let Some(d) = p.dur {
        total = d;
    }
    b[4..8].copy_from_slice(&bcd_time(total));
    let (audio_on, subp_on) = p.streams_on.unwrap_or((i64::from(!p.silent), 0));
    for i in 0..audio_on.clamp(0, 8) {
        put16(&mut b, 0x0c + 2 * i as usize, 0x8000 | (i << 8)); // audio stream i is on
    }
    for i in 0..subp_on.clamp(0, 32) {
        // Sub-picture stream i is on, the same stream for every shape of picture.
        put32(&mut b, 0x1c + 4 * i as usize, 0x8000_0000 | i << 24 | i << 16 | i << 8 | i);
    }
    put16(&mut b, 0x9c, p.next);
    put16(&mut b, 0x9e, p.prev);
    put16(&mut b, 0xa0, p.up);
    b[0xa3] = p.playback as u8;
    if np > 0 {
        put16(&mut b, 0xe6, prog_off as i64);
    }
    if n > 0 {
        put16(&mut b, 0xe8, cell_pb as i64);
        put16(&mut b, 0xea, cell_pos as i64);
    }
    for (i, e) in progs.iter().enumerate() {
        b[prog_off + i] = *e as u8;
    }
    for (i, c) in p.cells.iter().enumerate() {
        let o = cell_pb + 24 * i;
        let mut cat = c.mode << 6 | c.typ << 4;
        if c.seamless {
            cat |= 8;
        }
        if c.interleaved {
            cat |= 4;
        }
        b[o] = cat as u8;
        b[o + 2] = c.still as u8;
        b[o + 3] = c.cmd as u8;
        b[o + 4..o + 8].copy_from_slice(&bcd_time(c.dur));
        put32(&mut b, o + 8, i64::from(c.first));
        put32(&mut b, o + 16, i64::from(c.last));
        put32(&mut b, o + 20, i64::from(c.last));
        let (vob, id) = id_of(ids, c, i);
        put16(&mut b, cell_pos + 4 * i, vob);
        b[cell_pos + 4 * i + 3] = id as u8;
    }
    if n_cmd > 0 {
        put16(&mut b, 0xe4, cmd_off as i64);
        put16(&mut b, cmd_off, p.pre.len() as i64);
        put16(&mut b, cmd_off + 2, p.post.len() as i64);
        put16(&mut b, cmd_off + 4, p.cell_cmds.len() as i64);
        put16(&mut b, cmd_off + 6, (8 + 8 * n_cmd - 1) as i64);
        let mut at = cmd_off + 8;
        for list in [&p.pre, &p.post, &p.cell_cmds] {
            for c in list {
                b[at..at + 8].copy_from_slice(&c.0);
                at += 8;
            }
        }
    }
    b
}

/// Lays out a PGC information table; `cat` gives each row's category word.
pub fn encode_pgcit(pgcs: &[FxPgc], ids: &CellIds, cat: impl Fn(&FxPgc) -> i64) -> Vec<u8> {
    let head = 8 + 8 * pgcs.len();
    let blobs: Vec<Vec<u8>> = pgcs.iter().map(|p| encode_pgc(p, Some(ids))).collect();
    let size = head + blobs.iter().map(Vec::len).sum::<usize>();
    let mut b = vec![0u8; size];
    put16(&mut b, 0, pgcs.len() as i64);
    put32(&mut b, 4, size as i64 - 1);
    let mut at = head;
    for (i, p) in pgcs.iter().enumerate() {
        put32(&mut b, 8 + 8 * i, cat(p));
        put32(&mut b, 12 + 8 * i, at as i64);
        b[at..at + blobs[i].len()].copy_from_slice(&blobs[i]);
        at += blobs[i].len();
    }
    b
}

/// Wraps menus in a one-language (English) menu unit table.
pub fn encode_pgciut(menus: &[FxPgc], ids: &CellIds) -> Vec<u8> {
    let lu = encode_pgcit(menus, ids, |p| (0x80 | p.menu) << 24);
    let mut u = vec![0u8; 16 + lu.len()];
    put16(&mut u, 0, 1);
    let l = u.len() as i64 - 1;
    put32(&mut u, 4, l);
    u[8..10].copy_from_slice(b"en");
    u[11] = 0x80;
    put32(&mut u, 12, 16);
    u[16..].copy_from_slice(&lu);
    u
}

/// How many sectors n bytes take.
pub fn sectors_for(n: usize) -> usize {
    n.div_ceil(SECTOR)
}

/// How many sectors a menu with buttons and no cells gets for a cell of its own that waits for the
/// viewer.
pub const MENU_CELL_SECTORS: u32 = 4;

/// layoutMenus gives a menu with buttons and no cells a cell of its own, and says how long a menu VOB
/// the menus need.
pub fn layout_menus(menus: &[FxPgc]) -> (Vec<FxPgc>, u32) {
    let mut out = menus.to_vec();
    let mut end = 0u32;
    for p in &out {
        for c in &p.cells {
            end = end.max(c.last.wrapping_add(1));
        }
    }
    for p in &mut out {
        if p.cells.is_empty() && !p.buttons.is_empty() {
            p.cells = vec![FxCell { first: end, last: end + MENU_CELL_SECTORS - 1, dur: 10.0, still: 0xff, ..Default::default() }];
            end += MENU_CELL_SECTORS;
        }
    }
    (out, end)
}

impl FxVts {
    /// ptts builds a VTS's chapter table: per title, every program of its entry PGC and of the PGCs
    /// its next links chain to.
    pub fn ptts(&self) -> Vec<Vec<PTT>> {
        let mut max_t = self.pgcs.iter().map(|p| p.title).max().unwrap_or(0);
        for t in self.ptt.keys() {
            max_t = max_t.max(*t);
        }
        let mut out: Vec<Vec<PTT>> = vec![Vec::new(); max_t.max(0) as usize];
        for t in 1..=max_t {
            if let Some(l) = self.ptt.get(&t) {
                out[t as usize - 1] = l.clone();
                continue;
            }
            for (i, p) in self.pgcs.iter().enumerate() {
                if p.title != t || p.no_entry {
                    continue;
                }
                let mut seen = std::collections::HashSet::new();
                let mut k = i as i64 + 1;
                while k >= 1 && k <= self.pgcs.len() as i64 && !seen.contains(&k) {
                    seen.insert(k);
                    for pg in 0..self.pgcs[k as usize - 1].progs().len() {
                        out[t as usize - 1].push(PTT { pgcn: k, pgn: pg as i64 + 1 });
                    }
                    k = self.pgcs[k as usize - 1].next;
                }
                break;
            }
        }
        out
    }
}

/// Lays out a cell address table: one row per piece of each listed cell. Also gives the VOBU starts.
pub fn cadt(pgcs: &[FxPgc], ids: &CellIds, size: u32) -> (Vec<u8>, Vec<u32>) {
    struct Row {
        vob: i64,
        id: i64,
        first: u32,
        last: u32,
    }
    let mut rows: Vec<Row> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for p in pgcs {
        for (i, c) in p.cells.iter().enumerate() {
            let k = CellRange { first: c.first, last: c.last };
            let (vob, id) = id_of(ids, c, i);
            // Cells of an angle block share their sectors and differ in id.
            let key = (c.first, c.last, vob, id);
            if seen.contains(&key) || !c.listed(size) {
                continue;
            }
            seen.insert(key);
            let pieces = c.pieces.clone().unwrap_or_else(|| vec![k]);
            for pc in pieces {
                rows.push(Row { vob, id, first: pc.first, last: pc.last });
            }
        }
    }
    rows.sort_by_key(|r| r.first);
    let mut b = vec![0u8; 8 + 12 * rows.len()];
    let mut vobs = std::collections::HashSet::new();
    let mut starts: Vec<u32> = Vec::new();
    for (i, r) in rows.iter().enumerate() {
        vobs.insert(r.vob);
        put16(&mut b, 8 + 12 * i, r.vob);
        b[8 + 12 * i + 2] = r.id as u8;
        put32(&mut b, 8 + 12 * i + 4, i64::from(r.first));
        put32(&mut b, 8 + 12 * i + 8, i64::from(r.last));
        if starts.last() != Some(&r.first) {
            starts.push(r.first);
        }
    }
    put16(&mut b, 0, vobs.len() as i64);
    let l = b.len() as i64 - 1;
    put32(&mut b, 4, l);
    (b, starts)
}

/// Lays out a VOBU address map.
pub fn admap(starts: &[u32]) -> Vec<u8> {
    let mut b = vec![0u8; 4 + 4 * starts.len()];
    let l = b.len() as i64 - 1;
    put32(&mut b, 0, l);
    for (i, s) in starts.iter().enumerate() {
        put32(&mut b, 4 + 4 * i, i64::from(*s));
    }
    b
}

/// Lays out the time maps: one per PGC, an entry every few seconds naming the VOBU (here: the cell)
/// that plays then.
pub fn tmapti(pgcs: &[FxPgc]) -> Vec<u8> {
    let mut maps: Vec<Vec<u8>> = Vec::new();
    for p in pgcs {
        let total: f64 = p.cells.iter().map(|c| c.dur).sum();
        let unit = 4.max((total / 2000.0).ceil() as i64);
        let mut entries: Vec<u32> = Vec::new();
        let mut t = 0.0;
        let mut k = 1;
        for c in &p.cells {
            while (k * unit) as f64 <= t + c.dur && entries.len() < 2048 {
                entries.push(c.first);
                k += 1;
            }
            t += c.dur;
        }
        let mut m = vec![0u8; 4 + 4 * entries.len()];
        m[0] = unit.min(255) as u8;
        put16(&mut m, 2, entries.len() as i64);
        for (i, e) in entries.iter().enumerate() {
            put32(&mut m, 4 + 4 * i, i64::from(*e));
        }
        maps.push(m);
    }
    let size = 8 + 4 * maps.len() + maps.iter().map(Vec::len).sum::<usize>();
    let mut b = vec![0u8; size];
    put16(&mut b, 0, maps.len() as i64);
    put32(&mut b, 4, size as i64 - 1);
    let mut at = 8 + 4 * maps.len();
    for (i, m) in maps.iter().enumerate() {
        put32(&mut b, 8 + 4 * i, at as i64);
        b[at..at + m.len()].copy_from_slice(m);
        at += m.len();
    }
    b
}

struct Table {
    ptr: usize,
    data: Vec<u8>,
}

/// Lays out a title set's index file.
pub fn encode_vts(v: &FxVts) -> Vec<u8> {
    let ptts = v.ptts();
    let mut ptt_size = 8 + 4 * ptts.len();
    for l in &ptts {
        ptt_size += 4 * l.len();
    }
    let mut ptt = vec![0u8; ptt_size];
    put16(&mut ptt, 0, ptts.len() as i64);
    put32(&mut ptt, 4, ptt_size as i64 - 1);
    let mut at = 8 + 4 * ptts.len();
    for (i, l) in ptts.iter().enumerate() {
        put32(&mut ptt, 8 + 4 * i, at as i64);
        for e in l {
            put16(&mut ptt, at, e.pgcn);
            put16(&mut ptt, at + 2, e.pgn);
            at += 4;
        }
    }
    let ids = ids_for(&v.pgcs, v.title_sectors);
    let pgcit = encode_pgcit(&v.pgcs, &ids, |p| {
        let cat = p.block_mode << 22 | p.block_type << 20 | p.mask & 0xffff;
        if p.title == 0 {
            return cat;
        }
        if p.no_entry {
            return cat | p.title << 24;
        }
        cat | (0x80 | p.title) << 24
    });
    let (menus, menu_sectors) = layout_menus(&v.menus);
    let menu_ids = ids_for(&menus, 0);

    let mut tables = vec![Table { ptr: 0xc8, data: ptt }, Table { ptr: 0xcc, data: pgcit }];
    if !menus.is_empty() {
        let (c, starts) = cadt(&menus, &menu_ids, 0);
        tables.push(Table { ptr: 0xd0, data: encode_pgciut(&menus, &menu_ids) });
        tables.push(Table { ptr: 0xd8, data: c });
        tables.push(Table { ptr: 0xdc, data: admap(&starts) });
    }
    if !v.no_tmap {
        tables.push(Table { ptr: 0xd4, data: tmapti(&v.pgcs) });
    }
    let (c, starts) = cadt(&v.pgcs, &ids, v.title_sectors);
    if !v.no_cadt {
        tables.push(Table { ptr: 0xe0, data: c });
    }
    if !v.no_admap {
        let starts = if v.vobu_sectors > 0 {
            let mut s: Vec<u32> = super::navs_split(&v.pgcs, &ids, v.title_sectors, v.vobu_sectors).iter().map(|n| n.sector).collect();
            s.dedup();
            s
        } else {
            starts
        };
        tables.push(Table { ptr: 0xe4, data: admap(&starts) });
    }
    let mut ifo_sectors = 1;
    for t in &tables {
        ifo_sectors += sectors_for(t.data.len());
    }
    let mut b = vec![0u8; ifo_sectors * SECTOR];
    b[..12].copy_from_slice(b"DVDVIDEO-VTS");
    let mut sec = 1;
    for t in &tables {
        put32(&mut b, t.ptr, sec as i64);
        b[sec * SECTOR..sec * SECTOR + t.data.len()].copy_from_slice(&t.data);
        sec += sectors_for(t.data.len());
    }
    let ifo_last = ifo_sectors as i64 - 1;
    let title_vob = ifo_last + 1 + i64::from(menu_sectors);
    put32(&mut b, 0x0c, title_vob + i64::from(v.title_sectors) + ifo_last); // IFO, menu VOB, title VOBs, BUP
    put32(&mut b, 0x1c, ifo_last);
    if menu_sectors > 0 {
        put32(&mut b, 0xc0, ifo_last + 1);
    }
    put32(&mut b, 0xc4, title_vob);
    put16(&mut b, 0x200, 0x4000 | 3 << 10); // MPEG-2, NTSC, 16:9
    put16(&mut b, 0x202, v.audio);
    for i in 0..v.audio.clamp(0, 8) as usize {
        let o = 0x204 + 8 * i;
        b[o] = 0x04;
        b[o + 1] = 5; // AC-3 with a language, 6 channels
        b[o + 2..o + 4].copy_from_slice(b"en");
    }
    put16(&mut b, 0x254, v.subp);
    for i in 0..v.subp.clamp(0, 32) as usize {
        let o = 0x256 + 6 * i;
        b[o] = 1;
        b[o + 2..o + 4].copy_from_slice(b"en");
    }
    b
}

/// The size of one title set's attributes in VTS_ATRT, as discs write them.
const VTS_ATTRIBUTES: usize = 542;

/// VTS_ATRT, the title sets' attributes, which every disc has and libdvdread requires: a count, an offset
/// for each set, and each set's attributes (its category, and its streams' counts). The engine itself reads
/// the attributes from each title set's own IFO.
pub fn vts_atrt(d: &FxDisc) -> Vec<u8> {
    let n = d.vts.len();
    let mut b = vec![0u8; 8 + 4 * n + VTS_ATTRIBUTES * n];
    put16(&mut b, 0, n as i64);
    let l = b.len() as i64 - 1;
    put32(&mut b, 4, l);
    for (i, v) in d.vts.iter().enumerate() {
        let at = 8 + 4 * n + VTS_ATTRIBUTES * i;
        put32(&mut b, 8 + 4 * i, at as i64);
        put32(&mut b, at, VTS_ATTRIBUTES as i64 - 1);
        put16(&mut b, at + 0x108, 0x4000 | 3 << 10); // the title set's video, as its IFO says
        b[at + 0x10b] = v.audio.min(8) as u8;
        b[at + 0x15d] = v.subp.min(31) as u8;
    }
    b
}

/// Lays out the video manager's index file.
pub fn encode_vmg(d: &FxDisc) -> Vec<u8> {
    let mut tt = vec![0u8; 8 + 12 * d.titles.len()];
    put16(&mut tt, 0, d.titles.len() as i64);
    let l = tt.len() as i64 - 1;
    put32(&mut tt, 4, l);
    for (i, t) in d.titles.iter().enumerate() {
        let o = 8 + 12 * i;
        tt[o] = 0x3c;
        tt[o + 1] = 1;
        if t.vts >= 1 && t.vts <= d.vts.len() as i64 {
            let v = &d.vts[t.vts as usize - 1];
            let p = v.ptts();
            if t.vts_title >= 1 && t.vts_title <= p.len() as i64 {
                put16(&mut tt, o + 2, p[t.vts_title as usize - 1].len() as i64);
            }
            // The angles of the title's largest angle block.
            for pg in &v.pgcs {
                let mut n = 0u8;
                for c in &pg.cells {
                    if c.typ != 1 {
                        n = 0;
                        continue;
                    }
                    if c.mode == 1 {
                        n = 0;
                    }
                    n = n.wrapping_add(1);
                    if pg.title == t.vts_title {
                        tt[o + 1] = tt[o + 1].max(n);
                    }
                }
            }
        }
        tt[o + 6] = t.vts as u8;
        tt[o + 7] = t.vts_title as u8;
    }
    let (menus, menu_sectors) = layout_menus(&d.menus);
    let menu_ids = ids_for(&menus, 0);
    let mut tables = vec![Table { ptr: 0xc4, data: tt }];
    if !menus.is_empty() {
        let (c, starts) = cadt(&menus, &menu_ids, 0);
        tables.push(Table { ptr: 0xc8, data: encode_pgciut(&menus, &menu_ids) });
        tables.push(Table { ptr: 0xd8, data: c });
        tables.push(Table { ptr: 0xdc, data: admap(&starts) });
    }
    if let Some(parental) = &d.parental {
        let sets = d.vts.len();
        let mut p = vec![0u8; 16 + 16 * (sets + 1)];
        put16(&mut p, 0, 1);
        put16(&mut p, 2, sets as i64);
        let l = p.len() as i64 - 1;
        put32(&mut p, 4, l);
        p[8..10].copy_from_slice(b"US");
        put16(&mut p, 12, 16);
        for level in (1..=8).rev() {
            for k in 0..=sets {
                put16(&mut p, 16 + 2 * (8 - level) * (sets + 1) + 2 * k, i64::from(parental.get(level - 1).copied().unwrap_or(0)));
            }
        }
        tables.push(Table { ptr: 0xcc, data: p });
    }
    tables.push(Table { ptr: 0xd0, data: vts_atrt(d) });
    let fp = d.first_play.as_ref().map(|cmds| encode_pgc(&FxPgc { pre: cmds.clone(), ..Default::default() }, None));
    let mut ifo_sectors = 1;
    for t in &tables {
        ifo_sectors += sectors_for(t.data.len());
    }
    let mut b = vec![0u8; ifo_sectors * SECTOR];
    b[..12].copy_from_slice(b"DVDVIDEO-VMG");
    let mut sec = 1;
    for t in &tables {
        put32(&mut b, t.ptr, sec as i64);
        b[sec * SECTOR..sec * SECTOR + t.data.len()].copy_from_slice(&t.data);
        sec += sectors_for(t.data.len());
    }
    put32(&mut b, 0x0c, 2 * ifo_sectors as i64 + i64::from(menu_sectors) - 1);
    put32(&mut b, 0x1c, ifo_sectors as i64 - 1);
    put16(&mut b, 0x3e, d.vts.len() as i64);
    if menu_sectors > 0 {
        put32(&mut b, 0xc0, ifo_sectors as i64);
    }
    if let Some(fp) = fp {
        put32(&mut b, 0x84, 0x400);
        let n = fp.len().min(b.len().saturating_sub(0x400));
        b[0x400..0x400 + n].copy_from_slice(&fp[..n]);
    }
    b
}

impl FxDisc {
    /// files lays the disc's index files out as a VIDEO_TS folder in memory, BUPs included. It has no
    /// VOBs (see `vfiles` for those).
    pub fn files(&self) -> MemFiles {
        let mut m = MemFiles::new();
        for (i, v) in self.vts.iter().enumerate() {
            let b = encode_vts(v);
            let name = format!("VIDEO_TS/VTS_{:02}_0", i + 1);
            m.insert(format!("{name}.IFO"), b.clone());
            m.insert(format!("{name}.BUP"), b);
        }
        let vmg = encode_vmg(self);
        m.insert("VIDEO_TS/VIDEO_TS.IFO".to_string(), vmg.clone());
        m.insert("VIDEO_TS/VIDEO_TS.BUP".to_string(), vmg);
        m
    }
}

/// n titles of title set `vts`, numbered from 1.
pub fn titles_for(vts: i64, n: usize) -> Vec<FxTitle> {
    (0..n).map(|i| FxTitle { vts, vts_title: i as i64 + 1 }).collect()
}

fn cmd(b: [u8; 8]) -> Command {
    Command(b)
}

/// JumpTT n.
pub fn jump_tt(n: i64) -> Command {
    cmd([0x30, 0x02, 0, 0, 0, n as u8, 0, 0])
}

/// JumpVTS_TT n.
pub fn jump_vts_tt(n: i64) -> Command {
    cmd([0x30, 0x03, 0, 0, 0, n as u8, 0, 0])
}

/// JumpSS root menu.
pub fn jump_root_menu() -> Command {
    cmd([0x30, 0x06, 0, 0, 0, 0x43, 0, 0])
}

/// JumpSS title menu.
pub fn jump_title_menu() -> Command {
    cmd([0x30, 0x06, 0, 0, 0, 0x42, 0, 0])
}

/// LinkPGCN n.
pub fn link_pgcn(n: i64) -> Command {
    cmd([0x20, 0x04, 0, 0, 0, 0, (n >> 8) as u8, n as u8])
}

/// LinkCN n.
pub fn link_cn(n: i64) -> Command {
    cmd([0x20, 0x07, 0, 0, 0, 0, 0, n as u8])
}

/// "gN = v".
pub fn set_gprm(reg: i64, v: i64) -> Command {
    cmd([0x71, 0, 0, reg as u8, (v >> 8) as u8, v as u8, 0, 0])
}

/// "if (gN != v) LinkPGCN p": the guard a feature's pre-commands use to bounce a player that didn't
/// come through the menu.
pub fn if_gprm_ne_link_pgcn(reg: i64, v: i64, pgcn: i64) -> Command {
    cmd([0x20, 0xb4, 0, reg as u8, (v >> 8) as u8, v as u8, (pgcn >> 8) as u8, pgcn as u8])
}

/// tableSpan is where a table of an index file lies, from its sector pointer in the header: the bytes
/// from its first sector to its end address.
pub fn table_span(ifo: &[u8], ptr: usize, end_at: usize) -> (usize, usize) {
    let rd = |at: usize| -> usize { ifo.get(at..at + 4).map_or(0, |s| u32::from_be_bytes([s[0], s[1], s[2], s[3]]) as usize) };
    let base = rd(ptr) * SECTOR;
    let end = base + rd(base + end_at) + 1;
    (base.min(ifo.len()), end.min(ifo.len()))
}

/// wipeTable zeroes a table, as a scratch through its sectors would.
pub fn wipe_table(ifo: &mut [u8], ptr: usize) {
    let mut end_at = 4;
    if ptr == 0xdc || ptr == 0xe4 {
        end_at = 0; // a VOBU map starts with its end address
    }
    let (a, b) = table_span(ifo, ptr, end_at);
    ifo[a..b].fill(0);
}

/// The offset of a program chain inside a title set's IFO.
pub fn pgc_at(ifo: &[u8], pgcn: usize) -> usize {
    let rd32 = |at: usize| u32::from_be_bytes([ifo[at], ifo[at + 1], ifo[at + 2], ifo[at + 3]]) as usize;
    let base = rd32(0xcc) * SECTOR;
    base + rd32(base + 8 + 8 * (pgcn - 1) + 4)
}

/// Hands every cell playback entry of a program chain to `f`.
pub fn each_cell(ifo: &mut [u8], pgcn: usize, mut f: impl FnMut(usize, &mut [u8])) {
    let p = pgc_at(ifo, pgcn);
    let pb = p + usize::from(u16::from_be_bytes([ifo[p + 0xe8], ifo[p + 0xe9]]));
    for i in 0..usize::from(ifo[p + 3]) {
        f(i, &mut ifo[pb + 24 * i..pb + 24 * i + 24]);
    }
}
