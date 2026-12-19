// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! Title mapping heuristics (Go: `heuristics.go`): which title is the feature, which are episodes,
//! decoys or extras. Everything here works from the unencrypted structure of the disc (IFO/BUP
//! tables, PGC chains, cell timings and sector addresses, VOB sizes) and the disc's own navigation
//! commands. Nothing is decrypted and nothing here reads, derives or guesses CSS keys: a scrambled
//! disc is still refused elsewhere, whatever these scores say.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::ops::{BitAnd, BitOr, BitOrAssign};
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::sync::atomic::AtomicI64;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::consistency::{bad_range, plural_word, ptt_valid};
use crate::episodes::{Decision, Playlist, Version};
use crate::ifo::*;
use crate::nav::{Nav, NavOptions, Step, StepKind, next_cell_n};
use crate::open::TitleSummary;
use crate::paths::{ABSURD_CELL_SEC, deterministic_rand, played_title, same_path};
use crate::reach::{ButtonCommand, Reach};
use crate::tables::*;
use crate::vm::RegisterOptions;

/// Flag marks what the engine found out about a title.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Flag(pub u32);

impl Flag {
    /// No flag.
    pub const NONE: Flag = Flag(0);
    /// The engine's pick.
    pub const MAIN: Flag = Flag(1 << 0);
    /// Structure-protection decoy or junk.
    pub const DECOY: Flag = Flag(1 << 1);
    /// A menu or first-play command jumps here.
    pub const MENU_TARGET: Flag = Flag(1 << 2);
    /// The first menu's default ("Play") button plays this.
    pub const MENU_PLAY: Flag = Flag(1 << 3);
    /// First play reaches this long title by itself.
    pub const FIRST_PLAY: Flag = Flag(1 << 4);
    /// A short title first play passes on its way.
    pub const INTRO: Flag = Flag(1 << 5);
    /// One episode of a TV disc.
    pub const EPISODE: Flag = Flag(1 << 6);
    /// Plays the episodes one after another.
    pub const PLAY_ALL: Flag = Flag(1 << 7);
    /// The same cells in the same order as a lower-numbered title.
    pub const DUPLICATE: Flag = Flag(1 << 8);
    /// Another title's cells in a scrambled order.
    pub const SHUFFLED: Flag = Flag(1 << 9);
    /// Cells outside the title VOB.
    pub const OUT_OF_RANGE: Flag = Flag(1 << 10);
    /// Replays the same cells many times.
    pub const REPEATS: Flag = Flag(1 << 11);
    /// Many zero or sub-second cells.
    pub const CELL_SPAM: Flag = Flag(1 << 12);
    /// Its PGC chain links back on itself.
    pub const LOOP: Flag = Flag(1 << 13);
    /// Impossible cell durations.
    pub const ABSURD: Flag = Flag(1 << 14);
    /// Chapter table names PGCs or programs that don't exist.
    pub const BAD_CHAPTERS: Flag = Flag(1 << 15);
    /// Its title set was read from the .BUP copy.
    pub const FROM_BACKUP: Flag = Flag(1 << 16);
    /// Mostly the main title's video (another cut).
    pub const ALTERNATE: Flag = Flag(1 << 17);
    /// Cells the cell address table doesn't hold.
    pub const UNLISTED: Flag = Flag(1 << 18);
    /// Cells that claim far more time than their sectors can hold.
    pub const HOLLOW: Flag = Flag(1 << 19);
    /// Cells that lie over each other on the disc.
    pub const OVERLAP: Flag = Flag(1 << 20);
    /// No command or button on the disc leads to it.
    pub const UNREACHABLE: Flag = Flag(1 << 21);
    /// Its cells are put together by commands, not its chapter table.
    pub const ASSEMBLED: Flag = Flag(1 << 22);
    /// One part of a feature that runs on through several titles.
    pub const PART: Flag = Flag(1 << 23);
    /// Its title set has no video files.
    pub const NO_VIDEO: Flag = Flag(1 << 24);
    /// Lists more cells than were read.
    pub const TRUNCATED: Flag = Flag(1 << 25);
    /// One of several titles of the same length that copy one of them with parts swapped out.
    pub const CLONE: Flag = Flag(1 << 26);

    /// Reports whether every flag in `g` is set.
    pub fn has(self, g: Flag) -> bool {
        self.0 & g.0 == g.0
    }

    /// Reports whether any flag in `g` is set.
    pub fn any(self, g: Flag) -> bool {
        self.0 & g.0 != 0
    }

    /// Lists the flags set, in a fixed order.
    pub fn names(self) -> Vec<&'static str> {
        FLAG_NAMES.iter().enumerate().filter(|(i, _)| self.0 & (1 << i) != 0).map(|(_, n)| *n).collect()
    }
}

/// The names of the flags, bit by bit.
pub const FLAG_NAMES: [&str; 27] = [
    "main",
    "decoy",
    "menuTarget",
    "menuPlay",
    "firstPlay",
    "intro",
    "episode",
    "playAll",
    "duplicate",
    "shuffled",
    "outOfRange",
    "repeats",
    "cellSpam",
    "loop",
    "absurd",
    "badChapters",
    "fromBackup",
    "alternate",
    "unlisted",
    "hollow",
    "overlap",
    "unreachable",
    "assembled",
    "part",
    "noVideo",
    "truncated",
    "clone",
];

impl fmt::Display for Flag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.names().join(","))
    }
}

impl BitOr for Flag {
    type Output = Flag;
    fn bitor(self, o: Flag) -> Flag {
        Flag(self.0 | o.0)
    }
}

impl BitAnd for Flag {
    type Output = Flag;
    fn bitand(self, o: Flag) -> Flag {
        Flag(self.0 & o.0)
    }
}

impl BitOrAssign for Flag {
    fn bitor_assign(&mut self, o: Flag) {
        self.0 |= o.0;
    }
}

impl Serialize for Flag {
    /// Writes the flags as a list of names.
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.names().serialize(s)
    }
}

impl<'de> Deserialize<'de> for Flag {
    /// Reads a list of flag names; unknown names are ignored.
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Flag, D::Error> {
        let names = Vec::<String>::deserialize(d)?;
        let mut f = 0u32;
        for n in &names {
            for (i, k) in FLAG_NAMES.iter().enumerate() {
                if k == n {
                    f |= 1 << i;
                }
            }
        }
        Ok(Flag(f))
    }
}

/// The main title.
pub const CLASS_MAIN: &str = "main";
/// The title that plays the episodes of a TV disc one after another.
pub const CLASS_PLAY_ALL: &str = "playAll";
/// One episode of a TV disc.
pub const CLASS_EPISODE: &str = "episode";
/// A structure-protection decoy.
pub const CLASS_DECOY: &str = "decoy";
/// The same cells in the same order as a lower-numbered title.
pub const CLASS_DUPLICATE: &str = "duplicate";
/// Mostly the main title's video.
pub const CLASS_ALTERNATE: &str = "alternate";
/// One part of a feature that runs through several titles.
pub const CLASS_PART: &str = "part";
/// A short title first play passes on its way.
pub const CLASS_INTRO: &str = "intro";
/// A title of a few seconds.
pub const CLASS_STUB: &str = "stub";
/// A title of a few minutes.
pub const CLASS_TRAILER: &str = "trailer";
/// A title of up to three quarters of an hour.
pub const CLASS_FEATURETTE: &str = "featurette";
/// Anything else.
pub const CLASS_EXTRA: &str = "extra";

fn is_zero_i(n: &i64) -> bool {
    *n == 0
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// Evidence is one thing the engine weighed for a title: which signal, how many points it was worth
/// (in minutes of video; 0 for a remark) and, in words, what was seen. Signal names are stable, for
/// a server to key on.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Evidence {
    /// The signal's name.
    pub signal: String,
    /// What it was worth.
    pub points: f64,
    /// What was seen.
    pub detail: String,
}

/// Candidate is one title as the engine scored it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Candidate {
    /// The title number.
    #[serde(rename = "title")]
    pub title_num: i64,
    /// The title set.
    pub vts: i64,
    /// The title's number inside its title set.
    #[serde(rename = "vtsTitle")]
    pub vts_title: i64,
    /// The title's first PGC.
    pub pgc: i64,
    /// The play time.
    #[serde(rename = "durationSec")]
    pub duration: f64,
    /// Each readable cell counted once.
    #[serde(rename = "distinctSec")]
    pub distinct: f64,
    /// The number of chapters.
    pub chapters: i64,
    /// The number of cells.
    pub cells: i64,
    /// The score, in minutes of distinct video.
    pub score: f64,
    /// The class (`CLASS_*`).
    pub class: String,
    /// The flags.
    pub flags: Flag,
    /// What was found, in words.
    pub reasons: Vec<String>,
    /// Reasons in a form a program can read: one entry per signal, with its points.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<Evidence>,
    /// How the title's cells were found: "chapters" (its chapter table and next-PGC links) or
    /// "commands" (a dry run of its own commands, where that shows more of the film).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub path: String,
    /// Where the chapter times come from (see `TitleSummary::chapter_source`).
    #[serde(rename = "chapterSource", default, skip_serializing_if = "String::is_empty")]
    pub chapter_source: String,
    /// How many camera angles the title has.
    #[serde(default, skip_serializing_if = "is_zero_i")]
    pub angles: i64,
    /// The title the disc goes on to by itself when this one ends.
    #[serde(default, skip_serializing_if = "is_zero_i")]
    pub continues: i64,
    /// The title a feature in several parts starts at.
    #[serde(rename = "partOf", default, skip_serializing_if = "is_zero_i")]
    pub part_of: i64,
    #[serde(skip)]
    pub(crate) summary: Option<Arc<TitleSummary>>,
}

impl Candidate {
    /// The flattened title the candidate was scored from.
    pub fn summary(&self) -> Option<&TitleSummary> {
        self.summary.as_deref()
    }

    pub(crate) fn add(&mut self, signal: &str, points: f64, flag: Flag, detail: String) {
        let points = if points.is_finite() { points } else { 0.0 };
        self.score += points;
        self.flags |= flag;
        self.evidence.push(Evidence { signal: signal.to_string(), points: round1(points), detail: detail.clone() });
        let line = if points != 0.0 { format!("{points:+.1} {detail}") } else { detail };
        self.reasons.push(line);
    }
}

/// Episode is one episode of a TV disc, in viewing order.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Episode {
    /// 1-based viewing order.
    pub index: i64,
    /// The title it is in.
    pub title: i64,
    /// The title set.
    pub vts: i64,
    /// The program chain.
    pub pgc: i64,
    /// The play time.
    #[serde(rename = "durationSec")]
    pub duration: f64,
    /// Where the episode begins inside `title`, in seconds: 0 for a title that is one episode; a
    /// play-all title that is the only way to the episodes is split, and they say where.
    #[serde(rename = "startSec")]
    pub start_sec: f64,
    /// The chapter the episode begins at (1 for a title that is one episode).
    #[serde(rename = "firstChapter")]
    pub first_chapter: i64,
    /// How the episode was found: "titles" (a title of its own), "pgcs" (one program chain of a
    /// play-all title) or "vobs" (one VOB of a play-all title).
    pub source: String,
}

/// Ranking is the engine's full answer for a disc.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Ranking {
    /// The titles, best first.
    pub candidates: Vec<Candidate>,
    /// 0 when the disc has no title.
    pub main: i64,
    /// The title that plays the episodes one after another.
    #[serde(rename = "playAll", default, skip_serializing_if = "is_zero_i")]
    pub play_all: i64,
    /// The episodes, in viewing order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub episodes: Vec<Episode>,
    /// The decoy titles.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub decoys: Vec<i64>,
    /// The long title first play reaches.
    #[serde(rename = "firstPlay", default, skip_serializing_if = "is_zero_i")]
    pub first_play: i64,
    /// The title the first menu's default button plays.
    #[serde(rename = "menuPlay", default, skip_serializing_if = "is_zero_i")]
    pub menu_play: i64,
    /// What to tell the viewer about the disc as a whole.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// How sure the pick of the main title is, from 0 to 1.
    pub confidence: f64,
    /// The same in a word: high, medium or low.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub level: String,
    /// The pick of the main title explained: what spoke for it, what against, and who came second.
    /// `decisions` holds it together with the other things decided.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<Decision>,
    /// Everything decided (episodes, decoys, chapters, the feature's parts).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub decisions: Vec<Decision>,
    /// Exactly what to play for the main feature: its cells in order, across titles when the disc
    /// chains several into one film.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feature: Option<Playlist>,
    /// The ways the main feature can be seen: camera angles, the cuts parental levels choose, and
    /// other titles that are mostly the same video (another cut).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub versions: Vec<Version>,
    /// The titles the disc's own commands can get to from first play, by a static reading of every
    /// command. `buttons_read` says the menus' button commands were part of that reading; without
    /// them a title may be missing here only because a button names it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reachable: Vec<i64>,
    /// The menus' button commands were read.
    #[serde(rename = "buttonsRead", default, skip_serializing_if = "is_false")]
    pub buttons_read: bool,
}

impl Ranking {
    /// Returns the scored title by number.
    pub fn candidate(&self, title: i64) -> Option<&Candidate> {
        self.candidates.iter().find(|c| c.title_num == title)
    }
}

/// Weights tune the scoring. Scores are in "minutes of distinct video": a weight of 15 is worth as
/// much as a quarter of an hour of unique cells.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Weights {
    /// Per minute of distinct, readable video.
    pub distinct_per_minute: f64,
    /// Any cell starts outside the title VOB.
    pub out_of_range_any: f64,
    /// Times the share of such cells.
    pub out_of_range_share: f64,
    /// Times the share of play time spent on repeats.
    pub repeats: f64,
    /// Any jump back on the disc between cells.
    pub back_jump_any: f64,
    /// Times the share of steps that jump back.
    pub back_jump_share: f64,
    /// Another title's cells in scrambled order.
    pub shuffled: f64,
    /// Identical to a lower-numbered title (tie breaker).
    pub duplicate: f64,
    /// Most cells are zero or under a second long.
    pub cell_spam: f64,
    /// A cell claims more than four hours.
    pub absurd_cell: f64,
    /// The PGC chain links back on itself.
    pub loop_: f64,
    /// The chapter table points nowhere.
    pub bad_chapters: f64,
    /// Three or more chapters of sensible, even length.
    pub regular_chapters: f64,
    /// Its title set has the most audio streams.
    pub audio_match: f64,
    /// Its title set has the most subtitle streams.
    pub subp_match: f64,
    /// Its title set holds the most video.
    pub largest_vts: f64,
    /// First play reaches it by itself.
    pub first_play: f64,
    /// A menu or first-play command jumps to it.
    pub menu_reference: f64,
    /// The first menu's default button plays it.
    pub menu_play: f64,
    /// Any cell is missing from the cell address table.
    pub unlisted_any: f64,
    /// Times the share of such cells.
    pub unlisted_share: f64,
    /// Times the share of cells that don't start at a VOBU.
    pub off_vobu_share: f64,
    /// Times the share of play time in cells too small to hold it.
    pub hollow_share: f64,
    /// Cells lie over each other on the disc.
    pub overlap: f64,
    /// Nothing on the disc leads to it (buttons read).
    pub unreachable: f64,
    /// The first title jump of the first menu names it.
    pub first_menu_jump: f64,
    /// A program chain's play time isn't the sum of its cells.
    pub time_mismatch: f64,
    /// Its title set has no video files.
    pub no_video: f64,
    /// What the disc does by itself is worth more the more video it leads to: added per minute of
    /// the title's distinct video.
    pub first_play_per_minute: f64,
    /// See `first_play_per_minute`.
    pub menu_play_per_minute: f64,
    /// A quarter or more of its steps jump back on the disc.
    pub scrambled: f64,
    /// Its program chain turns on no audio stream, where others of its title set do.
    pub no_audio: f64,
    /// One of several titles of the same length that copies another with parts swapped out.
    pub clone: f64,
    /// Among titles of the same length, the disc's own menu or first play leads to it.
    pub menu_among_clones: f64,
}

/// The weights `main_title` uses.
pub const DEFAULT_WEIGHTS: Weights = Weights {
    distinct_per_minute: 1.0,
    out_of_range_any: -10.0,
    out_of_range_share: -20.0,
    repeats: -30.0,
    back_jump_any: -5.0,
    back_jump_share: -35.0,
    shuffled: -25.0,
    duplicate: -0.5,
    cell_spam: -30.0,
    absurd_cell: -20.0,
    loop_: -15.0,
    bad_chapters: -10.0,
    regular_chapters: 3.0,
    audio_match: 2.0,
    subp_match: 1.0,
    largest_vts: 5.0,
    first_play: 15.0,
    menu_reference: 4.0,
    menu_play: 25.0,
    unlisted_any: -8.0,
    unlisted_share: -25.0,
    off_vobu_share: -10.0,
    hollow_share: -20.0,
    overlap: -15.0,
    unreachable: -25.0,
    first_menu_jump: 6.0,
    time_mismatch: -3.0,
    no_video: -60.0,
    first_play_per_minute: 0.25,
    menu_play_per_minute: 0.35,
    scrambled: -25.0,
    no_audio: -20.0,
    clone: -25.0,
    menu_among_clones: 15.0,
};

impl Default for Weights {
    fn default() -> Weights {
        DEFAULT_WEIGHTS
    }
}

/// RankOptions add what only an opened disc can tell.
#[derive(Clone, Debug, Default)]
pub struct RankOptions {
    /// The title the first menu's default button plays (0 unknown).
    pub menu_play: i64,
    /// Titles any button of the first menu plays.
    pub menu_targets: Vec<i64>,
    /// The real size of each title set's title VOBs in sectors. By itself it only adds reasons (an
    /// incomplete copy), never changes a score, so `main_title`'s pick doesn't depend on it.
    pub file_sectors: HashMap<i64, u32>,
    /// Says `file_sectors` is the whole truth about the VOB files: a title set missing from it has
    /// no video at all, and a cell that starts past the end of its files can't be played. Those then
    /// count against a title, as they should when a disc carries title sets that are only an index.
    pub files_known: bool,
    /// The commands of the menus' buttons, read from the menu VOBs' NAV packs.
    pub buttons: Vec<ButtonCommand>,
    /// Says every menu cell was read, so a title no command and no button leads to really is
    /// unreachable.
    pub buttons_complete: bool,
    /// The weights (None: `DEFAULT_WEIGHTS`).
    pub weights: Option<Weights>,
}

// Durations that steer the classification.

/// First play reaching a title this long has found the film.
pub const MIN_FEATURE_SEC: f64 = 20.0 * 60.0;
/// A title shorter than this is a stub.
pub const STUB_SEC: f64 = 15.0;
/// A title shorter than this is a trailer.
pub const TRAILER_SEC: f64 = 4.0 * 60.0;
/// A title shorter than this is a featurette.
pub const FEATURETTE_SEC: f64 = 45.0 * 60.0;
/// How many steps a dry run follows.
pub const MAX_FOLLOW_STEPS: i64 = 200;
/// The shortest an episode is.
pub const MIN_EPISODE_SEC: f64 = 8.0 * 60.0;
/// A title shorter than this made of sub-second cells is an animation, not cell spam.
pub const MAX_ANIMATION_SEC: f64 = 60.0;
/// The longest an episode is.
pub const MAX_EPISODE_SEC: f64 = 75.0 * 60.0;
/// How far from their median episodes may stray.
pub const EPISODE_TOLERANT: f64 = 0.15;
/// A cell is hollow when it claims at least this many seconds...
pub const HOLLOW_MIN_SEC: f64 = 60.0;
/// ...and holds under this many sectors for each second of it. The thinnest real stream, a still
/// with mono sound, is several times that.
pub const HOLLOW_SECTORS_PER_SEC: f64 = 0.5;
/// How many VM commands and navigator hops all the dry runs of one analysis may take together.
pub const ANALYSIS_FUEL: i64 = 1_000_000;
/// How many steps the comparisons between titles of one analysis may take.
pub const ANALYSIS_WORK: i64 = 20_000_000;
/// How many titles of one length make a set of look-alikes.
pub const MIN_CLONES: usize = 3;
/// Titles whose play times differ by no more than this, or by a thousandth, are of one length.
pub const CLONE_TOLERANCE_SEC: f64 = 1.0;
/// A copy spends at least this share of its play time in cells most of its look-alikes don't play...
pub const CLONE_OWN_SHARE: f64 = 0.02;
/// ...where the title they copy spends at most this share there.
pub const CLONE_ORIGINAL_SHARE: f64 = 0.005;

/// A stretch of sectors a title plays, and when.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Span {
    pub(crate) r: CellRange,
    pub(crate) start: f64,
}

/// What one title's structure says.
#[derive(Clone, Debug, Default)]
pub(crate) struct Feat {
    pub(crate) ci: usize,
    pub(crate) ts: Arc<TitleSummary>,
    pub(crate) title: i64,
    pub(crate) vts: i64,
    /// Readable cells in play order.
    pub(crate) seq: Vec<CellRange>,
    pub(crate) seq_hash: u64,
    /// The sectors it is credited with, merged, ascending.
    pub(crate) iv: Vec<CellRange>,
    pub(crate) sectors: u64,
    /// Credited cells by first sector, with their first start time.
    pub(crate) spans: Vec<Span>,
    pub(crate) total: f64,
    /// Play time of readable cells.
    pub(crate) valid: f64,
    pub(crate) invalid: i64,
    pub(crate) partial: i64,
    /// Cells past the end of the real VOB files.
    pub(crate) past_end: i64,
    pub(crate) back: i64,
    pub(crate) tiny: i64,
    pub(crate) zero: i64,
    pub(crate) unlisted: i64,
    pub(crate) off_vobu: i64,
    pub(crate) overlaps: i64,
    /// Play time of hollow cells.
    pub(crate) hollow: f64,
    /// Program chains whose play time isn't the sum of their cells.
    pub(crate) mismatch: i64,
    pub(crate) max_cell: f64,
    pub(crate) looped: bool,
    pub(crate) bad_ptt: bool,
    /// Share of its play time that replays cells.
    pub(crate) repeat: f64,
    /// The title the disc goes on to by itself.
    pub(crate) next: i64,
    pub(crate) whole: bool,
    /// Commands and buttons outside titles that name it.
    pub(crate) refs: i64,
    /// Audio streams its first program chain turns on.
    pub(crate) audio: i64,
    pub(crate) borrowed_done: bool,
}

const FNV_OFFSET: u64 = 14695981039346656037;
const FNV_PRIME: u64 = 1099511628211;

pub(crate) fn fnv_write(h: &mut u64, bytes: &[u8]) {
    for &b in bytes {
        *h ^= u64::from(b);
        *h = h.wrapping_mul(FNV_PRIME);
    }
}

/// How long a play time reads: `h:mm:ss`, rounded to the second.
pub fn fmt_dur(sec: f64) -> String {
    let sec = if sec < 0.0 || !sec.is_finite() { 0.0 } else { sec };
    let s = (sec + 0.5) as i64;
    format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

/// Rounds to one decimal place.
pub fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

/// "title" or "titles", without the number.
pub fn plural_noun(n: i64, one: &str, many: &str) -> String {
    if n == 1 { one.to_string() } else { many.to_string() }
}

pub(crate) fn cmp_f(a: f64, b: f64) -> std::cmp::Ordering {
    (a + 0.0).total_cmp(&(b + 0.0))
}

/// Says whether following next-PGC links from `start` comes back.
pub fn pgc_chain_loops(v: &VTS, start: i64) -> bool {
    let mut seen: HashSet<i64> = HashSet::new();
    let mut p = start;
    while p >= 1 && p <= v.pgcs.len() as i64 {
        if !seen.insert(p) {
            return true;
        }
        match &v.pgcs[(p - 1) as usize].pgc {
            None => return false,
            Some(g) => p = g.next_pgcn,
        }
    }
    false
}

/// The global number of a title set's own title (0 when none).
pub fn global_title_of(d: &Disc, vts: i64, vts_ttn: i64) -> i64 {
    d.vmg.as_ref().and_then(|v| v.titles.iter().find(|t| t.vts == vts && t.vts_title == vts_ttn)).map_or(0, |t| t.number)
}

/// Runs the navigator on from `st` until it plays a title at least `min_dur` long, and returns it
/// with the shorter titles passed on the way. It stops at a menu that waits for the viewer or loops,
/// since what happens next needs a button press. `length` says how long a title plays.
pub fn follow_to_title(length: &mut dyn FnMut(i64) -> f64, nav: &mut Nav, st: Arc<Step>, min_dur: f64) -> (i64, Vec<i64>) {
    let mut intros: Vec<i64> = Vec::new();
    let mut seen: HashSet<i64> = HashSet::new();
    let mut st = st;
    for _ in 0..MAX_FOLLOW_STEPS {
        match st.kind {
            StepKind::Stop => return (0, intros),
            StepKind::Title => {
                if let Some(t) = st.title.as_ref().filter(|t| t.ttn >= 1) {
                    let ttn = t.ttn;
                    if length(ttn) >= min_dur {
                        return (ttn, intros);
                    }
                    if seen.insert(ttn) {
                        intros.push(ttn);
                    }
                }
            }
            StepKind::Menu => {
                if st.r#loop || st.still_sec == f64::INFINITY {
                    return (0, intros);
                }
            }
        }
        st = nav.cell_ended();
    }
    (0, intros)
}

impl Disc {
    /// Answers how long a title plays, from its chapter table.
    pub fn title_length(&self) -> impl FnMut(i64) -> f64 + '_ {
        let mut known: HashMap<i64, f64> = HashMap::new();
        move |ttn| {
            if let Some(&v) = known.get(&ttn) {
                return v;
            }
            let dur = self.title(ttn).map_or(0.0, |ts| ts.duration);
            known.insert(ttn, dur);
            dur
        }
    }
}

/// Dry-runs first play in the disc's own VM, with fixed random numbers, until it plays a
/// feature-length title by itself.
pub(crate) fn first_play_target(disc: &Arc<Disc>, length: &mut dyn FnMut(i64) -> f64, fuel: &Arc<AtomicI64>) -> (i64, Vec<i64>) {
    if disc.vmg.as_ref().is_none_or(|v| v.first_play.is_none()) {
        return (0, Vec::new());
    }
    std::panic::catch_unwind(AssertUnwindSafe(|| {
        let mut nav = Nav::new(
            disc.clone(),
            NavOptions { register_options: RegisterOptions { rand: Some(deterministic_rand()), ..Default::default() } },
        );
        nav.set_lean(true);
        nav.set_fuel(Some(fuel.clone()));
        let st = nav.start();
        nav.set_fuel(Some(fuel.clone())); // start makes a fresh register file
        follow_to_title(length, &mut nav, st, MIN_FEATURE_SEC)
    }))
    .unwrap_or((0, Vec::new()))
}

impl Disc {
    /// Scores every title, best first, from the IFOs alone.
    pub fn rank_titles(&self) -> Vec<Candidate> {
        self.analyze(&RankOptions::default()).candidates
    }

    /// Words the ranking for people: the pick, why, and warnings.
    pub fn explain(&self) -> String {
        self.analyze(&RankOptions::default()).explain()
    }

    /// Lists the episodes of a TV disc in viewing order; empty when the disc doesn't look like one.
    pub fn episodes(&self) -> Vec<Episode> {
        self.analyze(&RankOptions::default()).episodes
    }

    /// Scores and classifies every title. The dry runs need the disc behind an `Arc` (the
    /// navigator shares it), so this clones the disc once; `analyze_shared` does not.
    pub fn analyze(&self, opt: &RankOptions) -> Ranking {
        analyze_shared(&Arc::new(self.clone()), opt)
    }

    /// The title the ranking puts first (Go: `Analyze(RankOptions{}).Candidates[0].summary`).
    pub(crate) fn ranked_main_title(&self) -> Option<TitleSummary> {
        let r = self.analyze(&RankOptions::default());
        r.candidates.first().and_then(|c| c.summary.as_deref().cloned())
    }
}

/// What a title set's tables say about where video really is.
#[derive(Clone)]
pub(crate) struct VtsFacts<'a> {
    /// Of the title VOBs, by the IFO.
    pub(crate) size: u32,
    /// Of the title VOB files (0 unknown).
    pub(crate) file: u32,
    /// The cell address table, when it can be trusted.
    pub(crate) ix: Option<Arc<CellIndex>>,
    /// The VOBU map, when it can be trusted.
    pub(crate) vobus: Option<&'a [u32]>,
    pub(crate) v: Option<&'a VTS>,
}

/// One run of the engine.
pub(crate) struct Analysis<'a> {
    pub(crate) disc: &'a Arc<Disc>,
    pub(crate) d: &'a Disc,
    pub(crate) opt: &'a RankOptions,
    pub(crate) w: Weights,
    pub(crate) r: Ranking,
    pub(crate) fuel: Arc<AtomicI64>,
    pub(crate) work: i64,
    pub(crate) vts: HashMap<i64, VtsFacts<'a>>,
    pub(crate) feats: Vec<Feat>,
    pub(crate) by_title: HashMap<i64, usize>,
    pub(crate) reach: Reach,
    pub(crate) clean: HashMap<i64, Feat>,
}

/// Scores and classifies every title of a disc that is shared (an opened disc).
pub fn analyze_shared(disc: &Arc<Disc>, opt: &RankOptions) -> Ranking {
    let mut r = Ranking::default();
    let d: &Disc = disc;
    if d.vmg.is_none() {
        return r;
    }
    let mut a = Analysis {
        disc,
        d,
        opt,
        w: opt.weights.unwrap_or(DEFAULT_WEIGHTS),
        r: Ranking::default(),
        fuel: Arc::new(AtomicI64::new(ANALYSIS_FUEL)),
        work: ANALYSIS_WORK,
        vts: HashMap::new(),
        feats: Vec::new(),
        by_title: HashMap::new(),
        reach: Reach::default(),
        clean: HashMap::new(),
    };
    let numbers: Vec<i64> = d.vmg.as_ref().map(|v| v.titles.iter().map(|t| t.number).collect()).unwrap_or_default();
    for n in numbers {
        if let Some((mut f, c)) = a.title(n) {
            f.ci = a.r.candidates.len();
            a.r.candidates.push(c);
            a.by_title.insert(n, a.feats.len());
            a.feats.push(f);
        }
    }
    if a.feats.is_empty() {
        r.warnings.push("The disc lists no playable title.".to_string());
        return r;
    }
    a.cross_title();
    a.disc_signals();
    a.clones();
    a.chains();

    // Sort the candidates, best first, and point the features at their places.
    let mut order: Vec<usize> = (0..a.r.candidates.len()).collect();
    {
        let cs = &a.r.candidates;
        order.sort_by(|&i, &j| {
            let (x, y) = (&cs[i], &cs[j]);
            cmp_f(y.score, x.score)
                .then(cmp_f(y.distinct, x.distinct))
                .then(cmp_f(y.duration, x.duration))
                .then(x.title_num.cmp(&y.title_num))
        });
    }
    let mut sorted: Vec<Candidate> = Vec::with_capacity(order.len());
    let mut old: Vec<Option<Candidate>> = std::mem::take(&mut a.r.candidates).into_iter().map(Some).collect();
    for &i in &order {
        sorted.push(old[i].take().unwrap_or_default());
    }
    a.r.candidates = sorted;
    a.r.candidates[0].flags |= Flag::MAIN;
    a.r.main = a.r.candidates[0].title_num;
    for (pos, c) in a.r.candidates.iter().enumerate() {
        if let Some(&fi) = a.by_title.get(&c.title_num) {
            a.feats[fi].ci = pos;
        }
    }
    a.detect_episodes();
    a.classify();
    a.versions();
    a.feature();
    a.decide();
    a.warn();
    for c in a.r.candidates.iter_mut() {
        c.score = round1(c.score);
    }
    a.r
}

impl<'a> Analysis<'a> {
    /// Reads a title set's address tables once. A table earns trust by agreeing with at least one
    /// cell of one program chain: one that agrees with nothing is itself what is wrong, and says
    /// nothing about the titles.
    pub(crate) fn facts(&mut self, n: i64) -> VtsFacts<'a> {
        if let Some(f) = self.vts.get(&n) {
            return f.clone();
        }
        let d: &'a Disc = self.d;
        let mut f =
            VtsFacts { size: 0, file: self.opt.file_sectors.get(&n).copied().unwrap_or(0), ix: None, vobus: None, v: d.vts.get(&n) };
        let Some(v) = f.v else {
            self.vts.insert(n, f.clone());
            return f;
        };
        f.size = v.title_vob_sectors;
        let ix: Option<Arc<CellIndex>> = if v.table_usable(TBL_CADT) { CellIndex::new(&v.cell_addrs).map(Arc::new) } else { None };
        let vobus: Option<&'a [u32]> = if v.table_usable(TBL_ADMAP) { Some(&v.vobus[..]) } else { None };
        if ix.is_some() || vobus.is_some() {
            let mut done: HashSet<*const PGC> = HashSet::new();
            for e in &v.pgcs {
                let Some(p) = e.pgc.as_ref() else { continue };
                if !done.insert(Arc::as_ptr(p)) {
                    continue;
                }
                for c in &p.cells {
                    if bad_range(c, f.size) {
                        continue;
                    }
                    if f.ix.is_none()
                        && let Some(ix) = &ix
                        && ix.listed(c)
                    {
                        f.ix = Some(ix.clone());
                    }
                    if f.vobus.is_none()
                        && let Some(vb) = vobus
                        && is_vobu_start(vb, c.first_sector)
                    {
                        f.vobus = Some(vb);
                    }
                }
                if (f.ix.is_some() || ix.is_none()) && (f.vobus.is_some() || vobus.is_none()) {
                    break;
                }
            }
        }
        self.vts.insert(n, f.clone());
        f
    }

    /// Reads one title both ways (see paths.rs), scores each and keeps the one that shows more of
    /// what is really there.
    pub(crate) fn title(&mut self, number: i64) -> Option<(Feat, Candidate)> {
        let ts = Arc::new(self.d.title(number)?);
        let (mut f, mut c) = self.measure(ts.clone());
        self.score_title(&mut f, &mut c, &ts);
        if !self.has_commands(&ts) {
            f.whole = true;
            return Some((f, c));
        }
        let Some(p) = played_title(self.disc, number, RegisterOptions::default(), Some(self.fuel.clone()), ts.cells.len() as i64 + 8)
        else {
            return Some((f, c));
        };
        if same_path(&ts, &p.ts) || p.ts.cells.is_empty() {
            f.next = p.next;
            f.whole = p.whole;
            return Some((f, c));
        }
        // A run that was cut off (the budget, the cell limit) says nothing about what the title plays.
        if !p.whole && !p.looped {
            return Some((f, c));
        }
        let pts = Arc::new(p.ts.clone());
        let (mut g, mut gc) = self.measure(pts.clone());
        self.score_title(&mut g, &mut gc, &pts);
        g.next = p.next;
        g.whole = p.whole;
        if p.looped {
            gc.add("commandLoop", 0.0, Flag::NONE, "its own commands play it round in a circle".to_string());
        }
        if gc.score > c.score {
            gc.add(
                "assembled",
                0.0,
                Flag::ASSEMBLED,
                format!(
                    "its own commands play {} through {}, where its chapter table gives {}: the commands are followed",
                    fmt_dur(gc.duration),
                    plural_word(pgc_count(&pts), "program chain", "program chains"),
                    fmt_dur(c.duration)
                ),
            );
            return Some((g, gc));
        }
        if gc.duration < c.duration * 0.9 {
            c.add(
                "guarded",
                0.0,
                Flag::NONE,
                format!("started cold, its own commands leave it after {}: the disc sets something first, in a menu", fmt_dur(gc.duration)),
            );
        } else {
            f.next = p.next;
            f.whole = p.whole;
        }
        Some((f, c))
    }

    /// Says a dry run could show something the chapter table doesn't: some program chain of the
    /// title set carries a command.
    fn has_commands(&self, ts: &TitleSummary) -> bool {
        let Some(v) = self.d.vts.get(&ts.vts) else { return false };
        let mut seen: HashSet<i64> = HashSet::new();
        let mut check = |pgcn: i64| -> bool {
            if pgcn < 1 || pgcn > v.pgcs.len() as i64 || !seen.insert(pgcn) {
                return false;
            }
            v.pgcs[(pgcn - 1) as usize].pgc.as_ref().is_some_and(|p| p.pre.len() + p.post.len() + p.cell_cmds.len() > 0)
        };
        for c in &ts.cells {
            if check(c.pgcn) {
                return true;
            }
        }
        if ts.vts_title >= 1 && ts.vts_title <= v.ptt.len() as i64 {
            for x in &v.ptt[(ts.vts_title - 1) as usize] {
                if check(x.pgcn) {
                    return true;
                }
            }
        }
        for (i, e) in v.pgcs.iter().enumerate() {
            if e.entry && e.title_number == ts.vts_title && check(i as i64 + 1) {
                return true;
            }
        }
        false
    }

    /// Reads one title's structure.
    fn measure(&mut self, ts: Arc<TitleSummary>) -> (Feat, Candidate) {
        let mut c = Candidate {
            title_num: ts.number,
            vts: ts.vts,
            vts_title: ts.vts_title,
            duration: ts.duration,
            chapters: ts.chapters.len() as i64,
            cells: ts.cells.len() as i64,
            path: ts.path.clone(),
            chapter_source: ts.chapter_source.clone(),
            angles: ts.angles.max(1),
            summary: Some(ts.clone()),
            ..Default::default()
        };
        if let Some(first) = ts.cells.first() {
            c.pgc = first.pgcn;
        }
        let mut f = Feat { ts: ts.clone(), title: ts.number, vts: ts.vts, ..Default::default() };
        let facts = self.facts(ts.vts);
        let (v, size) = (facts.v, facts.size);
        struct Credit {
            span: Span,
            dur: f64,
            /// Interleaved: its sectors are shared by design.
            loose: bool,
        }
        let mut credits: Vec<Credit> = Vec::new();
        let mut seen: HashSet<CellRange> = HashSet::new();
        let mut prev: u32 = 0;
        let mut first = true;
        let mut h = FNV_OFFSET;
        for (i, tc) in ts.cells.iter().enumerate() {
            let cell = &tc.cell;
            let dur = if i + 1 < ts.cells.len() { ts.cells[i + 1].start - tc.start } else { ts.duration - tc.start };
            f.total += dur;
            if dur < 1.0 {
                f.tiny += 1;
            }
            if dur == 0.0 {
                f.zero += 1;
            }
            f.max_cell = f.max_cell.max(cell.duration);
            if cell.duration > ABSURD_CELL_SEC {
                continue; // a cell can't hold that much: its time isn't counted
            }
            // On an opened disc a cell that starts past the end of the video files, or in a title
            // set that has none, has nothing to play.
            if bad_range(cell, size) || (self.opt.files_known && cell.first_sector >= facts.file) {
                f.invalid += 1;
                continue;
            }
            if size != 0 && cell.last_sector >= size {
                f.partial += 1;
            }
            if facts.file != 0 && cell.last_sector >= facts.file {
                f.past_end += 1;
            }
            let k = CellRange { first: cell.first_sector, last: cell.last_sector };
            f.seq.push(k);
            fnv_write(&mut h, &k.first.to_be_bytes());
            fnv_write(&mut h, &k.last.to_be_bytes());
            f.valid += dur;
            if !first && cell.first_sector < prev {
                f.back += 1;
            }
            prev = cell.first_sector;
            first = false;
            if let Some(ix) = &facts.ix
                && !ix.listed(cell)
            {
                f.unlisted += 1;
                continue; // not among the cells the title set holds: no credit
            }
            if let Some(vb) = facts.vobus
                && !is_vobu_start(vb, cell.first_sector)
            {
                f.off_vobu += 1;
            }
            if dur >= HOLLOW_MIN_SEC && (((k.last - k.first) as u64 + 1) as f64) < dur * HOLLOW_SECTORS_PER_SEC {
                f.hollow += dur;
                continue;
            }
            if !seen.insert(k) {
                continue;
            }
            credits.push(Credit { span: Span { r: k, start: tc.start }, dur, loose: cell.interleaved || cell.block_type == 1 });
        }
        f.seq_hash = h;
        // Each sector is credited once: a cell that lies over another one only counts for the part
        // that is new.
        credits.sort_by(|x, y| x.span.r.first.cmp(&y.span.r.first).then(x.span.r.last.cmp(&y.span.r.last)));
        let mut covered: i64 = -1;
        for cr in &credits {
            let n = i64::from(cr.span.r.last) - i64::from(cr.span.r.first) + 1;
            let mut fresh = n;
            if !cr.loose {
                let from = i64::from(cr.span.r.first).max(covered + 1);
                fresh = (i64::from(cr.span.r.last) - from + 1).max(0);
                if fresh < n {
                    f.overlaps += 1;
                }
            }
            c.distinct += cr.dur * fresh as f64 / n as f64;
            covered = covered.max(i64::from(cr.span.r.last));
            f.spans.push(cr.span);
            match f.iv.last_mut() {
                Some(last) if i64::from(cr.span.r.first) <= i64::from(last.last) + 1 => last.last = last.last.max(cr.span.r.last),
                _ => f.iv.push(cr.span.r),
            }
        }
        for r in &f.iv {
            f.sectors += u64::from(r.last - r.first) + 1;
        }
        if let Some(v) = v {
            if c.pgc >= 1
                && c.pgc <= v.pgcs.len() as i64
                && let Some(p) = &v.pgcs[(c.pgc - 1) as usize].pgc
            {
                f.audio = p.audio_control.iter().filter(|&&s| s >= 0).count() as i64;
            }
            if ts.vts_title >= 1 && ts.vts_title <= v.ptt.len() as i64 {
                let ptts = &v.ptt[(ts.vts_title - 1) as usize];
                if let Some(p0) = ptts.first() {
                    f.looped = pgc_chain_loops(v, p0.pgcn);
                }
                for p in ptts {
                    if !ptt_valid(v, *p) {
                        f.bad_ptt = true;
                        break;
                    }
                }
                // A chain's play time is the sum of its cells' (one angle's worth).
                let mut done: HashSet<i64> = HashSet::new();
                for tc in &ts.cells {
                    if tc.pgcn < 1 || tc.pgcn > v.pgcs.len() as i64 || !done.insert(tc.pgcn) {
                        continue;
                    }
                    let Some(p) = &v.pgcs[(tc.pgcn - 1) as usize].pgc else { continue };
                    let mut sum = 0.0;
                    let mut n = 1;
                    while n >= 1 && n <= p.cells.len() as i64 {
                        sum += p.cells[(n - 1) as usize].duration;
                        n = next_cell_n(p, n);
                    }
                    if p.duration > 0.0 && sum > 0.0 && (p.duration - sum).abs() > 5.0 + 0.1 * p.duration.max(sum) {
                        f.mismatch += 1;
                    }
                }
            }
        }
        (f, c)
    }

    /// Applies the signals one title carries by itself.
    fn score_title(&mut self, f: &mut Feat, c: &mut Candidate, ts: &TitleSummary) {
        let w = self.w;
        let size = self.facts(ts.vts).size;
        c.add(
            "distinctVideo",
            w.distinct_per_minute * c.distinct / 60.0,
            Flag::NONE,
            format!("distinct video: {} of unique, readable cells (plays {})", fmt_dur(c.distinct), fmt_dur(c.duration)),
        );
        let cells = ts.cells.len() as i64;
        if ts.truncated {
            c.add("truncated", 0.0, Flag::TRUNCATED, format!("it lists more cells than any real title: only the first {cells} were read"));
        }
        if ts.estimated {
            c.add(
                "timesEstimated",
                0.0,
                Flag::NONE,
                "some cells give no play time: theirs was worked out from the time map or their share of the sectors".to_string(),
            );
        }
        let nseq = f.seq.len() as i64;
        if f.invalid > 0 {
            let share = f.invalid as f64 / cells.max(1) as f64;
            c.add(
                "outOfRange",
                w.out_of_range_any + w.out_of_range_share * share,
                Flag::OUT_OF_RANGE,
                format!("{} of {} cells point outside the title VOB or at sectors that don't exist", f.invalid, cells),
            );
        }
        if f.partial > 0 {
            c.add("pastVOBEnd", 0.0, Flag::OUT_OF_RANGE, format!("{} cells run past the end of the title VOB", f.partial));
        }
        if f.past_end > 0 {
            c.add(
                "pastFileEnd",
                0.0,
                Flag::NONE,
                format!("{} cells run past the end of the VOB files: the copy may be incomplete", f.past_end),
            );
        }
        if f.unlisted > 0 {
            let share = f.unlisted as f64 / nseq.max(1) as f64;
            c.add(
                "unlistedCells",
                w.unlisted_any + w.unlisted_share * share,
                Flag::UNLISTED,
                format!("{} of {} cells aren't in the title set's cell address table: there is no such video", f.unlisted, nseq),
            );
        }
        if f.off_vobu > 0 {
            let share = f.off_vobu as f64 / nseq.max(1) as f64;
            c.add(
                "offVOBU",
                w.off_vobu_share * share,
                Flag::NONE,
                format!("{} of {} cells don't start where the VOBU map says a VOBU starts", f.off_vobu, nseq),
            );
        }
        if f.hollow > 0.0 && f.total > 0.0 {
            c.add(
                "hollowCells",
                w.hollow_share * f.hollow / f.total,
                Flag::HOLLOW,
                format!("{} of its play time is in cells too small to hold it", fmt_dur(f.hollow)),
            );
        }
        if f.overlaps >= 2 && f.overlaps * 10 >= f.spans.len() as i64 {
            c.add(
                "overlappingCells",
                w.overlap,
                Flag::OVERLAP,
                format!("{} of its {} distinct cells lie over other cells on the disc", f.overlaps, f.spans.len()),
            );
        }
        if f.valid > 0.0 {
            let mut once = 0.0;
            let mut seen: HashSet<CellRange> = HashSet::new();
            for (i, tc) in ts.cells.iter().enumerate() {
                let k = CellRange { first: tc.cell.first_sector, last: tc.cell.last_sector };
                if seen.contains(&k) || bad_range(&tc.cell, size) || tc.cell.duration > ABSURD_CELL_SEC {
                    continue;
                }
                seen.insert(k);
                if i + 1 < ts.cells.len() {
                    once += ts.cells[i + 1].start - tc.start;
                } else {
                    once += ts.duration - tc.start;
                }
            }
            let rep = 1.0 - once / f.valid;
            if rep > 0.02 {
                f.repeat = rep;
                c.add(
                    "repeats",
                    w.repeats * rep,
                    Flag::REPEATS,
                    format!("{:.0}% of its play time replays cells it already played", 100.0 * rep),
                );
            }
        } else if nseq > 1 {
            let seen: HashSet<CellRange> = f.seq.iter().copied().collect();
            if (seen.len() as i64) < nseq {
                let rep = 1.0 - seen.len() as f64 / nseq as f64;
                f.repeat = rep;
                c.add("repeats", w.repeats * rep, Flag::REPEATS, format!("{} of {} cells are repeats", nseq - seen.len() as i64, nseq));
            }
        }
        if f.back > 0 {
            let steps = (nseq - 1).max(1);
            let share = f.back as f64 / steps as f64;
            c.add(
                "outOfOrder",
                w.back_jump_any + w.back_jump_share * share,
                Flag::NONE,
                format!("plays its cells out of disc order ({} of {} steps jump back)", f.back, steps),
            );
            // Authored video plays forwards through the disc, but for the odd shared scene. A title
            // that keeps jumping back was put together from other titles' cells.
            if f.back >= 4 && share >= 0.25 {
                c.add(
                    "scrambled",
                    w.scrambled,
                    Flag::SHUFFLED,
                    "a quarter or more of its steps jump back on the disc: it is put together from cells in no order".to_string(),
                );
            }
        }
        // A short title made of very short cells that all have some length is a frame-by-frame
        // animation, as a menu's transition or a game is authored: retail discs have them, and they
        // can't pass for a film. Spam is cells of no length at all, or short cells padding something
        // longer.
        let animation = f.zero == 0 && c.duration < MAX_ANIMATION_SEC;
        if (f.tiny >= 10 && f.tiny * 2 >= cells && !animation) || f.zero >= 20 {
            c.add(
                "cellSpam",
                w.cell_spam,
                Flag::CELL_SPAM,
                format!("{} of {} cells are under a second long ({} zero-length)", f.tiny, cells, f.zero),
            );
        }
        if f.max_cell > ABSURD_CELL_SEC {
            c.add("absurdCell", w.absurd_cell, Flag::ABSURD, format!("a cell claims to last {}, which isn't counted", fmt_dur(f.max_cell)));
        }
        if f.looped {
            c.add("loop", w.loop_, Flag::LOOP, "its PGC chain links back on itself".to_string());
        }
        if f.bad_ptt {
            c.add(
                "badChapters",
                w.bad_chapters,
                Flag::BAD_CHAPTERS,
                "its chapter table names PGCs or programs that don't exist".to_string(),
            );
        }
        if f.mismatch > 0 {
            c.add(
                "timeMismatch",
                w.time_mismatch,
                Flag::NONE,
                format!(
                    "{} a play time that isn't the sum of its cells'",
                    plural_word(f.mismatch, "program chain gives", "program chains give")
                ),
            );
        }
        if ts.chapter_source == "programs" {
            c.add(
                "chaptersFromPrograms",
                0.0,
                Flag::NONE,
                "its chapter table names nothing it plays: each program is taken as a chapter".to_string(),
            );
        }
        let n = ts.chapters.len();
        if n >= 3 && ts.duration > 0.0 {
            let mean = ts.duration / n as f64;
            let mut var = 0.0;
            for (i, s) in ts.chapters.iter().enumerate() {
                let e = if i + 1 < n { ts.chapters[i + 1] } else { ts.duration };
                var += (e - s - mean) * (e - s - mean);
            }
            let cv = (var / n as f64).sqrt() / mean;
            if cv < 0.8 && (60.0..=20.0 * 60.0).contains(&mean) {
                c.add(
                    "evenChapters",
                    w.regular_chapters,
                    Flag::NONE,
                    format!("{} chapters of even length (about {} each)", n, fmt_dur(mean)),
                );
            }
        }
        for rep in &self.d.ifo_reports {
            if rep.vts == ts.vts && rep.used == "BUP" {
                c.add("fromBackup", 0.0, Flag::FROM_BACKUP, format!("its title set was read from {}.BUP: {}", rep.name, rep.note));
            }
        }
        if self.opt.files_known && !self.opt.file_sectors.is_empty() && self.opt.file_sectors.get(&ts.vts).copied().unwrap_or(0) == 0 {
            c.add("noVideoFiles", w.no_video, Flag::NO_VIDEO, format!("title set {} has an index and no video files", ts.vts));
        }
    }
}

/// How many sectors two titles are both credited with. It costs the comparison budget; with none
/// left it answers 0 and says so.
pub(crate) fn shared(work: &mut i64, x: &Feat, y: &Feat) -> (u64, bool) {
    if x.vts != y.vts || x.iv.is_empty() || y.iv.is_empty() {
        return (0, true);
    }
    *work -= (x.iv.len() + y.iv.len()) as i64;
    if *work < 0 {
        return (0, false);
    }
    let mut n: u64 = 0;
    let (mut i, mut j) = (0, 0);
    while i < x.iv.len() && j < y.iv.len() {
        let lo = x.iv[i].first.max(y.iv[j].first);
        let hi = x.iv[i].last.min(y.iv[j].last);
        if lo <= hi {
            n += u64::from(hi - lo) + 1;
        }
        if x.iv[i].last < y.iv[j].last {
            i += 1;
        } else {
            j += 1;
        }
    }
    (n, true)
}

pub(crate) fn same_seq(a: &[CellRange], b: &[CellRange]) -> bool {
    a == b
}

impl Feat {
    /// Says `self` plays video it shares with `o` in another order than `o` does. A longer cut of
    /// `o` plays `o`'s cells in `o`'s order with more in between, wherever on the disc the extra
    /// scenes lie; a decoy made of `o`'s cells does not keep the order.
    pub(crate) fn scrambles(&self, o: &Feat) -> bool {
        let mut last = -1.0;
        for k in &self.seq {
            if let Some(t) = o.start_of(k.first) {
                if t < last {
                    return true;
                }
                last = t;
            }
        }
        false
    }

    /// When a title first plays the cell that holds a sector, and whether it plays it at all.
    pub(crate) fn start_of(&self, sector: u32) -> Option<f64> {
        let i = self.spans.partition_point(|s| s.r.first <= sector);
        // Spans are in order of their first sector; cells that lie over each other are rare, so the
        // one that holds the sector is at most a few back.
        let mut k = i as i64 - 1;
        while k >= 0 && k >= i as i64 - 8 {
            let s = &self.spans[k as usize];
            if sector <= s.r.last {
                return Some(s.start);
            }
            k -= 1;
        }
        None
    }
}

/// How many clean titles of a title set a scrambled one is compared with: a decoy copies the film,
/// and the film is among the titles with the most video played in order.
pub const MAX_SHUFFLE_REFS: usize = 16;

/// How many titles a feature in parts may run through.
pub const MAX_CHAIN: usize = 32;

fn merge_iv(all: &mut [CellRange]) -> Vec<CellRange> {
    all.sort_by_key(|r| r.first);
    let mut iv: Vec<CellRange> = Vec::new();
    for r in all.iter() {
        match iv.last_mut() {
            Some(last) if u64::from(r.first) <= u64::from(last.last) + 1 => last.last = last.last.max(r.last),
            _ => iv.push(*r),
        }
    }
    iv
}

impl<'a> Analysis<'a> {
    pub(crate) fn cand(&self, fi: usize) -> &Candidate {
        &self.r.candidates[self.feats[fi].ci]
    }

    pub(crate) fn cand_mut(&mut self, fi: usize) -> &mut Candidate {
        let ci = self.feats[fi].ci;
        &mut self.r.candidates[ci]
    }

    pub(crate) fn is_decoy(&self, fi: usize) -> bool {
        decoy_signs(&self.feats[fi], self.cand(fi)) > 0
    }

    /// Compares titles: duplicates and shuffled copies. Titles are first grouped by what they play,
    /// so the hundred identical decoys of a protected disc cost one comparison, not five thousand.
    fn cross_title(&mut self) {
        let mut firsts: HashMap<(i64, u64, usize), usize> = HashMap::new();
        let mut originals: Vec<usize> = Vec::new();
        for fi in 0..self.feats.len() {
            let f = &self.feats[fi];
            if f.seq.is_empty() {
                continue;
            }
            let k = (f.vts, f.seq_hash, f.seq.len());
            if let Some(&o) = firsts.get(&k)
                && same_seq(&self.feats[o].seq, &f.seq)
            {
                let on = self.feats[o].title;
                let wd = self.w.duplicate;
                self.cand_mut(fi).add("duplicate", wd, Flag::DUPLICATE, format!("plays the same cells in the same order as title {on}"));
                continue;
            }
            firsts.entry(k).or_insert(fi);
            originals.push(fi);
        }
        // References: per title set, the titles that play in order, most video first.
        let mut refs: HashMap<i64, Vec<usize>> = HashMap::new();
        let mut by_video = originals.clone();
        by_video.sort_by(|&x, &y| self.feats[x].back.cmp(&self.feats[y].back).then(self.feats[y].sectors.cmp(&self.feats[x].sectors)));
        for fi in by_video {
            let e = refs.entry(self.feats[fi].vts).or_default();
            if e.len() < MAX_SHUFFLE_REFS {
                e.push(fi);
            }
        }
        let mut spent = false;
        for fi in 0..self.feats.len() {
            let f = &self.feats[fi];
            if f.back == 0 || f.sectors == 0 || self.cand(fi).flags.has(Flag::SHUFFLED) {
                continue;
            }
            let Some(list) = refs.get(&f.vts) else { continue };
            for &oi in list {
                let (f, o) = (&self.feats[fi], &self.feats[oi]);
                if oi == fi || o.back >= f.back || same_seq(&o.seq, &f.seq) {
                    continue;
                }
                let (ov, ok) = shared(&mut self.work, f, o);
                if !ok {
                    spent = true;
                    break;
                }
                if ov * 5 >= f.sectors * 4 && ov * 2 >= o.sectors && f.scrambles(o) {
                    let on = o.title;
                    let ws = self.w.shuffled;
                    self.cand_mut(fi).add("shuffled", ws, Flag::SHUFFLED, format!("plays title {on}'s cells in a scrambled order"));
                    break;
                }
            }
        }
        if spent {
            self.r.warnings.push("This disc lists so many cells that not every title could be compared with every other.".to_string());
        }
        for fi in 0..self.feats.len() {
            self.borrowed(fi);
        }
    }

    /// Is, per title set, the video of the titles that play forwards with nothing wrong with them,
    /// as one stretch of sectors.
    fn in_order(&mut self, vts: i64) {
        if self.clean.contains_key(&vts) {
            return;
        }
        let mut all: Vec<CellRange> = Vec::new();
        for fi in 0..self.feats.len() {
            let f = &self.feats[fi];
            if f.vts == vts && f.back == 0 && f.sectors > 0 && !self.is_decoy(fi) {
                all.extend_from_slice(&f.iv);
            }
        }
        let u = Feat { vts, iv: merge_iv(&mut all), ..Default::default() };
        self.clean.insert(vts, u);
    }

    /// Takes back the credit a scrambled title got for video that other titles play in order: that
    /// video is theirs. A real film with an odd layout keeps what only it plays.
    fn borrowed(&mut self, fi: usize) {
        let f = &self.feats[fi];
        if !self.cand(fi).flags.has(Flag::SHUFFLED) || f.borrowed_done || f.sectors == 0 {
            return;
        }
        self.feats[fi].borrowed_done = true;
        let vts = self.feats[fi].vts;
        self.in_order(vts);
        let (ov, ok) = shared(&mut self.work, &self.feats[fi], &self.clean[&vts]);
        if !ok || ov == 0 {
            return;
        }
        let share = ov as f64 / self.feats[fi].sectors as f64;
        let dpm = self.w.distinct_per_minute;
        let c = self.cand_mut(fi);
        let pts = -dpm * c.distinct / 60.0 * share;
        c.add(
            "borrowedVideo",
            pts,
            Flag::NONE,
            format!("{:.0}% of its video is what other titles play in order: that isn't counted for it", 100.0 * share),
        );
    }

    /// Applies what the disc as a whole says: navigation targets, stream counts and where the video
    /// is.
    fn disc_signals(&mut self) {
        let d = self.d;
        let w = self.w;
        let opt = self.opt;
        let mut vts_used: HashSet<i64> = HashSet::new();
        for f in &self.feats {
            vts_used.insert(f.vts);
        }
        let lengths: HashMap<i64, f64> = self.feats.iter().map(|f| (f.title, self.r.candidates[f.ci].duration)).collect();
        let mut length = |t: i64| lengths.get(&t).copied().unwrap_or(0.0);
        let (fp, intros) = first_play_target(self.disc, &mut length, &self.fuel);
        self.r.first_play = fp;
        if let Some(&fi) = self.by_title.get(&fp) {
            let c = self.cand_mut(fi);
            let pts = w.first_play + w.first_play_per_minute * c.distinct / 60.0;
            c.add(
                "firstPlay",
                pts,
                Flag::FIRST_PLAY | Flag::MENU_TARGET,
                "first play reaches it by itself (a dry run of the disc's own program)".to_string(),
            );
        }
        for t in intros {
            if let Some(&fi) = self.by_title.get(&t) {
                self.cand_mut(fi).add("intro", 0.0, Flag::INTRO, "first play passes through it before anything else".to_string());
            }
        }
        self.reach = d.reachable(&opt.buttons);
        self.r.buttons_read = !opt.buttons.is_empty();
        self.r.reachable = self.reach.depth.keys().copied().collect();
        let named: Vec<(i64, i64)> = self.reach.direct.iter().map(|(&t, &n)| (t, n)).collect();
        for (t, n) in named {
            if let Some(&fi) = self.by_title.get(&t) {
                self.feats[fi].refs = n;
                if t != fp {
                    self.cand_mut(fi).add(
                        "menuReference",
                        w.menu_reference,
                        Flag::MENU_TARGET,
                        format!("{} in the menus jump to it", plural_word(n, "command", "commands")),
                    );
                }
            }
        }
        let fj = self.reach.first_jump;
        if let Some(&fi) = self.by_title.get(&fj)
            && fj != fp
        {
            self.cand_mut(fi).add(
                "firstMenuJump",
                w.first_menu_jump,
                Flag::MENU_TARGET,
                "it is the first title the disc's first menu jumps to".to_string(),
            );
        }
        for &t in &opt.menu_targets {
            if let Some(&fi) = self.by_title.get(&t)
                && !self.cand(fi).flags.has(Flag::MENU_TARGET)
            {
                self.cand_mut(fi).add("menuButton", w.menu_reference, Flag::MENU_TARGET, "a button of the first menu plays it".to_string());
            }
        }
        self.r.menu_play = opt.menu_play;
        if let Some(&fi) = self.by_title.get(&opt.menu_play) {
            let c = self.cand_mut(fi);
            let pts = w.menu_play + w.menu_play_per_minute * c.distinct / 60.0;
            c.add("menuPlay", pts, Flag::MENU_PLAY | Flag::MENU_TARGET, "the first menu's default button plays it".to_string());
        }
        // Nothing leads to it: only said when the buttons were read, and when the search found its
        // way to some title at all.
        if opt.buttons_complete && self.reach.complete && !opt.buttons.is_empty() && !self.reach.depth.is_empty() {
            for fi in 0..self.feats.len() {
                let t = self.cand(fi).title_num;
                if !self.reach.depth.contains_key(&t) && !self.cand(fi).flags.has(Flag::MENU_TARGET) {
                    self.cand_mut(fi).add(
                        "unreachable",
                        w.unreachable,
                        Flag::UNREACHABLE,
                        "no command and no menu button on the disc leads to it".to_string(),
                    );
                }
            }
        }
        // A film's program chain turns its soundtracks on (the audio stream control of the PGC). A
        // long title that turns none on, in a title set where other titles do, plays in silence on a
        // player.
        let mut most: HashMap<i64, i64> = HashMap::new();
        for f in &self.feats {
            let e = most.entry(f.vts).or_insert(0);
            *e = (*e).max(f.audio);
        }
        for fi in 0..self.feats.len() {
            let f = &self.feats[fi];
            if f.audio == 0 && most.get(&f.vts).copied().unwrap_or(0) > 0 && self.cand(fi).duration >= TRAILER_SEC {
                let vts = f.vts;
                self.cand_mut(fi).add(
                    "noAudioStreams",
                    w.no_audio,
                    Flag::NONE,
                    format!("its program chain turns on no audio stream, where other titles of title set {vts} do"),
                );
            }
        }
        if vts_used.len() < 2 {
            return;
        }
        let mut big_vts = 0;
        let mut big: u32 = 0;
        let (mut max_a, mut max_s, mut min_a, mut min_s) = (-1i64, -1i64, 1i64 << 30, 1i64 << 30);
        for n in 1..=MAX_TITLE_SETS {
            let Some(v) = d.vts.get(&n) else { continue };
            if !vts_used.contains(&n) {
                continue;
            }
            let mut size = v.title_vob_sectors;
            if let Some(&s) = opt.file_sectors.get(&n)
                && s != 0
            {
                size = s;
            }
            if size > big {
                big = size;
                big_vts = n;
            }
            max_a = max_a.max(v.audio.len() as i64);
            min_a = min_a.min(v.audio.len() as i64);
            max_s = max_s.max(v.subp.len() as i64);
            min_s = min_s.min(v.subp.len() as i64);
        }
        for fi in 0..self.feats.len() {
            let vts = self.feats[fi].vts;
            let Some(v) = d.vts.get(&vts) else { continue };
            let c = self.cand_mut(fi);
            if vts == big_vts && big > 0 {
                c.add("largestTitleSet", w.largest_vts, Flag::NONE, format!("title set {vts} holds the most video"));
            }
            if max_a != min_a && v.audio.len() as i64 == max_a {
                c.add("audioStreams", w.audio_match, Flag::NONE, format!("its title set has the most audio streams ({max_a})"));
            }
            if max_s != min_s && v.subp.len() as i64 == max_s {
                c.add("subtitleStreams", w.subp_match, Flag::NONE, format!("its title set has the most subtitle streams ({max_s})"));
            }
        }
    }

    /// Looks at titles of the same length side by side. Structure protection fills a disc with
    /// titles that last exactly as long as the film, so that length can't pick it; when each is the
    /// film's cells in the film's order with a few of them swapped for cells of its own, nothing else
    /// a title shows by itself tells them apart either. Together they do: every copy plays the
    /// cells most of the others play, but for the few it swapped, while the film plays only those.
    /// The disc's own menu, where it leads to one of them, says it outright.
    fn clones(&mut self) {
        let mut members: Vec<(i64, f64, usize)> = Vec::new();
        for fi in 0..self.feats.len() {
            let d = self.cand(fi).duration;
            if self.feats[fi].seq.is_empty() || d < MIN_FEATURE_SEC || self.is_decoy(fi) {
                continue;
            }
            members.push((self.feats[fi].vts, d, fi));
        }
        members.sort_by(|a, b| a.0.cmp(&b.0).then(cmp_f(a.1, b.1)).then(a.2.cmp(&b.2)));
        let mut i = 0;
        while i < members.len() {
            let (vts, d0, _) = members[i];
            let tol = CLONE_TOLERANCE_SEC.max(d0 / 1000.0);
            let mut j = i + 1;
            while j < members.len() && members[j].0 == vts && members[j].1 - d0 <= tol {
                j += 1;
            }
            let group: Vec<usize> = members[i..j].iter().map(|m| m.2).collect();
            i = j;
            if !self.look_alikes(&group) {
                self.r.warnings.push("This disc has so many titles of one length that not all of them could be compared.".to_string());
                return;
            }
        }
    }

    /// Judges one set of titles of the same length (see `clones`). It answers false when the
    /// comparison budget ran out.
    fn look_alikes(&mut self, group: &[usize]) -> bool {
        // Titles that play the same cells in the same order are one voice: a hundred copies of one
        // decoy don't outvote the film.
        let mut voices: Vec<Vec<usize>> = Vec::new();
        let mut by_seq: HashMap<(u64, usize), usize> = HashMap::new();
        for &fi in group {
            let f = &self.feats[fi];
            let k = (f.seq_hash, f.seq.len());
            match by_seq.get(&k) {
                Some(&v) if same_seq(&self.feats[voices[v][0]].seq, &f.seq) => voices[v].push(fi),
                _ => {
                    by_seq.insert(k, voices.len());
                    voices.push(vec![fi]);
                }
            }
        }
        let n = voices.len();
        if n < MIN_CLONES {
            return true;
        }
        self.work -= 2 * voices.iter().map(|v| self.feats[v[0]].ts.cells.len() as i64).sum::<i64>();
        if self.work < 0 {
            return false;
        }
        let key = |c: &Cell| CellRange { first: c.first_sector, last: c.last_sector };
        let mut votes: HashMap<CellRange, usize> = HashMap::new();
        for v in &voices {
            let mine: HashSet<CellRange> = self.feats[v[0]].ts.cells.iter().map(|tc| key(&tc.cell)).collect();
            for k in mine {
                *votes.entry(k).or_insert(0) += 1;
            }
        }
        // Each voice's share of play time in cells that no more than half of the voices play.
        let own: Vec<f64> = voices
            .iter()
            .map(|v| {
                let ts = &self.feats[v[0]].ts;
                let (mut odd, mut all) = (0.0, 0.0);
                for (i, tc) in ts.cells.iter().enumerate() {
                    let end = if i + 1 < ts.cells.len() { ts.cells[i + 1].start } else { ts.duration };
                    let dur = (end - tc.start).max(0.0);
                    all += dur;
                    if votes.get(&key(&tc.cell)).copied().unwrap_or(0) * 2 <= n {
                        odd += dur;
                    }
                }
                if all > 0.0 { odd / all } else { 0.0 }
            })
            .collect();
        let total = group.len();
        let dur = fmt_dur(self.cand(group[0]).duration);
        let w = self.w;
        let originals: Vec<usize> = (0..n).filter(|&v| own[v] <= CLONE_ORIGINAL_SHARE).collect();
        let mut copied = false;
        let first_original = originals.iter().flat_map(|&v| voices[v].iter().map(|&fi| self.feats[fi].title)).min();
        if let Some(orig) = first_original {
            for (v, &share) in own.iter().enumerate() {
                if share < CLONE_OWN_SHARE {
                    continue;
                }
                copied = true;
                for &fi in &voices[v] {
                    self.cand_mut(fi).add(
                        "clone",
                        w.clone,
                        Flag::CLONE,
                        format!(
                            "one of {total} titles that last {dur}: {:.0}% of its play time is in cells most of them don't play, where title {orig} plays only cells they share. It is a copy of title {orig} with parts swapped out",
                            100.0 * share
                        ),
                    );
                }
            }
            if copied {
                for &v in &originals {
                    for &fi in &voices[v] {
                        self.cand_mut(fi).add(
                            "cloneOriginal",
                            0.0,
                            Flag::NONE,
                            format!("of the {total} titles that last {dur}, it plays only cells most of them share: the others copy it with parts swapped out"),
                        );
                    }
                }
            }
        }
        // What the disc does by itself outweighs any length: among look-alikes it is the surest sign.
        let mut led = false;
        for (t, what) in [(self.r.menu_play, "the menu's Play button"), (self.r.first_play, "first play")] {
            let Some(&fi) = self.by_title.get(&t) else { continue };
            if led || t == 0 || !group.contains(&fi) || self.cand(fi).flags.has(Flag::CLONE) {
                continue;
            }
            led = true;
            self.cand_mut(fi).add(
                "menuAmongClones",
                w.menu_among_clones,
                Flag::NONE,
                format!("{total} titles last {dur}, so length can't pick the film among them: {what} leads to this one"),
            );
        }
        // Episodes of one length are no puzzle: only a film's length is worth a warning.
        if !led && !copied && self.cand(group[0]).duration > MAX_EPISODE_SEC {
            self.r.warnings.push(format!(
                "{total} titles last {dur} and none of them is plainly the one the others copy: only the disc's own menu can tell which is the film."
            ));
        }
        true
    }

    /// Lists the titles the disc plays one after another from a title, by itself: each ends with a
    /// jump to the next.
    pub(crate) fn chain(&self, head: usize) -> Vec<usize> {
        let mut out = vec![head];
        let mut seen: HashSet<i64> = HashSet::new();
        seen.insert(self.feats[head].title);
        let mut f = head;
        while out.len() < MAX_CHAIN {
            let Some(&n) = self.by_title.get(&self.feats[f].next) else { break };
            if seen.contains(&self.feats[n].title) || !self.feats[f].whole || self.is_decoy(n) {
                break;
            }
            seen.insert(self.feats[n].title);
            out.push(n);
            f = n;
        }
        out
    }

    /// Finds features the disc plays as several titles in a row, each jumping to the next when it
    /// ends: structure protection cuts a film up this way so that no single title is the film. The
    /// first title is credited with the video of the rest. Episodes that play on into the next one
    /// look the same from here; they are told apart by their even lengths.
    fn chains(&mut self) {
        let mut target: HashSet<i64> = HashSet::new();
        for f in &self.feats {
            if f.next != 0 && f.whole {
                target.insert(f.next);
            }
        }
        for fi in 0..self.feats.len() {
            let f = &self.feats[fi];
            if f.next == 0 || target.contains(&f.title) || self.is_decoy(fi) {
                continue;
            }
            let ch = self.chain(fi);
            if ch.len() < 2 {
                continue;
            }
            let next = self.feats[fi].next;
            self.cand_mut(fi).continues = next;
            let durs: Vec<f64> = ch.iter().map(|&m| self.cand(m).duration).collect();
            if episode_like(&durs) {
                continue;
            }
            let mut extra = 0.0;
            let mut nums: Vec<String> = Vec::new();
            let head_title = self.feats[fi].title;
            let first_title = self.feats[ch[0]].title;
            for &m in &ch[1..] {
                let mc = self.cand(m);
                extra += mc.distinct;
                nums.push(mc.title_num.to_string());
                let mnext = self.feats[m].next;
                let mc = self.cand_mut(m);
                mc.part_of = head_title;
                mc.continues = mnext;
                mc.add(
                    "partOfFeature",
                    0.0,
                    Flag::PART,
                    format!("the disc plays it straight after title {first_title}, as one feature that starts at title {head_title}"),
                );
            }
            let dpm = self.w.distinct_per_minute;
            self.cand_mut(fi).add(
                "continues",
                dpm * extra / 60.0,
                Flag::ASSEMBLED,
                format!(
                    "when it ends the disc plays on into {} {} by itself: one feature in {} parts, {} more of distinct video",
                    plural_noun(nums.len() as i64, "title", "titles"),
                    nums.join(", "),
                    ch.len(),
                    fmt_dur(extra)
                ),
            );
            // A decoy can scramble the cells of the whole feature, which no one part of it holds:
            // compare with all the parts together.
            let mut whole = Feat { vts: self.feats[fi].vts, ..Default::default() };
            let mut all: Vec<CellRange> = Vec::new();
            let mut before = 0.0;
            for &m in &ch {
                let mf = &self.feats[m];
                if mf.vts == self.feats[fi].vts {
                    all.extend_from_slice(&mf.iv);
                    for sp in &mf.spans {
                        whole.spans.push(Span { r: sp.r, start: before + sp.start });
                    }
                }
                before += self.cand(m).duration;
            }
            whole.spans.sort_by_key(|s| s.r.first);
            whole.iv = merge_iv(&mut all);
            let part: HashSet<usize> = ch.iter().copied().collect();
            for gi in 0..self.feats.len() {
                let g = &self.feats[gi];
                if part.contains(&gi) || g.back == 0 || g.sectors == 0 || self.cand(gi).flags.has(Flag::SHUFFLED) {
                    continue;
                }
                let (ov, ok) = shared(&mut self.work, g, &whole);
                if ok && ov * 5 >= g.sectors * 4 && g.scrambles(&whole) {
                    let ws = self.w.shuffled;
                    self.cand_mut(gi).add(
                        "shuffled",
                        ws,
                        Flag::SHUFFLED,
                        format!("plays cells of the feature that starts at title {head_title} in a scrambled order"),
                    );
                    self.borrowed(gi);
                }
            }
        }
    }
}

/// Says the titles could be a TV disc's episodes: three or more, each of an episode's length and all
/// about as long as each other.
pub(crate) fn episode_like(durations: &[f64]) -> bool {
    if durations.len() < 3 {
        return false;
    }
    let mut ds = durations.to_vec();
    ds.sort_by(|a, b| cmp_f(*a, *b));
    let med = ds[ds.len() / 2];
    ds[0] >= MIN_EPISODE_SEC
        && ds[ds.len() - 1] <= MAX_EPISODE_SEC
        && ds[0] >= med * (1.0 - EPISODE_TOLERANT)
        && ds[ds.len() - 1] <= med * (1.0 + EPISODE_TOLERANT)
}

/// Counts the independent signs that a title is a decoy.
pub(crate) fn decoy_signs(f: &Feat, c: &Candidate) -> i64 {
    let mut n = 0;
    for g in [Flag::SHUFFLED, Flag::CELL_SPAM, Flag::ABSURD, Flag::LOOP, Flag::NO_VIDEO] {
        if c.flags.has(g) {
            n += 1;
        }
    }
    // A copy of another title of its length is only a decoy when something else about it is wrong
    // too: real discs carry same-length variants (credits in each language) that a viewer may want.
    let faults = Flag::SHUFFLED
        | Flag::OVERLAP
        | Flag::OUT_OF_RANGE
        | Flag::CELL_SPAM
        | Flag::ABSURD
        | Flag::LOOP
        | Flag::NO_VIDEO
        | Flag::UNLISTED
        | Flag::HOLLOW
        | Flag::REPEATS;
    if c.flags.has(Flag::CLONE) && (c.flags.any(faults) || f.zero > 0 || f.back > 0) {
        n += 1;
    }
    if f.invalid > 0 && f.invalid * 2 >= f.seq.len() as i64 + f.invalid {
        n += 1;
    }
    if f.unlisted > 0 && f.unlisted * 2 >= f.seq.len() as i64 {
        n += 1;
    }
    if f.total > 0.0 && f.hollow * 2.0 >= f.total {
        n += 1;
    }
    if f.overlaps > 0 && f.overlaps * 2 >= f.spans.len() as i64 && c.flags.has(Flag::OVERLAP) {
        n += 1;
    }
    if f.repeat >= 0.5 {
        n += 1;
    }
    n
}

/// How many program chains a flattened title runs through.
pub(crate) fn pgc_count(ts: &TitleSummary) -> i64 {
    ts.cells.iter().map(|c| c.pgcn).collect::<HashSet<_>>().len() as i64
}
