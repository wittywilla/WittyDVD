// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The shapes a disc's answers take when they cross a boundary: a disc's structure, a navigator's
//! step, a menu with its pictures, a cell's sub-pictures, a ranking and the read statistics.
//!
//! In 0.9 a helper process and the server said these to each other over a pipe (Go `wire`). There is
//! no helper now: modules speak HTTP and a player links the engine in-process. What stays is what
//! the shapes promise. Every one round-trips as JSON (a menu's pictures and a cell's sub-pictures
//! travel as raw bytes after a small header, since they are most of the bytes). Every decoder has a
//! low limit on what it reads, and what arrives is only ever believed as far as the bytes that really
//! arrived: a picture is a slice of them, a count is checked against them, and a menu that lies about
//! its buttons or pictures is refused. What the values mean is for the caller to check against the disc.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use thiserror::Error;

use crate::*;

/// The most a menu's JSON header may be.
pub const MAX_MENU_HEADER: usize = 256 << 10;
/// The most a navigator's answer may be.
pub const MAX_STEP_ANSWER: usize = 256 << 10;
/// The most a program chain's answer may be.
pub const MAX_PGC_ANSWER: usize = 1 << 20;
/// The most a list of file extents or runs may be.
pub const MAX_EXTENTS_ANSWER: usize = 8 << 20;
/// The most a disc's structure may be.
pub const MAX_DISC_ANSWER: usize = 16 << 20;
/// The most a ranking may be.
pub const MAX_RANKING_ANSWER: usize = 4 << 20;
/// The most read statistics may be.
pub const MAX_READ_STATS_ANSWER: usize = 1 << 10;
/// The longest side a menu's picture may claim, in pixels.
pub const MAX_PICTURE_SIDE: i64 = 4096;
/// The highest button number a menu may have (a DVD numbers its buttons 1 to 36; some discs go past).
pub const MAX_BUTTON: i64 = 63;

/// Why an answer was refused.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum WireError {
    /// More bytes than the answer may be.
    #[error("the {what} is too large: {len} bytes")]
    TooLarge {
        /// What the answer was.
        what: &'static str,
        /// How many bytes arrived.
        len: usize,
    },
    /// The bytes are not what they should be.
    #[error("the {what} is unreadable: {why}")]
    Unreadable {
        /// What the answer was.
        what: &'static str,
        /// What was wrong.
        why: String,
    },
    /// The answer ends before it says it does.
    #[error("the {0} is cut short")]
    CutShort(&'static str),
    /// A part of the answer claims more than arrived or is not possible.
    #[error("the {what} {why}")]
    Lies {
        /// What the answer was.
        what: &'static str,
        /// What it claimed.
        why: String,
    },
    /// The answer could not be put into this form.
    #[error("{0}")]
    Unsendable(String),
}

fn unreadable(what: &'static str, e: impl std::fmt::Display) -> WireError {
    WireError::Unreadable { what, why: e.to_string() }
}

fn lies(what: &'static str, why: impl Into<String>) -> WireError {
    WireError::Lies { what, why: why.into() }
}

/// Reads a JSON answer of at most `limit` bytes.
fn decode<T: DeserializeOwned>(b: &[u8], limit: usize, what: &'static str) -> Result<T, WireError> {
    if b.len() > limit {
        return Err(WireError::TooLarge { what, len: b.len() });
    }
    serde_json::from_slice(b).map_err(|e| unreadable(what, e))
}

fn encode<T: Serialize>(v: &T) -> Result<Vec<u8>, WireError> {
    serde_json::to_vec(v).map_err(|e| WireError::Unsendable(e.to_string()))
}

// ---------------------------------------------------------------------------
// Numbers that JSON has no word for
// ---------------------------------------------------------------------------

/// A time that may be for ever (a still that waits for the viewer) travels as a number, or as the
/// text "inf", "-inf" or "nan".
mod loose_f64 {
    use super::*;

    pub fn serialize<S: Serializer>(v: &f64, s: S) -> Result<S::Ok, S::Error> {
        if v.is_finite() {
            s.serialize_f64(*v)
        } else if v.is_nan() {
            s.serialize_str("nan")
        } else if *v > 0.0 {
            s.serialize_str("inf")
        } else {
            s.serialize_str("-inf")
        }
    }

    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Loose {
        Num(f64),
        Text(String),
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<f64, D::Error> {
        match Loose::deserialize(d)? {
            Loose::Num(n) => Ok(n),
            Loose::Text(t) => match t.as_str() {
                "inf" => Ok(f64::INFINITY),
                "-inf" => Ok(f64::NEG_INFINITY),
                "nan" => Ok(f64::NAN),
                _ => Err(serde::de::Error::custom("not a number")),
            },
        }
    }
}

// ---------------------------------------------------------------------------
// A disc's structure
// ---------------------------------------------------------------------------

/// A program chain with everything the engine keeps of it. A stream the chain does not have is `null`
/// in `subpControl`; a stream that is on in every mode is an object, never `null`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WirePgc {
    /// The playing time in seconds.
    pub duration: f64,
    /// The first cell of each program.
    pub programs: Vec<i64>,
    /// The cells.
    pub cells: Vec<Cell>,
    /// The audio stream controls.
    pub audio_control: Vec<i64>,
    /// The sub-picture stream controls, `null` for a stream the chain lacks.
    pub subp_control: Vec<Option<SubpControl>>,
    /// The palette.
    pub palette: Vec<u32>,
    /// The prohibited user operations.
    pub uops: u32,
    /// The next chain.
    pub next_pgcn: i64,
    /// The previous chain.
    pub prev_pgcn: i64,
    /// The chain above.
    pub go_up_pgcn: i64,
    /// The chain's still time.
    pub still_time: i64,
    /// The playback mode.
    pub playback_mode: i64,
    /// The pre-commands.
    pub pre: Vec<[u8; 8]>,
    /// The post-commands.
    pub post: Vec<[u8; 8]>,
    /// The cell commands.
    pub cell_cmds: Vec<[u8; 8]>,
    /// The chain could not be read.
    pub unreadable: bool,
}

fn fixed<T: Copy + Default, const N: usize>(what: &'static str, v: &[T]) -> Result<[T; N], WireError> {
    if v.len() != N {
        return Err(lies(what, format!("has {} entries, not {N}", v.len())));
    }
    let mut out = [T::default(); N];
    out.copy_from_slice(v);
    Ok(out)
}

impl WirePgc {
    /// The wire form of a chain.
    pub fn from_pgc(p: &PGC) -> WirePgc {
        let cmds = |v: &[Command]| v.iter().map(|c| c.0).collect();
        WirePgc {
            duration: p.duration,
            programs: p.programs.clone(),
            cells: p.cells.clone(),
            audio_control: p.audio_control.to_vec(),
            subp_control: p.subp_control.to_vec(),
            palette: p.palette.to_vec(),
            uops: p.uops,
            next_pgcn: p.next_pgcn,
            prev_pgcn: p.prev_pgcn,
            go_up_pgcn: p.go_up_pgcn,
            still_time: p.still_time,
            playback_mode: p.playback_mode,
            pre: cmds(&p.pre),
            post: cmds(&p.post),
            cell_cmds: cmds(&p.cell_cmds),
            unreadable: p.unreadable,
        }
    }

    /// The chain this says, or why it is not one.
    pub fn into_pgc(self) -> Result<PGC, WireError> {
        let cmds = |v: Vec<[u8; 8]>| v.into_iter().map(Command).collect();
        let mut subp: [Option<SubpControl>; 32] = [None; 32];
        if self.subp_control.len() != 32 {
            return Err(lies("program chain", format!("has {} sub-picture controls, not 32", self.subp_control.len())));
        }
        subp.copy_from_slice(&self.subp_control);
        Ok(PGC {
            duration: self.duration,
            programs: self.programs,
            cells: self.cells,
            audio_control: fixed("program chain", &self.audio_control)?,
            subp_control: subp,
            palette: fixed("program chain", &self.palette)?,
            uops: self.uops,
            next_pgcn: self.next_pgcn,
            prev_pgcn: self.prev_pgcn,
            go_up_pgcn: self.go_up_pgcn,
            still_time: self.still_time,
            playback_mode: self.playback_mode,
            pre: cmds(self.pre),
            post: cmds(self.post),
            cell_cmds: cmds(self.cell_cmds),
            unreadable: self.unreadable,
        })
    }
}

/// A row of a menu or title table with its chain.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WirePgcEntry {
    /// An entry chain.
    pub entry: bool,
    /// The title number.
    pub title_number: i64,
    /// The menu type code.
    pub menu_type: i64,
    /// The block mode.
    pub block_mode: i64,
    /// The block type.
    pub block_type: i64,
    /// The parental mask.
    pub parental_mask: i64,
    /// The row was damaged.
    pub damaged: bool,
    /// The chain, when there is one.
    pub pgc: Option<WirePgc>,
}

impl WirePgcEntry {
    fn from_entry(e: &PGCEntry) -> WirePgcEntry {
        WirePgcEntry {
            entry: e.entry,
            title_number: e.title_number,
            menu_type: e.menu_type,
            block_mode: e.block_mode,
            block_type: e.block_type,
            parental_mask: e.parental_mask,
            damaged: e.damaged,
            pgc: e.pgc.as_deref().map(WirePgc::from_pgc),
        }
    }

    fn into_entry(self) -> Result<PGCEntry, WireError> {
        Ok(PGCEntry {
            entry: self.entry,
            title_number: self.title_number,
            menu_type: self.menu_type,
            block_mode: self.block_mode,
            block_type: self.block_type,
            parental_mask: self.parental_mask,
            damaged: self.damaged,
            pgc: self.pgc.map(|p| p.into_pgc().map(Arc::new)).transpose()?,
        })
    }
}

/// A language unit of menus.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WireLangUnit {
    /// The language code.
    pub language: String,
    /// The unit's existence flags.
    pub exists: i64,
    /// Its chains.
    pub pgcs: Vec<WirePgcEntry>,
}

fn units_out(us: &[LangUnit]) -> Vec<WireLangUnit> {
    us.iter()
        .map(|u| WireLangUnit {
            language: u.language.clone(),
            exists: u.exists,
            pgcs: u.pgcs.iter().map(WirePgcEntry::from_entry).collect(),
        })
        .collect()
}

fn units_in(us: Vec<WireLangUnit>) -> Result<Vec<LangUnit>, WireError> {
    us.into_iter()
        .map(|u| {
            Ok(LangUnit {
                language: u.language,
                exists: u.exists,
                pgcs: u.pgcs.into_iter().map(WirePgcEntry::into_entry).collect::<Result<_, _>>()?,
            })
        })
        .collect()
}

/// How the tables of an index file read.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireTable {
    /// The table's name.
    pub name: String,
    /// `missing`, `ok` or `damaged`.
    pub state: String,
    /// What was wrong.
    pub note: String,
}

fn diag_out(d: &Option<IfoDiag>) -> Option<Vec<WireTable>> {
    d.as_ref().map(|d| {
        let mut v: Vec<WireTable> =
            d.0.iter().map(|(k, t)| WireTable { name: (*k).to_string(), state: t.state.to_string(), note: t.note.clone() }).collect();
        v.sort_by(|a, b| a.name.cmp(&b.name));
        v
    })
}

fn diag_in(d: Option<Vec<WireTable>>) -> Option<IfoDiag> {
    let d = d?;
    let mut out = IfoDiag::new();
    for t in d {
        // Only the tables an index file has can be named; the names are the engine's own.
        let Some(name) = VMG_TABLES.iter().chain(VTS_TABLES.iter()).find(|n| **n == t.name) else { continue };
        let state = match t.state.as_str() {
            "ok" => TableState::Ok,
            "damaged" => TableState::Damaged,
            _ => TableState::Missing,
        };
        out.0.insert(name, TableDiag { state, note: t.note });
    }
    Some(out)
}

/// A video manager.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WireVmg {
    /// The version.
    pub version: i64,
    /// The region mask.
    pub region_mask: i64,
    /// How many title sets.
    pub num_title_sets: i64,
    /// The provider text.
    pub provider: String,
    /// The first-play chain.
    pub first_play: Option<WirePgc>,
    /// The title search table.
    pub titles: Vec<TitleSearch>,
    /// The menus.
    pub menus: Vec<WireLangUnit>,
    /// The menu video.
    pub menu_video: VideoAttr,
    /// The menu audio.
    pub menu_audio: Vec<AudioAttr>,
    /// The menu sub-pictures.
    pub menu_subp: Vec<SubpAttr>,
    /// The first sector of the menu VOB.
    pub menu_vob_sec: u32,
    /// The size of the menu VOB in sectors.
    pub menu_vob_sectors: u32,
    /// The parental tables.
    pub parental: Vec<ParentalCountry>,
    /// The menu cell addresses.
    pub menu_cell_addrs: Vec<CellAddr>,
    /// The menu VOBU sectors.
    pub menu_vobus: Vec<u32>,
    /// How the tables read.
    pub diag: Option<Vec<WireTable>>,
}

/// A title set.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WireVts {
    /// The number.
    pub number: i64,
    /// The version.
    pub version: i64,
    /// The menus.
    pub menus: Vec<WireLangUnit>,
    /// The title chains.
    pub pgcs: Vec<WirePgcEntry>,
    /// The chapter table.
    pub ptt: Vec<Vec<PTT>>,
    /// The menu video.
    pub menu_video: VideoAttr,
    /// The menu audio.
    pub menu_audio: Vec<AudioAttr>,
    /// The menu sub-pictures.
    pub menu_subp: Vec<SubpAttr>,
    /// The title video.
    pub video: VideoAttr,
    /// The title audio.
    pub audio: Vec<AudioAttr>,
    /// The title sub-pictures.
    pub subp: Vec<SubpAttr>,
    /// The first sector of the menu VOB.
    pub menu_vob_sec: u32,
    /// The first sector of the title VOBs.
    pub title_vob_sec: u32,
    /// The size of the menu VOB in sectors.
    pub menu_vob_sectors: u32,
    /// The size of the title VOBs in sectors.
    pub title_vob_sectors: u32,
    /// The title cell addresses.
    pub cell_addrs: Vec<CellAddr>,
    /// The menu cell addresses.
    pub menu_cell_addrs: Vec<CellAddr>,
    /// How many VOBUs.
    pub vobu_count: i64,
    /// The title VOBU sectors.
    pub vobus: Vec<u32>,
    /// The menu VOBU sectors.
    pub menu_vobus: Vec<u32>,
    /// The time maps: unit and entries.
    pub time_maps: Vec<(i64, Vec<u32>)>,
    /// How the tables read.
    pub diag: Option<Vec<WireTable>>,
}

/// A disc's structure.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WireDisc {
    /// The video manager.
    pub vmg: Option<WireVmg>,
    /// The title sets by number.
    pub vts: BTreeMap<String, WireVts>,
    /// What reading each index file found.
    pub ifo_reports: Vec<IFOReport>,
    /// What was mended.
    pub repairs: Vec<Repair>,
}

impl WireDisc {
    /// The wire form of a disc.
    pub fn from_disc(d: &Disc) -> WireDisc {
        WireDisc {
            vmg: d.vmg.as_ref().map(|v| WireVmg {
                version: v.version,
                region_mask: v.region_mask,
                num_title_sets: v.num_title_sets,
                provider: v.provider.clone(),
                first_play: v.first_play.as_ref().map(WirePgc::from_pgc),
                titles: v.titles.clone(),
                menus: units_out(&v.menus),
                menu_video: v.menu_video.clone(),
                menu_audio: v.menu_audio.clone(),
                menu_subp: v.menu_subp.clone(),
                menu_vob_sec: v.menu_vob_sec,
                menu_vob_sectors: v.menu_vob_sectors,
                parental: v.parental.clone(),
                menu_cell_addrs: v.menu_cell_addrs.clone(),
                menu_vobus: v.menu_vobus.clone(),
                diag: diag_out(&v.diag),
            }),
            vts: d
                .vts
                .iter()
                .map(|(n, v)| {
                    (
                        n.to_string(),
                        WireVts {
                            number: v.number,
                            version: v.version,
                            menus: units_out(&v.menus),
                            pgcs: v.pgcs.iter().map(WirePgcEntry::from_entry).collect(),
                            ptt: v.ptt.clone(),
                            menu_video: v.menu_video.clone(),
                            menu_audio: v.menu_audio.clone(),
                            menu_subp: v.menu_subp.clone(),
                            video: v.video.clone(),
                            audio: v.audio.clone(),
                            subp: v.subp.clone(),
                            menu_vob_sec: v.menu_vob_sec,
                            title_vob_sec: v.title_vob_sec,
                            menu_vob_sectors: v.menu_vob_sectors,
                            title_vob_sectors: v.title_vob_sectors,
                            cell_addrs: v.cell_addrs.clone(),
                            menu_cell_addrs: v.menu_cell_addrs.clone(),
                            vobu_count: v.vobu_count,
                            vobus: v.vobus.clone(),
                            menu_vobus: v.menu_vobus.clone(),
                            time_maps: v.time_maps.iter().map(|t| (t.unit, t.entries.clone())).collect(),
                            diag: diag_out(&v.diag),
                        },
                    )
                })
                .collect(),
            ifo_reports: d.ifo_reports.clone(),
            repairs: d.repairs.clone(),
        }
    }

    /// The disc this says, or why it is not one.
    pub fn into_disc(self) -> Result<Disc, WireError> {
        let vmg = match self.vmg {
            None => None,
            Some(v) => Some(VMG {
                version: v.version,
                region_mask: v.region_mask,
                num_title_sets: v.num_title_sets,
                provider: v.provider,
                first_play: v.first_play.map(WirePgc::into_pgc).transpose()?,
                titles: v.titles,
                menus: units_in(v.menus)?,
                menu_video: v.menu_video,
                menu_audio: v.menu_audio,
                menu_subp: v.menu_subp,
                menu_vob_sec: v.menu_vob_sec,
                menu_vob_sectors: v.menu_vob_sectors,
                parental: v.parental,
                menu_cell_addrs: v.menu_cell_addrs,
                menu_vobus: v.menu_vobus,
                diag: diag_in(v.diag),
            }),
        };
        let mut vts = BTreeMap::new();
        for (k, v) in self.vts {
            let n: i64 = k.parse().map_err(|_| lies("disc structure", format!("names a title set {k:?}")))?;
            vts.insert(
                n,
                VTS {
                    number: v.number,
                    version: v.version,
                    menus: units_in(v.menus)?,
                    pgcs: v.pgcs.into_iter().map(WirePgcEntry::into_entry).collect::<Result<_, _>>()?,
                    ptt: v.ptt,
                    menu_video: v.menu_video,
                    menu_audio: v.menu_audio,
                    menu_subp: v.menu_subp,
                    video: v.video,
                    audio: v.audio,
                    subp: v.subp,
                    menu_vob_sec: v.menu_vob_sec,
                    title_vob_sec: v.title_vob_sec,
                    menu_vob_sectors: v.menu_vob_sectors,
                    title_vob_sectors: v.title_vob_sectors,
                    cell_addrs: v.cell_addrs,
                    menu_cell_addrs: v.menu_cell_addrs,
                    vobu_count: v.vobu_count,
                    vobus: v.vobus,
                    menu_vobus: v.menu_vobus,
                    time_maps: v.time_maps.into_iter().map(|(unit, entries)| TimeMap { unit, entries }).collect(),
                    diag: diag_in(v.diag),
                },
            );
        }
        Ok(Disc { vmg, vts, ifo_reports: self.ifo_reports, repairs: self.repairs })
    }
}

/// The wire form of a disc's structure.
pub fn encode_disc(d: &Disc) -> Result<Vec<u8>, WireError> {
    encode(&WireDisc::from_disc(d))
}

/// Reads a disc's structure.
pub fn decode_disc(b: &[u8]) -> Result<Disc, WireError> {
    decode::<WireDisc>(b, MAX_DISC_ANSWER, "disc structure")?.into_disc()
}

/// The wire form of a program chain; `None` says there is none.
pub fn encode_pgc(p: Option<&PGC>) -> Result<Vec<u8>, WireError> {
    encode(&p.map(WirePgc::from_pgc))
}

/// Reads a program chain; `None` when there is none.
pub fn decode_pgc(b: &[u8]) -> Result<Option<PGC>, WireError> {
    decode::<Option<WirePgc>>(b, MAX_PGC_ANSWER, "program chain")?.map(WirePgc::into_pgc).transpose()
}

// ---------------------------------------------------------------------------
// A navigator's step
// ---------------------------------------------------------------------------

/// A navigator's step, with the time a still lasts allowed to be for ever.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WireStep {
    /// What to show.
    pub kind: StepKind,
    /// The domain: 0 first play, 1 video manager menus, 2 title set menus, 3 titles.
    pub domain: i64,
    /// The domain as text.
    pub domain_name: String,
    /// The title set.
    pub vts: i64,
    /// The program chain number.
    pub pgcn: i64,
    /// The cell number.
    pub cell_n: i64,
    /// The first sector of the cell.
    pub first_sector: u32,
    /// The last sector of the cell.
    pub last_sector: u32,
    /// How long the still lasts; may be for ever.
    #[serde(with = "loose_f64")]
    pub still_sec: f64,
    /// The disc replays this cell.
    pub loops: bool,
    /// The palette.
    pub palette: Vec<u32>,
    /// The button highlighted by default.
    pub default_button: i64,
    /// Counts the steps.
    pub serial: i64,
    /// Why it stopped.
    pub reason: String,
    /// The chain's own still is showing.
    pub hold: bool,
    /// The step came from a resume.
    pub resumed: bool,
    /// The title being played.
    pub title: Option<WireTitle>,
    /// The playing time of the cell.
    pub cell_duration: f64,
}

/// The title a title step plays.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WireTitle {
    /// The title number.
    pub ttn: i64,
    /// The title number in its title set.
    pub vts_ttn: i64,
    /// The chapter.
    pub pttn: i64,
    /// The cells from the current one on.
    pub cells: Vec<Cell>,
    /// Their numbers.
    pub cell_nums: Vec<i64>,
    /// Their playing time.
    pub duration: f64,
}

fn domain_number(d: Domain) -> i64 {
    match d {
        Domain::Fp => 0,
        Domain::Vmgm => 1,
        Domain::Vtsm => 2,
        Domain::Vts => 3,
    }
}

fn domain_from(n: i64) -> Result<Domain, WireError> {
    Ok(match n {
        0 => Domain::Fp,
        1 => Domain::Vmgm,
        2 => Domain::Vtsm,
        3 => Domain::Vts,
        _ => return Err(lies("step", format!("is in a domain {n}"))),
    })
}

impl WireStep {
    /// The wire form of a step.
    pub fn from_step(s: &Step) -> WireStep {
        WireStep {
            kind: s.kind,
            domain: domain_number(s.domain),
            domain_name: s.domain_name.clone(),
            vts: s.vts,
            pgcn: s.pgcn,
            cell_n: s.cell_n,
            first_sector: s.first_sector,
            last_sector: s.last_sector,
            still_sec: s.still_sec,
            loops: s.r#loop,
            palette: s.palette.to_vec(),
            default_button: s.default_button,
            serial: s.serial,
            reason: s.reason.clone(),
            hold: s.hold,
            resumed: s.resumed,
            title: s.title.as_ref().map(|t| WireTitle {
                ttn: t.ttn,
                vts_ttn: t.vts_ttn,
                pttn: t.pttn,
                cells: t.cells.clone(),
                cell_nums: t.cell_nums.clone(),
                duration: t.duration,
            }),
            cell_duration: s.cell_duration,
        }
    }

    /// The step this says.
    pub fn into_step(self) -> Result<Step, WireError> {
        Ok(Step {
            kind: self.kind,
            domain: domain_from(self.domain)?,
            domain_name: self.domain_name,
            vts: self.vts,
            pgcn: self.pgcn,
            cell_n: self.cell_n,
            first_sector: self.first_sector,
            last_sector: self.last_sector,
            still_sec: self.still_sec,
            r#loop: self.loops,
            palette: fixed("step", &self.palette)?,
            default_button: self.default_button,
            serial: self.serial,
            reason: self.reason,
            hold: self.hold,
            resumed: self.resumed,
            title: self.title.map(|t| TitleInfo {
                ttn: t.ttn,
                vts_ttn: t.vts_ttn,
                pttn: t.pttn,
                cells: t.cells,
                cell_nums: t.cell_nums,
                duration: t.duration,
            }),
            cell_duration: self.cell_duration,
        })
    }
}

/// The registers a navigator reports with every step.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WireRegisters {
    /// The general parameters.
    pub gprm: Vec<u16>,
    /// Which of them count seconds.
    pub counter: Vec<bool>,
    /// The system parameters.
    pub sprm: Vec<u16>,
    /// The part of a second not yet counted.
    pub clock_frac: f64,
}

impl WireRegisters {
    /// The wire form of a register file.
    pub fn from_registers(r: &Registers) -> WireRegisters {
        WireRegisters { gprm: r.gprm.to_vec(), counter: r.counter.to_vec(), sprm: r.sprm.to_vec(), clock_frac: r.clock_frac }
    }

    /// A register file with these values (and the default source of random numbers).
    pub fn into_registers(self) -> Result<Registers, WireError> {
        let mut r = Registers::new(&RegisterOptions::default());
        r.gprm = fixed("registers", &self.gprm)?;
        r.counter = fixed("registers", &self.counter)?;
        r.sprm = fixed("registers", &self.sprm)?;
        r.clock_frac = self.clock_frac;
        Ok(r)
    }
}

/// A navigator's state after a call: the step it gave (none when it had nothing to say) and its registers.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NavAnswer {
    /// The step.
    pub step: Option<WireStep>,
    /// The registers.
    pub regs: WireRegisters,
    /// A title cell was synced.
    pub synced: bool,
}

/// The wire form of a navigator's answer.
pub fn encode_nav(step: Option<&Step>, regs: &Registers, synced: bool) -> Result<Vec<u8>, WireError> {
    encode(&NavAnswer { step: step.map(WireStep::from_step), regs: WireRegisters::from_registers(regs), synced })
}

/// Reads a navigator's answer.
pub fn decode_nav(b: &[u8]) -> Result<NavAnswer, WireError> {
    decode(b, MAX_STEP_ANSWER, "step")
}

// ---------------------------------------------------------------------------
// File extents and runs
// ---------------------------------------------------------------------------

/// The wire form of a list of extents.
pub fn encode_extents(e: &[FileExtent]) -> Result<Vec<u8>, WireError> {
    encode(&e)
}

/// Reads a list of file extents.
pub fn decode_extents(b: &[u8]) -> Result<Vec<FileExtent>, WireError> {
    decode(b, MAX_EXTENTS_ANSWER, "list of extents")
}

/// A title's run on the wire.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WireRun {
    /// Where its bytes are.
    pub extents: Vec<FileExtent>,
    /// How long it plays.
    pub duration: f64,
    /// The time of its first picture.
    pub start_pts: u32,
    /// How long before its first picture its first packet lies.
    pub lead: f64,
    /// Which of the given cells it starts at.
    pub first_cell: i64,
    /// How many cells it plays.
    pub cells: i64,
}

/// The wire form of a title's runs.
pub fn encode_runs(r: &[TitleRun]) -> Result<Vec<u8>, WireError> {
    let w: Vec<WireRun> = r
        .iter()
        .map(|r| WireRun {
            extents: r.extents.clone(),
            duration: r.duration,
            start_pts: r.start_pts,
            lead: r.lead,
            first_cell: r.first_cell,
            cells: r.cells,
        })
        .collect();
    encode(&w)
}

/// Reads a title's runs.
pub fn decode_runs(b: &[u8]) -> Result<Vec<TitleRun>, WireError> {
    let w: Vec<WireRun> = decode(b, MAX_EXTENTS_ANSWER, "list of runs")?;
    Ok(w.into_iter()
        .map(|r| TitleRun {
            extents: r.extents,
            duration: r.duration,
            start_pts: r.start_pts,
            lead: r.lead,
            first_cell: r.first_cell,
            cells: r.cells,
        })
        .collect())
}

// ---------------------------------------------------------------------------
// Rankings and read statistics
// ---------------------------------------------------------------------------

/// The wire form of a ranking.
pub fn encode_ranking(r: &Ranking) -> Result<Vec<u8>, WireError> {
    encode(r)
}

/// Reads a ranking. What it says is an opinion: the caller checks title numbers against the disc.
pub fn decode_ranking(b: &[u8]) -> Result<Ranking, WireError> {
    decode(b, MAX_RANKING_ANSWER, "ranking")
}

/// The wire form of the read statistics.
pub fn encode_read_stats(s: &ReadStats) -> Result<Vec<u8>, WireError> {
    encode(s)
}

/// Reads the read statistics.
pub fn decode_read_stats(b: &[u8]) -> Result<ReadStats, WireError> {
    decode(b, MAX_READ_STATS_ANSWER, "read statistics")
}

// ---------------------------------------------------------------------------
// A menu with its pictures
// ---------------------------------------------------------------------------

/// A picture's place and size; its pixels follow the header.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PicHead {
    /// Left edge in the frame.
    pub x: i32,
    /// Top edge in the frame.
    pub y: i32,
    /// Width in pixels.
    pub width: i32,
    /// Height in pixels.
    pub height: i32,
}

/// A button without its pictures.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ButtonHead {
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
    /// Activated as soon as selected.
    pub auto: bool,
    /// The command.
    pub cmd: [u8; 8],
    /// The command in words.
    pub cmd_text: String,
    /// Its picture when selected.
    pub select: Option<PicHead>,
    /// Its picture when activated.
    pub action: Option<PicHead>,
    /// No visible highlight and no command.
    pub inert: bool,
}

/// A menu without its pictures.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MenuHead {
    /// The frame width.
    pub frame_w: i64,
    /// The frame height.
    pub frame_h: i64,
    /// 4/3 or 16/9.
    pub aspect: f64,
    /// The buttons.
    pub buttons: Vec<ButtonHead>,
    /// The button highlighted first.
    pub default_button: i64,
    /// The picture with nothing selected.
    pub normal: Option<PicHead>,
    /// When the buttons start working.
    pub buttons_from_sec: f64,
    /// When they stop.
    pub buttons_until_sec: f64,
    /// Some button has a highlight.
    pub has_highlights: bool,
    /// The cell is scrambled.
    pub scrambled: bool,
    /// The cell has no buttons.
    pub no_buttons: bool,
    /// The button the disc selects by itself.
    pub forced_select: i64,
    /// The button the disc presses by itself.
    pub forced_action: i64,
    /// When it does.
    pub action_at_sec: f64,
}

fn pic_head(r: &Option<Arc<RGBA>>) -> Result<Option<PicHead>, WireError> {
    let Some(r) = r else { return Ok(None) };
    let size = i64::from(r.width).checked_mul(i64::from(r.height)).and_then(|n| n.checked_mul(4));
    if r.width < 0 || r.height < 0 || size != i64::try_from(r.pix.len()).ok() {
        return Err(WireError::Unsendable("a picture's size doesn't match its pixels".into()));
    }
    Ok(Some(PicHead { x: r.x, y: r.y, width: r.width, height: r.height }))
}

/// The wire form of a menu picture: the length of a header (4 bytes, big endian), the header (JSON),
/// and then the pixels of each picture in turn.
pub fn encode_menu(p: &MenuPicture) -> Result<Vec<u8>, WireError> {
    let mut head = MenuHead {
        frame_w: p.frame_w,
        frame_h: p.frame_h,
        aspect: p.aspect,
        buttons: Vec::with_capacity(p.buttons.len()),
        default_button: p.default_button,
        normal: pic_head(&p.normal)?,
        buttons_from_sec: p.buttons_from_sec,
        buttons_until_sec: p.buttons_until_sec,
        has_highlights: p.has_highlights,
        scrambled: p.scrambled,
        no_buttons: p.no_buttons,
        forced_select: p.forced_select,
        forced_action: p.forced_action,
        action_at_sec: p.action_at_sec,
    };
    let mut pix: Vec<&[u8]> = Vec::new();
    if let Some(n) = &p.normal {
        pix.push(&n.pix);
    }
    for b in &p.buttons {
        head.buttons.push(ButtonHead {
            n: b.n,
            x0: b.x0,
            y0: b.y0,
            x1: b.x1,
            y1: b.y1,
            up: b.up,
            down: b.down,
            left: b.left,
            right: b.right,
            auto: b.auto,
            cmd: b.cmd.0,
            cmd_text: b.cmd_text.clone(),
            select: pic_head(&b.select)?,
            action: pic_head(&b.action)?,
            inert: b.inert,
        });
        for r in [&b.select, &b.action].into_iter().flatten() {
            pix.push(&r.pix);
        }
    }
    let head = encode(&head)?;
    let head_len = u32::try_from(head.len()).map_err(|_| WireError::Unsendable("a menu's header is too large".into()))?;
    let mut out = Vec::with_capacity(4 + head.len() + pix.iter().map(|b| b.len()).sum::<usize>());
    out.extend_from_slice(&head_len.to_be_bytes());
    out.extend_from_slice(&head);
    for b in pix {
        out.extend_from_slice(b);
    }
    Ok(out)
}

/// Checks what a menu says about its buttons against what a disc can hold.
fn check_buttons(h: &MenuHead) -> Result<(), WireError> {
    const WHAT: &str = "menu picture";
    let mut seen = std::collections::HashSet::new();
    let reach = |n: i64| (0..=MAX_BUTTON).contains(&n);
    let coord = |n: i64| (-MAX_PICTURE_SIDE..=MAX_PICTURE_SIDE).contains(&n);
    for b in &h.buttons {
        if !(1..=MAX_BUTTON).contains(&b.n) {
            return Err(lies(WHAT, format!("has a button numbered {}", b.n)));
        }
        if !seen.insert(b.n) {
            return Err(lies(WHAT, format!("has button {} twice", b.n)));
        }
        if ![b.up, b.down, b.left, b.right].into_iter().all(reach) {
            return Err(lies(WHAT, format!("sends button {} to a button that can't exist", b.n)));
        }
        if ![b.x0, b.y0, b.x1, b.y1].into_iter().all(coord) {
            return Err(lies(WHAT, format!("puts button {} outside any picture", b.n)));
        }
    }
    let named = |n: i64| n == 0 || seen.contains(&n);
    if !named(h.default_button) || !named(h.forced_select) || !named(h.forced_action) {
        return Err(lies(WHAT, "names a button it doesn't have"));
    }
    Ok(())
}

/// Reads a menu picture. Its pixels are copies of exactly the bytes that arrived, each the size its
/// picture says; a menu whose header, pictures or buttons say more than the bytes or a disc can hold is refused.
pub fn decode_menu(b: &[u8]) -> Result<MenuPicture, WireError> {
    const WHAT: &str = "menu picture";
    if b.len() < 4 {
        return Err(WireError::CutShort(WHAT));
    }
    let n = u64::from(u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
    if n > MAX_MENU_HEADER as u64 || n > (b.len() - 4) as u64 {
        return Err(lies(WHAT, "has an impossible header"));
    }
    let n = n as usize;
    let h: MenuHead = decode(&b[4..4 + n], MAX_MENU_HEADER, WHAT)?;
    check_buttons(&h)?;
    let mut rest = &b[4 + n..];
    let mut take = |p: Option<PicHead>| -> Result<Option<Arc<RGBA>>, WireError> {
        let Some(p) = p else { return Ok(None) };
        let side = |v: i32| (0..=MAX_PICTURE_SIDE).contains(&i64::from(v));
        if !side(p.width) || !side(p.height) {
            return Err(lies(WHAT, "has an impossible size"));
        }
        let size = p.width as usize * p.height as usize * 4;
        if size > rest.len() {
            return Err(WireError::CutShort(WHAT));
        }
        let (pix, tail) = rest.split_at(size);
        rest = tail;
        Ok(Some(Arc::new(RGBA { x: p.x, y: p.y, width: p.width, height: p.height, pix: pix.to_vec() })))
    };
    let normal = take(h.normal)?;
    let mut buttons = Vec::with_capacity(h.buttons.len());
    for bh in h.buttons {
        let select = take(bh.select)?;
        let action = take(bh.action)?;
        buttons.push(MenuButton {
            n: bh.n,
            x0: bh.x0,
            y0: bh.y0,
            x1: bh.x1,
            y1: bh.y1,
            up: bh.up,
            down: bh.down,
            left: bh.left,
            right: bh.right,
            auto: bh.auto,
            cmd: Command(bh.cmd),
            cmd_text: bh.cmd_text,
            select,
            action,
            inert: bh.inert,
        });
    }
    if !rest.is_empty() {
        return Err(lies(WHAT, "has bytes left over"));
    }
    Ok(MenuPicture {
        frame_w: h.frame_w,
        frame_h: h.frame_h,
        aspect: h.aspect,
        buttons,
        default_button: h.default_button,
        normal,
        buttons_from_sec: h.buttons_from_sec,
        buttons_until_sec: h.buttons_until_sec,
        has_highlights: h.has_highlights,
        scrambled: h.scrambled,
        no_buttons: h.no_buttons,
        forced_select: h.forced_select,
        forced_action: h.forced_action,
        action_at_sec: h.action_at_sec,
    })
}

// ---------------------------------------------------------------------------
// A cell's sub-pictures
// ---------------------------------------------------------------------------

/// The fixed part of a cell's sub-pictures: its start time, and the number of units.
pub const SUBS_HEAD: usize = 8;
/// The fixed record of each unit: stream, sector, time and size. A long cell has tens of thousands
/// of units, so they are fixed records, which one byte can't turn into a whole unit.
pub const SUBS_UNIT: usize = 20;

/// The wire form of a cell's sub-pictures.
pub fn encode_subs(c: &CellSubs) -> Vec<u8> {
    let total = SUBS_HEAD + c.units.len() * SUBS_UNIT + c.units.iter().map(|u| u.bytes.len()).sum::<usize>();
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&c.base_ptm.to_be_bytes());
    out.extend_from_slice(&(c.units.len() as u32).to_be_bytes());
    for u in &c.units {
        out.extend_from_slice(&(u.stream as u32).to_be_bytes());
        out.extend_from_slice(&u.sector.to_be_bytes());
        out.extend_from_slice(&(u.pts as u64).to_be_bytes());
        out.extend_from_slice(&(u.bytes.len() as u32).to_be_bytes());
    }
    for u in &c.units {
        out.extend_from_slice(&u.bytes);
    }
    out
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

/// Reads a cell's sub-pictures. The units' bytes are copies of what arrived, and nothing is set aside
/// for a count the bytes do not hold.
pub fn decode_subs(b: &[u8]) -> Result<CellSubs, WireError> {
    const WHAT: &str = "sub-pictures";
    if b.len() < SUBS_HEAD {
        return Err(WireError::CutShort(WHAT));
    }
    let n = u64::from(be32(&b[4..]));
    if n * SUBS_UNIT as u64 > (b.len() - SUBS_HEAD) as u64 {
        return Err(lies(WHAT, "claim more than arrived"));
    }
    let n = n as usize;
    let mut c = CellSubs { base_ptm: be32(b), units: Vec::with_capacity(n) };
    let mut rest = &b[SUBS_HEAD + n * SUBS_UNIT..];
    for i in 0..n {
        let r = &b[SUBS_HEAD + i * SUBS_UNIT..];
        let size = be32(&r[16..]) as usize;
        if size > rest.len() {
            return Err(WireError::CutShort(WHAT));
        }
        let pts = u64::from_be_bytes([r[8], r[9], r[10], r[11], r[12], r[13], r[14], r[15]]);
        c.units.push(SPUUnit { stream: be32(r) as i32, sector: be32(&r[4..]), pts: pts as i64, bytes: rest[..size].to_vec() });
        rest = &rest[size..];
    }
    if !rest.is_empty() {
        return Err(lies(WHAT, "have bytes left over"));
    }
    Ok(c)
}
