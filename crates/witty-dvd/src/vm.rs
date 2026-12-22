// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The DVD virtual machine: the register file, the decoder of the 8-byte commands and the
//! interpreter that runs a command list.

use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::ifo::PGC;

/// A function that gives a random number in [0, 1).
pub type RandFn = Arc<dyn Fn() -> f64 + Send + Sync>;

/// The default source of random numbers: a small xorshift generator seeded from the system.
fn default_rand() -> f64 {
    static STATE: AtomicU64 = AtomicU64::new(0);
    let mut x = STATE.load(Ordering::Relaxed);
    if x == 0 {
        use std::hash::{BuildHasher, Hasher};
        x = std::collections::hash_map::RandomState::new().build_hasher().finish() | 1;
    }
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    STATE.store(x, Ordering::Relaxed);
    (x >> 11) as f64 / (1u64 << 53) as f64
}

/// Register file of the DVD virtual machine.
#[derive(Clone)]
pub struct Registers {
    /// The sixteen general parameters.
    pub gprm: [u16; 16],
    /// GPRM counter mode (increments once per second).
    pub counter: [bool; 16],
    /// The system parameters.
    pub sprm: [u16; 24],
    /// The loosest parental level anything may set: the one the player was opened with, 15 for no limit.
    pub parental_limit: u16,
    /// The part of a second not yet counted by `tick`.
    pub clock_frac: f64,
    /// The source of random numbers for the Rnd command.
    pub rand: RandFn,
    /// When set, how many more commands and navigator hops may run: the title analysis dry-runs a
    /// disc's programs many times over, and a disc written to waste a player's time must not waste
    /// all of it. Clones of a register file share one fuel tank, as in Go (a shared pointer).
    pub fuel: Option<Arc<AtomicI64>>,
}

impl fmt::Debug for Registers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Registers")
            .field("gprm", &self.gprm)
            .field("counter", &self.counter)
            .field("sprm", &self.sprm)
            .finish_non_exhaustive()
    }
}

impl Registers {
    /// Takes n from the fuel and reports whether any is left.
    pub fn spend(&self, n: i64) -> bool {
        match &self.fuel {
            None => true,
            Some(f) => f.fetch_sub(n, Ordering::Relaxed) - n > 0,
        }
    }
}

/// SPRM index: menu language.
pub const SPRM_MENU_LANG: usize = 0;
/// SPRM index: audio stream number.
pub const SPRM_AUDIO: usize = 1;
/// SPRM index: sub-picture stream number.
pub const SPRM_SUBP: usize = 2;
/// SPRM index: angle number.
pub const SPRM_ANGLE: usize = 3;
/// SPRM index: title number.
pub const SPRM_TTN: usize = 4;
/// SPRM index: title number inside the title set.
pub const SPRM_VTS_TTN: usize = 5;
/// SPRM index: program chain number of the title.
pub const SPRM_TT_PGCN: usize = 6;
/// SPRM index: part of title (chapter) number.
pub const SPRM_PTTN: usize = 7;
/// SPRM index: highlighted button number.
pub const SPRM_HL_BTNN: usize = 8;
/// SPRM index: navigation timer.
pub const SPRM_NAV_TIMER: usize = 9;
/// SPRM index: program chain to jump to when the navigation timer expires.
pub const SPRM_NAV_PGCN: usize = 10;
/// SPRM index: audio mixing mode for karaoke.
pub const SPRM_AUDIO_MIX: usize = 11;
/// SPRM index: country code.
pub const SPRM_COUNTRY: usize = 12;
/// SPRM index: parental level.
pub const SPRM_PARENTAL: usize = 13;
/// SPRM index: video preferences.
pub const SPRM_VIDEO_MODE: usize = 14;
/// SPRM index: audio capabilities of the player.
pub const SPRM_AUDIO_CAP: usize = 15;
/// SPRM index: preferred audio language.
pub const SPRM_AUDIO_LANG: usize = 16;
/// SPRM index: preferred audio language extension.
pub const SPRM_AUDIO_EXT: usize = 17;
/// SPRM index: preferred sub-picture language.
pub const SPRM_SUBP_LANG: usize = 18;
/// SPRM index: preferred sub-picture language extension.
pub const SPRM_SUBP_EXT: usize = 19;
/// SPRM index: region mask.
pub const SPRM_REGION: usize = 20;

/// Two letters as a 16-bit code, or 0xffff when the text is not two bytes long.
pub fn code2(s: &str) -> u16 {
    let b = s.as_bytes();
    if b.len() != 2 {
        return 0xffff;
    }
    (b[0] as u16) << 8 | b[1] as u16
}

/// RegisterOptions seeds player preferences.
#[derive(Clone, Default)]
pub struct RegisterOptions {
    /// Menu language (two letters).
    pub menu_language: String,
    /// Audio language (two letters).
    pub audio_language: String,
    /// Subtitle language (two letters).
    pub subtitle_language: String,
    /// Region, 1-8.
    pub region: i64,
    /// Parental level, 1-8; 0 = no limit.
    pub parental: i64,
    /// Country, two letters; "" = US.
    pub country: String,
    /// Initial camera angle (0 = 1).
    pub angle: i64,
    /// The source of random numbers (None = the default one).
    pub rand: Option<RandFn>,
}

impl Registers {
    /// Builds a register file with spec defaults.
    pub fn new(o: &RegisterOptions) -> Registers {
        let rand: RandFn = o.rand.clone().unwrap_or_else(|| Arc::new(default_rand));
        let mut r = Registers { gprm: [0; 16], counter: [false; 16], sprm: [0; 24], parental_limit: 15, clock_frac: 0.0, rand, fuel: None };
        r.sprm[SPRM_MENU_LANG] = code2("en");
        r.sprm[SPRM_AUDIO] = 15;
        r.sprm[SPRM_SUBP] = 62;
        r.sprm[SPRM_ANGLE] = 1;
        if o.angle > 1 && o.angle <= 9 {
            r.sprm[SPRM_ANGLE] = o.angle as u16;
        }
        r.sprm[SPRM_TTN] = 1;
        r.sprm[SPRM_VTS_TTN] = 1;
        r.sprm[SPRM_PTTN] = 1;
        r.sprm[SPRM_HL_BTNN] = 1 << 10;
        r.sprm[SPRM_COUNTRY] = code2("US");
        r.sprm[SPRM_PARENTAL] = 15;
        // 16:9 display, normal mode: players show the whole anamorphic frame,
        // which is also what the button group and sub-picture choice assume.
        r.sprm[SPRM_VIDEO_MODE] = 3 << 10;
        r.sprm[SPRM_AUDIO_CAP] = (1 << 14) | (1 << 12) | (1 << 11);
        r.sprm[SPRM_AUDIO_LANG] = 0xffff;
        r.sprm[SPRM_SUBP_LANG] = 0xffff;
        r.sprm[SPRM_REGION] = 1;
        if !o.menu_language.is_empty() {
            r.sprm[SPRM_MENU_LANG] = code2(&o.menu_language);
        }
        if !o.audio_language.is_empty() {
            r.sprm[SPRM_AUDIO_LANG] = code2(&o.audio_language);
        }
        if !o.subtitle_language.is_empty() {
            r.sprm[SPRM_SUBP_LANG] = code2(&o.subtitle_language);
        }
        if o.region >= 1 && o.region <= 8 {
            r.sprm[SPRM_REGION] = 1 << (o.region - 1);
        }
        if o.parental >= 1 && o.parental <= 8 {
            r.sprm[SPRM_PARENTAL] = o.parental as u16;
            r.parental_limit = o.parental as u16;
        }
        if o.country.len() == 2 {
            r.sprm[SPRM_COUNTRY] = code2(&o.country.to_uppercase());
        }
        r
    }

    /// Whether the limit the player was opened with allows this parental level. Anything but 1 to 8 means no limit.
    pub fn allows_parental(&self, level: i64) -> bool {
        self.parental_limit > 8 || (1..=i64::from(self.parental_limit)).contains(&level)
    }

    /// Sets the parental level, unless it is looser than the limit. Says whether it did.
    pub fn set_parental(&mut self, level: i64) -> bool {
        let may = self.allows_parental(level);
        if may {
            self.sprm[SPRM_PARENTAL] = level as u16;
        }
        may
    }

    /// Advances the wall clock: counter GPRMs increment, the navigation timer
    /// counts down. Returns true when the nav timer just expired.
    pub fn tick(&mut self, seconds: f64) -> bool {
        let seconds = if seconds < 0.0 { 0.0 } else { seconds };
        let total = self.clock_frac + seconds;
        let whole = total as i64;
        self.clock_frac = total - whole as f64;
        if whole == 0 {
            return false;
        }
        for i in 0..self.gprm.len() {
            if self.counter[i] {
                self.gprm[i] = ((self.gprm[i] as i64 + whole) % 65536) as u16;
            }
        }
        let before = self.sprm[SPRM_NAV_TIMER];
        if before > 0 {
            if before as i64 <= whole {
                self.sprm[SPRM_NAV_TIMER] = 0;
            } else {
                self.sprm[SPRM_NAV_TIMER] = before - whole as u16;
            }
        }
        before > 0 && self.sprm[SPRM_NAV_TIMER] == 0
    }

    /// The value of an operand: an immediate, a GPRM or an SPRM (0 for a register that doesn't exist).
    pub fn read(&self, o: &Operand) -> u16 {
        if !o.is_reg {
            return o.val;
        }
        if (0..16).contains(&o.reg) {
            return self.gprm[o.reg as usize];
        }
        if o.reg >= 0x80 && o.reg < 0x80 + 24 {
            return self.sprm[(o.reg - 0x80) as usize];
        }
        0
    }
}

// ---------------------------------------------------------------------------
// Instruction decoding
// ---------------------------------------------------------------------------

/// Command is one 8-byte VM instruction (a newtype around the bytes, so it can be a map key).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Command(pub [u8; 8]);

/// An operand of an instruction: an immediate value or a register.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Operand {
    /// True when the operand names a register.
    pub is_reg: bool,
    /// The register: 0-15 are GPRMs, 0x80-0x97 are SPRMs; -1 means "not given".
    pub reg: i32,
    /// The immediate value.
    pub val: u16,
}

/// An operand that names a register.
pub fn reg_op(r: u8) -> Operand {
    Operand { is_reg: true, reg: r as i32, val: 0 }
}

/// An operand that holds an immediate value.
pub fn val_op(v: u16) -> Operand {
    Operand { is_reg: false, reg: 0, val: v }
}

impl fmt::Display for Operand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if !self.is_reg {
            return write!(f, "{}", self.val);
        }
        if self.reg < 16 {
            return write!(f, "g{}", self.reg);
        }
        write!(f, "s{}", self.reg - 0x80)
    }
}

/// Says the register of an operand exists.
pub fn valid_reg(o: &Operand) -> bool {
    !o.is_reg || o.reg < 16 || (o.reg >= 0x80 && o.reg < 0x80 + 24)
}

/// LinkOp enumerates link commands.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum LinkOp {
    /// No link.
    #[default]
    None,
    /// LinkTopCell.
    TopCell,
    /// LinkNextCell.
    NextCell,
    /// LinkPrevCell.
    PrevCell,
    /// LinkTopPG.
    TopPg,
    /// LinkNextPG.
    NextPg,
    /// LinkPrevPG.
    PrevPg,
    /// LinkTopPGC.
    TopPgc,
    /// LinkNextPGC.
    NextPgc,
    /// LinkPrevPGC.
    PrevPgc,
    /// LinkGoUpPGC.
    GoUpPgc,
    /// LinkTailPGC.
    TailPgc,
    /// Resume (RSM).
    Rsm,
    /// LinkPGCN.
    Pgcn,
    /// LinkPTTN.
    Pttn,
    /// LinkPGN.
    Pgn,
    /// LinkCN.
    Cn,
}

impl LinkOp {
    /// The name the command is shown with ("" for `None`).
    pub fn name(self) -> &'static str {
        match self {
            LinkOp::None => "",
            LinkOp::TopCell => "LinkTopCell",
            LinkOp::NextCell => "LinkNextCell",
            LinkOp::PrevCell => "LinkPrevCell",
            LinkOp::TopPg => "LinkTopPG",
            LinkOp::NextPg => "LinkNextPG",
            LinkOp::PrevPg => "LinkPrevPG",
            LinkOp::TopPgc => "LinkTopPGC",
            LinkOp::NextPgc => "LinkNextPGC",
            LinkOp::PrevPgc => "LinkPrevPGC",
            LinkOp::GoUpPgc => "LinkGoUpPGC",
            LinkOp::TailPgc => "LinkTailPGC",
            LinkOp::Rsm => "RSM",
            LinkOp::Pgcn => "LinkPGCN",
            LinkOp::Pttn => "LinkPTTN",
            LinkOp::Pgn => "LinkPGN",
            LinkOp::Cn => "LinkCN",
        }
    }
}

/// The link subset code of a command as a link, or None for a code that is invalid.
fn link_subset(code: i64) -> Option<LinkOp> {
    Some(match code {
        0 => LinkOp::None,
        1 => LinkOp::TopCell,
        2 => LinkOp::NextCell,
        3 => LinkOp::PrevCell,
        5 => LinkOp::TopPg,
        6 => LinkOp::NextPg,
        7 => LinkOp::PrevPg,
        9 => LinkOp::TopPgc,
        10 => LinkOp::NextPgc,
        11 => LinkOp::PrevPgc,
        12 => LinkOp::GoUpPgc,
        13 => LinkOp::TailPgc,
        16 => LinkOp::Rsm,
        _ => return None,
    })
}

/// Link is a decoded link target.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Link {
    /// What kind of link.
    pub op: LinkOp,
    /// PGCN / PTTN / PGN / CN.
    pub n: i64,
    /// Button to highlight (0 = unchanged).
    pub button: i64,
}

/// JumpOp enumerates jump/call commands.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum JumpOp {
    /// No jump.
    #[default]
    None,
    /// Exit.
    Exit,
    /// JumpTT.
    JumpTt,
    /// JumpVTS_TT.
    JumpVtsTt,
    /// JumpVTS_PTT.
    JumpVtsPtt,
    /// JumpSS.
    JumpSs,
    /// CallSS.
    CallSs,
}

/// Domain of playback.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Domain {
    /// First play.
    #[default]
    Fp,
    /// Video manager menus.
    Vmgm,
    /// Title set menus.
    Vtsm,
    /// Title set titles.
    Vts,
}

impl fmt::Display for Domain {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Domain::Fp => "fp",
            Domain::Vmgm => "vmgm",
            Domain::Vtsm => "vtsm",
            Domain::Vts => "vts",
        })
    }
}

/// Jump is a decoded jump/call target.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Jump {
    /// What kind of jump.
    pub op: JumpOp,
    /// Title number.
    pub ttn: i64,
    /// Chapter number.
    pub pttn: i64,
    /// The domain to go to.
    pub domain: Domain,
    /// Menu type for JumpSS/CallSS.
    pub menu: i64,
    /// Title set number.
    pub vts: i64,
    /// Program chain number (when `has_pgcn`).
    pub pgcn: i64,
    /// Says `pgcn` is meant.
    pub has_pgcn: bool,
    /// The cell to resume at (CallSS).
    pub rsm_cell: i64,
}

/// The operation of a Set command.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SetOp {
    /// No set.
    #[default]
    None,
    /// `=`
    Mov,
    /// `<->`
    Swp,
    /// `+=`
    Add,
    /// `-=`
    Sub,
    /// `*=`
    Mul,
    /// `/=`
    Div,
    /// `%=`
    Mod,
    /// `=rnd`
    Rnd,
    /// `&=`
    And,
    /// `|=`
    Or,
    /// `^=`
    Xor,
}

impl SetOp {
    fn from_code(c: u8) -> SetOp {
        match c {
            1 => SetOp::Mov,
            2 => SetOp::Swp,
            3 => SetOp::Add,
            4 => SetOp::Sub,
            5 => SetOp::Mul,
            6 => SetOp::Div,
            7 => SetOp::Mod,
            8 => SetOp::Rnd,
            9 => SetOp::And,
            10 => SetOp::Or,
            11 => SetOp::Xor,
            _ => SetOp::None,
        }
    }

    fn text(self) -> &'static str {
        match self {
            SetOp::None => "",
            SetOp::Mov => "=",
            SetOp::Swp => "<->",
            SetOp::Add => "+=",
            SetOp::Sub => "-=",
            SetOp::Mul => "*=",
            SetOp::Div => "/=",
            SetOp::Mod => "%=",
            SetOp::Rnd => "=rnd",
            SetOp::And => "&=",
            SetOp::Or => "|=",
            SetOp::Xor => "^=",
        }
    }
}

/// The operation of a compare.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CmpOp {
    /// No compare.
    #[default]
    None,
    /// `&`
    Bc,
    /// `==`
    Eq,
    /// `!=`
    Ne,
    /// `>=`
    Ge,
    /// `>`
    Gt,
    /// `<=`
    Le,
    /// `<`
    Lt,
}

impl CmpOp {
    fn from_code(c: u8) -> CmpOp {
        match c {
            1 => CmpOp::Bc,
            2 => CmpOp::Eq,
            3 => CmpOp::Ne,
            4 => CmpOp::Ge,
            5 => CmpOp::Gt,
            6 => CmpOp::Le,
            7 => CmpOp::Lt,
            _ => CmpOp::None,
        }
    }

    fn text(self) -> &'static str {
        match self {
            CmpOp::None => "",
            CmpOp::Bc => "&",
            CmpOp::Eq => "==",
            CmpOp::Ne => "!=",
            CmpOp::Ge => ">=",
            CmpOp::Gt => ">",
            CmpOp::Le => "<=",
            CmpOp::Lt => "<",
        }
    }
}

/// The operation of a SetSystem command.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SysOp {
    /// No system command.
    #[default]
    None,
    /// SetSTN.
    SetStn,
    /// SetNVTMR.
    SetNvtmr,
    /// SetGPRMMD.
    SetGprmmd,
    /// SetAMXMD.
    SetAmxmd,
    /// SetHL_BTNN.
    SetHlBtnn,
}

/// The special operation of a command of type 0.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SpecialOp {
    /// None.
    #[default]
    None,
    /// NOP.
    Nop,
    /// Goto.
    Goto,
    /// Break.
    Break,
    /// SetTmpPML.
    SetTmpPml,
}

/// How compare, set and link interact (command types 4-6).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum When {
    /// The compare gates everything.
    #[default]
    All,
    /// Set always; the compare gates the link.
    Link,
    /// The compare gates set and link.
    SetAndLink,
    /// The compare gates set; the link is always made.
    Set,
}

/// Instr is a decoded VM instruction.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Instr {
    /// The command as it is on the disc.
    pub raw: Command,
    /// The command type (the top three bits).
    pub typ: i64,
    /// Why the command is invalid ("" when it is valid).
    pub invalid: String,
    /// The compare operation.
    pub cmp: CmpOp,
    /// Left side of the compare.
    pub cmp_a: Operand,
    /// Right side of the compare.
    pub cmp_b: Operand,
    /// How compare, set and link interact.
    pub when: When,
    /// The set operation.
    pub set: SetOp,
    /// The GPRM the set writes.
    pub set_d: i64,
    /// The source of the set.
    pub set_s: Operand,
    /// The system operation.
    pub sys: SysOp,
    /// Audio / source operand of the system operation.
    pub sys_a: Operand,
    /// Sub-picture operand of the system operation.
    pub sys_b: Operand,
    /// Angle operand of the system operation.
    pub sys_c: Operand,
    /// PGC number / destination register of the system operation.
    pub sys_n: i64,
    /// Counter mode of SetGPRMMD.
    pub sys_ct: bool,
    /// The special operation.
    pub sp: SpecialOp,
    /// The level of SetTmpPML.
    pub sp_lvl: i64,
    /// The line to go to.
    pub sp_lin: i64,
    /// The link, if the command has one.
    pub link: Option<Link>,
    /// The jump, if the command has one.
    pub jump: Option<Jump>,
}

fn bad(mut inn: Instr, why: String) -> Instr {
    inn.invalid = why;
    inn
}

/// Decodes one 8-byte command.
pub fn decode(c: Command) -> Instr {
    let b = &c.0;
    let mut inn = Instr { raw: c, typ: (b[0] >> 5) as i64, ..Default::default() };
    let u16_at = |i: usize| (b[i] as u16) << 8 | b[i + 1] as u16;
    let direct = (b[0] >> 4) & 1 == 1;
    let set_field = b[0] & 0x0f;
    let cmp_direct = b[1] >> 7 == 1;
    let cop = CmpOp::from_code((b[1] >> 4) & 7);
    let cmd4 = (b[1] & 0x0f) as i64;
    let cmp_b = |reg_idx: usize, val_idx: usize| -> Operand { if cmp_direct { val_op(u16_at(val_idx)) } else { reg_op(b[reg_idx]) } };

    let link_of = |cmd: i64| -> Result<Option<Link>, String> {
        let button = (b[6] >> 2) as i64;
        match cmd {
            1 => {
                let code = (b[7] & 0x1f) as i64;
                let Some(op) = link_subset(code) else {
                    return Err(format!("link subset {:#x} invalid", code));
                };
                if op == LinkOp::None {
                    return Ok(None);
                }
                Ok(Some(Link { op, n: 0, button }))
            }
            4 => Ok(Some(Link { op: LinkOp::Pgcn, n: (u16_at(6) & 0x7fff) as i64, button: 0 })),
            5 => Ok(Some(Link { op: LinkOp::Pttn, n: ((b[6] & 3) as i64) << 8 | b[7] as i64, button })),
            6 => Ok(Some(Link { op: LinkOp::Pgn, n: (b[7] & 0x7f) as i64, button })),
            7 => Ok(Some(Link { op: LinkOp::Cn, n: b[7] as i64, button })),
            _ => Err(format!("link command {} invalid", cmd)),
        }
    };
    let jump_of = |cmd: i64| -> Result<Option<Jump>, String> {
        let sel = b[5] >> 6;
        let menu = (b[5] & 0x0f) as i64;
        // Title, program and PGC numbers are 7 and 15 bits wide; the top bit is
        // reserved and some discs leave junk in it.
        let pgcn = (u16_at(2) & 0x7fff) as i64;
        let ttn = (b[5] & 0x7f) as i64;
        match cmd {
            1 => Ok(Some(Jump { op: JumpOp::Exit, ..Default::default() })),
            2 => Ok(Some(Jump { op: JumpOp::JumpTt, ttn, ..Default::default() })),
            3 => Ok(Some(Jump { op: JumpOp::JumpVtsTt, ttn, ..Default::default() })),
            5 => Ok(Some(Jump { op: JumpOp::JumpVtsPtt, ttn, pttn: ((b[2] & 3) as i64) << 8 | b[3] as i64, ..Default::default() })),
            6 | 8 => {
                let mut j = Jump { op: JumpOp::JumpSs, ..Default::default() };
                if cmd == 8 {
                    j.op = JumpOp::CallSs;
                    j.rsm_cell = b[4] as i64;
                }
                match sel {
                    0 => j.domain = Domain::Fp,
                    1 => {
                        j.domain = Domain::Vmgm;
                        j.menu = menu;
                    }
                    2 => {
                        j.domain = Domain::Vtsm;
                        j.menu = menu;
                        if cmd == 6 {
                            j.vts = b[4] as i64;
                            j.ttn = (b[3] & 0x7f) as i64;
                        }
                    }
                    _ => {
                        j.domain = Domain::Vmgm;
                        j.pgcn = pgcn;
                        j.has_pgcn = true;
                    }
                }
                Ok(Some(j))
            }
            _ => Err(format!("jump command {} invalid", cmd)),
        }
    };

    match inn.typ {
        0 => {
            if cmd4 > 3 {
                return bad(inn, "special command invalid".into());
            }
            if cop != CmpOp::None {
                inn.cmp = cop;
                inn.cmp_a = reg_op(b[3]);
                inn.cmp_b = cmp_b(5, 4);
            }
            inn.sp = match cmd4 + 1 {
                1 => SpecialOp::Nop,
                2 => SpecialOp::Goto,
                3 => SpecialOp::Break,
                _ => SpecialOp::SetTmpPml,
            };
            inn.sp_lvl = (b[6] & 0x0f) as i64;
            inn.sp_lin = b[7] as i64;
        }
        1 if !direct => {
            if cop != CmpOp::None {
                inn.cmp = cop;
                inn.cmp_a = reg_op(b[3]);
                inn.cmp_b = cmp_b(5, 4);
            }
            if cmd4 != 0 {
                match link_of(cmd4) {
                    Ok(l) => inn.link = l,
                    Err(why) => return bad(inn, why),
                }
            }
        }
        1 => {
            if cop != CmpOp::None {
                inn.cmp = cop;
                inn.cmp_a = reg_op(b[6]);
                inn.cmp_b = reg_op(b[7]);
            }
            if cmd4 != 0 {
                match jump_of(cmd4) {
                    Ok(j) => inn.jump = j,
                    Err(why) => return bad(inn, why),
                }
            }
        }
        2 | 3 => {
            if cop != CmpOp::None && cmd4 != 0 {
                return bad(inn, "compare and link together are illegal".into());
            }
            if cop == CmpOp::None && cmd4 != 0 {
                match link_of(cmd4) {
                    Ok(l) => inn.link = l,
                    Err(why) => return bad(inn, why),
                }
            }
            if inn.typ == 2 {
                if cop != CmpOp::None {
                    inn.cmp = cop;
                    inn.cmp_a = reg_op(b[6]);
                    inn.cmp_b = reg_op(b[7]);
                }
                let pick = |x: u8| -> Option<Operand> {
                    if x & 0x80 == 0 {
                        return None;
                    }
                    if direct {
                        return Some(val_op((x & 0x7f) as u16));
                    }
                    Some(reg_op(x & 0x0f))
                };
                let src = |hi: usize, lo: usize| -> Operand { if direct { val_op(u16_at(hi)) } else { reg_op(b[lo] & 0x0f) } };
                let none = Operand { is_reg: true, reg: -1, val: 0 };
                match set_field {
                    0 => {}
                    1 => {
                        inn.sys = SysOp::SetStn;
                        inn.sys_a = pick(b[3]).unwrap_or(none);
                        inn.sys_b = pick(b[4]).unwrap_or(none);
                        inn.sys_c = pick(b[5]).unwrap_or(none);
                    }
                    2 => {
                        inn.sys = SysOp::SetNvtmr;
                        inn.sys_n = u16_at(4) as i64;
                        inn.sys_a = if direct { val_op(u16_at(2)) } else { reg_op(b[3]) };
                    }
                    3 => {
                        inn.sys = SysOp::SetGprmmd;
                        inn.sys_n = (b[5] & 0x0f) as i64;
                        inn.sys_ct = b[5] & 0x80 != 0;
                        inn.sys_a = if direct { val_op(u16_at(2)) } else { reg_op(b[3]) };
                    }
                    4 => {
                        inn.sys = SysOp::SetAmxmd;
                        inn.sys_a = src(4, 5);
                    }
                    6 => {
                        inn.sys = SysOp::SetHlBtnn;
                        inn.sys_a = src(4, 5);
                    }
                    _ => return bad(inn, "SetSystem operation invalid".into()),
                }
            } else {
                if set_field > 11 {
                    return bad(inn, "set operation invalid".into());
                }
                if cop != CmpOp::None {
                    inn.cmp = cop;
                    inn.cmp_a = reg_op(b[2]);
                    inn.cmp_b = cmp_b(7, 6);
                }
                if set_field != 0 {
                    inn.set = SetOp::from_code(set_field);
                    inn.set_d = (b[3] & 0x0f) as i64;
                    inn.set_s = if direct { val_op(u16_at(4)) } else { reg_op(b[5]) };
                }
            }
        }
        4..=6 => {
            if set_field > 11 {
                return bad(inn, "set operation invalid".into());
            }
            if inn.typ != 4 && direct && cmp_direct {
                return bad(inn, "immediate set with immediate compare is illegal".into());
            }
            let dst = (b[1] & 0x0f) as i64;
            match link_of(1) {
                Ok(l) => inn.link = l,
                Err(why) => return bad(inn, why),
            }
            if inn.typ == 4 {
                if set_field != 0 {
                    inn.set = SetOp::from_code(set_field);
                    inn.set_d = dst;
                    inn.set_s = if direct { val_op(u16_at(2)) } else { reg_op(b[3]) };
                }
                if cop != CmpOp::None {
                    inn.cmp = cop;
                    inn.cmp_a = reg_op(dst as u8);
                    inn.cmp_b = cmp_b(5, 4);
                }
                inn.when = When::Link;
            } else {
                if set_field != 0 {
                    inn.set = SetOp::from_code(set_field);
                    inn.set_d = dst;
                    inn.set_s = if direct { val_op(u16_at(2)) } else { reg_op(b[2]) };
                }
                if cop != CmpOp::None {
                    let a = if direct { b[4] } else { b[3] };
                    inn.cmp = cop;
                    inn.cmp_a = reg_op(a);
                    inn.cmp_b = cmp_b(5, 4);
                }
                inn.when = if inn.typ == 5 { When::SetAndLink } else { When::Set };
            }
        }
        _ => return bad(inn, "command type 7 unknown".into()),
    }
    for o in [inn.cmp_a, inn.cmp_b, inn.set_s, inn.sys_a, inn.sys_b, inn.sys_c] {
        if o.is_reg && o.reg >= 0 && !valid_reg(&o) {
            let why = format!("register {:#x} does not exist", o.reg);
            return bad(inn, why);
        }
    }
    inn
}

impl fmt::Display for Instr {
    /// A human readable form (for diagnostics).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if !self.invalid.is_empty() {
            return write!(f, "invalid: {}", self.invalid);
        }
        let mut parts: Vec<String> = Vec::new();
        let mut cond = String::new();
        if self.cmp != CmpOp::None {
            cond = format!("if ({} {} {}) ", self.cmp_a, self.cmp.text(), self.cmp_b);
        }
        match self.sp {
            SpecialOp::Nop => parts.push("NOP".into()),
            SpecialOp::Goto => parts.push(format!("Goto {}", self.sp_lin)),
            SpecialOp::Break => parts.push("Break".into()),
            SpecialOp::SetTmpPml => parts.push(format!("SetTmpPML {}, {}", self.sp_lvl, self.sp_lin)),
            SpecialOp::None => {}
        }
        if self.set != SetOp::None {
            parts.push(format!("g{} {} {}", self.set_d, self.set.text(), self.set_s));
        }
        match self.sys {
            SysOp::SetStn => {
                let mut s = String::from("SetSTN");
                if self.sys_a.reg != -1 {
                    s += &format!(" audio={}", self.sys_a);
                }
                if self.sys_b.reg != -1 {
                    s += &format!(" subp={}", self.sys_b);
                }
                if self.sys_c.reg != -1 {
                    s += &format!(" angle={}", self.sys_c);
                }
                parts.push(s);
            }
            SysOp::SetNvtmr => parts.push(format!("SetNVTMR {} pgc {}", self.sys_a, self.sys_n)),
            SysOp::SetGprmmd => {
                let mode = if self.sys_ct { "counter" } else { "register" };
                parts.push(format!("SetGPRMMD g{} = {} ({})", self.sys_n, self.sys_a, mode));
            }
            SysOp::SetAmxmd => parts.push(format!("SetAMXMD {}", self.sys_a)),
            SysOp::SetHlBtnn => parts.push(format!("SetHL_BTNN {}", self.sys_a)),
            SysOp::None => {}
        }
        if let Some(j) = &self.jump {
            parts.push(j.to_string());
        }
        if let Some(l) = &self.link {
            parts.push(l.to_string());
        }
        if parts.is_empty() {
            parts.push("NOP".into());
        }
        write!(f, "{}{}", cond, parts.join("; "))
    }
}

impl fmt::Display for Link {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.op.name())?;
        if self.op >= LinkOp::Pgcn {
            write!(f, " {}", self.n)?;
        }
        if self.button != 0 {
            write!(f, " (button {})", self.button)?;
        }
        Ok(())
    }
}

fn menu_name(menu: i64) -> &'static str {
    match menu {
        2 => "title",
        3 => "root",
        4 => "subpicture",
        5 => "audio",
        6 => "angle",
        7 => "chapter",
        _ => "",
    }
}

impl fmt::Display for Jump {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let place = || -> String {
            if self.domain == Domain::Fp {
                "FP".into()
            } else if self.has_pgcn {
                format!("VMGM pgc {}", self.pgcn)
            } else if self.domain == Domain::Vtsm {
                let mut s = String::from("VTSM");
                if self.vts != 0 {
                    s += &format!(" vts {} title {}", self.vts, self.ttn);
                }
                s + " menu " + menu_name(self.menu)
            } else {
                format!("VMGM menu {}", menu_name(self.menu))
            }
        };
        match self.op {
            JumpOp::Exit => f.write_str("Exit"),
            JumpOp::JumpTt => write!(f, "JumpTT {}", self.ttn),
            JumpOp::JumpVtsTt => write!(f, "JumpVTS_TT {}", self.ttn),
            JumpOp::JumpVtsPtt => write!(f, "JumpVTS_PTT {} chapter {}", self.ttn, self.pttn),
            JumpOp::JumpSs => write!(f, "JumpSS {}", place()),
            _ => {
                write!(f, "CallSS {}", place())?;
                if self.rsm_cell != 0 {
                    write!(f, " (resume cell {})", self.rsm_cell)?;
                }
                Ok(())
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Execution
// ---------------------------------------------------------------------------

/// ResultKind says how a command list ended.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ResultKind {
    /// Ran off the end.
    #[default]
    End,
    /// Break.
    Break,
    /// Exit.
    Exit,
    /// A link.
    Link,
    /// A jump or call.
    Jump,
    /// Invalid command / runaway.
    Stop,
}

/// RunResult is the result of running a command list (Go's `Result`; renamed so that it does not
/// shadow `std::result::Result` when the crate root is glob-imported).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunResult {
    /// How the list ended.
    pub kind: ResultKind,
    /// The link, for `ResultKind::Link`.
    pub link: Option<Link>,
    /// The jump, for `ResultKind::Jump`.
    pub jump: Option<Jump>,
    /// Why the run stopped.
    pub reason: String,
    /// How many commands ran.
    pub steps: i64,
}

/// What the interpreter does after one instruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepKind {
    /// Go on with the next command.
    Next,
    /// Go to a line.
    Goto,
    /// Break.
    Break,
    /// Exit.
    Exit,
    /// A link was made.
    Link,
    /// A jump was made.
    Jump,
}

/// Applies a compare operation (true for no operation).
pub fn compare(op: CmpOp, a: u16, b: u16) -> bool {
    match op {
        CmpOp::Bc => a & b != 0,
        CmpOp::Eq => a == b,
        CmpOp::Ne => a != b,
        CmpOp::Ge => a >= b,
        CmpOp::Gt => a > b,
        CmpOp::Le => a <= b,
        CmpOp::Lt => a < b,
        CmpOp::None => true,
    }
}

/// Clamps a number to the range of a 16-bit register.
pub fn clamp16(v: i64) -> u16 {
    v.clamp(0, 65535) as u16
}

impl Registers {
    fn do_set(&mut self, inn: &Instr) {
        let d = self.gprm[inn.set_d as usize];
        let s = self.read(&inn.set_s);
        let v: u16 = match inn.set {
            SetOp::Mov => s,
            SetOp::Swp => {
                self.gprm[inn.set_d as usize] = s;
                if inn.set_s.is_reg && inn.set_s.reg >= 0 && inn.set_s.reg < 16 {
                    self.gprm[inn.set_s.reg as usize] = d;
                }
                return;
            }
            SetOp::Add => clamp16(d as i64 + s as i64),
            SetOp::Sub => clamp16(d as i64 - s as i64),
            SetOp::Mul => clamp16(d as i64 * s as i64),
            SetOp::Div => d.checked_div(s).unwrap_or(65535),
            SetOp::Mod => d.checked_rem(s).unwrap_or(0),
            SetOp::Rnd => {
                if s == 0 {
                    0
                } else {
                    let mut n = ((self.rand)() * s as f64) as i64 + 1;
                    if n > s as i64 {
                        n = s as i64;
                    }
                    n as u16
                }
            }
            SetOp::And => d & s,
            SetOp::Or => d | s,
            SetOp::Xor => d ^ s,
            SetOp::None => 0,
        };
        self.gprm[inn.set_d as usize] = v;
    }

    fn set_sprm(&mut self, i: usize, v: u16) {
        self.sprm[i] = v;
    }

    fn do_system(&mut self, inn: &Instr) {
        match inn.sys {
            SysOp::SetStn => {
                if inn.sys_a.reg != -1 {
                    let v = self.read(&inn.sys_a);
                    self.set_sprm(SPRM_AUDIO, v);
                }
                if inn.sys_b.reg != -1 {
                    let v = self.read(&inn.sys_b);
                    self.set_sprm(SPRM_SUBP, v);
                }
                if inn.sys_c.reg != -1 {
                    let v = self.read(&inn.sys_c);
                    self.set_sprm(SPRM_ANGLE, v);
                }
            }
            SysOp::SetNvtmr => {
                let v = self.read(&inn.sys_a);
                self.set_sprm(SPRM_NAV_TIMER, v);
                self.set_sprm(SPRM_NAV_PGCN, inn.sys_n as u16);
            }
            SysOp::SetGprmmd => {
                let v = self.read(&inn.sys_a);
                self.gprm[inn.sys_n as usize] = v;
                self.counter[inn.sys_n as usize] = inn.sys_ct;
            }
            SysOp::SetAmxmd => {
                let v = self.read(&inn.sys_a);
                self.set_sprm(SPRM_AUDIO_MIX, v);
            }
            SysOp::SetHlBtnn => {
                let v = self.read(&inn.sys_a);
                self.set_sprm(SPRM_HL_BTNN, v);
            }
            SysOp::None => {}
        }
    }

    /// Says the compare of an instruction holds (or there is none).
    fn cond(&self, inn: &Instr) -> bool {
        inn.cmp == CmpOp::None || compare(inn.cmp, self.read(&inn.cmp_a), self.read(&inn.cmp_b))
    }

    /// Runs one instruction.
    pub fn exec(&mut self, inn: &Instr, res: &mut RunResult) -> (StepKind, i64) {
        let link: Option<Link> = match inn.when {
            When::Link => {
                if inn.set != SetOp::None {
                    self.do_set(inn);
                }
                if self.cond(inn) { inn.link } else { None }
            }
            When::SetAndLink => {
                if !self.cond(inn) {
                    return (StepKind::Next, 0);
                }
                if inn.set != SetOp::None {
                    self.do_set(inn);
                }
                inn.link
            }
            When::Set => {
                if self.cond(inn) && inn.set != SetOp::None {
                    self.do_set(inn);
                }
                inn.link
            }
            When::All => {
                if !self.cond(inn) {
                    return (StepKind::Next, 0);
                }
                if inn.set != SetOp::None {
                    self.do_set(inn);
                }
                if inn.sys != SysOp::None {
                    self.do_system(inn);
                }
                match inn.sp {
                    SpecialOp::Goto => return (StepKind::Goto, inn.sp_lin),
                    SpecialOp::Break => return (StepKind::Break, 0),
                    SpecialOp::SetTmpPml => {
                        // A player asks its owner before a disc loosens the level. Here the limit is the answer:
                        // refused, the disc goes on with the next command.
                        if !self.set_parental(inn.sp_lvl) {
                            return (StepKind::Next, 0);
                        }
                        return (StepKind::Goto, inn.sp_lin);
                    }
                    _ => {}
                }
                if let Some(j) = inn.jump {
                    if j.op == JumpOp::Exit {
                        return (StepKind::Exit, 0);
                    }
                    res.jump = Some(j);
                    return (StepKind::Jump, 0);
                }
                inn.link
            }
        };
        let Some(link) = link else {
            return (StepKind::Next, 0);
        };
        if link.button != 0 {
            self.set_sprm(SPRM_HL_BTNN, (link.button as u16) << 10);
        }
        res.link = Some(link);
        (StepKind::Link, 0)
    }
}

/// Decoded instructions are cached: a disc only has a few thousand distinct
/// commands but the navigator re-runs them constantly (every cell, button and
/// loop check), and decoding allocates. Decoded instructions are immutable.
static DECODED: Mutex<Option<HashMap<Command, Arc<Instr>>>> = Mutex::new(None);

/// Decodes a command, remembering the result.
pub fn decode_cached(c: Command) -> Arc<Instr> {
    let mut guard = DECODED.lock().unwrap_or_else(|e| e.into_inner());
    let m = guard.get_or_insert_with(HashMap::new);
    if let Some(i) = m.get(&c) {
        return i.clone();
    }
    let d = Arc::new(decode(c));
    if m.len() >= 1 << 14 {
        m.clear();
    }
    m.insert(c, d.clone());
    d
}

/// The most commands one run may execute.
pub const MAX_VM_STEPS: i64 = 10000;

/// The reason given when the analysis budget runs out.
pub const ERR_FUEL: &str = "the analysis budget is spent";

/// RunOptions tune `run`.
#[derive(Clone, Copy, Debug, Default)]
pub struct RunOptions {
    /// 0-based first instruction.
    pub start: i64,
    /// Run exactly one instruction (cell commands, button commands).
    pub once: bool,
}

impl Registers {
    /// Executes a command list against the registers.
    pub fn run(&mut self, cmds: &[Command], o: RunOptions) -> RunResult {
        let mut res = RunResult { kind: ResultKind::End, ..Default::default() };
        if cmds.is_empty() {
            return res;
        }
        let mut pc = o.start;
        let mut steps: i64 = 0;
        loop {
            if steps >= MAX_VM_STEPS {
                res.kind = ResultKind::Stop;
                res.reason = "command loop ran away".into();
                return res;
            }
            if pc < 0 || pc >= cmds.len() as i64 {
                res.steps = steps;
                return res;
            }
            if !self.spend(1) {
                res.kind = ResultKind::Stop;
                res.reason = ERR_FUEL.into();
                return res;
            }
            let inn = decode_cached(cmds[pc as usize]);
            if !inn.invalid.is_empty() {
                res.kind = ResultKind::Stop;
                res.reason = format!("command {}: {}", pc + 1, inn.invalid);
                return res;
            }
            let (k, arg) = self.exec(&inn, &mut res);
            res.steps = steps + 1;
            match k {
                StepKind::Next => pc += 1,
                StepKind::Goto => pc = arg - 1, // lines are 1-based
                StepKind::Break => {
                    res.kind = ResultKind::Break;
                    return res;
                }
                StepKind::Exit => {
                    res.kind = ResultKind::Exit;
                    return res;
                }
                StepKind::Link => {
                    res.kind = ResultKind::Link;
                    return res;
                }
                StepKind::Jump => {
                    res.kind = ResultKind::Jump;
                    return res;
                }
            }
            if o.once {
                return res;
            }
            steps += 1;
        }
    }
}

impl PGC {
    /// Reports whether the PGC's pre-commands select a button
    /// (SetHL_BTNN) before its cells play, the mark of an interactive screen
    /// inside a title (voting, games). Links that merely carry a button number
    /// for the menu the title returns to (common at the end of features) don't
    /// count.
    pub fn sets_highlight(&self) -> bool {
        self.pre.iter().any(|c| decode_cached(*c).sys == SysOp::SetHlBtnn)
    }
}

/// Helpers the tests of this crate share.
#[cfg(test)]
pub(crate) mod testing {
    use super::Command;

    /// Builds a command from its first bytes (the rest are zero).
    pub(crate) fn cmd(b: &[u8]) -> Command {
        let mut c = Command::default();
        c.0[..b.len()].copy_from_slice(b);
        c
    }
}

#[cfg(test)]
mod tests {
    use super::testing::cmd;
    use super::*;

    /// Executes a command list with Rnd fixed to the middle of its range.
    fn exec_list(r: &mut Registers, cmds: &[Command]) -> RunResult {
        r.rand = Arc::new(|| 0.5);
        r.run(cmds, RunOptions::default())
    }

    fn regs() -> Registers {
        Registers::new(&RegisterOptions::default())
    }

    #[test]
    fn vm_arithmetic() {
        struct Case {
            name: &'static str,
            prog: Vec<Command>,
            reg: usize,
            want: u16,
        }
        let c = |name, prog, reg, want| Case { name, prog, reg, want };
        let cases = vec![
            // Type 3, immediate: 0x7s = 011 1 ssss, b3 = destination, b4-5 = value.
            c("mov", vec![cmd(&[0x71, 0, 0, 1, 0x01, 0x2c])], 1, 300),
            c("add saturates", vec![cmd(&[0x71, 0, 0, 1, 0xfd, 0xe8]), cmd(&[0x73, 0, 0, 1, 0x03, 0xe8])], 1, 65535),
            c("sub floors at 0", vec![cmd(&[0x71, 0, 0, 1, 0, 5]), cmd(&[0x74, 0, 0, 1, 0, 9])], 1, 0),
            c("mul saturates", vec![cmd(&[0x71, 0, 0, 1, 0x10, 0]), cmd(&[0x75, 0, 0, 1, 0x10, 0])], 1, 65535),
            c("div", vec![cmd(&[0x71, 0, 0, 1, 0, 17]), cmd(&[0x76, 0, 0, 1, 0, 5])], 1, 3),
            c("div by zero", vec![cmd(&[0x71, 0, 0, 1, 0, 17]), cmd(&[0x76, 0, 0, 1, 0, 0])], 1, 65535),
            c("mod", vec![cmd(&[0x71, 0, 0, 1, 0, 17]), cmd(&[0x77, 0, 0, 1, 0, 5])], 1, 2),
            c("and", vec![cmd(&[0x71, 0, 0, 1, 0, 0x0f]), cmd(&[0x79, 0, 0, 1, 0, 0x3c])], 1, 0x0c),
            c("or", vec![cmd(&[0x71, 0, 0, 1, 0, 0x0f]), cmd(&[0x7a, 0, 0, 1, 0, 0x30])], 1, 0x3f),
            c("xor", vec![cmd(&[0x71, 0, 0, 1, 0, 0x0f]), cmd(&[0x7b, 0, 0, 1, 0, 0x3c])], 1, 0x33),
            // Rnd gives 1..n; rand fixed at 0.5 picks the middle.
            c("rnd", vec![cmd(&[0x78, 0, 0, 1, 0, 6])], 1, 4),
            // Register source: b5 names the register (type 3, I=0).
            c("mov from register", vec![cmd(&[0x71, 0, 0, 2, 0, 40]), cmd(&[0x61, 0, 0, 1, 0, 2])], 1, 40),
            c("read SPRM", vec![cmd(&[0x61, 0, 0, 1, 0, 0x80 + SPRM_PARENTAL as u8])], 1, 15),
        ];
        for c in cases {
            let mut r = regs();
            let res = exec_list(&mut r, &c.prog);
            assert_eq!(res.kind, ResultKind::End, "{}: {:?}", c.name, res);
            assert_eq!(r.gprm[c.reg], c.want, "{}: g{} = {}, want {}", c.name, c.reg, r.gprm[c.reg], c.want);
        }
    }

    #[test]
    fn vm_swap() {
        let mut r = regs();
        exec_list(&mut r, &[cmd(&[0x71, 0, 0, 1, 0, 7]), cmd(&[0x71, 0, 0, 2, 0, 9]), cmd(&[0x62, 0, 0, 1, 0, 2])]);
        assert!(r.gprm[1] == 9 && r.gprm[2] == 7, "swap: g1={} g2={}", r.gprm[1], r.gprm[2]);
    }

    #[test]
    fn vm_combined_commands() {
        // Type 4: set, then compare the result and link. g1 = 5; if (g1 == 5) LinkTailPGC.
        let mut r = regs();
        let res = exec_list(&mut r, &[cmd(&[0x91, 0xa1, 0, 5, 0, 5, 0, 0x0d])]);
        assert!(
            r.gprm[1] == 5 && res.kind == ResultKind::Link && res.link.unwrap().op == LinkOp::TailPgc,
            "type 4: g1={} {:?}",
            r.gprm[1],
            res
        );
        // Type 5, immediate set: if (g2 == g3) { g1 = 7; LinkTailPGC }. Compare
        // registers are b4 and b5 when the set value is immediate.
        for eq in [true, false] {
            let mut r = regs();
            r.gprm[2] = 4;
            r.gprm[3] = 4;
            if !eq {
                r.gprm[3] = 5;
            }
            let res = exec_list(&mut r, &[cmd(&[0xb1, 0x21, 0, 7, 2, 3, 0, 0x0d])]);
            assert!(eq == (r.gprm[1] == 7) && eq == (res.kind == ResultKind::Link), "type 5 eq={}: g1={} {:?}", eq, r.gprm[1], res);
        }
        // Type 6: the compare only gates the set; the link always happens.
        let mut r = regs();
        r.gprm[2] = 1;
        r.gprm[3] = 2;
        let res = exec_list(&mut r, &[cmd(&[0xd1, 0x21, 0, 7, 2, 3, 0, 0x0d])]);
        assert!(r.gprm[1] == 0 && res.kind == ResultKind::Link, "type 6: g1={} {:?}", r.gprm[1], res);
        // Type 5, register set: if (g3 == 9) { g1 = g2 } with b2 = source and
        // b3 = compare register, b4-5 = compare value.
        let mut r = regs();
        r.gprm[2] = 11;
        r.gprm[3] = 9;
        exec_list(&mut r, &[cmd(&[0xa1, 0xa1, 2, 3, 0, 9, 0, 0])]);
        assert_eq!(r.gprm[1], 11, "type 5 register: g1={}", r.gprm[1]);
    }

    #[test]
    fn vm_system_commands() {
        let mut r = regs();
        // SetSTN audio=2 subp=5 (on), angle unchanged.
        exec_list(&mut r, &[cmd(&[0x51, 0, 0, 0x82, 0xc5, 0])]);
        assert!(r.sprm[SPRM_AUDIO] == 2 && r.sprm[SPRM_SUBP] == 0x45 && r.sprm[SPRM_ANGLE] == 1, "SetSTN: {:?}", &r.sprm[..4]);
        // SetHL_BTNN 3.
        exec_list(&mut r, &[cmd(&[0x56, 0, 0, 0, 0x0c, 0])]);
        assert_eq!(r.sprm[SPRM_HL_BTNN], 3 << 10, "SetHL_BTNN: {:#x}", r.sprm[SPRM_HL_BTNN]);
        // SetNVTMR 30 s, PGC 5: expires after 30 whole seconds, not before.
        exec_list(&mut r, &[cmd(&[0x52, 0, 0, 30, 0, 5])]);
        assert!(
            r.sprm[SPRM_NAV_TIMER] == 30 && r.sprm[SPRM_NAV_PGCN] == 5,
            "SetNVTMR: {} {}",
            r.sprm[SPRM_NAV_TIMER],
            r.sprm[SPRM_NAV_PGCN]
        );
        assert!(!r.tick(29.6) && r.tick(0.5), "nav timer expiry");
        // SetGPRMMD g3 = 10 in counter mode: it counts wall-clock seconds.
        exec_list(&mut r, &[cmd(&[0x53, 0, 0, 10, 0, 0x83])]);
        r.tick(2.5);
        assert_eq!(r.gprm[3], 12, "counter after 2.5s: {}", r.gprm[3]);
        r.tick(0.5);
        assert!(r.gprm[3] == 13 && r.counter[3], "counter after 3s: {}", r.gprm[3]);
        // Back to register mode: the value stays and stops counting.
        exec_list(&mut r, &[cmd(&[0x53, 0, 0, 0, 0, 0x03]), cmd(&[0x71, 0, 0, 3, 0, 13])]);
        r.tick(5.0);
        assert!(r.gprm[3] == 13 && !r.counter[3], "register mode: {}", r.gprm[3]);
        // SetAMXMD (karaoke mixing) only records the mode.
        exec_list(&mut r, &[cmd(&[0x54, 0, 0, 0, 0x04, 0x04])]);
        assert_eq!(r.sprm[SPRM_AUDIO_MIX], 0x0404, "SetAMXMD: {:#x}", r.sprm[SPRM_AUDIO_MIX]);
    }

    #[test]
    fn vm_special_commands() {
        // SetTmpPML 4 then go to line 3, skipping line 2.
        let mut r = regs();
        exec_list(&mut r, &[cmd(&[0x00, 0x03, 0, 0, 0, 0, 4, 3]), cmd(&[0x71, 0, 0, 1, 0, 1]), cmd(&[0x71, 0, 0, 2, 0, 2])]);
        assert!(
            r.sprm[SPRM_PARENTAL] == 4 && r.gprm[1] == 0 && r.gprm[2] == 2,
            "SetTmpPML: s13={} g1={} g2={}",
            r.sprm[SPRM_PARENTAL],
            r.gprm[1],
            r.gprm[2]
        );
        // With a limit, a looser level is refused and the disc goes on with line 2; a stricter one is set.
        let limited = |level: u8| {
            let mut r = Registers::new(&RegisterOptions { parental: 3, ..Default::default() });
            exec_list(&mut r, &[cmd(&[0x00, 0x03, 0, 0, 0, 0, level, 3]), cmd(&[0x71, 0, 0, 1, 0, 1]), cmd(&[0x71, 0, 0, 2, 0, 2])]);
            (r.sprm[SPRM_PARENTAL], r.gprm[1])
        };
        for looser in [4, 8, 0, 9, 15] {
            assert_eq!(limited(looser), (3, 1), "level {looser}");
        }
        assert_eq!((limited(3), limited(2)), ((3, 0), (2, 0)));
        // Break ends the list; nothing after it runs.
        let mut r = regs();
        let res = exec_list(&mut r, &[cmd(&[0x00, 0x02]), cmd(&[0x71, 0, 0, 1, 0, 1])]);
        assert!(res.kind == ResultKind::Break && r.gprm[1] == 0, "Break: {:?} g1={}", res, r.gprm[1]);
        // Compare with an SPRM operand: if (s20 & 1) Goto 3.
        let mut r = Registers::new(&RegisterOptions { region: 1, ..Default::default() });
        exec_list(
            &mut r,
            &[cmd(&[0x00, 0x91, 0, 0x80 + SPRM_REGION as u8, 0, 1, 0, 3]), cmd(&[0x71, 0, 0, 1, 0, 1]), cmd(&[0x71, 0, 0, 2, 0, 2])],
        );
        assert!(r.gprm[1] == 0 && r.gprm[2] == 2, "region compare: g1={} g2={}", r.gprm[1], r.gprm[2]);
    }

    #[test]
    fn vm_reserved_bits() {
        let cases: Vec<(Command, &str)> = vec![
            // The reserved top bits of title, program and PGC numbers are ignored.
            (cmd(&[0x30, 0x02, 0, 0, 0, 0x85, 0, 0]), "JumpTT 5"),
            (cmd(&[0x20, 0x04, 0, 0, 0, 0, 0x80, 0x03]), "LinkPGCN 3"),
            (cmd(&[0x20, 0x06, 0, 0, 0, 0, 0, 0x82]), "LinkPGN 2"),
            (cmd(&[0x30, 0x06, 0x80, 0x07, 0, 0xc0, 0, 0]), "JumpSS VMGM pgc 7"),
            (cmd(&[0x30, 0x06, 0, 0x82, 0x03, 0x83, 0, 0]), "JumpSS VTSM vts 3 title 2 menu root"),
            // A register that does not exist makes the command invalid.
            (cmd(&[0x71, 0, 0, 1, 0, 0, 0, 0]), "g1 = 0"),
            (cmd(&[0x61, 0, 0, 1, 0, 0x20, 0, 0]), "invalid: register 0x20 does not exist"),
            (cmd(&[0xe0]), "invalid: command type 7 unknown"),
        ];
        for (c, want) in cases {
            let got = super::decode(c).to_string();
            assert_eq!(got, want, "{:02x?}: got {:?} want {:?}", c.0, got, want);
        }
        let res = regs().run(&[cmd(&[0xe0])], RunOptions::default());
        assert_eq!(res.kind, ResultKind::Stop, "invalid command must stop: {:?}", res);
    }

    #[test]
    fn video_mode_register() {
        let r = regs();
        let (aspect, mode) = (r.sprm[SPRM_VIDEO_MODE] >> 10 & 3, r.sprm[SPRM_VIDEO_MODE] >> 8 & 3);
        assert!(aspect == 3 && mode == 0, "SPRM14 = {:#x}: want a 16:9 display in normal mode", r.sprm[SPRM_VIDEO_MODE]);
    }

    #[test]
    fn decode() {
        let cases: Vec<(Command, &str)> = vec![
            (cmd(&[0x30, 0x02, 0, 0, 0, 1, 0, 0]), "JumpTT 1"),
            (cmd(&[0x20, 0x01, 0, 0, 0, 0, 0, 0x0d]), "LinkTailPGC"),
            (cmd(&[0x91, 0x0a, 0, 1, 0, 0, 0, 0]), "g10 = 1"),
            (cmd(&[0x20, 0xa4, 0, 0x0a, 0, 2, 0, 0x30]), "if (g10 == 2) LinkPGCN 48"),
            (cmd(&[0x30, 0x06, 0, 0, 0, 0x43, 0, 0]), "JumpSS VMGM menu root"),
            (cmd(&[0x30, 0x08, 0, 0, 0x01, 0x83, 0, 0]), "CallSS VTSM menu root (resume cell 1)"),
            (cmd(&[0x00, 0x01, 0, 0, 0, 0, 0, 12]), "Goto 12"),
            (cmd(&[0x30, 0x05, 0, 0x03, 0, 1, 0, 0]), "JumpVTS_PTT 1 chapter 3"),
            (cmd(&[0x71, 0x01, 0, 0x0a, 0, 1, 0, 0x0d]), "g10 = 1; LinkTailPGC"),
        ];
        for (c, want) in cases {
            let got = super::decode(c).to_string();
            assert_eq!(got, want, "{:02x?}: got {:?} want {:?}", c.0, got, want);
        }
    }

    #[test]
    fn run() {
        let mut r = regs();
        // g10 = 2 ; if (g10 == 2) LinkPGCN 48 ; JumpTT 1 (never reached)
        let res = r.run(
            &[cmd(&[0x91, 0x0a, 0, 2, 0, 0, 0, 0]), cmd(&[0x20, 0xa4, 0, 0x0a, 0, 2, 0, 0x30]), cmd(&[0x30, 0x02, 0, 0, 0, 1, 0, 0])],
            RunOptions::default(),
        );
        assert!(res.kind == ResultKind::Link && res.link.is_some_and(|l| l.op == LinkOp::Pgcn && l.n == 48), "unexpected result {:?}", res);
        assert_eq!(r.gprm[10], 2, "g10 = {}", r.gprm[10]);
        // Goto loops are bounded.
        let res = r.run(&[cmd(&[0x00, 0x01, 0, 0, 0, 0, 0, 1])], RunOptions::default());
        assert_eq!(res.kind, ResultKind::Stop, "runaway loop not stopped: {:?}", res);
        // Button links set SPRM8.
        let res = r.run(&[cmd(&[0x20, 0x01, 0, 0, 0, 0, 3 << 2, 0x0d])], RunOptions::default());
        assert!(
            res.kind == ResultKind::Link && r.sprm[SPRM_HL_BTNN] >> 10 == 3,
            "button highlight not applied: {:?} sprm8={}",
            res,
            r.sprm[SPRM_HL_BTNN]
        );
    }
}
