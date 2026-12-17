// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! DVD-Video index files: IFO parsing.
//!
//! It is written from the public DVD-Video structure (the same layout documented by
//! libdvdread/libdvdnav) and never requires a mounted disc: the caller provides IFO bytes and
//! sector-range readers.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::consistency::Repair;
use crate::tables::*;
use crate::vm::{Command, Domain, code2};

/// The size of a sector in bytes.
pub const SECTOR: usize = 2048;

// Limits that keep hostile or broken discs from exhausting memory.

/// The most commands of one kind a PGC may hold.
pub const MAX_COMMANDS: i64 = 1024;
/// Rows of one PGCIT (decoy discs carry thousands).
pub const MAX_PGCS: i64 = 8192;
/// The most language units of one table.
pub const MAX_LANG_UNITS: i64 = 100;
/// The most title sets of a disc.
pub const MAX_TITLE_SETS: i64 = 99;
/// Chapters of one title.
pub const MAX_PTT_ENTRIES: i64 = 2048;
/// The most cells of one PGC.
pub const MAX_CELLS_PER_PGC: i64 = 255;
/// Rows of one C_ADT.
pub const MAX_CELL_ADDRS: i64 = 32768;
/// Rows of one VOBU_ADMAP (a DVD-9 holds about 8.5 million sectors).
pub const MAX_VOBUS: i64 = 1 << 20;
/// The most time maps of one table.
pub const MAX_TIME_MAPS: i64 = 8192;
/// Entries of one time map.
pub const MAX_TIME_ENTRIES: i64 = 2048;
/// What one disc may hold in all, whatever its tables claim: each row of a
/// PGCIT can point anywhere, so a few kilobytes could otherwise ask for
/// gigabytes.
pub const MAX_DISC_PGCS: i64 = 32768;
/// The most cells one disc may hold in all.
pub const MAX_DISC_CELLS: i64 = 400000;

/// Budget is what parsing may still allocate. One is shared by every index
/// file of a disc; `parse_vmg` and `parse_vts` called by themselves get their own.
#[derive(Clone, Copy, Debug)]
pub struct Budget {
    /// How many more program chains may be read.
    pub pgcs: i64,
    /// How many more cells may be read.
    pub cells: i64,
}

impl Budget {
    /// A fresh budget.
    pub fn new() -> Budget {
        Budget { pgcs: MAX_DISC_PGCS, cells: MAX_DISC_CELLS }
    }
}

impl Default for Budget {
    fn default() -> Self {
        Budget::new()
    }
}

/// A BCD byte as a number.
pub fn bcd(b: u8) -> i64 {
    (b >> 4) as i64 * 10 + (b & 0x0f) as i64
}

/// A DVD time stamp converted to seconds.
pub fn dvd_time(b: &[u8]) -> f64 {
    if b.len() < 4 {
        return 0.0;
    }
    let fb = b[3];
    let mut fps = 0.0;
    match fb >> 6 {
        1 => fps = 25.0,
        3 => fps = 30000.0 / 1001.0,
        _ => {}
    }
    let mut sec = (bcd(b[0]) * 3600 + bcd(b[1]) * 60 + bcd(b[2])) as f64;
    if fps > 0.0 {
        sec += bcd(fb & 0x3f) as f64 / fps;
    }
    // A time field holds at most 99:59:59. Bytes that aren't decimal digits
    // (junk cells are often 0xff throughout) would read as more, and a
    // server refuses a disc whose times no disc can have.
    sec.min(MAX_DVD_TIME)
}

/// The longest time a DVD time field can state, in seconds.
pub const MAX_DVD_TIME: f64 = (99 * 3600 + 59 * 60 + 59) as f64;

/// Two letters of a language code as lower case text, or "" when they aren't letters.
pub fn lang_code(b: &[u8]) -> String {
    if b.len() < 2 {
        return String::new();
    }
    let lower = |x: u8| if x.is_ascii_uppercase() { x + 32 } else { x };
    let (a, c) = (lower(b[0]), lower(b[1]));
    if !a.is_ascii_lowercase() || !c.is_ascii_lowercase() {
        return String::new();
    }
    String::from_utf8_lossy(&[a, c]).into_owned()
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// VideoAttr describes a video stream.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoAttr {
    /// MPEG version, 1 or 2.
    pub mpeg: i64,
    /// ntsc | pal
    pub standard: String,
    /// 16:9
    pub wide: bool,
    /// Letterbox.
    pub letterbox: bool,
    /// The picture size code.
    #[serde(rename = "pictureSize")]
    pub picture_size: i64,
    /// Permitted display formats.
    #[serde(rename = "permittedDf")]
    pub permitted_df: i64,
}

/// Parses the two bytes of a video attribute.
pub fn parse_video_attr(v: u16) -> VideoAttr {
    let mut a = VideoAttr { mpeg: 1, standard: "ntsc".into(), ..Default::default() };
    if (v >> 14) & 3 == 1 {
        a.mpeg = 2;
    }
    if (v >> 12) & 3 == 1 {
        a.standard = "pal".into();
    }
    a.wide = (v >> 10) & 3 == 3;
    a.permitted_df = (v >> 8) as i64 & 3;
    a.picture_size = (v >> 3) as i64 & 7;
    a.letterbox = v & 4 != 0;
    a
}

impl VideoAttr {
    /// Width/Height of the coded picture.
    pub fn size(&self) -> (i64, i64) {
        let h = if self.standard == "pal" { 576 } else { 480 };
        match self.picture_size {
            1 => (704, h),
            2 => (352, h),
            3 => (352, h / 2),
            _ => (720, h),
        }
    }
}

/// AudioAttr describes an audio stream.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioAttr {
    /// The codec: ac3, mp1, mp2, lpcm, dts, sdds or unknown.
    pub codec: String,
    /// The language, when the stream has one.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub language: String,
    /// The number of channels.
    pub channels: i64,
    /// The extension code.
    pub extension: i64,
    /// The application mode.
    #[serde(rename = "appMode")]
    pub app_mode: i64,
}

/// The codecs by their three-bit code.
pub const AUDIO_CODECS: [&str; 8] = ["ac3", "", "mp1", "mp2", "lpcm", "", "dts", "sdds"];

/// The MPEG-PS stream id of a DVD's video, as ffmpeg reports it.
pub const VIDEO_STREAM_ID: i64 = 0x1e0;

impl AudioAttr {
    /// Says the stream is a karaoke mix: backing on the front channels, the
    /// guide melody and vocals on the others.
    pub fn karaoke(&self) -> bool {
        self.app_mode == 1 && self.channels > 2
    }

    /// The MPEG-PS stream id ffmpeg gives physical audio stream n of
    /// this format (0 when the format has no fixed id).
    pub fn stream_id(&self, n: i64) -> i64 {
        match self.codec.as_str() {
            "ac3" => 0x80 + n,
            "dts" => 0x88 + n,
            "lpcm" => 0xa0 + n,
            "mp1" | "mp2" => 0x1c0 + n,
            _ => 0,
        }
    }
}

/// Parses the eight bytes of an audio attribute (missing bytes read as 0).
pub fn parse_audio_attr(b: &[u8]) -> AudioAttr {
    let g = |i: usize| b.get(i).copied().unwrap_or(0);
    let mut a = AudioAttr {
        codec: AUDIO_CODECS[(g(0) >> 5) as usize].to_string(),
        channels: (g(1) & 7) as i64 + 1,
        extension: g(5) as i64,
        app_mode: (g(0) & 3) as i64,
        language: String::new(),
    };
    if a.codec.is_empty() {
        a.codec = "unknown".into();
    }
    if (g(0) >> 2) & 3 == 1 {
        a.language = lang_code(&[g(2), g(3)]);
    }
    a
}

/// SubpAttr describes a sub-picture stream.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubpAttr {
    /// The language, when the stream has one.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub language: String,
    /// The extension code.
    pub extension: i64,
}

/// Parses the six bytes of a sub-picture attribute (missing bytes read as 0).
pub fn parse_subp_attr(b: &[u8]) -> SubpAttr {
    let g = |i: usize| b.get(i).copied().unwrap_or(0);
    let mut a = SubpAttr { extension: g(5) as i64, language: String::new() };
    if g(0) & 3 == 1 {
        a.language = lang_code(&[g(2), g(3)]);
    }
    a
}

/// Cell is one cell of a PGC (cell playback info + position).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Cell {
    /// 0 normal, 1 first of angle block, 2 middle, 3 last
    #[serde(rename = "blockMode")]
    pub block_mode: i64,
    /// 1 = angle block
    #[serde(rename = "blockType")]
    pub block_type: i64,
    /// Seamless playback.
    pub seamless: bool,
    /// Interleaved.
    pub interleaved: bool,
    /// The system clock is discontinuous here.
    #[serde(rename = "stcDiscontinuity")]
    pub stc_discontinuity: bool,
    /// Seamless angle change.
    #[serde(rename = "seamlessAngle")]
    pub seamless_angle: bool,
    /// Restricted.
    pub restricted: bool,
    /// Seconds, 0xff = infinite
    #[serde(rename = "stillTime")]
    pub still_time: i64,
    /// 1-based index into PGC cell commands, 0 none
    pub command: i64,
    /// The playing time in seconds.
    #[serde(rename = "durationSec")]
    pub duration: f64,
    /// The first sector of the cell.
    #[serde(rename = "firstSector")]
    pub first_sector: u32,
    /// The end of the first interleaved unit.
    #[serde(rename = "firstIlvuEndSector")]
    pub first_ilvu_end: u32,
    /// The start of the last VOBU.
    #[serde(rename = "lastVobuStartSector")]
    pub last_vobu_start: u32,
    /// The last sector of the cell.
    #[serde(rename = "lastSector")]
    pub last_sector: u32,
    /// The VOB id.
    #[serde(rename = "vobId")]
    pub vob_id: i64,
    /// The cell id.
    #[serde(rename = "cellId")]
    pub cell_id: i64,
}

/// SubpControl says which sub-picture stream to use per display mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct SubpControl {
    /// For 4:3.
    pub narrow: i64,
    /// For 16:9.
    pub wide: i64,
    /// For letterbox.
    pub letterbox: i64,
    /// For pan and scan.
    pub pan_scan: i64,
}

/// PGC is a program chain.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PGC {
    /// The playing time in seconds.
    #[serde(rename = "durationSec")]
    pub duration: f64,
    /// Entry cell number (1-based) per program
    pub programs: Vec<i64>,
    /// The cells.
    pub cells: Vec<Cell>,
    /// Stream number or -1
    #[serde(rename = "audioControl")]
    pub audio_control: [i64; 8],
    /// Sub-picture control per stream (not in JSON).
    #[serde(skip)]
    pub subp_control: [Option<SubpControl>; 32],
    /// 0x00YYCrCb
    pub palette: [u32; 16],
    /// Prohibited user operations.
    pub uops: u32,
    /// The next chain.
    #[serde(rename = "nextPgcn")]
    pub next_pgcn: i64,
    /// The previous chain.
    #[serde(rename = "prevPgcn")]
    pub prev_pgcn: i64,
    /// The chain above.
    #[serde(rename = "goUpPgcn")]
    pub go_up_pgcn: i64,
    /// The still time in seconds.
    #[serde(rename = "stillTime")]
    pub still_time: i64,
    /// The playback mode.
    #[serde(rename = "playbackMode")]
    pub playback_mode: i64,
    /// The pre-commands (not in JSON).
    #[serde(skip)]
    pub pre: Vec<Command>,
    /// The post-commands (not in JSON).
    #[serde(skip)]
    pub post: Vec<Command>,
    /// The cell commands (not in JSON).
    #[serde(skip)]
    pub cell_cmds: Vec<Command>,
    /// Stands in for a chain that lies outside the file.
    #[serde(skip)]
    pub unreadable: bool,
}

/// PGCEntry is a PGCIT row: a PGC plus its category.
///
/// Rows that point at the same chain share it (`Arc`); to change a shared chain, replace the
/// `Arc` of every row that holds it (see `consistency::check_vts`).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PGCEntry {
    /// Says the chain is an entry chain.
    pub entry: bool,
    /// VTS title number (title domain)
    #[serde(rename = "titleNumber")]
    pub title_number: i64,
    /// Menu domain: 2 title,3 root,4 subp,5 audio,6 angle,7 chapter
    #[serde(rename = "menuType")]
    pub menu_type: i64,
    /// Parental block: 1 first, 2 middle, 3 last
    #[serde(rename = "blockMode")]
    pub block_mode: i64,
    /// 1 = parental block (alternative versions of a scene)
    #[serde(rename = "blockType")]
    pub block_type: i64,
    /// ParentalMask names the parental IDs this PGC is for; inside a parental
    /// block the player plays the PGC whose mask matches PTL_MAIT for its level.
    #[serde(rename = "parentalMask")]
    pub parental_mask: i64,
    /// Damaged says the chain could not be read at all: `pgc` is then an empty
    /// stand-in that keeps the row's number.
    #[serde(default, skip_serializing_if = "is_false")]
    pub damaged: bool,
    /// The chain (None only for entries built by hand).
    #[serde(skip)]
    pub pgc: Option<Arc<PGC>>,
}

/// LangUnit is a menu language unit.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct LangUnit {
    /// The language.
    pub language: String,
    /// The "exists" flags.
    pub exists: i64,
    /// The chains.
    pub pgcs: Vec<PGCEntry>,
}

/// TitleSearch is one TT_SRPT row.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TitleSearch {
    /// The title number.
    pub number: i64,
    /// The title set.
    pub vts: i64,
    /// The title's number inside its title set.
    #[serde(rename = "vtsTitle")]
    pub vts_title: i64,
    /// The number of angles.
    pub angles: i64,
    /// The number of chapters.
    pub chapters: i64,
    /// The parental mask.
    pub parental: i64,
    /// The playback type.
    #[serde(rename = "playType")]
    pub play_type: i64,
    /// The sector of the title set (no JSON tag in Go: the field name is used).
    #[serde(rename = "VTSSector")]
    pub vts_sector: u32,
}

/// PTT is one chapter entry: PGC number and program number.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PTT {
    /// The chain number.
    pub pgcn: i64,
    /// The program number.
    pub pgn: i64,
}

/// VMG is VIDEO_TS.IFO.
#[derive(Clone, Debug, Default)]
pub struct VMG {
    /// The version byte.
    pub version: i64,
    /// Bit set = region prohibited
    pub region_mask: i64,
    /// The number of title sets.
    pub num_title_sets: i64,
    /// The provider text.
    pub provider: String,
    /// The first play chain.
    pub first_play: Option<PGC>,
    /// The titles.
    pub titles: Vec<TitleSearch>,
    /// The menus.
    pub menus: Vec<LangUnit>,
    /// The menu video attributes.
    pub menu_video: VideoAttr,
    /// The menu audio attributes.
    pub menu_audio: Vec<AudioAttr>,
    /// The menu sub-picture attributes.
    pub menu_subp: Vec<SubpAttr>,
    /// The start sector of the menu VOB.
    pub menu_vob_sec: u32,
    /// MenuVOBSectors is the size of VIDEO_TS.VOB in sectors according to
    /// the IFO (0 when the IFO does not say).
    pub menu_vob_sectors: u32,
    /// Parental is the parental management table (PTL_MAIT), per country.
    pub parental: Vec<ParentalCountry>,
    /// MenuCellAddrs is the menu VOB's cell address table (VMGM_C_ADT).
    pub menu_cell_addrs: Vec<CellAddr>,
    /// The VOBU start sectors of the menu VOB.
    pub menu_vobus: Vec<u32>,
    /// How each table read; None for a VMG built by hand.
    pub diag: Option<IfoDiag>,
}

/// ParentalCountry is one country's parental management masks: `masks[level-1]`
/// holds one parental ID mask for the VMG (index 0) and each title set.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct ParentalCountry {
    /// The country, two upper case letters.
    pub country: String,
    /// The masks per level.
    pub masks: [Vec<u16>; 8],
}

/// VTS is VTS_xx_0.IFO.
#[derive(Clone, Debug, Default)]
pub struct VTS {
    /// The title set number.
    pub number: i64,
    /// The version byte.
    pub version: i64,
    /// The menus.
    pub menus: Vec<LangUnit>,
    /// The program chains of the titles.
    pub pgcs: Vec<PGCEntry>,
    /// Per VTS title (1-based title - 1)
    pub ptt: Vec<Vec<PTT>>,
    /// The menu video attributes.
    pub menu_video: VideoAttr,
    /// The menu audio attributes.
    pub menu_audio: Vec<AudioAttr>,
    /// The menu sub-picture attributes.
    pub menu_subp: Vec<SubpAttr>,
    /// The title video attributes.
    pub video: VideoAttr,
    /// The title audio attributes.
    pub audio: Vec<AudioAttr>,
    /// The title sub-picture attributes.
    pub subp: Vec<SubpAttr>,
    /// The start sector of the menu VOB.
    pub menu_vob_sec: u32,
    /// The start sector of the title VOBs.
    pub title_vob_sec: u32,
    /// Size of the menu VOB in sectors according to the IFO (0 when unknown).
    /// Cells that start beyond it are junk.
    pub menu_vob_sectors: u32,
    /// Size of the title VOBs in sectors according to the IFO (0 when unknown).
    /// Cells that start beyond it are junk.
    pub title_vob_sectors: u32,
    /// CellAddrs is the cell address table of the title VOBs (VTS_C_ADT):
    /// where each cell the title set really holds lies. Empty when the IFO has no such table.
    pub cell_addrs: Vec<CellAddr>,
    /// The same for the menu VOB.
    pub menu_cell_addrs: Vec<CellAddr>,
    /// VOBUs is how many VOBUs the title VOBs hold according to
    /// VTS_VOBU_ADMAP (0 when the IFO has no such table). (Go: `VOBUs`.)
    pub vobu_count: i64,
    /// VOBU start sectors, ascending (VTS_VOBU_ADMAP)
    pub vobus: Vec<u32>,
    /// VOBU start sectors of the menu VOB.
    pub menu_vobus: Vec<u32>,
    /// Per PGC (VTS_TMAPTI)
    pub time_maps: Vec<TimeMap>,
    /// How each table read; None for a title set built by hand.
    pub diag: Option<IfoDiag>,
}

/// The error of the IFO parsers (Go: `ErrBadIFO` wrapped with a reason).
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum IfoError {
    /// The file is not what it should be.
    #[error("dvd: malformed IFO: {0}")]
    Malformed(String),
}

/// The text of an error without the "dvd: " and "malformed IFO: " prefixes (Go: `plainIFOErr`, from open.go).
pub fn plain_ifo_err(err: &dyn std::fmt::Display) -> String {
    let s = err.to_string();
    let s = s.strip_prefix("dvd: ").unwrap_or(&s);
    s.strip_prefix("malformed IFO: ").unwrap_or(s).to_string()
}

/// `{:#x}` as Go prints it: a negative number gets a leading minus.
pub fn go_hex(n: i64) -> String {
    if n < 0 { format!("-{:#x}", n.unsigned_abs()) } else { format!("{:#x}", n) }
}

/// A reader of big-endian fields of an index file that never panics: what lies outside the file
/// reads as 0.
#[derive(Clone, Copy, Debug)]
pub struct Reader<'a> {
    /// The bytes of the file.
    pub b: &'a [u8],
}

static ZEROS: [u8; 256] = [0; 256];

impl<'a> Reader<'a> {
    fn len(&self) -> i64 {
        self.b.len() as i64
    }

    /// Reports whether [off, off+n) lies inside the file. It is written so
    /// that no offset, however large, overflows.
    pub fn ok(&self, off: i64, n: i64) -> bool {
        off >= 0 && n >= 0 && n <= self.len() && off <= self.len() - n
    }

    /// The byte offset of a sector of the file, or -1 when the file
    /// doesn't reach that far.
    pub fn sector(&self, sec: u32) -> i64 {
        if (sec as u64) * SECTOR as u64 >= self.b.len() as u64 {
            return -1;
        }
        sec as i64 * SECTOR as i64
    }

    /// base+off, or -1 when that lies outside the file.
    pub fn rel(&self, base: i64, off: u32) -> i64 {
        if base < 0 || off as u64 > self.b.len() as u64 || base > self.len() - off as i64 {
            return -1;
        }
        base + off as i64
    }

    /// A byte (0 outside the file).
    pub fn u8(&self, off: i64) -> i64 {
        if !self.ok(off, 1) {
            return 0;
        }
        self.b[off as usize] as i64
    }

    /// A big-endian 16-bit number (0 outside the file).
    pub fn u16(&self, off: i64) -> i64 {
        if !self.ok(off, 2) {
            return 0;
        }
        let o = off as usize;
        u16::from_be_bytes([self.b[o], self.b[o + 1]]) as i64
    }

    /// A big-endian 32-bit number (0 outside the file).
    pub fn u32(&self, off: i64) -> u32 {
        if !self.ok(off, 4) {
            return 0;
        }
        let o = off as usize;
        u32::from_be_bytes([self.b[o], self.b[o + 1], self.b[o + 2], self.b[o + 3]])
    }

    /// n bytes (zeros outside the file; n is at most 256 then).
    pub fn bytes(&self, off: i64, n: i64) -> &'a [u8] {
        if !self.ok(off, n) {
            return ZEROS.get(..n.max(0) as usize).unwrap_or(&[]);
        }
        &self.b[off as usize..(off + n) as usize]
    }
}

/// Stands in for a program chain that can't be read, so nothing that
/// walks a PGC table meets a nil.
pub fn empty_pgc() -> PGC {
    PGC { audio_control: [-1; 8], ..Default::default() }
}

/// Reads one program chain. It fails only when the fixed part of the
/// chain lies outside the file; a table inside it that is cut short keeps
/// what could be read and says so in the second result.
pub fn parse_pgc(r: &Reader, base: i64, bud: &mut Budget) -> Result<(PGC, String), IfoError> {
    if !r.ok(base, 0xec) {
        return Err(IfoError::Malformed(format!("PGC at {} runs past end", go_hex(base))));
    }
    let mut p = PGC {
        duration: dvd_time(r.bytes(base + 4, 4)),
        uops: r.u32(base + 8),
        next_pgcn: r.u16(base + 0x9c),
        prev_pgcn: r.u16(base + 0x9e),
        go_up_pgcn: r.u16(base + 0xa0),
        still_time: r.u8(base + 0xa2),
        playback_mode: r.u8(base + 0xa3),
        ..Default::default()
    };
    let mut damage = "";
    let n_programs = r.u8(base + 2);
    let n_cells = r.u8(base + 3);
    for i in 0..8i64 {
        let v = r.u16(base + 0x0c + i * 2);
        p.audio_control[i as usize] = -1;
        if v & 0x8000 != 0 {
            p.audio_control[i as usize] = (v >> 8) & 7;
        }
    }
    for i in 0..32i64 {
        let v = r.u32(base + 0x1c + i * 4);
        if v & 0x80000000 != 0 {
            p.subp_control[i as usize] = Some(SubpControl {
                narrow: (v >> 24) as i64 & 31,
                wide: (v >> 16) as i64 & 31,
                letterbox: (v >> 8) as i64 & 31,
                pan_scan: v as i64 & 31,
            });
        }
    }
    for i in 0..16i64 {
        p.palette[i as usize] = r.u32(base + 0xa4 + i * 4) & 0xffffff;
    }
    let cmd_off = r.u16(base + 0xe4);
    let prog_off = r.u16(base + 0xe6);
    let cell_pb_off = r.u16(base + 0xe8);
    let cell_pos_off = r.u16(base + 0xea);

    if prog_off != 0 {
        for i in 0..n_programs {
            if !r.ok(base + prog_off + i, 1) {
                damage = "program map cut short";
                break;
            }
            p.programs.push(r.u8(base + prog_off + i));
        }
    }
    if cell_pb_off != 0 {
        // Room for the cells the table can really hold, not for what it claims.
        let room = n_cells.min(MAX_CELLS_PER_PGC).min((r.len() - base - cell_pb_off).max(0) / 24).min(bud.cells.max(0));
        p.cells.reserve(room as usize);
        let mut i = 0;
        while i < n_cells && i < MAX_CELLS_PER_PGC {
            let o = base + cell_pb_off + i * 24;
            if !r.ok(o, 24) {
                damage = "cell playback table cut short";
                break;
            }
            if bud.cells <= 0 {
                damage = "the disc lists more cells than a disc can hold";
                break;
            }
            bud.cells -= 1;
            let cat = r.u8(o);
            p.cells.push(Cell {
                block_mode: (cat >> 6) & 3,
                block_type: (cat >> 4) & 3,
                seamless: cat & 8 != 0,
                interleaved: cat & 4 != 0,
                stc_discontinuity: cat & 2 != 0,
                seamless_angle: cat & 1 != 0,
                restricted: r.u8(o + 1) & 0x40 != 0,
                still_time: r.u8(o + 2),
                command: r.u8(o + 3),
                duration: dvd_time(r.bytes(o + 4, 4)),
                first_sector: r.u32(o + 8),
                first_ilvu_end: r.u32(o + 12),
                last_vobu_start: r.u32(o + 16),
                last_sector: r.u32(o + 20),
                vob_id: 0,
                cell_id: 0,
            });
            i += 1;
        }
    } else if n_cells != 0 {
        damage = "cells counted but no cell playback table";
    }
    if cell_pos_off != 0 {
        for i in 0..p.cells.len() {
            let o = base + cell_pos_off + i as i64 * 4;
            if !r.ok(o, 4) {
                damage = "cell position table cut short";
                break;
            }
            p.cells[i].vob_id = r.u16(o);
            p.cells[i].cell_id = r.u8(o + 3);
        }
    }
    if cmd_off != 0 {
        let c = base + cmd_off;
        if !r.ok(c, 8) {
            damage = "command table outside the file";
        }
        let (n_pre, n_post, n_cell) = (r.u16(c), r.u16(c + 2), r.u16(c + 4));
        let mut take = |first: i64, n: i64| -> Vec<Command> {
            let mut out = Vec::new();
            let mut i = 0;
            while i < n && i < MAX_COMMANDS {
                let o = c + 8 + (first + i) * 8;
                if !r.ok(o, 8) {
                    damage = "command table cut short";
                    break;
                }
                let mut cmd = Command::default();
                cmd.0.copy_from_slice(r.bytes(o, 8));
                out.push(cmd);
                i += 1;
            }
            out
        };
        p.pre = take(0, n_pre);
        p.post = take(n_pre, n_post);
        p.cell_cmds = take(n_pre + n_post, n_cell);
    }
    Ok((p, damage.to_string()))
}

/// Reads a program chain table. A row whose chain can't be read
/// keeps its place with an empty chain, so PGC numbers stay what the disc's
/// commands expect; the diagnosis says how many there were. Rows that point
/// at the same chain (decoy discs list one chain hundreds of times) share it.
pub fn parse_pgcit(r: &Reader, base: i64, bud: &mut Budget) -> (Vec<PGCEntry>, TableDiag) {
    if !r.ok(base, 8) {
        return (Vec::new(), damaged("outside the file"));
    }
    let mut n = r.u16(base);
    let mut diag = TableDiag { state: TableState::Ok, note: String::new() };
    if n == 0 {
        return (Vec::new(), damaged("lists no program chain"));
    }
    if n > MAX_PGCS {
        n = MAX_PGCS;
        diag = damaged(format!("lists more than {} program chains: the rest are left out", MAX_PGCS));
    }
    if !r.ok(base + 8, 8) {
        return (Vec::new(), damaged("cut short"));
    }
    let mut out: Vec<PGCEntry> = Vec::with_capacity(n.min((r.len() - base - 8) / 8).max(0) as usize);
    let mut seen: HashMap<u32, Arc<PGC>> = HashMap::new();
    let mut bad = 0;
    let mut first = String::new();
    for i in 0..n {
        let o = base + 8 + i * 8;
        if !r.ok(o, 8) {
            diag = damaged(format!("cut short after {} of {} rows", i, n));
            break;
        }
        let (cat, off) = (r.u32(o), r.u32(o + 4));
        let pgc = match seen.get(&off) {
            Some(p) => p.clone(),
            None => {
                let res: Result<(PGC, String), String> = if bud.pgcs <= 0 {
                    Err("the disc lists more program chains than a disc can hold".to_string())
                } else {
                    bud.pgcs -= 1;
                    parse_pgc(r, r.rel(base, off), bud).map_err(|e| plain_ifo_err(&e))
                };
                let (mut pgc, note, is_bad) = match res {
                    Ok((p, note)) => (p, note, false),
                    Err(msg) => (empty_pgc(), msg, true),
                };
                if !note.is_empty() {
                    bad += 1;
                    if first.is_empty() {
                        first = format!("program chain {}: {}", i + 1, note);
                    }
                }
                if is_bad {
                    pgc.unreadable = true;
                }
                let pgc = Arc::new(pgc);
                seen.insert(off, pgc.clone());
                pgc
            }
        };
        out.push(PGCEntry {
            entry: cat & 0x80000000 != 0,
            title_number: (cat >> 24) as i64 & 0x7f,
            menu_type: (cat >> 24) as i64 & 0x0f,
            block_mode: (cat >> 22) as i64 & 3,
            block_type: (cat >> 20) as i64 & 3,
            parental_mask: (cat & 0xffff) as i64,
            damaged: pgc.unreadable,
            pgc: Some(pgc),
        });
    }
    if bad > 0 && diag.state == TableState::Ok {
        diag = damaged(format!("{} of {} program chains are damaged ({})", bad, seen.len(), first));
    }
    (out, diag)
}

/// Reads a table of menu language units.
pub fn parse_pgciut(r: &Reader, base: i64, bud: &mut Budget) -> (Vec<LangUnit>, TableDiag) {
    if !r.ok(base, 8) {
        return (Vec::new(), damaged("outside the file"));
    }
    let n = r.u16(base);
    if n == 0 {
        return (Vec::new(), damaged("lists no language unit"));
    }
    let mut diag = TableDiag { state: TableState::Ok, note: String::new() };
    let mut units = Vec::new();
    let mut i = 0;
    while i < n && i < MAX_LANG_UNITS {
        let o = base + 8 + i * 8;
        if !r.ok(o, 8) {
            diag = damaged("cut short");
            break;
        }
        let mut lu = LangUnit { language: lang_code(r.bytes(o, 2)), exists: r.u8(o + 3), pgcs: Vec::new() };
        let (pgcs, d) = parse_pgcit(r, r.rel(base, r.u32(o + 4)), bud);
        lu.pgcs = pgcs;
        if d.state != TableState::Ok && diag.state == TableState::Ok {
            diag = damaged(format!("language unit {}: {}", i + 1, d.note));
        }
        units.push(lu);
        i += 1;
    }
    (units, diag)
}

/// Parses VIDEO_TS.IFO. It fails only when the file isn't a VMG at
/// all: a table that is missing or damaged is left empty.
pub fn parse_vmg(b: &[u8]) -> Result<VMG, IfoError> {
    parse_vmg_with(b, &mut Budget::new())
}

/// Parses VIDEO_TS.IFO against a budget shared with the other index files (Go: `parseVMG`).
pub fn parse_vmg_with(b: &[u8], bud: &mut Budget) -> Result<VMG, IfoError> {
    if b.len() < 0x200 || &b[..12] != b"DVDVIDEO-VMG" {
        return Err(IfoError::Malformed("not a VMG".into()));
    }
    let r = Reader { b };
    let mut v = VMG {
        version: r.u8(0x20),
        region_mask: (r.u32(0x22) >> 16) as i64 & 0xff,
        num_title_sets: r.u16(0x3e),
        provider: String::from_utf8_lossy(trim_zero(r.bytes(0x40, 32))).into_owned(),
        menu_vob_sec: r.u32(0xc0),
        ..Default::default()
    };
    let mut diag = IfoDiag::new();
    // The VMG is laid out as IFO, menu VOB, BUP: the menu VOB ends where the
    // backup copy of the IFO (as long as the IFO) begins.
    let (last, ifo_last) = (r.u32(0x0c), r.u32(0x1c));
    if v.menu_vob_sec != 0 && last as u64 > ifo_last as u64 + v.menu_vob_sec as u64 {
        v.menu_vob_sectors = last - ifo_last - v.menu_vob_sec;
    }
    let sec = r.u32(0xcc);
    if sec != 0 {
        v.parental = parse_ptlmait(&r, r.sector(sec));
        diag.set(TBL_PTLMAIT, !v.parental.is_empty(), "unreadable");
    }
    let fp = r.u32(0x84);
    if fp != 0 {
        let note = match parse_pgc(&r, r.rel(0, fp), bud) {
            Ok((pgc, note)) => {
                v.first_play = Some(pgc);
                note
            }
            Err(e) => plain_ifo_err(&e),
        };
        diag.set(TBL_FIRST_PLAY, note.is_empty(), &note);
    }
    // TT_SRPT
    diag.0.insert(TBL_TTSRPT, damaged("missing"));
    let sec = r.u32(0xc4);
    if sec != 0 {
        let base = r.sector(sec);
        let n = r.u16(base);
        let mut note = "";
        if base < 0 {
            note = "outside the file";
        } else if n == 0 {
            note = "lists no title";
        }
        let mut i = 0;
        while i < n && i < 99 {
            let o = base + 8 + i * 12;
            if !r.ok(o, 12) {
                note = "cut short";
                break;
            }
            v.titles.push(TitleSearch {
                number: i + 1,
                play_type: r.u8(o),
                angles: r.u8(o + 1),
                chapters: r.u16(o + 2),
                parental: r.u16(o + 4),
                vts: r.u8(o + 6),
                vts_title: r.u8(o + 7),
                vts_sector: r.u32(o + 8),
            });
            i += 1;
        }
        diag.set(TBL_TTSRPT, note.is_empty(), note);
    }
    let sec = r.u32(0xc8);
    if sec != 0 {
        let (menus, d) = parse_pgciut(&r, r.sector(sec), bud);
        v.menus = menus;
        diag.0.insert(TBL_VMGM_PGCIUT, d);
    }
    let sec = r.u32(0xd8);
    if sec != 0 {
        let (addrs, d) = parse_cadt(&r, r.sector(sec));
        v.menu_cell_addrs = addrs;
        diag.0.insert(TBL_VMGM_CADT, d);
    }
    let sec = r.u32(0xdc);
    if sec != 0 {
        let (vobus, d) = parse_admap(&r, r.sector(sec));
        v.menu_vobus = vobus;
        diag.0.insert(TBL_VMGM_ADMAP, d);
    }
    v.menu_video = parse_video_attr(r.u16(0x100) as u16);
    let mut i = 0;
    while i < r.u16(0x102) && i < 1 {
        v.menu_audio.push(parse_audio_attr(r.bytes(0x104 + i * 8, 8)));
        i += 1;
    }
    let mut i = 0;
    while i < r.u16(0x154) && i < 1 {
        v.menu_subp.push(parse_subp_attr(r.bytes(0x156 + i * 6, 6)));
        i += 1;
    }
    v.diag = Some(diag);
    Ok(v)
}

/// Parses VTS_xx_0.IFO. It fails only when the file isn't a VTS at
/// all: a table that is missing or damaged is left empty, and Open then looks
/// for it in the backup copy.
pub fn parse_vts(b: &[u8], number: i64) -> Result<VTS, IfoError> {
    parse_vts_with(b, number, &mut Budget::new())
}

/// Parses VTS_xx_0.IFO against a budget shared with the other index files (Go: `parseVTS`).
pub fn parse_vts_with(b: &[u8], number: i64, bud: &mut Budget) -> Result<VTS, IfoError> {
    if b.len() < 0x300 || &b[..12] != b"DVDVIDEO-VTS" {
        return Err(IfoError::Malformed("not a VTS".into()));
    }
    let r = Reader { b };
    let mut v = VTS { number, version: r.u8(0x20), menu_vob_sec: r.u32(0xc0), title_vob_sec: r.u32(0xc4), ..Default::default() };
    let mut diag = IfoDiag::new();
    // A title set is laid out as IFO, menu VOB, title VOBs, BUP.
    let (last, ifo_last) = (r.u32(0x0c), r.u32(0x1c));
    if v.title_vob_sec != 0 && last as u64 > ifo_last as u64 + v.title_vob_sec as u64 {
        v.title_vob_sectors = last - ifo_last - v.title_vob_sec;
        if v.menu_vob_sec != 0 && v.menu_vob_sec < v.title_vob_sec {
            v.menu_vob_sectors = v.title_vob_sec - v.menu_vob_sec;
        }
    }
    // PTT_SRPT
    diag.0.insert(TBL_PTT, damaged("missing"));
    let sec = r.u32(0xc8);
    if sec != 0 {
        let (ptt, d) = parse_ptt(&r, r.sector(sec));
        v.ptt = ptt;
        diag.0.insert(TBL_PTT, d);
    }
    diag.0.insert(TBL_PGCIT, damaged("missing"));
    let sec = r.u32(0xcc);
    if sec != 0 {
        let (pgcs, d) = parse_pgcit(&r, r.sector(sec), bud);
        v.pgcs = pgcs;
        diag.0.insert(TBL_PGCIT, d);
    }
    let sec = r.u32(0xd0);
    if sec != 0 {
        let (menus, d) = parse_pgciut(&r, r.sector(sec), bud);
        v.menus = menus;
        diag.0.insert(TBL_VTSM_PGCIUT, d);
    }
    let sec = r.u32(0xd4);
    if sec != 0 {
        let (maps, d) = parse_tmapti(&r, r.sector(sec));
        v.time_maps = maps;
        diag.0.insert(TBL_TMAPTI, d);
    }
    let sec = r.u32(0xd8);
    if sec != 0 {
        let (addrs, d) = parse_cadt(&r, r.sector(sec));
        v.menu_cell_addrs = addrs;
        diag.0.insert(TBL_VTSM_CADT, d);
    }
    let sec = r.u32(0xdc);
    if sec != 0 {
        let (vobus, d) = parse_admap(&r, r.sector(sec));
        v.menu_vobus = vobus;
        diag.0.insert(TBL_VTSM_ADMAP, d);
    }
    let sec = r.u32(0xe0);
    if sec != 0 {
        let (addrs, d) = parse_cadt(&r, r.sector(sec));
        v.cell_addrs = addrs;
        diag.0.insert(TBL_CADT, d);
    }
    let sec = r.u32(0xe4);
    if sec != 0 {
        let (vobus, d) = parse_admap(&r, r.sector(sec));
        v.vobus = vobus;
        diag.0.insert(TBL_ADMAP, d);
        v.vobu_count = v.vobus.len() as i64;
    }
    v.menu_video = parse_video_attr(r.u16(0x100) as u16);
    let mut i = 0;
    while i < r.u16(0x102) && i < 1 {
        v.menu_audio.push(parse_audio_attr(r.bytes(0x104 + i * 8, 8)));
        i += 1;
    }
    let mut i = 0;
    while i < r.u16(0x154) && i < 1 {
        v.menu_subp.push(parse_subp_attr(r.bytes(0x156 + i * 6, 6)));
        i += 1;
    }
    v.video = parse_video_attr(r.u16(0x200) as u16);
    let mut i = 0;
    while i < r.u16(0x202) && i < 8 {
        v.audio.push(parse_audio_attr(r.bytes(0x204 + i * 8, 8)));
        i += 1;
    }
    let mut i = 0;
    while i < r.u16(0x254) && i < 32 {
        v.subp.push(parse_subp_attr(r.bytes(0x256 + i * 6, 6)));
        i += 1;
    }
    v.diag = Some(diag);
    Ok(v)
}

/// Reads a title set's chapter table: per title, the PGC and program
/// each chapter starts at. A title whose list lies outside the table gets an
/// empty list, so title numbers stay what TT_SRPT expects.
pub fn parse_ptt(r: &Reader, base: i64) -> (Vec<Vec<PTT>>, TableDiag) {
    if !r.ok(base, 8) {
        return (Vec::new(), damaged("outside the file"));
    }
    let mut n = r.u16(base);
    if n == 0 {
        return (Vec::new(), damaged("lists no title"));
    }
    let mut diag = TableDiag { state: TableState::Ok, note: String::new() };
    if n > 99 {
        n = 99;
        diag = damaged("lists more than 99 titles");
    }
    let mut last = r.len();
    let e = r.rel(base, r.u32(base + 4));
    if e >= 0 && e + 1 < last {
        last = e + 1;
    }
    let head = 8 + 4 * n;
    let mut offs: Vec<i64> = Vec::with_capacity(n as usize);
    for i in 0..n {
        let mut at = -1;
        let o = base + 8 + i * 4;
        if r.ok(o, 4) {
            let off = r.u32(o);
            if off as i64 >= head {
                at = r.rel(base, off);
            }
        }
        if at < 0 || at + 4 > last {
            at = -1;
            diag = damaged(format!("title {}'s chapters lie outside the table", i + 1));
        }
        offs.push(at);
    }
    let mut out: Vec<Vec<PTT>> = Vec::with_capacity(n as usize);
    for &start in &offs {
        let mut list: Vec<PTT> = Vec::new();
        if start >= 0 {
            // The list runs to the next list that starts after it.
            let mut end = last;
            for &o in &offs {
                if o > start && o < end {
                    end = o;
                }
            }
            let mut o = start;
            while o + 4 <= end && (list.len() as i64) < MAX_PTT_ENTRIES {
                list.push(PTT { pgcn: r.u16(o), pgn: r.u16(o + 2) });
                o += 4;
            }
        }
        out.push(list);
    }
    (out, diag)
}

/// Parses the VMG parental management table: per country, eight
/// blocks (level 8 first, level 1 last) of one mask for the VMG and each title
/// set.
pub fn parse_ptlmait(r: &Reader, base: i64) -> Vec<ParentalCountry> {
    if !r.ok(base, 8) {
        return Vec::new();
    }
    let (countries, sets) = (r.u16(base), r.u16(base + 2));
    if sets > MAX_TITLE_SETS {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut i = 0;
    while i < countries && i < 256 {
        let e = base + 8 + i * 8;
        i += 1;
        if !r.ok(e, 8) {
            break;
        }
        let mut pc = ParentalCountry { country: lang_code(r.bytes(e, 2)).to_uppercase(), ..Default::default() };
        let at = base + r.u16(e + 4);
        if !r.ok(at, 16 * (sets + 1)) {
            continue;
        }
        for level in (1..=8i64).rev() {
            let blk = at + 2 * (8 - level) * (sets + 1);
            let masks: Vec<u16> = (0..=sets).map(|k| r.u16(blk + 2 * k) as u16).collect();
            pc.masks[(level - 1) as usize] = masks;
        }
        out.push(pc);
    }
    out
}

/// The bytes up to the first zero.
pub fn trim_zero(b: &[u8]) -> &[u8] {
    match b.iter().position(|&c| c == 0) {
        Some(i) => &b[..i],
        None => b,
    }
}

/// MenuTypes maps menu names to the entry PGC menu type codes.
pub const MENU_TYPES: [(&str, i64); 6] = [("title", 2), ("root", 3), ("subpicture", 4), ("audio", 5), ("angle", 6), ("chapter", 7)];

/// The entry PGC menu type code of a menu name (Go: `MenuTypes[name]`).
pub fn menu_type(name: &str) -> Option<i64> {
    MENU_TYPES.iter().find(|(n, _)| *n == name).map(|(_, c)| *c)
}

/// Disc bundles the parsed IFOs of one DVD.
#[derive(Clone, Debug, Default)]
pub struct Disc {
    /// The video manager (None only for a disc built by hand without one).
    pub vmg: Option<VMG>,
    /// The title sets by number.
    pub vts: BTreeMap<i64, VTS>,
    /// IFOReports says, per index file, whether the IFO or its .BUP backup
    /// was used and why (filled by Open; empty for discs built by hand).
    pub ifo_reports: Vec<IFOReport>,
    /// Repairs lists where the disc's tables disagreed with each other, and
    /// what was mended from which table (filled by Open; see `Disc::cross_check`).
    pub repairs: Vec<Repair>,
}

/// IFOReport is what reading one IFO and its backup found.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IFOReport {
    /// VIDEO_TS or VTS_nn_0
    pub name: String,
    /// 0 for the VMG
    pub vts: i64,
    /// IFO or BUP
    pub used: String,
    /// Says the IFO and its backup differ.
    #[serde(default, skip_serializing_if = "is_false")]
    pub mismatch: bool,
    /// What was found.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
    /// Tables says how each table read and which copy it was taken from: a
    /// table damaged in one copy is taken from the other.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tables: Vec<TableReport>,
}

impl Disc {
    /// The size in sectors of the VOB a domain plays from, as the
    /// IFO states it (0 when unknown).
    pub fn vob_sectors(&self, domain: Domain, vts: i64) -> u32 {
        match domain {
            Domain::Fp | Domain::Vmgm => self.vmg.as_ref().map_or(0, |v| v.menu_vob_sectors),
            Domain::Vtsm => self.vts.get(&vts).map_or(0, |v| v.menu_vob_sectors),
            Domain::Vts => self.vts.get(&vts).map_or(0, |v| v.title_vob_sectors),
        }
    }

    /// The parental ID mask PTL_MAIT gives title set vts for a
    /// country (SPRM12) and parental level (SPRM13). Without parental control
    /// (level 15) the player acts at level 8, which permits everything; a country
    /// the table does not list uses the first entry. 0 means the disc has no
    /// table.
    pub fn parental_mask(&self, country: u16, level: i64, vts: i64) -> u16 {
        let Some(vmg) = &self.vmg else { return 0 };
        let t = &vmg.parental;
        if t.is_empty() {
            return 0;
        }
        let level = if !(1..=8).contains(&level) { 8 } else { level };
        let mut pc = &t[0];
        for c in t {
            if c.country.len() == 2 && code2(&c.country) == country {
                pc = c;
                break;
            }
        }
        let m = &pc.masks[(level - 1) as usize];
        if vts < 0 || vts as usize >= m.len() {
            return 0;
        }
        m[vts as usize]
    }

    /// The lowest region number the disc allows (1-8), or 1 if all-region.
    pub fn region(&self) -> i64 {
        let mask = self.vmg.as_ref().map_or(0, |v| v.region_mask);
        for i in 0..8 {
            if mask & (1 << i) == 0 {
                return i + 1;
            }
        }
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn karaoke_mix_is_known_from_the_audio_attribute() {
        // AC-3, application mode 1 (karaoke), language "en", 5 channels.
        let a = parse_audio_attr(&[0x05, 0x04, b'e', b'n', 0, 0, 0, 0]);
        assert_eq!((a.codec.as_str(), a.language.as_str(), a.channels, a.app_mode), ("ac3", "en", 5, 1));
        assert!(a.karaoke(), "a karaoke mix: backing on the front, guide and vocals on the others");
        // The same stream with two channels has no other channels for the vocals.
        assert!(!parse_audio_attr(&[0x05, 0x01, b'e', b'n', 0, 0, 0, 0]).karaoke());
        // Application mode 2 (surround) is not karaoke.
        assert!(!parse_audio_attr(&[0x06, 0x04, b'e', b'n', 0, 0, 0, 0]).karaoke());
    }

    fn put16(b: &mut [u8], off: usize, v: i64) {
        b[off..off + 2].copy_from_slice(&(v as u16).to_be_bytes());
    }

    fn put32(b: &mut [u8], off: usize, v: i64) {
        b[off..off + 4].copy_from_slice(&(v as u32).to_be_bytes());
    }

    /// Builds a VIDEO_TS.IFO with one title (VTS 1, title 1), a menu VOB
    /// of 40 sectors and a parental table for "US" that maps level 8 to mask
    /// 0x0002 and every other level to 0x0001 for title set 1.
    fn test_vmg() -> Vec<u8> {
        let mut b = vec![0u8; 3 * SECTOR];
        b[..12].copy_from_slice(b"DVDVIDEO-VMG");
        put32(&mut b, 0x0c, 3 + 40 + 3 - 1); // last sector of the VMG: IFO, menu VOB, BUP
        put32(&mut b, 0x1c, 2); // last sector of the IFO
        put16(&mut b, 0x3e, 1);
        put32(&mut b, 0xc0, 3); // menu VOB
        put32(&mut b, 0xc4, 1); // TT_SRPT
        put32(&mut b, 0xcc, 2); // PTL_MAIT
        let tt = SECTOR;
        put16(&mut b, tt, 1);
        put32(&mut b, tt + 4, 8 + 12 - 1);
        b[tt + 8] = 0x3c; // playback type
        b[tt + 9] = 1; // angles
        put16(&mut b, tt + 10, 1); // chapters
        b[tt + 14] = 1; // VTS 1
        b[tt + 15] = 1; // title 1
        let pt = 2 * SECTOR;
        put16(&mut b, pt, 1); // countries
        put16(&mut b, pt + 2, 1); // title sets
        b[pt + 8..pt + 10].copy_from_slice(b"us");
        put16(&mut b, pt + 12, 16); // offset of the country's masks
        for level in (1..=8usize).rev() {
            let blk = pt + 16 + 2 * (8 - level) * 2;
            put16(&mut b, blk, 0xffff);
            put16(&mut b, blk + 2, if level == 8 { 0x0002 } else { 0x0001 });
        }
        b
    }

    /// Builds a VTS_01_0.IFO with one title made of PGCs given as
    /// (cells, parental mask, block mode<<2 | block type); the title VOB holds
    /// 100 sectors.
    fn test_vts(pgcs: &[[i64; 3]]) -> Vec<u8> {
        let mut b = vec![0u8; 4 * SECTOR];
        b[..12].copy_from_slice(b"DVDVIDEO-VTS");
        put32(&mut b, 0x0c, 4 + 10 + 100 + 4 - 1); // IFO, menu VOB, title VOB, BUP
        put32(&mut b, 0x1c, 3);
        put32(&mut b, 0xc0, 4); // menu VOB
        put32(&mut b, 0xc4, 14); // title VOB
        put32(&mut b, 0xc8, 1); // PTT_SRPT
        put32(&mut b, 0xcc, 2); // PGCIT
        let pt = SECTOR;
        put16(&mut b, pt, 1);
        put32(&mut b, pt + 4, 12 + 4 - 1);
        put32(&mut b, pt + 8, 12);
        put16(&mut b, pt + 12, 1);
        put16(&mut b, pt + 14, 1);
        let it = 2 * SECTOR;
        put16(&mut b, it, pgcs.len() as i64);
        let mut at = 8 + 8 * pgcs.len();
        for (i, spec) in pgcs.iter().enumerate() {
            let (cells, mask, block) = (spec[0] as usize, spec[1], spec[2]);
            let mut cat = mask | block << 20;
            if i == 0 {
                cat |= 0x81000000; // 0x81 in the top byte: entry PGC of title 1
            }
            put32(&mut b, it + 8 + i * 8, cat);
            put32(&mut b, it + 12 + i * 8, at as i64);
            let p = it + at;
            b[p + 2] = cells as u8;
            b[p + 3] = cells as u8;
            put16(&mut b, p + 0xe6, 0xec);
            put16(&mut b, p + 0xe8, (0xec + cells) as i64);
            for c in 0..cells {
                b[p + 0xec + c] = (c + 1) as u8;
                let cp = p + 0xec + cells + c * 24;
                put32(&mut b, cp + 8, (c * 10) as i64);
                put32(&mut b, cp + 20, (c * 10 + 9) as i64);
            }
            at += 0xec + cells + cells * 24;
        }
        b
    }

    #[test]
    fn parse_parental_and_sizes() {
        let vmg = parse_vmg(&test_vmg()).unwrap();
        assert_eq!(vmg.menu_vob_sectors, 40, "menu VOB size {}", vmg.menu_vob_sectors);
        assert!(vmg.parental.len() == 1 && vmg.parental[0].country == "US", "parental table: {:?}", vmg.parental);
        let d = Disc { vmg: Some(vmg), ..Default::default() };
        let us = code2("US");
        assert_eq!(d.parental_mask(us, 15, 1), 0x0002, "no parental control acts at level 8");
        assert_eq!(d.parental_mask(us, 3, 1), 0x0001, "level 3");
        assert_eq!(d.parental_mask(code2("DE"), 3, 1), 0x0001, "unlisted country uses the first entry");

        let vts = parse_vts(&test_vts(&[[2, 0x0001, 1 << 2 | 1], [1, 0x0002, 3 << 2 | 1]]), 1).unwrap();
        assert!(vts.menu_vob_sectors == 10 && vts.title_vob_sectors == 100, "VOB sizes {} {}", vts.menu_vob_sectors, vts.title_vob_sectors);
        let e = &vts.pgcs[1];
        assert!(e.parental_mask == 0x0002 && e.block_type == 1 && e.block_mode == 3, "PGC category: {:?}", e);
    }

    /// A time field of bytes that aren't digits reads as the longest time a DVD
    /// can state, never more: junk cells are often 0xff throughout, and what a
    /// server is told about a disc must be something a disc can say.
    #[test]
    fn time_field_is_bounded() {
        for b in [[0xff, 0xff, 0xff, 0xff], [0x99, 0x99, 0x99, 0xff], [0xfa, 0x00, 0x00, 0x40]] {
            let got = dvd_time(&b);
            assert!((0.0..=MAX_DVD_TIME).contains(&got), "{:02x?} reads as {} seconds", b, got);
        }
        let got = dvd_time(&[0x01, 0x30, 0x15, 0x40 | 0x12]);
        assert_eq!(got, 5415.0 + 12.0 / 25.0, "1:30:15 and 12 frames reads as {}", got);
    }
}
