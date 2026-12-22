// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The player session: the navigator's steps as what a window shows (Go: `session.go`), on WittyDisc's
//! session contract v2.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use witty_disc_fs::DiscFs;
use witty_disc_session::log::{MENUS, NAV, note, quietly, word};
use witty_disc_session::{
    Action, BoxError, ButtonView, CODE_MISSING, CODE_PROTECTED, CODE_UNREADABLE, Info, Location, MSG_DRIVE_UNREADABLE, MSG_DVD_PROTECTED,
    Media, Menu, Prefs, Presentation, RefusalError, Session, Start, SubEvent, TitleInfo, TitleView, Track, is_protected, plain_reason,
    stop_presentation,
};

use super::guide::{Chosen, FeaturePlan, Guide, build_guide, choose, feature_plan};
use super::media::Placer;
use super::pictures::{SubCache, encode_frame, physical_sub, sized_key};
use crate::ifo::*;
use crate::interleave::SectorRange;
use crate::menu::{MenuPicture, MenuScanOptions, SectorReader};
use crate::nav::{Nav, NavOptions, Step, StepKind};
use crate::navpack::{pack_scrambled, scan_sectors};
use crate::open::{DvdError, Opened, Space, TitleSummary, space_for};
use crate::scale::output_size;
use crate::spu::ycrcb_to_rgb;
use crate::vm::{Command, Domain, RegisterOptions, SPRM_ANGLE, SPRM_AUDIO, SPRM_NAV_TIMER, SPRM_PARENTAL, SPRM_SUBP};

/// Marks a karaoke audio stream played without its vocals.
pub const KARAOKE_OFF: i64 = 0x100;
/// A cell this short is a still picture with no sound.
pub const STILL_MAX_SEC: f64 = 1.5;
/// How many sectors are looked at in each place to decide whether a disc is protected.
const SAMPLE_SECTORS: i64 = 32;
/// How many places of the feature are looked at.
const SAMPLE_PLACES: usize = 5;
/// The size of the frame a pointer's coordinates are given on.
const POINTER_W: i64 = 1920;
const POINTER_H: i64 = 1080;

/// Shares a disc between the engine and the session, which asks it where bytes lie.
pub(crate) struct SharedFs(pub(crate) Arc<dyn DiscFs>);

impl DiscFs for SharedFs {
    fn label(&self) -> &str {
        self.0.label()
    }
    fn files(&self) -> &[witty_disc_fs::Entry] {
        self.0.files()
    }
    fn open(&self, path: &str) -> std::io::Result<Arc<dyn witty_disc_fs::Image>> {
        self.0.open(path)
    }
    fn is_image(&self) -> bool {
        self.0.is_image()
    }
    fn find(&self, path: &str) -> Option<&witty_disc_fs::Entry> {
        self.0.find(path)
    }
    fn format(&self) -> &'static str {
        self.0.format()
    }
    fn place(&self, path: &str) -> std::io::Result<witty_disc_fs::Place> {
        self.0.place(path)
    }
    fn has_dir(&self, dir: &str) -> bool {
        self.0.has_dir(dir)
    }
    fn read_file(&self, path: &str, max: i64) -> std::io::Result<Vec<u8>> {
        self.0.read_file(path, max)
    }
    fn read_file_partial(&self, path: &str, max: i64) -> std::io::Result<(Vec<u8>, Option<std::io::Error>)> {
        self.0.read_file_partial(path, max)
    }
}

fn protected() -> RefusalError {
    RefusalError::new(CODE_PROTECTED, MSG_DVD_PROTECTED)
}

fn unreadable() -> RefusalError {
    RefusalError::new(CODE_UNREADABLE, MSG_DRIVE_UNREADABLE)
}

/// Names what a program chain's prohibited-operation bits forbid.
pub fn uop_locks(m: u32) -> Vec<String> {
    let mut out = Vec::new();
    let mut add = |name: &str, bits: &[u32]| {
        if bits.iter().any(|b| m >> b & 1 == 1) {
            out.push(name.to_string());
        }
    };
    add("seek", &[0, 5, 8, 9]);
    add("chapter", &[1]);
    add("skip", &[6, 7]);
    add("pause", &[19]);
    add("audio", &[20]);
    add("subtitle", &[21]);
    add("angle", &[22]);
    out
}

/// The disc's lock that forbids an action now, if any. A title's program chain names what the disc
/// forbids (`uop_locks`); a session obeys it unless the viewer turned the disc's locks off. Seeking and
/// pausing are the player's own: they are reported in `TitleView.locks` for it to obey.
pub fn locked_by(a: &Action, cur: &Presentation, prefs: &Prefs) -> Option<&'static str> {
    if prefs.ignore_locks || cur.kind != "title" {
        return None;
    }
    let locks = &cur.title.as_ref()?.locks;
    let lock = match (a.kind.as_str(), a.key.as_str()) {
        ("chapter", _) | ("key", "next" | "prev") => "skip",
        ("title", _) if a.chapter > 1 => "chapter",
        ("audio", _) => "audio",
        ("subtitle", _) => "subtitle",
        ("angle", _) => "angle",
        _ => return None,
    };
    locks.iter().any(|l| l == lock).then_some(lock)
}

/// Whether a menu's cell is one picture that is held, with no sound of its own.
fn holds_a_picture(st: &Step) -> bool {
    !st.r#loop && (st.cell_duration <= STILL_MAX_SEC || (st.still_sec.is_infinite() && st.cell_duration <= 3.0))
}

/// Whether any of `n` sectors from `first` is CSS scrambled; `None` when they can't be read.
fn sample_scrambled(o: &Opened, sp: Space, first: u32, n: i64) -> Option<bool> {
    let buf = o.reader(sp).ok()?.read_sectors(first, n).ok()?;
    Some(buf.as_chunks::<SECTOR>().0.iter().any(|p| pack_scrambled(p)))
}

/// Looks at a title that is about to play, at the start and in the middle of its first, middle and last
/// cells: a disc can protect one title and leave the film it was opened for clear. What can't be read says
/// nothing.
fn title_scrambled(o: &Opened, sp: Space, ts: &TitleSummary) -> bool {
    let n = ts.cells.len();
    if n == 0 {
        return false;
    }
    let mut places = vec![0, n / 2, n - 1];
    places.dedup();
    places.into_iter().any(|i| {
        let c = &ts.cells[i].cell;
        if c.last_sector < c.first_sector {
            return false;
        }
        let len = i64::from(c.last_sector - c.first_sector) + 1;
        let middle = c.first_sector + (c.last_sector - c.first_sector) / 2;
        let mut at = vec![(c.first_sector, len.min(SAMPLE_SECTORS))];
        if len > 2 * SAMPLE_SECTORS {
            at.push((middle, SAMPLE_SECTORS));
        }
        at.into_iter().any(|(first, n)| sample_scrambled(o, sp, first, n) == Some(true))
    })
}

/// Samples the menus and the feature (as the opened disc's ranking finds it) for CSS. Scrambled packs say so outright. On a drive, the film
/// failing to read does too: drives refuse protected sectors to a player that hasn't unlocked them,
/// and this one never does.
pub fn check_protection(o: &Opened, drive: bool) -> Result<(), RefusalError> {
    let scrambled = |sp: Space, first: u32| match sample_scrambled(o, sp, first, SAMPLE_SECTORS) {
        Some(bad) => (bad, false),
        None => (false, true),
    };
    if scrambled(Space { domain: Domain::Vmgm, vts: 0 }, 0).0 {
        return Err(protected());
    }
    // The title the opened disc's ranking puts first, the one that plays: ranked once and kept for the session.
    let Some(main) = o.analyze().candidates.first().and_then(|c| c.summary.as_deref()) else { return Ok(()) };
    if main.cells.is_empty() {
        return Ok(());
    }
    let sp = Space { domain: Domain::Vts, vts: main.vts };
    if o.reader(sp).is_err() {
        return if drive { Err(unreadable()) } else { Ok(()) };
    }
    let (mut failed, mut tried) = (0, 0);
    let step = main.cells.len() / SAMPLE_PLACES + 1;
    for i in (0..main.cells.len()).step_by(step) {
        let c = &main.cells[i].cell;
        if c.last_sector < c.first_sector {
            continue;
        }
        // Past the first VOBU, which can be clear on an otherwise scrambled disc.
        let at = c.first_sector + (c.last_sector - c.first_sector) / 2;
        let (bad, err) = scrambled(sp, at);
        if bad {
            return Err(protected());
        }
        tried += 1;
        if err {
            failed += 1;
        }
    }
    if drive && tried > 0 && failed == tried {
        return Err(unreadable());
    }
    Ok(())
}

/// A cell found in a title laid out for playing: the title, the title of each cell, the cell.
type Found = (Arc<TitleSummary>, Option<Arc<Vec<i64>>>, usize);

/// What is playing as one stream.
#[derive(Clone)]
struct Playing {
    ts: Arc<TitleSummary>,
    /// The cell playback started from.
    idx: usize,
    /// The title of each cell when `ts` is the feature's plan; `None` for a title played by itself.
    titles: Option<Arc<Vec<i64>>>,
}

impl Playing {
    fn title_of(&self, i: usize) -> i64 {
        self.titles.as_ref().and_then(|t| t.get(i).copied()).unwrap_or(self.ts.number)
    }
}

/// The most sizes a menu's overlay is kept at (a window being resized asks for many).
const MAX_ART_SIZES: usize = 4;

/// The pictures of one menu screen, drawn once for each size they are asked at.
struct Art {
    pic: MenuPicture,
    overlay: HashMap<(u32, u32), Vec<u8>>,
    highlights: HashMap<(i64, (u32, u32)), Vec<u8>>,
}

/// DvdSession is one opened DVD.
pub struct DvdSession {
    opened: Opened,
    nav: Nav,
    prefs: Prefs,
    drive: bool,
    placer: Placer,
    last_tick: Instant,
    pub(crate) current: Option<Presentation>,
    menus: HashMap<i64, Art>,
    titles: HashMap<i64, Option<Arc<TitleSummary>>>,
    /// Whether each title played so far is scrambled: by title, angle and whether it is the film's plan.
    looked: HashMap<(i64, i64, bool), bool>,
    playing: Option<Playing>,
    no_vocals: bool,
    /// Where into the resume cell the viewer left a title for a menu, so Resume continues from the
    /// same frame.
    resume_at: f64,
    /// The exact title position to restart a rebuilt stream at.
    seek_to: f64,
    feature: Option<FeaturePlan>,
    planned: bool,
    guide: Option<Guide>,
    /// The parental level the session started with.
    parental: u16,
    /// The subtitle stream the viewer last chose, shown for its forced subtitles when they are off.
    last_sub: Option<i64>,
    subs: SubCache,
}

/// Opens a disc as a session and refuses it if it is protected.
pub fn open_session(fs: Box<dyn DiscFs>, drive: bool, prefs: Prefs) -> Result<DvdSession, BoxError> {
    let fs: Arc<dyn DiscFs> = Arc::from(fs);
    let opened = match Opened::from_fs(Box::new(SharedFs(fs.clone())), "") {
        Ok(o) => o,
        Err(e) if drive => {
            let _ = e;
            return Err(unreadable().into());
        }
        Err(e) => return Err(e.into()),
    };
    if let Err(e) = check_protection(&opened, drive) {
        let _ = opened.close();
        return Err(e.into());
    }
    let ro = RegisterOptions {
        menu_language: prefs.menu_language.clone(),
        audio_language: prefs.audio_language.clone(),
        subtitle_language: prefs.subtitle_language.clone(),
        region: prefs.dvd_region,
        parental: prefs.dvd_parental,
        country: prefs.country.clone(),
        angle: prefs.angle,
        ..Default::default()
    };
    let nav = Nav::new(opened.disc.clone(), NavOptions { register_options: ro });
    let parental = nav.registers().sprm[SPRM_PARENTAL];
    Ok(DvdSession {
        opened,
        nav,
        prefs,
        drive,
        placer: Placer::new(fs),
        last_tick: Instant::now(),
        current: None,
        menus: HashMap::new(),
        titles: HashMap::new(),
        looked: HashMap::new(),
        playing: None,
        no_vocals: false,
        resume_at: 0.0,
        seek_to: 0.0,
        feature: None,
        planned: false,
        guide: None,
        parental,
        last_sub: None,
        subs: SubCache::default(),
    })
}

impl DvdSession {
    /// The navigator, for tests.
    #[cfg(test)]
    pub(crate) fn nav(&self) -> &Nav {
        &self.nav
    }

    /// The player's registers as the disc's program sees them: region, parental level, country, languages and the
    /// viewer's streams.
    pub fn registers(&self) -> &crate::vm::Registers {
        self.nav.registers()
    }

    /// The disc as the engine reads it.
    pub fn opened(&self) -> &Opened {
        &self.opened
    }

    /// A PNG of the menu with key `art` (`overlay`, or `highlight` of button `n`) drawn for `want`:
    /// the whole video's size on the viewer's screen, in square pixels, the menu's aspect fitted
    /// inside it; none draws it at the menu's display size. The whole frame, smoothed, so a player
    /// stretches it over the video as it is. Drawn once a size, then kept with the menu.
    pub fn art_at(&mut self, art: i64, kind: &str, n: i64, want: Option<(u32, u32)>) -> Option<Vec<u8>> {
        let a = self.menus.get_mut(&art)?;
        let (w, h) = (a.pic.frame_w, a.pic.frame_h);
        let out = output_size(w, h, a.pic.aspect > 1.5, want);
        match kind {
            "overlay" => {
                if let Some(p) = a.overlay.get(&out) {
                    return Some(p.clone());
                }
                let p = encode_frame(Some(a.pic.normal.as_deref()?), w, h, out)?;
                if a.overlay.len() >= MAX_ART_SIZES {
                    a.overlay.clear();
                }
                a.overlay.insert(out, p.clone());
                Some(p)
            }
            "highlight" => {
                if let Some(b) = a.highlights.get(&(n, out)) {
                    return Some(b.clone());
                }
                let sel = a.pic.buttons.iter().find(|b| b.n == n)?.select.clone();
                let p = encode_frame(sel.as_deref(), w, h, out)?;
                if a.highlights.len() >= MAX_ART_SIZES * 8 {
                    a.highlights.clear();
                }
                a.highlights.insert((n, out), p.clone());
                Some(p)
            }
            _ => None,
        }
    }

    /// A subtitle picture by its event's key, drawn for `want` as [`DvdSession::art_at`] draws a
    /// menu's. It covers its event's area; a player stretches it over that part of the video. Over the
    /// session's routes the size comes in the key: `<key>@<width>x<height>`.
    pub fn sub_pic_at(&mut self, key: &str, want: Option<(u32, u32)>) -> Option<Vec<u8>> {
        self.subs.pic(key, want)
    }

    /// The guide: the engine's ranking in a form for a window. The lists are built once; the read
    /// counts are current.
    pub fn guide(&mut self) -> Guide {
        if self.guide.is_none() {
            let plan = self.plan();
            self.guide = Some(build_guide(&self.opened, plan.as_ref()));
        }
        let mut g = self.guide.clone().unwrap_or_default().within(i64::from(self.nav.registers().parental_limit));
        let st = self.opened.read_stats();
        g.padded_sectors = st.bad_sectors;
        g.read_retries = st.retries;
        g
    }

    /// Plays one of the guide's choices, setting the angle or parental level it asks for first.
    pub fn choose(&mut self, id: &str) -> Result<Presentation, RefusalError> {
        let g = self.guide();
        let c: Chosen = choose(&g, id)?;
        // A cut looser than the limit the session was opened with isn't played, whoever asks.
        if c.parental > 0 && !self.nav.registers_mut().set_parental(c.parental) {
            return Err(RefusalError::new(CODE_MISSING, "The parental level set for discs doesn't allow this version."));
        }
        if c.angle > 0 {
            self.nav.set_angle(c.angle);
            // The angle asked for by name wins over the one remembered when the session opened.
            self.prefs.angle = c.angle;
        }
        if c.parental == 0 && c.feature {
            // The cut the disc gives a player with no parental limit set.
            let p = self.parental;
            self.nav.registers_mut().sprm[SPRM_PARENTAL] = p;
        }
        Ok(self.start(&c.start))
    }

    fn plan(&mut self) -> Option<FeaturePlan> {
        if !self.planned {
            self.planned = true;
            self.feature = feature_plan(&self.opened);
        }
        self.feature.clone()
    }

    // ---------------------------------------------------------------------------------------
    // Starting and the viewer's actions
    // ---------------------------------------------------------------------------------------

    fn play_title(&mut self, ttn: i64, chapter: i64) -> Presentation {
        if let Some(fp) = self.plan()
            && ttn == fp.ts.number
            && chapter > 1
            && self.angle(ttn) == 1
        {
            let ch = (chapter as usize).min(fp.ts.chapters.len());
            if ch > 1 {
                return self.play_from(ttn, 1, fp.ts.chapters[ch - 1]);
            }
        }
        let st = self.nav.play_title(ttn, chapter);
        // Started directly (not through the disc's menus): the viewer's remembered angle wins over
        // the one the title's own commands picked.
        let a = self.prefs.angle;
        if a > 1
            && st.kind == StepKind::Title
            && let Some(t) = &st.title
            && let Some(ts) = t.ttn.checked_sub(1).and_then(|i| self.opened.disc.vmg.as_ref()?.titles.get(i as usize))
            && a <= ts.angles
        {
            self.nav.set_angle(a);
        }
        self.show(st)
    }

    /// Plays a title from a place inside it: an episode of a title that plays them all. `chapter` is
    /// where the disc's own chapter table puts that place.
    fn play_from(&mut self, ttn: i64, chapter: i64, sec: f64) -> Presentation {
        let p = self.show_step_of_title(ttn, chapter);
        let Some(pl) = &self.playing else { return p };
        if p.kind != "title" || sec <= 0.0 || sec >= pl.ts.duration {
            return p;
        }
        self.jump(sec)
    }

    fn show_step_of_title(&mut self, ttn: i64, chapter: i64) -> Presentation {
        let st = self.nav.play_title(ttn, chapter.max(1));
        self.show(st)
    }

    /// Restarts the stream being played at a position, and tells the navigator which cell that is.
    fn jump(&mut self, sec: f64) -> Presentation {
        self.sync_position(sec);
        self.seek_to = sec;
        self.present_current(true)
    }

    fn press(&mut self, n: i64) -> Presentation {
        let cur = self.current.clone();
        let Some(cur) = cur.filter(|c| c.menu.is_some()) else {
            let st = self.nav.press_button(n, None);
            return self.show(st);
        };
        note(MENUS, || format!("button {n} pressed"));
        let cmd: Option<Command> = self.menus.get(&cur.serial).and_then(|a| a.pic.buttons.iter().rev().find(|b| b.n == n).map(|b| b.cmd));
        let st = self.nav.press_button(n, cmd.as_ref());
        self.show(st)
    }

    fn key_press(&mut self, key: &str) -> Presentation {
        match key {
            "menu" | "root" => {
                let st = self.nav.menu_key("root");
                return self.show(st);
            }
            "title" => {
                let st = self.nav.menu_key("title");
                return self.show(st);
            }
            "resume" => {
                let st = self.nav.resume();
                return self.show(st);
            }
            "return" => {
                let st = self.nav.go_up();
                return self.show(st);
            }
            "next" => {
                let st = self.nav.next_chapter();
                return self.show(st);
            }
            "prev" => {
                let st = self.nav.prev_chapter();
                return self.show(st);
            }
            _ => {}
        }
        let cur = self.current_or_stop();
        let Some(menu) = cur.menu.as_ref().filter(|m| !m.buttons.is_empty()) else { return cur };
        let mut sel = menu.selected;
        let sel_btn = match menu.buttons.iter().find(|b| b.n == sel) {
            Some(b) => b.clone(),
            None => {
                sel = menu.buttons[0].n;
                menu.buttons[0].clone()
            }
        };
        let next = match key {
            "up" => sel_btn.up,
            "down" => sel_btn.down,
            "left" => sel_btn.left,
            "right" => sel_btn.right,
            "enter" | "ok" | "select" => return self.press(sel),
            _ => return cur,
        };
        let next = if next == 0 { sel } else { next };
        if menu.buttons.iter().any(|b| b.n == next && b.auto) {
            return self.press(next);
        }
        let st = self.nav.select_button(next);
        self.show(st)
    }

    /// A tap on the picture, on a 1920 by 1080 frame: it presses the button under it.
    fn pointer(&mut self, x: i64, y: i64) -> Presentation {
        let cur = self.current_or_stop();
        let Some(menu) = cur.menu.as_ref() else { return cur };
        if menu.width <= 0 || menu.height <= 0 || x < 0 || y < 0 {
            return cur;
        }
        let (px, py) = (x * menu.width / POINTER_W, y * menu.height / POINTER_H);
        match menu.buttons.iter().find(|b| px >= b.x1 && px <= b.x2 && py >= b.y1 && py <= b.y2) {
            Some(b) => {
                let n = b.n;
                self.press(n)
            }
            None => cur,
        }
    }

    /// Advances the disc clocks by the wall time since the last action. It returns a step if the
    /// navigation timer fired.
    fn tick(&mut self) -> Option<Arc<Step>> {
        let now = Instant::now();
        let el = now.duration_since(self.last_tick).as_secs_f64();
        self.last_tick = now;
        self.nav.tick(el)
    }

    /// Maps the viewer's position in a title back to the cell the navigator should consider current.
    fn sync_position(&mut self, pos: f64) {
        let Some(cur) = &self.current else { return };
        if cur.kind != "title" || pos <= 0.0 {
            return;
        }
        let Some(pl) = self.playing.clone() else { return };
        let cells = &pl.ts.cells;
        let Some(k) = cells.iter().rposition(|c| c.start <= pos + 0.01) else { return };
        // A feature in several titles: the navigator has to be in the title the viewer has reached
        // before it can be told the cell.
        if pl.titles.is_some() {
            let t = pl.title_of(k);
            let in_title = self.nav.current().is_some_and(|st| st.title.as_ref().is_some_and(|ti| ti.ttn == t));
            if !in_title {
                let st = self.nav.play_title(t, 1);
                if st.kind != StepKind::Title || st.title.as_ref().is_none_or(|ti| ti.ttn != t) {
                    return;
                }
            }
        }
        if !self.nav.sync_title_cell(cells[k].pgcn, cells[k].cell_n) {
            return;
        }
        if let Some(p) = self.playing.as_mut() {
            p.idx = k;
        }
        self.resume_at = pos - cells[k].start;
    }

    /// Called when the player finished the clip and any still time.
    fn ended(&mut self) -> Presentation {
        let titled = self.current.as_ref().is_some_and(|c| c.kind == "title" && c.title.is_some());
        if let (true, Some(pl)) = (titled, self.playing.clone()) {
            // The player played the rest of the flattened title in one stream; walk the navigator
            // through exactly those cells so cell and post commands run, and stop as soon as the
            // disc goes somewhere else.
            let mut st = self.nav.cell_ended();
            for i in pl.idx + 1..pl.ts.cells.len() {
                let c = &pl.ts.cells[i];
                if st.kind != StepKind::Title
                    || st.pgcn != c.pgcn
                    || st.cell_n != c.cell_n
                    || st.title.as_ref().is_none_or(|t| t.ttn != pl.title_of(i))
                {
                    break;
                }
                st = self.nav.cell_ended();
            }
            return self.show(st);
        }
        let st = self.nav.cell_ended();
        self.show(st)
    }

    fn current_or_stop(&self) -> Presentation {
        self.current.clone().unwrap_or_else(|| stop_presentation(0, ""))
    }

    fn show(&mut self, st: Arc<Step>) -> Presentation {
        self.present(st, false)
    }

    fn present_current(&mut self, rebuild: bool) -> Presentation {
        match self.nav.current() {
            Some(st) => self.present(st, rebuild),
            None => self.current_or_stop(),
        }
    }

    // ---------------------------------------------------------------------------------------
    // Presentations
    // ---------------------------------------------------------------------------------------

    /// Turns a step into a presentation. A step with the same serial as the current presentation is
    /// the same screen with a moved highlight (or a message), so it reuses everything unless
    /// `rebuild` is set (stream changes).
    fn present(&mut self, st: Arc<Step>, rebuild: bool) -> Presentation {
        if let Some(cur) = &self.current
            && !rebuild
            && cur.serial == st.serial
            && cur.kind != "stop"
            && st.kind != StepKind::Stop
        {
            let mut p = cur.clone();
            p.reason = st.reason.clone();
            if let Some(m) = p.menu.as_mut()
                && m.buttons.iter().any(|b| b.n == st.default_button)
            {
                m.selected = st.default_button;
            }
            self.current = Some(p.clone());
            return p;
        }
        let mut p = Presentation { serial: st.serial, reason: st.reason.clone(), ..Default::default() };
        let prev = self.playing.take();
        let fail = |p: &mut Presentation, err: &BoxError| {
            p.kind = "stop".into();
            p.reason = plain_reason(&**err);
            p.media = Some(Media { kind: "none".into(), ..Default::default() });
            p.protected = is_protected(&**err);
        };
        match st.kind {
            StepKind::Stop => {
                p.kind = "stop".into();
                p.media = Some(Media { kind: "none".into(), ..Default::default() });
            }
            StepKind::Title => {
                // A rebuild (audio change) keeps the cell the viewer has reached.
                let keep = match (&prev, &st.title) {
                    (Some(pl), Some(ti)) if rebuild => self.still_plays(pl, ti.ttn),
                    _ => false,
                };
                let pl = if keep { prev } else { self.linear_title(&st) };
                match pl {
                    Some(pl) => {
                        p.kind = "title".into();
                        match self.build_title(&st, &pl, &mut p) {
                            Err(e) => fail(&mut p, &e),
                            Ok(()) => self.playing = Some(pl),
                        }
                    }
                    None => {
                        // Interactive or branching title cells (games, quizzes, stills) play cell by
                        // cell like a menu so their buttons and commands work.
                        p.kind = "menu".into();
                        if let Err(e) = self.build_menu(&st, &mut p) {
                            fail(&mut p, &e);
                        }
                    }
                }
            }
            StepKind::Menu => {
                p.kind = "menu".into();
                if let Err(e) = self.build_menu(&st, &mut p) {
                    fail(&mut p, &e);
                }
            }
        }
        let t = self.nav.registers().sprm[SPRM_NAV_TIMER];
        if t > 0 && p.kind != "stop" {
            p.timer_sec = f64::from(t);
        }
        self.current = Some(p.clone());
        p
    }

    /// Says a stream being played is still the right one for a step in a title, so a rebuild (an
    /// audio change, a seek) can keep it.
    fn still_plays(&mut self, pl: &Playing, ttn: i64) -> bool {
        if let Some(titles) = &pl.titles {
            return match self.plan() {
                Some(fp) if Arc::ptr_eq(&fp.ts, &pl.ts) => titles.contains(&ttn),
                _ => false,
            };
        }
        pl.ts.number == ttn && self.title(ttn).is_some_and(|t| Arc::ptr_eq(&t, &pl.ts))
    }

    /// The flattened title (cached per session). A title whose film only its own commands put
    /// together is read the way the engine's ranking read it: its chapter table alone would give a
    /// fragment.
    fn title(&mut self, ttn: i64) -> Option<Arc<TitleSummary>> {
        let angle = self.angle(ttn);
        let key = ttn * 16 + angle;
        if let Some(ts) = self.titles.get(&key) {
            return ts.clone();
        }
        let mut ts = self.opened.disc.title_angle(ttn, angle).map(Arc::new);
        if angle == 1
            && let Some(c) = self.opened.analyze().candidate(ttn)
            && c.path == "commands"
            && let Some(s) = c.summary.clone()
            && !s.cells.is_empty()
        {
            ts = Some(s);
        }
        self.titles.insert(key, ts.clone());
        ts
    }

    /// The camera angle to play for a title, 1 when it has only one.
    fn angle(&self, ttn: i64) -> i64 {
        let n = self
            .opened
            .disc
            .vmg
            .as_ref()
            .and_then(|v| v.titles.get((ttn - 1).max(0) as usize).filter(|_| ttn >= 1))
            .map_or(1, |t| t.angles);
        let a = i64::from(self.nav.registers().sprm[SPRM_ANGLE]);
        if a < 1 || a > n { 1 } else { a }
    }

    /// Changes the camera angle of the title playing and continues at the same moment.
    fn switch_angle(&mut self, angle: i64, pos: f64) -> Presentation {
        let cur = self.current_or_stop();
        let ttn = match (&cur.title, cur.kind.as_str(), &self.playing) {
            (Some(t), "title", Some(_)) => t.ttn,
            _ => {
                self.nav.set_angle(angle);
                return cur;
            }
        };
        self.nav.set_angle(angle);
        let Some(ts) = self.title(ttn) else { return cur };
        if ts.cells.is_empty() {
            return cur;
        }
        let k = ts.cells.iter().rposition(|c| c.start <= pos + 0.01).unwrap_or(0);
        self.nav.sync_title_cell(ts.cells[k].pgcn, ts.cells[k].cell_n);
        self.playing = Some(Playing { ts, idx: k, titles: None });
        self.seek_to = pos;
        self.present_current(true)
    }

    /// Decides whether a title step can play as one continuous stream from its current cell: the cell
    /// must be part of the title's normal chain, nothing in that chain may pause (stills) or loop,
    /// and the cell must not carry buttons. Anything else is played cell by cell.
    fn linear_title(&mut self, st: &Step) -> Option<Playing> {
        let ti = st.title.as_ref()?;
        if st.r#loop || st.hold || st.still_sec != 0.0 {
            return None;
        }
        // A cell of the feature plays the feature: every title the disc chains into the film, on one
        // timeline.
        let mut found: Option<Found> = None;
        if let Some(fp) = self.plan()
            && self.angle(fp.ts.number) == 1
            && let Some(i) = fp.find(ti.ttn, st.pgcn, st.cell_n)
        {
            found = Some((fp.ts.clone(), Some(fp.titles.clone()), i));
        }
        let (ts, titles, idx) = match found {
            Some(f) => f,
            None => {
                let ts = self.title(ti.ttn)?;
                let i = ts.cells.iter().position(|c| c.pgcn == st.pgcn && c.cell_n == st.cell_n)?;
                (ts, None, i)
            }
        };
        let disc = self.opened.disc.clone();
        let v = disc.vts.get(&ts.vts)?;
        for c in &ts.cells[idx..] {
            if c.cell.still_time != 0 || c.pgcn < 1 || c.pgcn > v.pgcs.len() as i64 {
                return None;
            }
            // Short chains that set a highlight are interactive screens; a feature film never is,
            // whatever its commands do for the menu afterwards. Random and shuffle chains pick
            // their programs as they play.
            let p = v.pgcs[(c.pgcn - 1) as usize].pgc.as_ref()?;
            if p.still_time != 0 || p.playback_mode != 0 || (p.sets_highlight() && p.duration < 600.0) {
                return None;
            }
        }
        // Look for in-title buttons. Short cells (extras, games) are scanned in full because their
        // buttons often appear only near the end; long feature cells only at the start. Scans are
        // cached.
        let hops = if st.cell_duration <= 300.0 { 0 } else { 48 };
        let pic = self.opened.menu(space_for(st.domain, st.vts), st.first_sector, st.last_sector, &self.scan_options(st, hops));
        if let Ok(pic) = pic
            && pic.buttons.iter().any(|b| !b.inert)
        {
            return None;
        }
        Some(Playing { ts, idx, titles })
    }

    fn video_attr(&self, st: &Step) -> VideoAttr {
        let d = &self.opened.disc;
        match st.domain {
            Domain::Vtsm => {
                if let Some(v) = d.vts.get(&st.vts) {
                    return v.menu_video.clone();
                }
            }
            Domain::Vts => {
                if let Some(v) = d.vts.get(&st.vts) {
                    return v.video.clone();
                }
            }
            _ => {}
        }
        d.vmg.as_ref().map(|v| v.menu_video.clone()).unwrap_or_default()
    }

    /// The menu scan options for a step. Inside a title the highlight belongs to the sub-picture
    /// stream the disc selected.
    fn scan_options(&self, st: &Step, max_hops: i64) -> MenuScanOptions {
        let mut o = MenuScanOptions {
            palette: st.palette,
            video: self.video_attr(st),
            wide: self.prefs.wide,
            nav_button: st.default_button,
            max_hops,
            ..Default::default()
        };
        if let Some(pgc) = self.nav.step_pgc(st) {
            let n = if st.domain == Domain::Vts { usize::from(self.nav.registers().sprm[SPRM_SUBP] & 31) } else { 0 };
            o.subp_control = pgc.subp_control[n].or(pgc.subp_control[0]);
        }
        o
    }

    fn build_menu(&mut self, st: &Step, p: &mut Presentation) -> Result<(), BoxError> {
        let sp = space_for(st.domain, st.vts);
        let pic = match self.opened.menu(sp, st.first_sector, st.last_sector, &self.scan_options(st, 0)) {
            Ok(pic) => pic,
            Err(DvdError::NoNav) => {
                // The cell does not start with a NAV pack (damaged sectors, junk cells): play what is
                // there without buttons rather than stop.
                let v = self.video_attr(st);
                let (w, h) = v.size();
                MenuPicture {
                    aspect: if v.wide { 16.0 / 9.0 } else { 4.0 / 3.0 },
                    no_buttons: true,
                    frame_w: w,
                    frame_h: h,
                    ..Default::default()
                }
            }
            Err(e) if self.drive => {
                let _ = e;
                return Err(unreadable().into());
            }
            Err(e) => return Err(e.into()),
        };
        if pic.scrambled {
            return Err(protected().into());
        }
        note(MENUS, || {
            let place = format!("{} {} chain {} cell {}", st.domain, st.vts, st.pgcn, st.cell_n);
            format!("menu read from {place}: {} buttons, {} by {}", pic.buttons.len(), pic.frame_w, pic.frame_h)
        });
        let serial = st.serial;
        let (lp, is_still) = (st.r#loop, holds_a_picture(st));
        let mut m = self.menu_media(sp, st)?;
        let mut menu = Menu {
            width: pic.frame_w,
            height: pic.frame_h,
            aspect: "4:3".into(),
            selected: pic.default_button,
            art: serial,
            buttons_from_sec: pic.buttons_from_sec,
            has_highlights: pic.has_highlights,
            buttons: Vec::new(),
            forced_action: pic.forced_action,
            action_at_sec: pic.action_at_sec,
            in_title: st.domain == Domain::Vts,
            ..Default::default()
        };
        if pic.aspect > 1.5 {
            menu.aspect = "16:9".into();
        }
        m.aspect = menu.aspect.clone();
        // Most discs end the highlight with the cell (then a still holds it); only an earlier end
        // takes the buttons away.
        let u = pic.buttons_until_sec;
        if u > 0.0 && !is_still && !lp && u < st.cell_duration - 0.5 {
            menu.buttons_until_sec = u;
        }
        for b in pic.buttons.iter().filter(|b| !b.inert) {
            menu.buttons.push(ButtonView {
                n: b.n,
                x1: b.x0,
                y1: b.y0,
                x2: b.x1,
                y2: b.y1,
                up: b.up,
                down: b.down,
                left: b.left,
                right: b.right,
                auto: b.auto,
                lit: b.select.as_ref().is_some_and(|s| s.opaque()),
                ..Default::default()
            });
        }
        menu.has_overlay = pic.normal.is_some();
        p.media = Some(m);
        p.menu = Some(menu);
        self.menus.insert(serial, Art { pic, overlay: HashMap::new(), highlights: HashMap::new() });
        self.menus.retain(|k, _| *k >= serial - 4);
        Ok(())
    }

    /// The stream of a menu's cell. Its shape isn't told here: the menu's picture says it.
    fn menu_media(&mut self, sp: Space, st: &Step) -> Result<Media, BoxError> {
        let segs = self.step_extents(sp, st)?;
        let token = format!("m-{}-{}-{}-{}", st.domain_name, st.vts, st.pgcn, st.cell_n);
        let mut m = self.placer.media("mpeg", &token, &[segs], &[st.cell_duration])?;
        m.video = VIDEO_STREAM_ID;
        m.r#loop = st.r#loop;
        m.duration = st.cell_duration;
        m.deinterlace = true;
        m.still_sec = if st.still_sec.is_infinite() { -1.0 } else { st.still_sec };
        if !holds_a_picture(st) {
            if st.domain == Domain::Vts {
                let id = self.opened.disc.vts.get(&st.vts).map_or(0, |v| self.title_audio(v, self.nav.step_pgc(st).as_deref()));
                if id > 0 {
                    m.audio = id;
                    m.token.push_str(&format!("-a{id:x}"));
                }
            } else {
                m.audio_first = true;
            }
        }
        Ok(m)
    }

    /// The menu clip that plays when the one showing has ended, found by a copy of the navigator so that nothing
    /// changes (Go: `prefetchNext`). A clip that loops or waits for the viewer has none, and neither has a scrambled
    /// one: when the disc gets there it is refused in words.
    fn next_menu_clip(&mut self) -> Option<Media> {
        let m = self.current.as_ref().filter(|p| p.kind == "menu").and_then(|p| p.media.as_ref())?;
        if m.r#loop || m.still_sec < 0.0 {
            return None;
        }
        let mut ahead = self.nav.clone();
        let st = quietly(|| ahead.cell_ended());
        if st.kind != StepKind::Menu {
            return None;
        }
        let sp = space_for(st.domain, st.vts);
        if sample_scrambled(&self.opened, sp, st.first_sector, SAMPLE_SECTORS) != Some(false) {
            return None;
        }
        // Built as it will be then, with the registers as the disc leaves them.
        let now = std::mem::replace(&mut self.nav, ahead);
        let built = self.menu_media(sp, &st);
        let wide = self.video_attr(&st).wide;
        self.nav = now;
        let mut m = built.ok()?;
        m.aspect = if wide { "16:9" } else { "4:3" }.into();
        Some(m)
    }

    /// The video of the step's cell, following only that cell's VOBUs when it is interleaved
    /// (multi-angle blocks, seamless branching).
    fn step_extents(&self, sp: Space, st: &Step) -> Result<Vec<crate::open::FileExtent>, BoxError> {
        if let Some(p) = self.nav.step_pgc(st)
            && st.cell_n >= 1
            && st.cell_n <= p.cells.len() as i64
        {
            let c = &p.cells[(st.cell_n - 1) as usize];
            if c.interleaved || c.block_type == 1 {
                let ext = self.opened.cell_extents(sp, c)?;
                if !ext.is_empty() {
                    return Ok(ext);
                }
            }
        }
        let ext = self.opened.range_extents(sp, st.first_sector, st.last_sector)?;
        if ext.is_empty() {
            return Err("the video of this menu is missing from the disc".into());
        }
        Ok(ext)
    }

    /// The MPEG-PS stream id of the audio the viewer hears in a title-domain step, 0 when the title
    /// set has no audio.
    fn title_audio(&self, v: &VTS, pgc: Option<&PGC>) -> i64 {
        if v.audio.is_empty() {
            return 0;
        }
        let mut n = usize::from(self.nav.registers().sprm[SPRM_AUDIO] & 7);
        if n >= v.audio.len() {
            n = 0;
        }
        let mut phys = n as i64;
        if let Some(p) = pgc
            && p.audio_control[n] >= 0
        {
            phys = p.audio_control[n];
        }
        v.audio[n].stream_id(phys)
    }

    fn build_title(&mut self, st: &Step, pl: &Playing, p: &mut Presentation) -> Result<(), BoxError> {
        let ts = pl.ts.clone();
        let ti = st.title.as_ref().ok_or("this step has no title")?;
        // The title the stream is known by: the one the feature starts at, whichever of its titles
        // the navigator is in.
        let ttn = ts.number;
        let sp = Space { domain: Domain::Vts, vts: ts.vts };
        let first = ts.cells.get(pl.idx).ok_or("this title has no cells")?;
        let looked = (ttn, self.angle(ttn), pl.titles.is_some());
        let bad = match self.looked.get(&looked) {
            Some(bad) => *bad,
            None => {
                let bad = title_scrambled(&self.opened, sp, &ts);
                self.looked.insert(looked, bad);
                bad
            }
        };
        if bad {
            return Err(protected().into());
        }
        let mut start = first.start;
        if self.seek_to > 0.0 {
            start = self.seek_to; // stream change: continue exactly where the viewer was
        } else if st.resumed && self.resume_at > 0.0 && self.resume_at < first.cell.duration {
            start += self.resume_at;
        }
        self.seek_to = 0.0;
        self.resume_at = 0.0;
        let disc = self.opened.disc.clone();
        let v = disc.vts.get(&ts.vts).ok_or("this title's data is missing from the disc")?;
        let pgc = self.nav.step_pgc(st);
        self.pick_default_streams(v, pgc.as_deref());
        let (audio_n, sub_raw) = {
            let r = self.nav.registers();
            (usize::from(r.sprm[SPRM_AUDIO] & 7), i64::from(r.sprm[SPRM_SUBP]))
        };
        let sub_n = if sub_raw & 0x40 != 0 { sub_raw & 31 } else { -1 };
        let audio_id = self.title_audio(v, pgc.as_deref());
        let mut parts = Vec::with_capacity(ts.cells.len());
        let mut durations = Vec::with_capacity(ts.cells.len());
        for c in &ts.cells {
            parts.push(self.opened.cell_extents(sp, &c.cell)?);
            durations.push(c.cell.duration);
        }
        let angle = self.angle(ttn);
        let mut token = format!("t{ttn}-x{audio_id:x}-g{angle}");
        if pl.titles.is_some() {
            token.push_str("-f");
        }
        let karaoke = self.no_vocals && audio_n < v.audio.len() && v.audio[audio_n].karaoke();
        if karaoke {
            token.push_str("-nv");
        }
        let mut m = self.placer.media("mpeg", &token, &parts, &durations)?;
        m.video = VIDEO_STREAM_ID;
        m.audio = audio_id;
        m.duration = ts.duration;
        m.deinterlace = true;
        m.front_only = karaoke;
        let (fw, fh) = ts.video.size();
        m.aspect = if ts.video.wide { "16:9" } else { "4:3" }.into();
        if start > 0.0 {
            let loc = self.locate_in(&ts, start)?;
            m.start_sec = start;
            m.start_offset = loc.offset;
            m.start_at = loc.sec;
            m.start_pts = loc.pts;
        }
        let aspect = m.aspect.clone();
        p.media = Some(m);
        let mut chapter = ti.pttn;
        if pl.titles.is_some() {
            // The feature's chapters are counted along the whole of it.
            chapter = 1;
            for (i, c) in ts.chapters.iter().enumerate() {
                if *c <= start + 0.5 {
                    chapter = i as i64 + 1;
                }
            }
        }
        let mut tv = TitleView {
            ttn,
            chapter,
            duration: ts.duration,
            start_sec: start,
            chapters: ts.chapters.clone(),
            audio_n: audio_n as i64,
            sub_n,
            audio: Vec::new(),
            subtitles: Vec::new(),
            frame_w: fw,
            frame_h: fh,
            aspect,
            forced_stream: self.forced_stream(v, pgc.as_deref(), sub_raw),
            angle,
            angles: 1,
            ..Default::default()
        };
        if karaoke {
            tv.audio_n = audio_n as i64 | KARAOKE_OFF;
        }
        if let Some(pgc) = &pgc {
            tv.locks = uop_locks(pgc.uops);
            for c in &pgc.palette {
                let (r, g, b) = ycrcb_to_rgb((c >> 16 & 0xff) as i32, (c >> 8 & 0xff) as i32, (c & 0xff) as i32);
                tv.palette.push(format!("{r:02x}{g:02x}{b:02x}"));
            }
        }
        if let Some(t) = disc.vmg.as_ref().and_then(|v| v.titles.get(ttn.max(1) as usize - 1)).filter(|t| ttn >= 1 && t.angles > 1) {
            tv.angles = t.angles;
        }
        for (i, a) in v.audio.iter().enumerate() {
            if let Some(p) = &pgc
                && i < 8
                && p.audio_control[i] < 0
            {
                continue; // not present in this title
            }
            let purpose = if a.karaoke() { "Karaoke with vocals".to_string() } else { a.purpose().to_string() };
            tv.audio.push(Track {
                n: i as i64,
                language: a.language.clone(),
                codec: a.codec.clone(),
                channels: a.channels,
                purpose,
                ..Default::default()
            });
            if a.karaoke() {
                tv.audio.push(Track {
                    n: i as i64 | KARAOKE_OFF,
                    language: a.language.clone(),
                    codec: a.codec.clone(),
                    channels: 2,
                    purpose: "Karaoke, sing along".into(),
                    ..Default::default()
                });
            }
        }
        for (i, sub) in v.subp.iter().enumerate() {
            if let Some(p) = &pgc
                && p.subp_control.get(i).is_some_and(Option::is_none)
            {
                continue;
            }
            tv.subtitles.push(Track {
                n: i as i64,
                language: sub.language.clone(),
                purpose: sub.purpose().to_string(),
                id: 0x20 + physical_sub(pgc.as_deref(), i, ts.video.wide, self.prefs.wide),
                ..Default::default()
            });
        }
        p.title = Some(tv);
        Ok(())
    }

    /// The stream whose forced subtitles show even with subtitles off: the one showing, else the one
    /// the viewer last chose, else the one in the viewer's language, else -1.
    fn forced_stream(&self, v: &VTS, pgc: Option<&PGC>, sub_raw: i64) -> i64 {
        let ok = |n: i64| {
            n >= 0 && (n as usize) < v.subp.len() && pgc.is_none_or(|p| p.subp_control.get(n as usize).is_some_and(Option::is_some))
        };
        if ok(sub_raw & 31) {
            return sub_raw & 31;
        }
        if let Some(n) = self.last_sub.filter(|n| ok(*n)) {
            return n;
        }
        let want = &self.prefs.subtitle_language;
        if !want.is_empty()
            && let Some(i) = v.subp.iter().enumerate().position(|(i, s)| ok(i as i64) && s.language.eq_ignore_ascii_case(want))
        {
            return i as i64;
        }
        -1
    }

    /// Applies the viewer's language preferences when the disc has not chosen streams itself.
    fn pick_default_streams(&mut self, v: &VTS, pgc: Option<&PGC>) {
        let (audio, subp) = {
            let r = self.nav.registers();
            (usize::from(r.sprm[SPRM_AUDIO]), usize::from(r.sprm[SPRM_SUBP]))
        };
        let avail = |i: usize| pgc.is_none_or(|p| i < 8 && p.audio_control[i] >= 0);
        if audio >= v.audio.len() || !avail(audio) {
            let want = &self.prefs.audio_language;
            let mut pick = v
                .audio
                .iter()
                .enumerate()
                .position(|(i, a)| avail(i) && a.purpose().is_empty() && !want.is_empty() && a.language.eq_ignore_ascii_case(want));
            if pick.is_none() {
                pick = (0..v.audio.len()).find(|&i| avail(i));
            }
            if let Some(i) = pick {
                self.nav.set_audio(i as i64);
            }
        }
        if subp & 31 >= v.subp.len() || pgc.is_some_and(|p| p.subp_control[subp & 31].is_none()) {
            let want = self.prefs.subtitle_language.clone();
            if !want.is_empty()
                && let Some(i) = v.subp.iter().enumerate().position(|(i, sa)| {
                    pgc.is_none_or(|p| p.subp_control[i].is_some()) && sa.purpose().is_empty() && sa.language.eq_ignore_ascii_case(&want)
                })
            {
                self.nav.set_subpicture(i as i64, true);
            }
        }
    }

    // ---------------------------------------------------------------------------------------
    // Seeking
    // ---------------------------------------------------------------------------------------

    /// Finds the VOBU to start decoding from for a position in a title laid out as `ts`.
    fn locate_in(&self, ts: &TitleSummary, sec: f64) -> Result<Location, BoxError> {
        let sp = Space { domain: Domain::Vts, vts: ts.vts };
        if ts.cells.is_empty() {
            return Ok(Location { offset: 0, sec: 0.0, pts: -1 });
        }
        let k = ts.cells.iter().take_while(|c| c.start <= sec + 0.01).count().saturating_sub(1);
        let mut base = 0i64;
        for c in &ts.cells[..k] {
            for e in self.opened.cell_extents(sp, &c.cell)? {
                base += e.length;
            }
        }
        let cell = &ts.cells[k];
        let here = Location { offset: base, sec: cell.start, pts: -1 };
        let into = sec - cell.start;
        if into < 1.0 {
            return Ok(here);
        }
        let runs = self.opened.cell_ranges(sp, &cell.cell)?;
        let sectors: i64 = runs.iter().map(|r| i64::from(r.last) - i64::from(r.first) + 1).sum();
        if sectors <= 0 || cell.cell.duration <= 0.0 {
            return Ok(here);
        }
        let rd = self.opened.reader(sp)?;
        // The VOBU address map says where every VOBU starts: the search reads one sector (the NAV pack) per step
        // and lands on the very VOBU. A map that doesn't match the disc is left for the search by reading.
        let starts = vobu_starts(self.opened.vobu_map(sp), &runs);
        if let Some((at, ptm, first)) = seek_by_map(rd.as_ref(), &runs, &starts, sectors, into, cell.cell.duration) {
            return Ok(Location { offset: base + at * SECTOR as i64, sec: cell.start + (ptm - first) / 90000.0, pts: ptm as i64 });
        }
        let Some((_, first)) = nav_at(rd.as_ref(), &runs, 0) else { return Ok(here) };
        let first = f64::from(first);
        let target = first + into * 90000.0;
        // Narrow in on the VOBU by interpolating between what is known: a few reads are enough,
        // since bit rates change slowly. Interpolation alone can creep towards the answer from one
        // side, so a repeat on the same side halves.
        let (mut lo, mut lo_ptm) = (0i64, first);
        let (mut hi, mut hi_ptm) = (sectors, first + cell.cell.duration * 90000.0);
        let mut best = Location { offset: base, sec: cell.start, pts: first as i64 };
        let mut side = 0i32;
        let mut i = 0;
        while i < 14 && hi - lo > 64 && hi_ptm > lo_ptm {
            i += 1;
            let mut guess = lo + ((hi - lo) as f64 * (target - lo_ptm) / (hi_ptm - lo_ptm)) as i64;
            if !(-1..=1).contains(&side) {
                guess = lo + (hi - lo) / 2;
            }
            guess = guess.clamp(lo + 1, (hi - 1).max(lo + 1));
            match nav_at(rd.as_ref(), &runs, guess) {
                Some((at, ptm)) if at < hi => {
                    let ptm = f64::from(ptm);
                    if ptm <= target {
                        lo = at;
                        lo_ptm = ptm;
                        side = side.max(0) + 1;
                        best = Location { offset: base + at * SECTOR as i64, sec: cell.start + (ptm - first) / 90000.0, pts: ptm as i64 };
                        if target - ptm < 90000.0 {
                            break; // under a second to decode through
                        }
                    } else {
                        hi = at;
                        hi_ptm = ptm;
                        side = side.min(0) - 1;
                    }
                }
                _ => {
                    hi_ptm = lo_ptm + (hi_ptm - lo_ptm) * (guess - lo) as f64 / (hi - lo) as f64;
                    hi = guess;
                    side = side.min(0) - 1;
                }
            }
        }
        Ok(best)
    }
}

/// The VOBU starts an address map lists inside a cell's runs, as positions in the runs (sectors from the cell's
/// start).
fn vobu_starts(map: &[u32], runs: &[SectorRange]) -> Vec<i64> {
    let mut out = Vec::new();
    let mut at = 0i64;
    for r in runs {
        let from = map.partition_point(|&v| v < r.first);
        let to = map.partition_point(|&v| v <= r.last).max(from);
        out.extend(map[from..to].iter().map(|&v| at + i64::from(v - r.first)));
        at += i64::from(r.last) - i64::from(r.first) + 1;
    }
    out
}

/// The start time of the VOBU whose NAV pack is at a position in the runs: one sector read. `None` when that
/// sector isn't a NAV pack.
fn nav_one(rd: &dyn SectorReader, runs: &[SectorRange], index: i64) -> Option<u32> {
    let (r, off) = run_at(runs, index)?;
    let buf = rd.read_sectors(r.first + off as u32, 1).ok()?;
    if buf.len() < SECTOR {
        return None;
    }
    scan_sectors(&buf[..SECTOR], index as u32).navs.into_iter().next().and_then(|n| n.pci).map(|p| p.vobu_start_ptm)
}

/// Finds the VOBU playing `into` seconds into a cell of `dur` seconds from the VOBU starts its address map lists
/// (`starts`, positions in the runs, `sectors` in all): interpolating on the start times read, one NAV pack per
/// step, and halving when the guesses keep falling on one side. Gives the VOBU's position, its start time and
/// the cell's first start time, or `None` when the map doesn't start at the cell or names a sector that isn't a
/// NAV pack, and can't be trusted.
fn seek_by_map(rd: &dyn SectorReader, runs: &[SectorRange], starts: &[i64], sectors: i64, into: f64, dur: f64) -> Option<(i64, f64, f64)> {
    if starts.first() != Some(&0) {
        return None;
    }
    let first = f64::from(nav_one(rd, runs, 0)?);
    let target = first + into * 90000.0;
    let pos = |k: usize| starts.get(k).copied().unwrap_or(sectors);
    let (mut lo, mut lo_ptm) = (0usize, first);
    let (mut hi, mut hi_ptm) = (starts.len(), first + dur * 90000.0);
    let mut side = 0i32;
    // Under a second to decode through is close enough; the steps are bounded however the times run.
    for _ in 0..64 {
        if hi - lo <= 1 || target - lo_ptm < 90000.0 {
            break;
        }
        let k = if (-1..=1).contains(&side) && hi_ptm > lo_ptm {
            let (a, b) = (pos(lo), pos(hi));
            let guess = a + ((b - a) as f64 * ((target - lo_ptm) / (hi_ptm - lo_ptm)).clamp(0.0, 1.0)) as i64;
            starts.partition_point(|&s| s <= guess).saturating_sub(1)
        } else {
            lo + (hi - lo) / 2
        };
        let k = k.clamp(lo + 1, hi - 1);
        let ptm = f64::from(nav_one(rd, runs, starts[k])?);
        if ptm <= target {
            (lo, lo_ptm) = (k, ptm);
            side = side.max(0) + 1;
        } else {
            (hi, hi_ptm) = (k, ptm);
            side = side.min(0) - 1;
        }
    }
    Some((pos(lo), lo_ptm, first))
}

/// Reads the first NAV pack at or after a position (in sectors of the cell's runs), reading little:
/// on a real drive every seek costs. Gives its sector in the runs and its start time.
fn nav_at(rd: &dyn SectorReader, runs: &[SectorRange], mut index: i64) -> Option<(i64, u32)> {
    const CHUNK: i64 = 32;
    for _ in 0..32 {
        let (r, off) = run_at(runs, index)?;
        let n = (i64::from(r.last) - i64::from(r.first) + 1 - off).min(CHUNK);
        let buf = rd.read_sectors(r.first + off as u32, n).ok()?;
        if buf.len() < SECTOR {
            return None;
        }
        for nv in scan_sectors(&buf, index as u32).navs {
            if let Some(p) = nv.pci {
                return Some((i64::from(nv.sector), p.vobu_start_ptm));
            }
        }
        index += n;
    }
    None
}

fn run_at(runs: &[SectorRange], mut index: i64) -> Option<(SectorRange, i64)> {
    if index < 0 {
        return None;
    }
    for r in runs {
        let n = i64::from(r.last) - i64::from(r.first) + 1;
        if index < n {
            return Some((*r, index));
        }
        index -= n;
    }
    None
}

impl Session for DvdSession {
    fn info(&self) -> Info {
        let r = self.opened.analyze();
        let mut titles = Vec::new();
        for t in self.opened.disc.titles() {
            let mut ti = TitleInfo { n: t.number, duration: t.duration, chapters: t.chapters.len() as i64, main: t.number == r.main };
            // A title its commands put together is as long as the ranking read it.
            if let Some(c) = r.candidate(t.number)
                && c.path == "commands"
            {
                ti.duration = c.duration;
                ti.chapters = c.chapters;
            }
            titles.push(ti);
        }
        let d = &self.opened.disc;
        let has_menus =
            d.vmg.as_ref().is_some_and(|v| v.first_play.is_some() || !v.menus.is_empty()) || d.vts.values().any(|v| !v.menus.is_empty());
        Info { kind: "dvd".into(), label: self.opened.label.clone(), main: r.main, titles, has_menus, ..Default::default() }
    }

    fn start(&mut self, how: &Start) -> Presentation {
        match how {
            Start::Disc => {
                let st = self.nav.start();
                self.show(st)
            }
            Start::Menu { menu, vts } => {
                let st = self.nav.open_menu(menu, *vts);
                self.show(st)
            }
            Start::Title { ttn, chapter } => self.play_title(*ttn, (*chapter).max(1)),
            Start::From { ttn, chapter, sec } => self.play_from(*ttn, *chapter, *sec),
            // A Blu-ray's play item has no meaning on a DVD: the title from its start.
            Start::Item { ttn, .. } => self.play_title(*ttn, 1),
        }
    }

    fn current(&self) -> Presentation {
        self.current_or_stop()
    }

    fn do_action(&mut self, a: Action) -> Presentation {
        if let Some(st) = self.tick() {
            return self.show(st);
        }
        let cur = self.current_or_stop();
        if let Some(lock) = locked_by(&a, &cur, &self.prefs) {
            let mut p = cur;
            p.reason = format!("The disc doesn't allow that here ({lock}).");
            return p;
        }
        if a.kind != "tick" {
            note(NAV, || format!("the player: {} {} at {:.1} s", word(&a.kind), word(&a.key), a.position_sec));
        }
        match a.kind.as_str() {
            "tick" => cur,
            "press" => self.press(a.button),
            "select" => {
                let st = self.nav.select_button(a.button);
                self.show(st)
            }
            "pointer" => self.pointer(a.x, a.y),
            "key" => {
                if matches!(a.key.as_str(), "menu" | "root" | "title" | "return") {
                    self.sync_position(a.position_sec);
                }
                self.key_press(&a.key)
            }
            "ended" => self.ended(),
            "title" => self.play_title(a.ttn, a.chapter),
            "menu" => {
                let kind = if a.menu.is_empty() { "root" } else { a.menu.as_str() };
                self.sync_position(a.position_sec);
                let st = self.nav.menu_key(kind);
                self.show(st)
            }
            "resume" => {
                let st = self.nav.resume();
                self.show(st)
            }
            "chapter" => {
                let st = if a.chapter > 0 { self.nav.next_chapter() } else { self.nav.prev_chapter() };
                self.show(st)
            }
            "audio" => {
                // A stream number with 0x100 is a karaoke stream without its vocals. A stream the title
                // doesn't have changes nothing.
                if !self.nav.set_audio(a.stream & !KARAOKE_OFF) {
                    return cur;
                }
                self.no_vocals = a.stream & KARAOKE_OFF != 0;
                if cur.kind == "title" {
                    self.sync_position(a.position_sec);
                    self.seek_to = a.position_sec;
                    return self.present_current(true);
                }
                cur
            }
            "angle" => self.switch_angle(a.stream, a.position_sec),
            "subtitle" => {
                // Subtitles are decoded with the stream: no new stream, no restart. A stream the title
                // doesn't have changes nothing.
                if !self.nav.set_subpicture(a.stream, a.on) {
                    return cur;
                }
                self.last_sub = Some(a.stream & 31);
                if cur.kind == "title"
                    && let Some(mut tv) = cur.title.clone()
                {
                    tv.sub_n = if a.on { a.stream } else { -1 };
                    tv.forced_stream = a.stream & 31;
                    let mut p = cur;
                    p.title = Some(tv);
                    self.current = Some(p.clone());
                    return p;
                }
                cur
            }
            _ => cur,
        }
    }

    fn upcoming(&mut self) -> Option<Media> {
        self.next_menu_clip()
    }

    fn locate(&mut self, sec: f64) -> Result<Location, BoxError> {
        match &self.playing {
            None => Ok(Location { offset: 0, sec: 0.0, pts: -1 }),
            Some(pl) => self.locate_in(&pl.ts.clone(), sec),
        }
    }

    fn art(&mut self, art: i64, kind: &str, n: i64, _f: i64, size: Option<(u32, u32)>) -> Option<Vec<u8>> {
        self.art_at(art, kind, n, size)
    }

    fn sound(&mut self, _id: i64) -> Option<Vec<u8>> {
        None // DVDs have no button sounds
    }

    fn subtitles(&mut self, ttn: i64, n: i64, from: f64, to: f64) -> Result<Vec<SubEvent>, BoxError> {
        let mut ts = self.title(ttn);
        if let Some(pl) = &self.playing
            && pl.titles.is_some()
            && pl.ts.number == ttn
        {
            ts = Some(pl.ts.clone()); // the feature's own timeline
        }
        let ts = ts.ok_or("no such title or stream")?;
        self.subs.events(&self.opened, &ts, n, from, to, self.prefs.wide)
    }

    fn sub_pic(&mut self, key: &str) -> Option<Vec<u8>> {
        let (key, want) = sized_key(key);
        self.sub_pic_at(key, want)
    }

    fn close(&mut self) -> Result<(), BoxError> {
        self.opened.close().map_err(Into::into)
    }
}
