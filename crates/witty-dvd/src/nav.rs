// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The DVD navigator: it follows the disc's own programs (first play, pre, cell and post
//! commands, buttons, links and jumps) and tells the presentation layer what to show next.
//!
//! The engine (`Ctx`) holds the disc and works on a `NavState`; `Nav` owns both and is the public
//! face. A hostile disc can neither loop forever (the hop and fuel budgets hold) nor panic.

use std::sync::Arc;
use std::sync::atomic::AtomicI64;

use serde::{Deserialize, Serialize};
use witty_disc_session::log::{NAV, note};

use crate::ifo::*;
use crate::vm::{
    Command, Domain, ERR_FUEL, Jump, JumpOp, Link, LinkOp, RegisterOptions, Registers, ResultKind, RunOptions, RunResult, SPRM_ANGLE,
    SPRM_AUDIO, SPRM_COUNTRY, SPRM_HL_BTNN, SPRM_MENU_LANG, SPRM_NAV_PGCN, SPRM_PARENTAL, SPRM_PTTN, SPRM_SUBP, SPRM_TT_PGCN, SPRM_TTN,
    SPRM_VTS_TTN, code2,
};

/// How many actions one navigator call may take before the disc is called stuck.
pub const MAX_HOPS: i64 = 1000;

/// StepKind is what the navigator wants shown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StepKind {
    /// A menu (or first play).
    Menu,
    /// A title.
    Title,
    /// Nothing: playback stopped.
    #[default]
    Stop,
}

/// TitleInfo describes the title being played in a title step.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TitleInfo {
    /// The title number on the disc.
    pub ttn: i64,
    /// The title number inside its title set.
    #[serde(rename = "vtsTtn")]
    pub vts_ttn: i64,
    /// The chapter number.
    pub pttn: i64,
    /// The cells of the title from the current one on (not in JSON).
    #[serde(skip)]
    pub cells: Vec<Cell>,
    /// The cell numbers matching `cells`.
    #[serde(rename = "cellNums")]
    pub cell_nums: Vec<i64>,
    /// The playing time of those cells in seconds.
    #[serde(rename = "durationSec")]
    pub duration: f64,
}

/// Step is the navigator's instruction to the presentation layer.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Step {
    /// What to show.
    pub kind: StepKind,
    /// The domain (not in JSON; `domain_name` is).
    #[serde(skip)]
    pub domain: Domain,
    /// The domain as text.
    #[serde(rename = "domain")]
    pub domain_name: String,
    /// The title set.
    pub vts: i64,
    /// The program chain number.
    pub pgcn: i64,
    /// The cell number.
    #[serde(rename = "cellN")]
    pub cell_n: i64,
    /// The first sector of the cell.
    #[serde(rename = "firstSector")]
    pub first_sector: u32,
    /// The last sector of the cell.
    #[serde(rename = "lastSector")]
    pub last_sector: u32,
    /// The still time; +Inf = wait for the viewer.
    #[serde(rename = "stillSec")]
    pub still_sec: f64,
    /// The disc replays this cell with identical state (an animated menu loop).
    pub r#loop: bool,
    /// The palette of the chain.
    pub palette: [u32; 16],
    /// The button highlighted by default (0 = none).
    #[serde(rename = "defaultButton")]
    pub default_button: i64,
    /// Counts the steps of this navigator.
    pub serial: i64,
    /// Why playback stopped or a command did nothing.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
    /// The chain's own still is showing after its last cell.
    #[serde(default, skip_serializing_if = "is_false")]
    pub hold: bool,
    /// The step came from a resume at the saved point.
    #[serde(default, skip_serializing_if = "is_false")]
    pub resumed: bool,
    /// The title being played (title steps only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<TitleInfo>,
    /// The playing time of the cell in seconds.
    #[serde(rename = "cellDurationSec")]
    pub cell_duration: f64,
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// NavOptions configure a navigator.
#[derive(Clone, Default)]
pub struct NavOptions {
    /// The player preferences (Go embedded `RegisterOptions`).
    pub register_options: RegisterOptions,
}

#[derive(Clone, Copy)]
struct ResumePoint {
    vts: i64,
    pgcn: i64,
    cell_n: i64,
    at_point: bool,
    sprm: [u16; 5],
}

const RESUME_SPRMS: [usize; 5] = [SPRM_TTN, SPRM_VTS_TTN, SPRM_TT_PGCN, SPRM_PTTN, SPRM_HL_BTNN];

struct NavState {
    regs: Registers,
    domain: Domain,
    vts: i64,
    pgcn: i64,
    cell_n: i64,
    held: bool,
    resume: Option<ResumePoint>,
    serial: i64,
    current: Option<Arc<Step>>,
    in_button: bool,
    // Random and shuffle program chains: programs started so far in the current PGC, and which
    // ones (shuffle never repeats).
    pb_count: i64,
    pb_played: [bool; 128],
    // menu_lu remembers, per menu space (0 = VMGM, n = VTSM n), the language unit (index+1) used
    // because SPRM0's unit lacked a requested menu.
    menu_lu: [u8; MAX_TITLE_SETS as usize + 1],
    // skips counts unplayable cells passed in a row (junk structures).
    skips: i64,
    // Set when the last action only passed over a junk cell: it does not use up a hop.
    free_hop: bool,
}

impl Clone for NavState {
    fn clone(&self) -> NavState {
        NavState {
            regs: self.regs.clone(),
            domain: self.domain,
            vts: self.vts,
            pgcn: self.pgcn,
            cell_n: self.cell_n,
            held: self.held,
            resume: self.resume,
            serial: self.serial,
            current: self.current.clone(),
            in_button: false,
            pb_count: self.pb_count,
            pb_played: self.pb_played,
            menu_lu: self.menu_lu,
            skips: self.skips,
            free_hop: false,
        }
    }
}

/// An internal navigator transition.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Act {
    Pgc,
    Cell,
    Post,
    Vm,
    Link,
    Jump,
    Resume,
    #[default]
    Noop,
    Stop,
    /// Carries a finished step.
    Done,
}

#[derive(Clone, Default)]
struct Action {
    t: Act,
    domain: Domain,
    vts: i64,
    pgcn: i64,
    program: i64,
    cell: i64,
    no_pre: bool,
    n: i64,
    resumed: bool,
    r: RunResult,
    link: Option<Link>,
    jump: Option<Jump>,
    reason: String,
    step: Option<Arc<Step>>,
}

fn stop_a(reason: impl Into<String>) -> Action {
    Action { t: Act::Stop, reason: reason.into(), ..Default::default() }
}

fn pgc_a(d: Domain, vts: i64, pgcn: i64) -> Action {
    Action { t: Act::Pgc, domain: d, vts, pgcn, ..Default::default() }
}

fn cell_a(n: i64) -> Action {
    Action { t: Act::Cell, n, ..Default::default() }
}

fn post_a() -> Action {
    Action { t: Act::Post, ..Default::default() }
}

fn done(st: Arc<Step>) -> Action {
    Action { t: Act::Done, step: Some(st), ..Default::default() }
}

/// The n-th element (1-based) of a list, if there is one.
fn at<T>(v: &[T], n: i64) -> Option<&T> {
    if n < 1 { None } else { v.get((n - 1) as usize) }
}

/// Nav is a DVD navigator for one viewer.
pub struct Nav {
    /// The disc being navigated (shared with other navigators).
    pub disc: Arc<Disc>,
    opts: NavOptions,
    first_play: Option<Arc<PGC>>,
    st: NavState,
    // lean is set for the dry runs of the title analysis, which step through thousands of cells
    // and want only where each step is: title steps then come without their list of cells and
    // without the loop check.
    lean: bool,
}

/// The navigator's engine: the disc and the lean flag, with every transition as a method that
/// works on a `NavState`.
#[derive(Clone, Copy)]
struct Ctx<'a> {
    disc: &'a Disc,
    first_play: Option<&'a Arc<PGC>>,
    lean: bool,
}

// ---------------------------------------------------------------------------
// Cell helpers
// ---------------------------------------------------------------------------

fn still_of(t: i64) -> f64 {
    if t <= 0 {
        0.0
    } else if t == 0xff {
        f64::INFINITY
    } else {
        t as f64
    }
}

/// angle_cell maps cell n to the cell for the current angle inside an angle block.
pub fn angle_cell(p: &PGC, n: i64, angle: i64) -> i64 {
    let len = p.cells.len() as i64;
    if n < 1 || n > len {
        return n;
    }
    let c = &p.cells[(n - 1) as usize];
    if c.block_type != 1 || c.block_mode != 1 {
        return n;
    }
    let mut k = n;
    let mut a = 1;
    while a < angle {
        if k >= len || p.cells[(k - 1) as usize].block_mode == 3 {
            break;
        }
        k += 1;
        a += 1;
    }
    k
}

/// next_cell_n is the cell after n, skipping the rest of an angle block.
pub fn next_cell_n(p: &PGC, n: i64) -> i64 {
    let len = p.cells.len() as i64;
    if n < 1 || n > len {
        return n + 1;
    }
    if p.cells[(n - 1) as usize].block_type != 1 {
        return n + 1;
    }
    let mut k = n;
    while k <= len && p.cells[(k - 1) as usize].block_type == 1 && p.cells[(k - 1) as usize].block_mode != 3 {
        k += 1;
    }
    k + 1
}

/// program_of is the 1-based program that contains cell n.
pub fn program_of(p: &PGC, n: i64) -> i64 {
    let mut pg = 1;
    for (i, entry) in p.programs.iter().enumerate() {
        if *entry <= n {
            pg = i as i64 + 1;
        }
    }
    pg
}

/// next_title_pgc is the PGC a title continues with after pgcn: its next-PGC link, or else the next
/// PGC the title's chapter table names (discs whose chapters span PGCs without linking them). 0
/// ends the title. (Go: `nextTitlePGC`, declared in open.go.)
pub fn next_title_pgc(v: Option<&VTS>, vts_ttn: i64, pgcn: i64) -> i64 {
    let Some(v) = v else { return 0 };
    let Some(e) = at(&v.pgcs, pgcn) else { return 0 };
    if let Some(p) = &e.pgc
        && p.next_pgcn != 0
    {
        return p.next_pgcn;
    }
    if let Some(list) = at(&v.ptt, vts_ttn) {
        for x in list {
            if x.pgcn > pgcn && x.pgcn <= v.pgcs.len() as i64 {
                return x.pgcn;
            }
        }
    }
    0
}

/// lang_unit is the index of the menu language unit for SPRM0, if any.
fn lang_unit(units: &[LangUnit], want: u16) -> Option<usize> {
    units.iter().position(|u| !u.language.is_empty() && code2(&u.language) == want)
}

/// random_mode decodes a PGC's program playback mode: 0 is sequential, otherwise bit 7 chooses
/// shuffle (true) or random (false) and bits 6-0 the number of programs to play.
fn random_mode(p: &PGC) -> Option<(bool, i64)> {
    if p.playback_mode == 0 || p.programs.is_empty() {
        return None;
    }
    Some((p.playback_mode & 0x80 != 0, p.playback_mode & 0x7f))
}

fn highlighted(s: &NavState) -> i64 {
    let b = (s.regs.sprm[SPRM_HL_BTNN] >> 10) as i64;
    if (1..=36).contains(&b) { b } else { 0 }
}

fn menu_uop(kind: &str) -> u32 {
    match kind {
        "title" => 10,
        "root" => 11,
        "subpicture" => 12,
        "audio" => 13,
        "angle" => 14,
        _ => 15, // chapter
    }
}

/// One transition, for the log: where the navigator is and what it does next.
fn what_next(s: &NavState, a: &Action) -> String {
    let at = format!("{} {} chain {} cell {}", s.domain, s.vts, s.pgcn, s.cell_n);
    match a.t {
        Act::Pgc => format!("{at}: enters {} {} chain {}", a.domain, a.vts, a.pgcn),
        Act::Cell => format!("{at}: plays cell {}", a.n),
        Act::Post => format!("{at}: runs the chain's post commands"),
        Act::Vm => format!("{at}: its commands ended with {:?}", a.r.kind),
        Act::Link => format!("{at}: links {:?}", a.link),
        Act::Jump => format!("{at}: jumps {:?}", a.jump),
        Act::Resume => format!("{at}: resumes"),
        Act::Noop => format!("{at}: stays as it is"),
        Act::Stop | Act::Done => format!("{at}: stops ({})", a.reason),
    }
}

impl<'a> Ctx<'a> {
    fn titles(&self) -> &'a [TitleSearch] {
        self.disc.vmg.as_ref().map_or(&[], |v| &v.titles)
    }

    // -----------------------------------------------------------------------
    // PGC lookup
    // -----------------------------------------------------------------------

    /// The menu language units of a menu space and its key in `menu_lu`.
    fn menu_units(&self, d: Domain, vts: i64) -> (&'a [LangUnit], usize) {
        match d {
            Domain::Vmgm => (self.disc.vmg.as_ref().map_or(&[], |v| &v.menus), 0),
            Domain::Vtsm => match self.disc.vts.get(&vts) {
                Some(v) if (1..=MAX_TITLE_SETS).contains(&vts) => (&v.menus, vts as usize),
                _ => (&[], 0),
            },
            _ => (&[], 0),
        }
    }

    /// The language unit a menu space plays from: one chosen earlier because SPRM0's unit lacked a
    /// menu, else SPRM0's, else the first.
    fn menu_lang_unit(&self, s: &NavState, units: &[LangUnit], key: usize) -> usize {
        let k = s.menu_lu[key] as usize;
        if k >= 1 && k <= units.len() {
            return k - 1;
        }
        lang_unit(units, s.regs.sprm[SPRM_MENU_LANG]).unwrap_or(0)
    }

    fn pgc_list(&self, s: &NavState, d: Domain, vts: i64) -> &'a [PGCEntry] {
        match d {
            Domain::Vmgm | Domain::Vtsm => {
                let (units, key) = self.menu_units(d, vts);
                if units.is_empty() {
                    return &[];
                }
                &units[self.menu_lang_unit(s, units, key)].pgcs
            }
            Domain::Vts => self.disc.vts.get(&vts).map_or(&[], |v| &v.pgcs),
            Domain::Fp => &[],
        }
    }

    fn pgc_of(&self, s: &NavState, d: Domain, vts: i64, pgcn: i64) -> Option<Arc<PGC>> {
        if d == Domain::Fp {
            return self.first_play.cloned();
        }
        at(self.pgc_list(s, d, vts), pgcn)?.pgc.clone()
    }

    fn cur_pgc(&self, s: &NavState) -> Option<Arc<PGC>> {
        self.pgc_of(s, s.domain, s.vts, s.pgcn)
    }

    /// playable reports whether a cell can be read at all. Junk cells (structural copy protection,
    /// damaged IFOs) point backwards or start past the end of their VOB; the navigator passes over
    /// them like cells with no picture.
    fn playable(&self, s: &NavState, c: &Cell) -> bool {
        if c.last_sector < c.first_sector {
            return false;
        }
        let size = self.disc.vob_sectors(s.domain, s.vts);
        size == 0 || c.first_sector < size
    }

    /// pick_program chooses the next program of a random (repeats allowed) or shuffle (each program
    /// once) PGC; 0 when the PGC has played its count.
    fn pick_program(&self, s: &mut NavState, p: &PGC) -> i64 {
        let Some((shuffle, count)) = random_mode(p) else { return 0 };
        if s.pb_count >= count {
            return 0;
        }
        let mut np = p.programs.len();
        if np >= s.pb_played.len() {
            np = s.pb_played.len() - 1;
        }
        fn pick(regs: &Registers, k: usize) -> usize {
            let i = ((regs.rand)() * k as f64) as i64;
            i.clamp(0, k as i64 - 1).max(0) as usize
        }
        let mut pg = 1 + pick(&s.regs, np);
        if shuffle {
            let left: Vec<usize> = (1..=np).filter(|i| !s.pb_played[*i]).collect();
            if left.is_empty() {
                return 0;
            }
            pg = left[pick(&s.regs, left.len())];
        }
        s.pb_count += 1;
        s.pb_played[pg] = true;
        pg as i64
    }

    /// parental_pgc picks, inside a parental block of title PGCs (alternative versions of a scene),
    /// the one PTL_MAIT names for the player's parental level and country. Outside a block, or when
    /// the disc has no table, the PGC is played as named.
    fn parental_pgc(&self, s: &NavState, vts: i64, pgcn: i64) -> i64 {
        let list = self.pgc_list(s, Domain::Vts, vts);
        if pgcn < 1 || pgcn as usize > list.len() || list[(pgcn - 1) as usize].block_type != 1 {
            return pgcn;
        }
        let i = (pgcn - 1) as usize;
        let (mut first, mut last) = (i, i);
        while first > 0 && list[first].block_mode != 1 && list[first - 1].block_type == 1 {
            first -= 1;
        }
        while last + 1 < list.len() && list[last].block_mode != 3 && list[last + 1].block_type == 1 {
            last += 1;
        }
        let mask = self.disc.parental_mask(s.regs.sprm[SPRM_COUNTRY], s.regs.sprm[SPRM_PARENTAL] as i64, vts);
        if mask == 0 {
            return pgcn;
        }
        for (k, e) in list.iter().enumerate().take(last + 1).skip(first) {
            if (e.parental_mask as u16) & mask != 0 {
                return k as i64 + 1;
            }
        }
        pgcn
    }

    fn global_title(&self, vts: i64, vts_ttn: i64) -> i64 {
        self.titles().iter().find(|t| t.vts == vts && t.vts_title == vts_ttn).map_or(0, |t| t.number)
    }

    fn title_vts(&self, s: &NavState) -> i64 {
        at(self.titles(), s.regs.sprm[SPRM_TTN] as i64).map_or(0, |t| t.vts)
    }

    fn ptt_list(&self, s: &NavState) -> &'a [PTT] {
        let Some(v) = self.disc.vts.get(&s.vts) else { return &[] };
        at(&v.ptt, s.regs.sprm[SPRM_VTS_TTN] as i64).map_or(&[], |l| l.as_slice())
    }

    // -----------------------------------------------------------------------
    // Presenting
    // -----------------------------------------------------------------------

    fn stop_step(&self, s: &mut NavState, reason: &str) -> Arc<Step> {
        s.serial += 1;
        let st = Arc::new(Step {
            kind: StepKind::Stop,
            domain: s.domain,
            domain_name: s.domain.to_string(),
            vts: s.vts,
            pgcn: s.pgcn,
            cell_n: s.cell_n,
            serial: s.serial,
            reason: reason.to_string(),
            ..Default::default()
        });
        s.current = Some(st.clone());
        st
    }

    fn title_info(&self, s: &NavState, p: &PGC) -> TitleInfo {
        let angle = s.regs.sprm[SPRM_ANGLE] as i64;
        let mut ti = TitleInfo {
            ttn: s.regs.sprm[SPRM_TTN] as i64,
            vts_ttn: s.regs.sprm[SPRM_VTS_TTN] as i64,
            pttn: s.regs.sprm[SPRM_PTTN] as i64,
            ..Default::default()
        };
        let mut c = s.cell_n;
        while c >= 1 && c <= p.cells.len() as i64 {
            let k = angle_cell(p, c, angle);
            if let Some(cell) = at(&p.cells, k) {
                ti.cells.push(cell.clone());
                ti.cell_nums.push(k);
                ti.duration += cell.duration;
            }
            c = next_cell_n(p, c);
        }
        ti
    }

    fn present(&self, s: &mut NavState, resumed: bool, sim: bool) -> Arc<Step> {
        let Some(p) = self.cur_pgc(s) else { return self.stop_step(s, "no program chain") };
        let Some(cell) = at(&p.cells, s.cell_n) else { return self.stop_step(s, "no program chain") };
        // In a random PGC any program may be the last one played; its PGC still comes after the
        // cell instead (see after_cell).
        let random = random_mode(&p).is_some();
        let last = next_cell_n(&p, s.cell_n) > p.cells.len() as i64 && !random;
        let mut still = still_of(cell.still_time);
        if s.held {
            still = still_of(p.still_time);
        } else if last && cell.command == 0 {
            still += still_of(p.still_time);
        }
        s.serial += 1;
        let mut st = Step {
            kind: StepKind::Menu,
            domain: s.domain,
            domain_name: s.domain.to_string(),
            vts: s.vts,
            pgcn: s.pgcn,
            cell_n: s.cell_n,
            first_sector: cell.first_sector,
            last_sector: cell.last_sector,
            still_sec: still,
            palette: p.palette,
            default_button: highlighted(s),
            serial: s.serial,
            hold: s.held,
            resumed,
            cell_duration: cell.duration,
            ..Default::default()
        };
        if s.domain == Domain::Vts {
            st.kind = StepKind::Title;
            st.title = Some(if self.lean {
                TitleInfo {
                    ttn: s.regs.sprm[SPRM_TTN] as i64,
                    vts_ttn: s.regs.sprm[SPRM_VTS_TTN] as i64,
                    pttn: s.regs.sprm[SPRM_PTTN] as i64,
                    ..Default::default()
                }
            } else {
                self.title_info(s, &p)
            });
        }
        let looping_wanted = !(sim || (self.lean && st.kind == StepKind::Title));
        let arc = Arc::new(st);
        s.current = Some(arc.clone());
        if looping_wanted && self.loops(s, &arc) {
            let mut m = (*arc).clone();
            m.r#loop = true;
            let m = Arc::new(m);
            s.current = Some(m.clone());
            return m;
        }
        arc
    }

    /// loops reports whether, when this cell ends, the disc simply replays it with identical state
    /// (an animated menu loop). Clients then loop locally.
    fn loops(&self, s: &NavState, st: &Step) -> bool {
        if st.kind == StepKind::Stop || st.hold || st.still_sec == f64::INFINITY {
            return false;
        }
        let mut c = s.clone();
        let q = self.cell_ended(&mut c, true);
        q.kind == st.kind
            && q.domain == st.domain
            && q.vts == st.vts
            && q.pgcn == st.pgcn
            && q.cell_n == st.cell_n
            && !q.hold
            && c.regs.gprm == s.regs.gprm
            && c.regs.sprm == s.regs.sprm
            && c.regs.counter == s.regs.counter
    }

    fn keep(&self, s: &mut NavState, reason: &str) -> Arc<Step> {
        let Some(cur) = s.current.clone() else {
            let reason = if reason.is_empty() { "the disc has not been started" } else { reason };
            return self.stop_step(s, reason);
        };
        let mut p = (*cur).clone();
        if p.kind != StepKind::Stop {
            p.default_button = highlighted(s);
            p.reason.clear();
        }
        if !reason.is_empty() {
            p.reason = reason.to_string();
        }
        let looping_wanted = p.kind != StepKind::Stop;
        let arc = Arc::new(p);
        s.current = Some(arc.clone());
        if looping_wanted && self.loops(s, &arc) {
            let mut m = (*arc).clone();
            m.r#loop = true;
            let m = Arc::new(m);
            s.current = Some(m.clone());
            return m;
        }
        arc
    }

    // -----------------------------------------------------------------------
    // The state machine
    // -----------------------------------------------------------------------

    fn settle(&self, s: &mut NavState, mut a: Action, sim: bool) -> Arc<Step> {
        let mut hop = 0;
        while hop < MAX_HOPS {
            if a.t == Act::Done {
                return match a.step.take() {
                    Some(st) => st,
                    None => self.stop_step(s, "stopped"),
                };
            }
            if !s.regs.spend(1) {
                return self.stop_step(s, ERR_FUEL);
            }
            s.free_hop = false;
            a = self.step(s, a, sim);
            if !std::mem::take(&mut s.free_hop) {
                hop += 1;
            }
        }
        self.stop_step(s, &format!("the disc's programs kept jumping without showing anything ({MAX_HOPS} hops)"))
    }

    fn step(&self, s: &mut NavState, a: Action, sim: bool) -> Action {
        if !sim && !self.lean {
            note(NAV, || what_next(s, &a));
        }
        match a.t {
            Act::Pgc => return self.enter_pgc(s, a),
            Act::Cell => return self.show_cell(s, &a, sim),
            Act::Post => return self.run_post(s),
            Act::Vm => return self.action_of_vm(a.r),
            Act::Link => {
                return match a.link {
                    Some(l) => self.do_link(s, &l),
                    None => stop_a("unknown link"),
                };
            }
            Act::Jump => {
                return match a.jump {
                    Some(j) => self.do_jump(s, &j),
                    None => stop_a("unknown jump"),
                };
            }
            Act::Resume => return self.do_resume(s),
            Act::Noop => {
                if s.in_button && s.current.as_ref().is_some_and(|c| c.kind != StepKind::Stop) {
                    return done(self.keep(s, &a.reason));
                }
                return done(self.stop_step(s, &a.reason));
            }
            Act::Stop | Act::Done => {}
        }
        let reason = if a.reason.is_empty() { "stopped" } else { a.reason.as_str() };
        done(self.stop_step(s, reason))
    }

    fn action_of_vm(&self, r: RunResult) -> Action {
        match r.kind {
            ResultKind::Link => return Action { t: Act::Link, link: r.link, ..Default::default() },
            ResultKind::Jump => return Action { t: Act::Jump, jump: r.jump, ..Default::default() },
            ResultKind::Exit => return stop_a("the disc ended playback (Exit)"),
            _ => {}
        }
        if r.reason.is_empty() { stop_a("the program stopped") } else { stop_a(r.reason) }
    }

    fn enter_pgc(&self, s: &mut NavState, mut a: Action) -> Action {
        let Some(mut p) = self.pgc_of(s, a.domain, a.vts, a.pgcn) else {
            let place = if a.vts != 0 { format!(" of title set {}", a.vts) } else { String::new() };
            return stop_a(format!("{} program chain {}{} does not exist", a.domain, a.pgcn, place));
        };
        if a.domain == Domain::Vts {
            let q = self.parental_pgc(s, a.vts, a.pgcn);
            if q != a.pgcn {
                a.pgcn = q;
                match self.pgc_of(s, a.domain, a.vts, q) {
                    Some(x) => p = x,
                    None => return stop_a(format!("{} program chain {} of title set {} does not exist", a.domain, q, a.vts)),
                }
            }
        }
        s.domain = a.domain;
        s.vts = a.vts;
        s.pgcn = a.pgcn;
        s.cell_n = 0;
        s.held = false;
        s.pb_count = 0;
        s.pb_played = [false; 128];
        if a.domain == Domain::Vts {
            s.regs.sprm[SPRM_TT_PGCN] = a.pgcn as u16;
            if let Some(e) = at(self.pgc_list(s, Domain::Vts, a.vts), a.pgcn)
                && e.entry
                && e.title_number != 0
                && e.title_number != s.regs.sprm[SPRM_VTS_TTN] as i64
            {
                s.regs.sprm[SPRM_VTS_TTN] = e.title_number as u16;
                let g = self.global_title(a.vts, e.title_number);
                if g != 0 {
                    s.regs.sprm[SPRM_TTN] = g as u16;
                }
            }
        }
        if !a.no_pre {
            let r = s.regs.run(&p.pre, RunOptions::default());
            if r.kind != ResultKind::End && r.kind != ResultKind::Break {
                return Action { t: Act::Vm, r, ..Default::default() };
            }
        }
        if p.cells.is_empty() {
            return post_a();
        }
        let mut cell = 1;
        if a.program > 0 && a.program <= p.programs.len() as i64 {
            cell = p.programs[(a.program - 1) as usize];
            if random_mode(&p).is_some() && (a.program as usize) < s.pb_played.len() {
                s.pb_count = 1;
                s.pb_played[a.program as usize] = true;
            }
        } else if a.cell > 0 {
            cell = a.cell;
        } else if random_mode(&p).is_some() {
            let pg = self.pick_program(s, &p);
            if pg == 0 {
                return post_a();
            }
            cell = p.programs[(pg - 1) as usize];
        }
        if cell < 1 {
            cell = 1;
        }
        Action { t: Act::Cell, n: cell, resumed: a.resumed, ..Default::default() }
    }

    fn show_cell(&self, s: &mut NavState, a: &Action, sim: bool) -> Action {
        let Some(p) = self.cur_pgc(s) else { return done(self.stop_step(s, "no program chain")) };
        let mut n = a.n;
        if n > p.cells.len() as i64 {
            // Ran off the end: run post commands.
            return post_a();
        }
        if n < 1 {
            n = 1;
        }
        s.cell_n = angle_cell(&p, n, s.regs.sprm[SPRM_ANGLE] as i64);
        s.held = false;
        if s.domain == Domain::Vts {
            let pgn = program_of(&p, s.cell_n);
            let list = self.ptt_list(s);
            // Looking the chapter up is a walk through the chapter table: for a dry run it draws
            // on the budget like the commands do.
            if !s.regs.spend(list.len() as i64 / 16) {
                return done(self.stop_step(s, ERR_FUEL));
            }
            for (i, x) in list.iter().enumerate() {
                if x.pgcn == s.pgcn && x.pgn <= pgn {
                    s.regs.sprm[SPRM_PTTN] = (i + 1) as u16;
                }
            }
        }
        let Some(cell) = at(&p.cells, s.cell_n) else { return done(self.stop_step(s, "no program chain")) };
        if !self.playable(s, cell) {
            s.skips += 1;
            if s.skips > MAX_HOPS {
                s.skips = 0;
                return done(self.stop_step(s, "the program chain has no playable cells"));
            }
            let next = self.after_cell(s, sim);
            // Passing over a junk cell is not a hop of its own.
            s.free_hop = true;
            return next;
        }
        s.skips = 0;
        done(self.present(s, a.resumed, sim))
    }

    /// cell_ended advances when the current cell (and any still) has finished.
    fn cell_ended(&self, s: &mut NavState, sim: bool) -> Arc<Step> {
        match &s.current {
            Some(c) if c.kind != StepKind::Stop => {}
            _ => return self.keep(s, ""),
        }
        if s.held {
            return self.settle(s, post_a(), sim);
        }
        let a = self.after_cell(s, sim);
        self.settle(s, a, sim)
    }

    /// after_cell runs the current cell's command and says where to go next: to the next cell (in
    /// a random PGC, the next program drawn), a PGC still, or the post commands.
    fn after_cell(&self, s: &mut NavState, sim: bool) -> Action {
        let Some(p) = self.cur_pgc(s) else { return done(self.stop_step(s, "no program chain")) };
        let Some(cell) = at(&p.cells, s.cell_n) else { return done(self.stop_step(s, "no program chain")) };
        if cell.command != 0 {
            let r = s.regs.run(&p.cell_cmds, RunOptions { start: cell.command - 1, once: true });
            if r.kind != ResultKind::End && r.kind != ResultKind::Break {
                return Action { t: Act::Vm, r, ..Default::default() };
            }
        }
        let mut next = next_cell_n(&p, s.cell_n);
        let random = random_mode(&p).is_some();
        let len = p.cells.len() as i64;
        if random && (next > len || program_of(&p, next) != program_of(&p, s.cell_n)) {
            next = len + 1;
            let pg = self.pick_program(s, &p);
            if pg > 0 {
                next = p.programs[(pg - 1) as usize];
            }
        }
        if next <= len {
            return cell_a(next);
        }
        if (cell.command != 0 || random) && p.still_time != 0 && self.playable(s, cell) {
            s.held = true;
            return done(self.present(s, false, sim));
        }
        post_a()
    }

    fn run_post(&self, s: &mut NavState) -> Action {
        let Some(p) = self.cur_pgc(s) else { return stop_a("no program chain") };
        s.held = false;
        let r = s.regs.run(&p.post, RunOptions::default());
        if r.kind != ResultKind::End && r.kind != ResultKind::Break {
            return Action { t: Act::Vm, r, ..Default::default() };
        }
        match s.domain {
            Domain::Fp => return self.play_title(s, 1, 1),
            Domain::Vts => {
                let next = next_title_pgc(self.disc.vts.get(&s.vts), s.regs.sprm[SPRM_VTS_TTN] as i64, s.pgcn);
                if next != 0 {
                    return pgc_a(Domain::Vts, s.vts, next);
                }
                return stop_a(format!("title {} ended", s.regs.sprm[SPRM_TTN]));
            }
            _ => {}
        }
        stop_a("the menu ended without saying where to go")
    }

    fn do_link(&self, s: &NavState, l: &Link) -> Action {
        let Some(p) = self.cur_pgc(s) else { return stop_a("no program chain") };
        let cur = if s.cell_n == 0 { 1 } else { s.cell_n };
        let rel = |target: i64, what: &str| -> Action {
            if target != 0 && s.domain != Domain::Fp {
                pgc_a(s.domain, s.vts, target)
            } else {
                stop_a(format!("there is no {what} program chain"))
            }
        };
        let prog_cell = |pg: i64| -> i64 { at(&p.programs, pg).copied().unwrap_or(1) };
        match l.op {
            LinkOp::TopCell => cell_a(cur),
            LinkOp::NextCell => {
                if s.cell_n == 0 {
                    cell_a(1)
                } else {
                    cell_a(next_cell_n(&p, s.cell_n))
                }
            }
            LinkOp::PrevCell => cell_a(if cur > 1 { cur - 1 } else { 1 }),
            LinkOp::TopPg => cell_a(prog_cell(program_of(&p, cur))),
            LinkOp::NextPg => {
                let mut pg = 1;
                if s.cell_n != 0 {
                    pg = program_of(&p, cur) + 1;
                }
                match at(&p.programs, pg) {
                    Some(c) => cell_a(*c),
                    None => post_a(),
                }
            }
            LinkOp::PrevPg => {
                let pg = (program_of(&p, cur) - 1).max(1);
                cell_a(prog_cell(pg))
            }
            LinkOp::TopPgc => pgc_a(s.domain, s.vts, s.pgcn),
            LinkOp::NextPgc => rel(p.next_pgcn, "next"),
            LinkOp::PrevPgc => rel(p.prev_pgcn, "previous"),
            LinkOp::GoUpPgc => rel(p.go_up_pgcn, "go-up"),
            LinkOp::TailPgc => post_a(),
            LinkOp::Rsm => Action { t: Act::Resume, ..Default::default() },
            LinkOp::Pgcn => rel(l.n, &l.n.to_string()),
            LinkOp::Pgn => match at(&p.programs, l.n) {
                Some(c) => cell_a(*c),
                None => stop_a(format!("program {} does not exist", l.n)),
            },
            LinkOp::Cn => {
                if l.n >= 1 && l.n <= p.cells.len() as i64 {
                    cell_a(l.n)
                } else {
                    stop_a(format!("cell {} does not exist", l.n))
                }
            }
            LinkOp::Pttn => {
                if s.domain != Domain::Vts {
                    return stop_a("LinkPTTN outside a title");
                }
                let list = self.ptt_list(s);
                let Some(ptt) = at(list, l.n) else { return stop_a(format!("chapter {} does not exist", l.n)) };
                if ptt.pgcn == s.pgcn {
                    return cell_a(prog_cell(ptt.pgn));
                }
                Action { t: Act::Pgc, domain: Domain::Vts, vts: s.vts, pgcn: ptt.pgcn, program: ptt.pgn, ..Default::default() }
            }
            LinkOp::None => stop_a("unknown link"),
        }
    }

    fn play_title(&self, s: &mut NavState, ttn: i64, pttn: i64) -> Action {
        let Some(t) = at(self.titles(), ttn) else { return stop_a(format!("title {ttn} does not exist")) };
        self.play_vts_title(s, t.vts, t.vts_title, pttn, ttn)
    }

    fn play_vts_title(&self, s: &mut NavState, vts: i64, vts_ttn: i64, pttn: i64, mut ttn: i64) -> Action {
        let Some(v) = self.disc.vts.get(&vts) else { return stop_a(format!("title set {vts} is missing")) };
        let ptts: &[PTT] = at(&v.ptt, vts_ttn).map_or(&[], |l| l.as_slice());
        let target = match at(ptts, pttn) {
            Some(t) if t.pgcn >= 1 && t.pgcn <= v.pgcs.len() as i64 => *t,
            _ => {
                // No chapter table entry, or one naming a PGC that does not exist: chapter 1 is
                // the title's entry PGC.
                let idx = v.pgcs.iter().position(|e| e.entry && e.title_number == vts_ttn);
                match idx {
                    Some(i) if pttn <= 1 => PTT { pgcn: i as i64 + 1, pgn: 1 },
                    _ => return stop_a(format!("title {vts_ttn} of title set {vts} has no chapter {pttn}")),
                }
            }
        };
        if ttn == 0 {
            ttn = self.global_title(vts, vts_ttn);
        }
        if ttn != 0 {
            s.regs.sprm[SPRM_TTN] = ttn as u16;
        }
        s.regs.sprm[SPRM_VTS_TTN] = vts_ttn as u16;
        s.regs.sprm[SPRM_PTTN] = pttn as u16;
        let mut program = target.pgn;
        let random = at(&v.pgcs, target.pgcn).and_then(|e| e.pgc.as_deref()).is_some_and(|p| random_mode(p).is_some());
        if random && pttn <= 1 {
            program = 0; // a random title starts with a program drawn at random
        }
        Action { t: Act::Pgc, domain: Domain::Vts, vts, pgcn: target.pgcn, program, ..Default::default() }
    }

    /// menu_action enters the entry PGC of a menu type. The language unit for SPRM0 is searched
    /// first; when it lacks that menu (or the disc has no unit in that language), the first other
    /// unit that has it is used and remembered, so the menu's own links stay inside that unit.
    fn menu_action(&self, s: &mut NavState, d: Domain, vts: i64, typ: i64) -> Action {
        let (units, key) = self.menu_units(d, vts);
        let def = lang_unit(units, s.regs.sprm[SPRM_MENU_LANG]).unwrap_or(0);
        let mut order = vec![def];
        let k = s.menu_lu[key] as usize;
        if k >= 1 && k - 1 != def {
            order.push(k - 1);
        }
        order.extend(0..units.len());
        for u in order {
            let Some(unit) = units.get(u) else { continue };
            for (i, e) in unit.pgcs.iter().enumerate() {
                if e.entry && e.menu_type == typ {
                    s.menu_lu[key] = if u != def { (u + 1) as u8 } else { 0 };
                    return pgc_a(d, vts, i as i64 + 1);
                }
            }
        }
        let who = if d == Domain::Vtsm { format!("title set {vts}") } else { "the disc".to_string() };
        stop_a(format!("{who} has no menu of type {typ}"))
    }

    fn enter_ss(&self, s: &mut NavState, j: &Jump) -> Action {
        match j.domain {
            Domain::Fp => return pgc_a(Domain::Fp, 0, 0),
            Domain::Vmgm => {
                if j.has_pgcn {
                    return pgc_a(Domain::Vmgm, 0, j.pgcn);
                }
                return self.menu_action(s, Domain::Vmgm, 0, j.menu);
            }
            _ => {}
        }
        let mut vts = s.vts;
        if s.domain != Domain::Vts && s.domain != Domain::Vtsm {
            vts = self.title_vts(s);
        }
        if j.vts != 0 {
            vts = j.vts;
            if j.ttn != 0 {
                s.regs.sprm[SPRM_VTS_TTN] = j.ttn as u16;
                let g = self.global_title(vts, j.ttn);
                if g != 0 {
                    s.regs.sprm[SPRM_TTN] = g as u16;
                }
            }
        }
        self.menu_action(s, Domain::Vtsm, vts, j.menu)
    }

    fn save_resume(&self, s: &mut NavState, rsm_cell: i64) {
        let mut r = ResumePoint { vts: s.vts, pgcn: s.pgcn, cell_n: rsm_cell, at_point: rsm_cell == 0, sprm: [0; 5] };
        if r.cell_n == 0 {
            r.cell_n = s.cell_n;
        }
        if r.cell_n == 0 {
            r.cell_n = 1;
        }
        for (i, idx) in RESUME_SPRMS.iter().enumerate() {
            r.sprm[i] = s.regs.sprm[*idx];
        }
        s.resume = Some(r);
    }

    fn do_jump(&self, s: &mut NavState, j: &Jump) -> Action {
        match j.op {
            JumpOp::JumpTt => self.play_title(s, j.ttn, 1),
            JumpOp::JumpVtsTt | JumpOp::JumpVtsPtt => {
                let mut vts = s.vts;
                if vts == 0 {
                    vts = self.title_vts(s);
                }
                let pttn = if j.op == JumpOp::JumpVtsPtt { j.pttn } else { 1 };
                self.play_vts_title(s, vts, j.ttn, pttn, 0)
            }
            JumpOp::JumpSs => self.enter_ss(s, j),
            JumpOp::CallSs => {
                if s.domain == Domain::Vts {
                    self.save_resume(s, j.rsm_cell);
                }
                self.enter_ss(s, j)
            }
            _ => stop_a("unknown jump"),
        }
    }

    fn do_resume(&self, s: &mut NavState) -> Action {
        let Some(r) = s.resume else {
            return Action { t: Act::Noop, reason: "there is nothing to resume".into(), ..Default::default() };
        };
        if self.pgc_of(s, Domain::Vts, r.vts, r.pgcn).is_none() {
            return stop_a("the resume point no longer exists");
        }
        s.resume = None;
        for (i, idx) in RESUME_SPRMS.iter().enumerate() {
            s.regs.sprm[*idx] = r.sprm[i];
        }
        s.domain = Domain::Vts;
        s.vts = r.vts;
        s.pgcn = r.pgcn;
        Action { t: Act::Cell, n: r.cell_n, resumed: r.at_point, ..Default::default() }
    }
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

impl Clone for Nav {
    /// Returns an independent navigator in the same state, for what-if exploration (Go: `Clone`).
    fn clone(&self) -> Nav {
        Nav { disc: self.disc.clone(), opts: self.opts.clone(), first_play: self.first_play.clone(), st: self.st.clone(), lean: self.lean }
    }
}

impl Nav {
    /// Creates a navigator over parsed IFOs (Go: `NewNav`).
    pub fn new(disc: impl Into<Arc<Disc>>, opts: NavOptions) -> Nav {
        let disc: Arc<Disc> = disc.into();
        let first_play = disc.vmg.as_ref().and_then(|v| v.first_play.clone()).map(Arc::new);
        let mut n = Nav {
            disc,
            opts,
            first_play,
            st: NavState {
                regs: Registers::new(&RegisterOptions::default()),
                domain: Domain::Fp,
                vts: 0,
                pgcn: 0,
                cell_n: 0,
                held: false,
                resume: None,
                serial: 0,
                current: None,
                in_button: false,
                pb_count: 0,
                pb_played: [false; 128],
                menu_lu: [0; MAX_TITLE_SETS as usize + 1],
                skips: 0,
                free_hop: false,
            },
            lean: false,
        };
        n.st = n.fresh();
        n
    }

    fn fresh(&self) -> NavState {
        let mut ro = self.opts.register_options.clone();
        if ro.region == 0 {
            ro.region = self.disc.region();
        }
        NavState {
            regs: Registers::new(&ro),
            domain: Domain::Fp,
            vts: 0,
            pgcn: 0,
            cell_n: 0,
            held: false,
            resume: None,
            serial: 0,
            current: None,
            in_button: false,
            pb_count: 0,
            pb_played: [false; 128],
            menu_lu: [0; MAX_TITLE_SETS as usize + 1],
            skips: 0,
            free_hop: false,
        }
    }

    /// The engine and the state as two disjoint borrows.
    fn split(&mut self) -> (Ctx<'_>, &mut NavState) {
        (Ctx { disc: &self.disc, first_play: self.first_play.as_ref(), lean: self.lean }, &mut self.st)
    }

    /// Sets the lean mode of the title analysis: title steps come without their list of cells and
    /// without the loop check.
    pub fn set_lean(&mut self, lean: bool) {
        self.lean = lean;
    }

    /// Sets (or removes) the shared fuel tank of the registers. `start` and `open_menu` make a
    /// fresh register file, so set it again after them.
    pub fn set_fuel(&mut self, fuel: Option<Arc<AtomicI64>>) {
        self.st.regs.fuel = fuel;
    }

    /// Exposes the live register file.
    pub fn registers(&self) -> &Registers {
        &self.st.regs
    }

    /// Exposes the live register file for changes.
    pub fn registers_mut(&mut self) -> &mut Registers {
        &mut self.st.regs
    }

    /// Returns the last step.
    pub fn current(&self) -> Option<Arc<Step>> {
        self.st.current.clone()
    }

    /// The program chain of a cell of the current state: domain, title set and chain number,
    /// resolved the way the navigator does (menu language unit, first play). (Go: `pgcOf(nav.st, ...)`.)
    pub fn pgc_of(&self, d: Domain, vts: i64, pgcn: i64) -> Option<Arc<PGC>> {
        let c = Ctx { disc: &self.disc, first_play: self.first_play.as_ref(), lean: self.lean };
        c.pgc_of(&self.st, d, vts, pgcn)
    }

    /// Returns the program chain a step plays, resolved the way the navigator does (menu language
    /// unit, first play).
    pub fn step_pgc(&self, st: &Step) -> Option<Arc<PGC>> {
        self.pgc_of(st.domain, st.vts, st.pgcn)
    }

    /// Runs first-play and returns what to show.
    pub fn start(&mut self) -> Arc<Step> {
        self.st = self.fresh();
        let (c, s) = self.split();
        if c.first_play.is_none() {
            let a = c.play_title(s, 1, 1);
            return c.settle(s, a, false);
        }
        c.settle(s, pgc_a(Domain::Fp, 0, 0), false)
    }

    /// Tells the navigator the shown cell (and still) finished.
    pub fn cell_ended(&mut self) -> Arc<Step> {
        let (c, s) = self.split();
        c.cell_ended(s, false)
    }

    /// Activates button `btn` with its 8-byte command (from the PCI).
    pub fn press_button(&mut self, btn: i64, cmd: Option<&Command>) -> Arc<Step> {
        let (c, s) = self.split();
        if s.current.as_ref().is_none_or(|x| x.kind == StepKind::Stop) {
            return c.keep(s, "no menu is showing");
        }
        if (1..=36).contains(&btn) {
            s.regs.sprm[SPRM_HL_BTNN] = (btn as u16) << 10;
        }
        let Some(cmd) = cmd else { return c.keep(s, &format!("button {btn} has no command")) };
        let r = s.regs.run(&[*cmd], RunOptions { once: true, ..Default::default() });
        if r.kind == ResultKind::Stop {
            return c.keep(s, &format!("button {btn}: {}", r.reason));
        }
        if r.kind == ResultKind::End || r.kind == ResultKind::Break {
            return c.keep(s, "");
        }
        s.in_button = true;
        let st = c.settle(s, Action { t: Act::Vm, r, ..Default::default() }, false);
        s.in_button = false;
        st
    }

    /// Tells the navigator which cell of the current title the viewer has reached. Clients play a
    /// whole title as one stream, so without this the navigator would still think it is on the
    /// first cell when the viewer calls a menu (and Resume would restart from there).
    pub fn sync_title_cell(&mut self, pgcn: i64, cell_n: i64) -> bool {
        let (c, s) = self.split();
        if s.domain != Domain::Vts || s.current.as_ref().is_none_or(|x| x.kind != StepKind::Title) {
            return false;
        }
        let Some(p) = c.pgc_of(s, Domain::Vts, s.vts, pgcn) else { return false };
        if cell_n < 1 || cell_n > p.cells.len() as i64 {
            return false;
        }
        if pgcn != s.pgcn {
            s.pgcn = pgcn;
            s.regs.sprm[SPRM_TT_PGCN] = pgcn as u16;
        }
        s.cell_n = cell_n;
        let pgn = program_of(&p, cell_n);
        for (i, x) in c.ptt_list(s).iter().enumerate() {
            if x.pgcn == pgcn && x.pgn <= pgn {
                s.regs.sprm[SPRM_PTTN] = (i + 1) as u16;
            }
        }
        true
    }

    /// Highlights button `btn` without activating it.
    pub fn select_button(&mut self, btn: i64) -> Arc<Step> {
        let (c, s) = self.split();
        if (1..=36).contains(&btn) {
            s.regs.sprm[SPRM_HL_BTNN] = (btn as u16) << 10;
        }
        c.keep(s, "")
    }

    /// Handles the remote's TITLE / MENU (root) / etc. keys.
    pub fn menu_key(&mut self, kind: &str) -> Arc<Step> {
        let (c, s) = self.split();
        let Some(typ) = menu_type(kind) else { return c.keep(s, &format!("unknown menu {kind}")) };
        if s.current.is_some()
            && let Some(p) = c.cur_pgc(s)
            && (p.uops >> menu_uop(kind)) & 1 == 1
        {
            return c.keep(s, &format!("the disc does not allow the {kind} menu here"));
        }
        let mut j = Jump { op: JumpOp::CallSs, domain: Domain::Vtsm, menu: typ, ..Default::default() };
        if kind == "title" {
            j.domain = Domain::Vmgm;
        }
        if s.domain == Domain::Vts {
            c.save_resume(s, 0);
        }
        let mut a = c.enter_ss(s, &j);
        if a.t == Act::Stop && kind != "title" {
            // No VTS root menu: fall back to the title menu like most players.
            let j = Jump { op: JumpOp::CallSs, domain: Domain::Vmgm, menu: menu_type("title").unwrap_or(0), ..Default::default() };
            a = c.enter_ss(s, &j);
        }
        c.settle(s, a, false)
    }

    /// The remote's RETURN key: follow the PGC's go-up link, or resume the title when there is
    /// none.
    pub fn go_up(&mut self) -> Arc<Step> {
        {
            let (c, s) = self.split();
            if s.current.as_ref().is_some_and(|x| x.kind != StepKind::Stop)
                && let Some(p) = c.cur_pgc(s)
                && p.go_up_pgcn != 0
                && s.domain != Domain::Fp
            {
                return c.settle(s, pgc_a(s.domain, s.vts, p.go_up_pgcn), false);
            }
            if s.resume.is_none() {
                return c.keep(s, "");
            }
        }
        self.resume()
    }

    /// Starts the disc directly in one of its menus ("title" for the disc's title menu, or
    /// root/chapter/audio/subpicture/angle of title set `vts`). Discs that insist on running
    /// first-play before their menus fall back to a normal start.
    pub fn open_menu(&mut self, kind: &str, vts: i64) -> Arc<Step> {
        self.st = self.fresh();
        let Some(typ) = menu_type(kind) else { return self.start() };
        let st = {
            let (c, s) = self.split();
            let mut j = Jump { op: JumpOp::JumpSs, domain: Domain::Vtsm, menu: typ, vts, ..Default::default() };
            if kind == "title" || vts == 0 {
                j = Jump { op: JumpOp::JumpSs, domain: Domain::Vmgm, menu: typ, ..Default::default() };
            } else if let Some(t) = c.titles().iter().find(|t| t.vts == vts) {
                // The title set's menus belong to one of its titles: use the first.
                j.ttn = t.vts_title;
            }
            let a = c.enter_ss(s, &j);
            c.settle(s, a, false)
        };
        if st.kind == StepKind::Stop {
            return self.start();
        }
        st
    }

    /// Returns to the title that called the menu.
    pub fn resume(&mut self) -> Arc<Step> {
        let (c, s) = self.split();
        c.settle(s, Action { t: Act::Resume, ..Default::default() }, false)
    }

    /// Jumps straight to a title (and optional chapter).
    pub fn play_title(&mut self, ttn: i64, pttn: i64) -> Arc<Step> {
        let pttn = pttn.max(1);
        let snap = self.st.clone();
        let (c, s) = self.split();
        let a = c.play_title(s, ttn, pttn);
        let st = c.settle(s, a, false);
        if st.kind == StepKind::Title && st.title.as_ref().is_some_and(|t| t.ttn == ttn) {
            return st;
        }
        // Many discs guard their feature: its pre-commands bounce to a menu unless the disc's own
        // "Play movie" button set a flag first. The viewer asked for this title explicitly, so
        // enter it without the guard.
        self.st = snap;
        let (c, s) = self.split();
        let mut a = c.play_title(s, ttn, pttn);
        if a.t == Act::Pgc {
            a.no_pre = true;
        }
        c.settle(s, a, false)
    }

    /// Moves to the next chapter of the current title.
    pub fn next_chapter(&mut self) -> Arc<Step> {
        let (c, s) = self.split();
        if s.domain != Domain::Vts {
            return c.keep(s, "not in a title");
        }
        let len = c.ptt_list(s).len() as i64;
        let cur = s.regs.sprm[SPRM_PTTN] as i64;
        if cur >= len {
            return c.settle(s, post_a(), false);
        }
        let a = c.do_link(s, &Link { op: LinkOp::Pttn, n: cur + 1, button: 0 });
        c.settle(s, a, false)
    }

    /// Moves to the previous chapter of the current title.
    pub fn prev_chapter(&mut self) -> Arc<Step> {
        let (c, s) = self.split();
        if s.domain != Domain::Vts {
            return c.keep(s, "not in a title");
        }
        let cur = s.regs.sprm[SPRM_PTTN] as i64;
        let n = if cur <= 1 { 1 } else { cur - 1 };
        let a = c.do_link(s, &Link { op: LinkOp::Pttn, n, button: 0 });
        c.settle(s, a, false)
    }

    /// Handles SPRM9 expiry: jump to the PGC named in SPRM10.
    pub fn nav_timer_fired(&mut self) -> Arc<Step> {
        let (c, s) = self.split();
        let pgcn = s.regs.sprm[SPRM_NAV_PGCN] as i64;
        if pgcn == 0 {
            return c.keep(s, "");
        }
        let d = if s.domain == Domain::Fp { Domain::Vmgm } else { s.domain };
        c.settle(s, pgc_a(d, s.vts, pgcn), false)
    }

    /// Changes the viewer's audio stream.
    ///
    /// A stream the title set playing doesn't have (or a number no disc can have) is refused: it answers false
    /// and nothing changes. In a menu, any of the eight a disc may have is taken.
    pub fn set_audio(&mut self, stream: i64) -> bool {
        let have = self.playing_vts().map_or(8, |v| v.audio.len() as i64);
        if !(0..have.min(8)).contains(&stream) {
            return false;
        }
        self.st.regs.sprm[SPRM_AUDIO] = stream as u16;
        true
    }

    /// Changes the viewer's sub-picture stream and whether it shows.
    ///
    /// Turning subtitles off always works. A stream the title set playing doesn't have (or a number no disc
    /// can have) is refused: it answers false and nothing changes. In a menu, any of the 32 a disc may have
    /// is taken.
    pub fn set_subpicture(&mut self, stream: i64, on: bool) -> bool {
        if !on {
            self.st.regs.sprm[SPRM_SUBP] = 62;
            return true;
        }
        let have = self.playing_vts().map_or(32, |v| v.subp.len() as i64);
        if !(0..have.min(32)).contains(&stream) {
            return false;
        }
        self.st.regs.sprm[SPRM_SUBP] = stream as u16 | 0x40;
        true
    }

    /// The title set whose title is playing, if one is.
    fn playing_vts(&self) -> Option<&VTS> {
        let st = self.st.current.as_ref()?;
        if st.domain != Domain::Vts {
            return None;
        }
        self.disc.vts.get(&st.vts)
    }

    /// Changes the viewer's camera angle.
    pub fn set_angle(&mut self, a: i64) {
        self.st.regs.sprm[SPRM_ANGLE] = a as u16;
    }

    /// Advances timers; returns a new step if the nav timer fired.
    pub fn tick(&mut self, seconds: f64) -> Option<Arc<Step>> {
        // The navigation timer only runs during title playback; in menus discs use it as scratch
        // state, so firing there would jump unexpectedly.
        let fired = self.st.regs.tick(seconds);
        if fired && self.st.domain == Domain::Vts && self.st.current.as_ref().is_some_and(|c| c.kind != StepKind::Stop) {
            return Some(self.nav_timer_fired());
        }
        None
    }
}

#[cfg(test)]
#[path = "nav_tests.rs"]
mod tests;
