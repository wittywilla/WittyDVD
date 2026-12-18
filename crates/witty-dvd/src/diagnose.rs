// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The disc check (Go: package `diagnose`): what an administrator is told about a DVD. It reads the
//! index files one by one, opens the disc, samples packs for scrambling, lists what the disc holds,
//! reports how the tables were mended and how the film was chosen, and can press every button of every
//! menu to find the ones that lead nowhere. It writes down counts and numbers, never disc content, so a
//! report is safe to send with a bug report. Nothing is decrypted.
//!
//! The check reports through a [`Job`]: the module's check gives it progress and a way to stop it.

use std::collections::{HashMap, HashSet, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use witty_disc_fs::DiscFs;

use crate::menu::{MenuScanOptions, SectorReader, scan_menu};
use crate::open::{DvdError, Opened, Space, space_for};
use crate::player::SharedFs;
use crate::*;

/// The most screens a crawl visits.
pub const MAX_SCREENS: usize = 300;
/// The most cells a crawl runs through looking for something to press.
pub const MAX_SETTLE_CELLS: usize = 400;
/// The most different dead ends a crawl lists.
pub const MAX_DEAD_ENDS: usize = 50;
/// How many crashes end a crawl.
pub const MAX_CRASHES: usize = 3;
/// How long a crawl may take.
pub const CRAWL_BUDGET: Duration = Duration::from_secs(600);
/// Past this many seconds a title is the film: a walk stops there.
pub const LONG_TITLE_SEC: f64 = 600.0;

/// What is said to someone whose disc is scrambled.
pub const ENCRYPTED_ADVICE: &str =
    "Encrypted discs aren't supported, and nothing here can change that. A disc without copy protection will play.";

/// How bad a finding is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    /// All is well.
    Ok,
    /// Something to know.
    Info,
    /// Something that may matter.
    Warn,
    /// Something wrong.
    Problem,
}

/// One thing found.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Finding {
    /// How bad it is.
    pub severity: Severity,
    /// A short title.
    pub title: String,
    /// What it is.
    pub what: String,
    /// What to do about it.
    pub fix: String,
    /// The lines under it.
    pub details: Vec<String>,
    /// How many more lines there were than are shown.
    pub more: usize,
}

impl Finding {
    /// A finding with a title and a text.
    pub fn new(severity: Severity, title: impl Into<String>, what: impl Into<String>) -> Finding {
        Finding { severity, title: title.into(), what: what.into(), fix: String::new(), details: Vec::new(), more: 0 }
    }

    fn fix(mut self, fix: impl Into<String>) -> Finding {
        self.fix = fix.into();
        self
    }

    fn details(mut self, details: Vec<String>) -> Finding {
        self.details = details;
        self
    }

    fn more(mut self, more: usize) -> Finding {
        self.more = more;
        self
    }
}

/// What a check reports to: progress, findings, and whether to stop.
pub trait Job: Send + Sync {
    /// Says what the check is doing now and how far along it is (0 to 1).
    fn step(&self, phase: &str, fraction: f64);
    /// Says how far along the check is (0 to 1).
    fn progress(&self, fraction: f64);
    /// Adds a finding.
    fn add(&self, finding: Finding);
    /// Gives the disc's name when nothing else did.
    fn set_label(&self, label: &str);
    /// Rests as long as a read took when the host is busy; false when the check should stop.
    fn rest(&self, spent: Duration) -> bool;
    /// Whether the check was told to stop.
    fn stopped(&self) -> bool;
}

/// A [`Job`] that keeps what it is told: the findings, the label and the last progress.
#[derive(Default)]
pub struct Collector {
    inner: Mutex<CollectorState>,
    stop: std::sync::atomic::AtomicBool,
    #[allow(clippy::type_complexity)]
    on_progress: Option<Box<dyn Fn(f64, &str) + Send + Sync>>,
}

#[derive(Default)]
struct CollectorState {
    findings: Vec<Finding>,
    label: String,
    phase: String,
    fraction: f64,
}

impl Collector {
    /// A collector that calls `f` with the progress and the phase every time they change.
    pub fn with_progress(f: impl Fn(f64, &str) + Send + Sync + 'static) -> Collector {
        Collector { on_progress: Some(Box::new(f)), ..Default::default() }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, CollectorState> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The findings so far.
    pub fn findings(&self) -> Vec<Finding> {
        self.lock().findings.clone()
    }

    /// The label the check gave the disc, if it did.
    pub fn label(&self) -> String {
        self.lock().label.clone()
    }

    /// The progress last reported.
    pub fn fraction(&self) -> f64 {
        self.lock().fraction
    }

    /// Tells the check to stop.
    pub fn stop(&self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

impl Job for Collector {
    fn step(&self, phase: &str, fraction: f64) {
        {
            let mut s = self.lock();
            s.phase = phase.to_string();
            s.fraction = fraction;
        }
        if let Some(f) = &self.on_progress {
            f(fraction, phase);
        }
    }
    fn progress(&self, fraction: f64) {
        let phase = {
            let mut s = self.lock();
            s.fraction = fraction;
            s.phase.clone()
        };
        if let Some(f) = &self.on_progress {
            f(fraction, &phase);
        }
    }
    fn add(&self, finding: Finding) {
        self.lock().findings.push(finding);
    }
    fn set_label(&self, label: &str) {
        self.lock().label = label.to_string();
    }
    fn rest(&self, _spent: Duration) -> bool {
        !self.stopped()
    }
    fn stopped(&self) -> bool {
        self.stop.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// What the long parts of a check are, and where they go on the progress bar.
#[derive(Clone, Debug)]
pub struct DiscOptions {
    /// Press every menu button.
    pub crawl: bool,
    /// Where the crawl starts on the progress bar.
    pub from: f64,
    /// Where it ends.
    pub to: f64,
    /// How long the crawl may take.
    pub crawl_budget: Duration,
    /// Read everything on the disc to look for damage (see [`damage`]). It runs after the check.
    pub damage: bool,
    /// Where the damage scan starts on the progress bar.
    pub damage_from: f64,
}

impl Default for DiscOptions {
    fn default() -> DiscOptions {
        DiscOptions { crawl: false, from: 0.0, to: 1.0, crawl_budget: CRAWL_BUDGET, damage: false, damage_from: 0.0 }
    }
}

/// Shares out the progress bar among the long parts of a check: where the crawl starts and ends, and where
/// the damage scan starts.
pub fn bar_spans(crawl: bool, damage: bool) -> (f64, f64, f64) {
    match (crawl, damage) {
        (true, true) => (0.2, 0.45, 0.45),
        (_, true) => (0.2, 0.2, 0.2),
        _ => (0.2, 0.98, 0.98),
    }
}

impl DiscOptions {
    /// These options with the crawl and the damage scan laid out on the progress bar as [`bar_spans`] says.
    pub fn with_bar(mut self) -> DiscOptions {
        (self.from, self.to, self.damage_from) = bar_spans(self.crawl, self.damage);
        self
    }
}

/// Says what a place in a file is used for: the file's name on the disc and a byte offset in.
pub type WhereFn = Box<dyn Fn(&str, i64) -> String + Send + Sync>;

/// What is known afterwards: whether a damage scan should expect scrambled video, and what a place in a
/// file is used for.
pub struct CheckOutcome {
    /// Some of the sampled video is scrambled.
    pub scrambled: bool,
    /// Words for a place in a file; empty when the disc was not opened.
    pub where_fn: WhereFn,
}

/// Keeps the first `max` of a list and says how many were left out.
fn clip(mut list: Vec<String>, max: usize) -> (Vec<String>, usize) {
    let total = list.len();
    list.truncate(max);
    let more = total - list.len();
    (list, more)
}

/// Runs a part of the check so that a crash in the engine is a finding, not the end of the check.
fn engine(job: &dyn Job, phase: &str, f: impl FnOnce()) -> bool {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(()) => true,
        Err(p) => {
            job.add(
                Finding::new(
                    Severity::Problem,
                    "The engine crashed on this disc",
                    format!("The disc engine crashed while {phase}. That's a bug, and is itself a useful result."),
                )
                .fix("Please send this report (it holds no disc content) with a bug report.")
                .details(vec![format!("The engine said: {}", panic_text(&p))]),
            );
            false
        }
    }
}

fn panic_text(p: &Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = p.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = p.downcast_ref::<String>() {
        s.clone()
    } else {
        "an unknown fault".to_string()
    }
}

/// Words a size.
pub fn bytes_text(n: i64) -> String {
    if n >= 1 << 30 {
        format!("{:.1} GB", n as f64 / (1u64 << 30) as f64)
    } else if n >= 1 << 20 {
        format!("{:.0} MB", n as f64 / (1u64 << 20) as f64)
    } else if n >= 1 << 10 {
        format!("{:.0} KB", n as f64 / 1024.0)
    } else {
        format!("{n} bytes")
    }
}

/// Words a time as h:mm:ss.
pub fn hms(sec: f64) -> String {
    let s = (sec + 0.5) as i64;
    format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

fn format_name(f: &str) -> String {
    match f {
        "udf" => "UDF".into(),
        "iso9660" => "ISO 9660".into(),
        other => other.into(),
    }
}

/// Takes a path out of a file error, leaving what went wrong.
fn plain_io(e: &std::io::Error) -> String {
    if e.kind() == std::io::ErrorKind::NotFound { "file does not exist".to_string() } else { e.to_string() }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{n} {many}") }
}

fn go_duration(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 60 { format!("{}m{}s", s / 60, s % 60) } else { format!("{s}s") }
}

// ---------------------------------------------------------------------------
// The check
// ---------------------------------------------------------------------------

/// Checks a disc, and when `o.damage` is set reads all of it to look for damage, as the check's last part.
/// The disc is only read.
pub fn check_all(job: &dyn Job, fs: Arc<dyn DiscFs>, o: &DiscOptions) -> CheckOutcome {
    let out = check(job, fs.clone(), o);
    if o.damage && !job.stopped() {
        let d = damage::DamageOptions { from: o.damage_from, where_fn: Some(&out.where_fn), packs: true, scrambled: out.scrambled };
        damage::scan_damage(job, fs.as_ref(), &d);
    }
    out
}

/// Checks a disc, reporting to `job`. The disc is only read.
pub fn check(job: &dyn Job, fs: Arc<dyn DiscFs>, o: &DiscOptions) -> CheckOutcome {
    let none = || -> WhereFn { Box::new(|_, _| String::new()) };
    job.step("Reading the DVD's index files", 0.05);
    engine(job, "reading the DVD's index files", || index_files(job, fs.as_ref()));
    let mut opened = None;
    let mut err = None;
    if !engine(job, "opening the DVD", || match Opened::from_fs(Box::new(SharedFs(fs.clone())), "") {
        Ok(d) => opened = Some(d),
        Err(e) => err = Some(e),
    }) {
        return CheckOutcome { scrambled: false, where_fn: none() };
    }
    let Some(d) = opened else {
        let said = err.map(|e| plain_ifo_err(&e)).unwrap_or_default();
        job.add(
            Finding::new(
                Severity::Problem,
                "The DVD can't be opened",
                "The engine couldn't get as far as the disc's main index. Without it nothing on the disc can be found.",
            )
            .fix("If the damage scan was on, it follows below. Otherwise make a new copy of the disc.")
            .details(vec![format!("The engine said: {said}")]),
        );
        return CheckOutcome { scrambled: false, where_fn: none() };
    };
    if fs.label().is_empty() {
        job.set_label(&d.label);
    }
    let size: i64 = fs.files().iter().map(|f| f.size).sum();
    job.add(Finding::new(Severity::Ok, "This is a DVD", format!("{}, {}.", kind_sentence(fs.as_ref()), bytes_text(size))));

    job.step("Checking whether the video is scrambled", 0.1);
    let (mut scrambled, mut menus_scrambled) = (false, false);
    engine(job, "checking whether the video is scrambled", || (scrambled, menus_scrambled) = encryption(job, &d));
    if job.stopped() {
        let _ = d.close();
        return CheckOutcome { scrambled, where_fn: none() };
    }

    job.step("Reading the titles and menus", 0.18);
    let mut titles = Vec::new();
    let mut main = None;
    engine(job, "reading the titles and menus", || {
        titles = d.disc.titles();
        main = d.disc.main_title();
        structure(job, &d, &titles, main.as_ref());
    });
    engine(job, "checking the tables against each other", || tables(job, &d));
    engine(job, "ranking the titles", || {
        if menus_scrambled {
            ranking_report(job, &d.disc.analyze(&RankOptions::default()), main.as_ref());
        } else {
            ranking_report(job, d.analyze(), main.as_ref());
        }
    });

    if o.crawl {
        if menus_scrambled {
            job.add(Finding::new(
                Severity::Info,
                "The menu buttons weren't pressed",
                "The menus themselves are scrambled, so they can't be read.",
            ));
        } else {
            job.step("Pressing every menu button", o.from);
            crawl(job, &d, o);
        }
    }
    let sizes: HashMap<String, i64> = fs.files().iter().map(|f| (f.path.to_uppercase(), f.size)).collect();
    let where_fn = where_words(sizes, titles, main.as_ref().map_or(0, |m| m.number));
    let _ = d.close();
    CheckOutcome { scrambled, where_fn }
}

fn kind_sentence(fs: &dyn DiscFs) -> String {
    if fs.is_image() { format!("A {} image", format_name(fs.format())) } else { "A folder".to_string() }
}

/// Checks each IFO and its backup by itself: the engine quietly uses whichever works, and quietly drops a
/// title set when neither does. This says which file it was.
fn index_files(job: &dyn Job, fs: &dyn DiscFs) {
    fn one(fs: &dyn DiscFs, base: &str, parse: &mut dyn FnMut(&[u8]) -> Result<(), String>) -> (Option<String>, Option<String>) {
        let mut out = [None, None];
        for (i, ext) in [".IFO", ".BUP"].into_iter().enumerate() {
            out[i] = match fs.read_file(&format!("VIDEO_TS/{base}{ext}"), MAX_IFO_BYTES) {
                Ok(b) => parse(&b).err(),
                Err(e) => Some(plain_io(&e)),
            };
        }
        let [a, b] = out;
        (a, b)
    }
    let mut vmg: Option<VMG> = None;
    let (mut bad, mut backup_only, mut no_backup) = (Vec::new(), Vec::new(), Vec::new());
    let mut seen = |name: &str, r: (Option<String>, Option<String>)| match r {
        (Some(i), Some(_)) => bad.push(format!("{name}.IFO and its backup: {i}")),
        (Some(i), None) => backup_only.push(format!("{name}.IFO: {i}")),
        (None, Some(_)) => no_backup.push(format!("{name}.BUP")),
        (None, None) => {}
    };
    let r = one(fs, "VIDEO_TS", &mut |b| match parse_vmg(b) {
        Ok(v) => {
            if vmg.is_none() {
                vmg = Some(v);
            }
            Ok(())
        }
        Err(e) => Err(plain_ifo_err(&e)),
    });
    seen("VIDEO_TS", r);
    let mut count = 0;
    if let Some(v) = &vmg {
        count = v.num_title_sets;
        for t in &v.titles {
            count = count.max(t.vts);
        }
    }
    for n in 1..=count.min(99) {
        let base = format!("VTS_{n:02}_0");
        let r = one(fs, &base, &mut |b| parse_vts(b, n).map(|_| ()).map_err(|e| plain_ifo_err(&e)));
        seen(&base, r);
    }
    if !bad.is_empty() {
        let (list, more) = clip(bad, 50);
        job.add(
            Finding::new(Severity::Problem, "Index files of this DVD are damaged", "Neither these files nor their backups can be read. What they describe won't play, and if the first one is on the list, nothing will.")
                .fix("Make a new copy of the disc. If the disc itself is scratched, clean it first.")
                .details(list)
                .more(more),
        );
    }
    if !backup_only.is_empty() {
        let (list, more) = clip(backup_only, 50);
        job.add(
            Finding::new(
                Severity::Warn,
                "Index files are damaged, but their backups work",
                "The disc plays from its backup copies, as a player would. It's a sign the copy or the disc isn't in full health.",
            )
            .fix("It should play. A new copy, or the damage scan, will show whether more is wrong.")
            .details(list)
            .more(more),
        );
    }
    if !no_backup.is_empty() {
        let (list, more) = clip(no_backup, 50);
        job.add(
            Finding::new(
                Severity::Info,
                "Some backup index files are missing or unreadable",
                "The main copies are fine, so this does no harm by itself. Copies of discs sometimes leave the backups out.",
            )
            .details(list)
            .more(more),
        );
    }
}

// ---------------------------------------------------------------------------
// Scrambling
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct PackRange {
    first: u32,
    last: u32,
}

#[derive(Clone, Copy, Default)]
struct PackTally {
    scrambled: usize,
    total: usize,
}

impl PackTally {
    fn add(&mut self, o: PackTally) {
        self.scrambled += o.scrambled;
        self.total += o.total;
    }

    fn words(&self) -> String {
        if self.total == 0 {
            return "no video packs found to sample".to_string();
        }
        format!("{} of {} sampled packs scrambled ({:.0}%)", self.scrambled, self.total, 100.0 * self.scrambled as f64 / self.total as f64)
    }
}

/// Says a pack carries sound or picture, the only packs that can be scrambled: navigation and padding
/// never are, and don't count either way.
pub fn pack_holds_stream(pack: &[u8]) -> bool {
    if pack.len() < 20 || pack[..4] != [0, 0, 1, 0xba] || pack[4] & 0xc0 != 0x40 {
        return false;
    }
    let mut p = 14 + usize::from(pack[13] & 7);
    while p + 9 <= pack.len() {
        if pack[p] != 0 || pack[p + 1] != 0 || pack[p + 2] != 1 {
            return false;
        }
        let id = pack[p + 3];
        if id == 0xbb || id == 0xbe || id == 0xbf {
            p += 6 + usize::from(u16::from_be_bytes([pack[p + 4], pack[p + 5]]));
            continue;
        }
        return true;
    }
    false
}

/// Looks at a few packs from evenly spaced places across some stretches of a VOB space. This looks only
/// at the scrambling flag: nothing is decrypted.
fn sample_packs(job: &dyn Job, rd: &dyn SectorReader, ranges: &[PackRange], points: i64) -> PackTally {
    const PER_POINT: i64 = 8;
    let total: i64 = ranges.iter().filter(|r| r.last >= r.first).map(|r| i64::from(r.last - r.first) + 1).sum();
    let mut t = PackTally::default();
    if total == 0 {
        return t;
    }
    for i in 0..points {
        let mut at = total * i / points;
        let mut sector = 0u32;
        for r in ranges.iter().filter(|r| r.last >= r.first) {
            let n = i64::from(r.last - r.first) + 1;
            if at < n {
                sector = r.first + at as u32;
                break;
            }
            at -= n;
        }
        let start = Instant::now();
        let buf = match rd.read_sectors(sector, PER_POINT) {
            Ok(b) if !b.is_empty() => b,
            _ => continue,
        };
        for pack in buf.chunks_exact(SECTOR) {
            if !pack_holds_stream(pack) {
                continue;
            }
            t.total += 1;
            if pack_scrambled(pack) {
                t.scrambled += 1;
            }
        }
        if !job.rest(start.elapsed()) {
            return t;
        }
    }
    t
}

fn space_sectors(d: &Opened, sp: Space) -> u32 {
    d.extents(sp).map_or(0, |e| (e.iter().map(|x| x.length).sum::<i64>() / SECTOR as i64) as u32)
}

/// Samples the main title, the rest and the menus: some discs are scrambled only in part, so a sample of
/// one place wouldn't do. Says (anything scrambled, the menus scrambled).
fn encryption(job: &dyn Job, d: &Opened) -> (bool, bool) {
    let (mut main_t, mut other, mut menu) = (PackTally::default(), PackTally::default(), PackTally::default());
    let mut main_vts = 0;
    let main = d.disc.main_title();
    if let Some(m) = &main {
        main_vts = m.vts;
        let sp = Space { domain: Domain::Vts, vts: m.vts };
        if let Ok(rd) = d.reader(sp) {
            let limit = space_sectors(d, sp);
            let mut ranges = Vec::new();
            let mut seen = HashSet::new();
            for c in &m.cells {
                let mut r = PackRange { first: c.cell.first_sector, last: c.cell.last_sector };
                if seen.contains(&r) || r.first >= limit || r.last < r.first {
                    continue;
                }
                seen.insert(r);
                if r.last >= limit {
                    r.last = limit - 1;
                }
                ranges.push(r);
            }
            main_t = sample_packs(job, rd.as_ref(), &ranges, 32);
        }
    }
    let whole = |sp: Space, points: i64, into: &mut PackTally| {
        let n = space_sectors(d, sp);
        if n == 0 || job.stopped() {
            return;
        }
        let Ok(rd) = d.reader(sp) else { return };
        into.add(sample_packs(job, rd.as_ref(), &[PackRange { first: 0, last: n - 1 }], points));
    };
    whole(Space { domain: Domain::Vmgm, vts: 0 }, 6, &mut menu);
    for n in 1..=99 {
        if !d.disc.vts.contains_key(&n) {
            continue;
        }
        whole(Space { domain: Domain::Vtsm, vts: n }, 6, &mut menu);
        if n != main_vts {
            whole(Space { domain: Domain::Vts, vts: n }, 8, &mut other);
        } else if main_t.total == 0 {
            whole(Space { domain: Domain::Vts, vts: n }, 32, &mut main_t);
        }
    }
    let mut all = main_t;
    all.add(other);
    all.add(menu);
    let lines =
        vec![format!("Main title: {}", main_t.words()), format!("Other titles: {}", other.words()), format!("Menus: {}", menu.words())];
    if job.stopped() {
    } else if all.total == 0 {
        job.add(
            Finding::new(Severity::Warn, "No video could be sampled", "No readable sound or picture packs were found where the disc says they are. The video files may be missing, or the copy may be incomplete.").details(lines),
        );
    } else if all.scrambled == 0 {
        job.add(
            Finding::new(Severity::Ok, "The video isn't scrambled", "Samples from across the disc are all clear, so this disc can play.")
                .details(lines),
        );
    } else {
        let part = if all.scrambled * 10 < all.total * 9 {
            "Only part of it is, which is how some discs are made. The clear part may start and then fail where the scrambling begins."
        } else {
            "The whole disc looks scrambled."
        };
        job.add(
            Finding::new(
                Severity::Problem,
                "This DVD is scrambled",
                format!(
                    "{:.0}% of the sound and picture sampled is CSS-scrambled. {part} The server never decrypts anything, so scrambled video won't play here.",
                    100.0 * all.scrambled as f64 / all.total as f64
                ),
            )
            .fix(ENCRYPTED_ADVICE)
            .details(lines),
        );
    }
    (all.scrambled > 0, menu.scrambled > 0)
}

// ---------------------------------------------------------------------------
// Structure, tables and ranking
// ---------------------------------------------------------------------------

fn count_pgcs(units: &[LangUnit]) -> usize {
    units.iter().map(|u| u.pgcs.len()).sum()
}

fn region_text(mask: i64) -> String {
    if mask == 0 {
        return "any region".to_string();
    }
    let allowed: Vec<String> = (1..=8).filter(|r| mask & (1 << (r - 1)) == 0).map(|r| r.to_string()).collect();
    if allowed.is_empty() {
        return "no region at all, which is usually a damaged index".to_string();
    }
    format!("region {}", allowed.join(", "))
}

/// Writes down what the disc holds: only counts and numbers.
fn structure(job: &dyn Job, d: &Opened, titles: &[TitleSummary], main: Option<&TitleSummary>) {
    let vmg = d.disc.vmg.as_ref();
    let mut menus = vmg.map_or(0, |v| count_pgcs(&v.menus));
    let mut sets = 0;
    for n in 1..=99 {
        if let Some(v) = d.disc.vts.get(&n) {
            sets += 1;
            menus += count_pgcs(&v.menus);
        }
    }
    let mut det = vec![
        format!(
            "{}, {}, {}",
            plural(sets, "title set", "title sets"),
            plural(titles.len(), "title", "titles"),
            plural(menus, "menu screen program", "menu screen programs")
        ),
        format!("Plays in {}", region_text(vmg.map_or(0, |v| v.region_mask))),
    ];
    let main_no = main.map_or(0, |m| m.number);
    if let Some(m) = main {
        det.push(format!("Main title (best guess): title {}, {}", m.number, hms(m.duration)));
    }
    if vmg.is_none_or(|v| v.first_play.is_none()) {
        det.push("The disc has no first-play program".to_string());
    }
    let mut shown = 0;
    for t in titles.iter().take(40) {
        shown += 1;
        let shape = if t.video.wide { "16:9" } else { "4:3" };
        let mark = if t.number == main_no { " (main)" } else { "" };
        det.push(format!(
            "Title {}{}: {}, {}, {}, {}, {}, {} {}",
            t.number,
            mark,
            hms(t.duration),
            plural(t.chapters.len(), "chapter", "chapters"),
            plural(t.angles.max(0) as usize, "angle", "angles"),
            plural(t.audio.len(), "audio track", "audio tracks"),
            plural(t.subp.len(), "subtitle track", "subtitle tracks"),
            t.video.standard.to_uppercase(),
            shape
        ));
    }
    let what = if titles.len() > 40 {
        "The first 40 titles are listed. A disc with very many titles often has decoys, added as copy protection: the main title guess skips them."
    } else {
        "What the disc's index says it holds."
    };
    job.add(Finding::new(Severity::Info, "What's on this DVD", what).details(det).more(titles.len() - shown));

    if titles.is_empty() {
        job.add(
            Finding::new(Severity::Problem, "The DVD lists no titles", "The index was read, but it names nothing to play.")
                .fix("Make a new copy of the disc."),
        );
    }
    // Files the index needs. A cell past the end of the video files is either a decoy or a copy that
    // stopped early; the main title makes the difference.
    let mut missing = Vec::new();
    let (mut past, mut past_main) = (0, 0);
    for (&n, v) in d.disc.vts.iter().filter(|(n, _)| (1..=99).contains(*n)) {
        if d.extents(Space { domain: Domain::Vts, vts: n }).is_ok_and(|e| e.is_empty()) && !v.pgcs.is_empty() {
            missing.push(format!("VTS_{n:02}_1.VOB"));
        }
        if d.extents(Space { domain: Domain::Vtsm, vts: n }).is_ok_and(|e| e.is_empty()) && count_pgcs(&v.menus) > 0 {
            missing.push(format!("VTS_{n:02}_0.VOB"));
        }
    }
    for t in titles {
        let Ok(ext) = d.extents(Space { domain: Domain::Vts, vts: t.vts }) else { continue };
        let size: i64 = ext.iter().map(|e| e.length).sum();
        if t.cells.iter().any(|c| i64::from(c.cell.last_sector) * SECTOR as i64 >= size) {
            past += 1;
            if t.number == main_no {
                past_main += 1;
            }
        }
    }
    if !missing.is_empty() {
        let (list, more) = clip(missing, 50);
        job.add(
            Finding::new(
                Severity::Problem,
                "Video files of this DVD are missing",
                "The index names video that isn't there. What it holds won't play.",
            )
            .fix("Make a new copy of the disc, with every file of the VIDEO_TS folder.")
            .details(list)
            .more(more),
        );
    }
    if past_main > 0 {
        job.add(
            Finding::new(
                Severity::Problem,
                "The main title runs past the end of the video files",
                "The copy looks incomplete: the index expects more video than there is.",
            )
            .fix("Make a new copy of the disc."),
        );
    } else if past > 0 {
        job.add(Finding::new(
            Severity::Info,
            "Some titles point past the end of the video files",
            format!(
                "{} this, though not the main one. Decoy titles added as copy protection do this. The ones with real video are fine.",
                plural(past, "title does", "titles do")
            ),
        ));
    }
}

/// Reports which copy of each index file was read, the tables that were taken from the other copy, what
/// the cross-checks mended, and the sectors that couldn't be read.
fn tables(job: &dyn Job, d: &Opened) {
    let mut det = Vec::new();
    let mut sev = Severity::Info;
    for rep in d.disc.ifo_reports.iter().filter(|r| r.mismatch) {
        det.push(format!("{}: read from the {}. {}", rep.name, rep.used, rep.note));
        for t in rep.tables.iter().filter(|t| t.state != "ok") {
            sev = Severity::Warn;
            det.push(format!("    {} is {} in both copies ({})", t.name, t.state, t.note));
        }
    }
    for r in &d.disc.repairs {
        let mut did = "Noted".to_string();
        if r.fixed {
            did = "Mended".to_string();
            if !r.from.is_empty() {
                did += &format!(" from {}", r.from);
            }
        }
        let place = if r.vts != 0 { format!("title set {}", r.vts) } else { "the disc".to_string() };
        det.push(format!("{did}, {place} ({}): {}", r.table, r.note));
    }
    let st = d.read_stats();
    if st.bad_sectors > 0 {
        sev = Severity::Warn;
        let was = if st.bad_sectors == 1 { "was" } else { "were" };
        det.push(format!("{} couldn't be read and {was} passed on as zeros.", plural(st.bad_sectors as usize, "sector", "sectors")));
    }
    if det.is_empty() {
        return;
    }
    let (l, more) = clip(det, 40);
    job.add(
        Finding::new(
            sev,
            "The disc's index needed mending",
            "A DVD keeps its index twice and says most things in more than one table. Where the copies or the tables disagreed, the ones that agree with the rest were used.",
        )
        .details(l)
        .more(more),
    );
}

/// Reports how the title scoring engine ranks the titles, with the menus' own Play button when they can
/// be read (NAV packs only: nothing is decrypted).
fn ranking_report(job: &dyn Job, r: &Ranking, main: Option<&TitleSummary>) {
    if r.candidates.is_empty() {
        return;
    }
    const SHOWN: usize = 8;
    let mut det = Vec::new();
    for (i, c) in r.candidates.iter().take(SHOWN).enumerate() {
        let mut line = format!(
            "{}. Title {} (title set {}, PGC {}): {}, score {:.1}, {}",
            i + 1,
            c.title_num,
            c.vts,
            c.pgc,
            hms(c.duration),
            c.score,
            c.class
        );
        let fl = c.flags.names();
        if !fl.is_empty() {
            line += &format!(" [{}]", fl.join(", "));
        }
        det.push(line);
        for why in &c.reasons {
            det.push(format!("    {why}"));
        }
    }
    if !r.episodes.is_empty() {
        let list: Vec<String> = r.episodes.iter().map(|e| format!("{} ({})", e.title, hms(e.duration))).collect();
        det.push(format!("Episodes in viewing order: {}", list.join(", ")));
    }
    if let Some(w) = &r.why {
        det.insert(0, format!("Confidence: {:.0}% ({}). {}", 100.0 * w.confidence, w.level, w.summary));
    }
    for d in r.decisions.iter().filter(|d| d.kind != "main") {
        det.push(format!("Decided ({}, {:.0}% sure): {}", d.kind, 100.0 * d.confidence, d.summary));
    }
    for v in &r.versions {
        det.push(format!("Version: {}, {}", v.label, hms(v.duration)));
    }
    let mut what = format!(
        "Every title is scored from the disc's index, its own commands and, when they can be read, its menus' buttons. Title {} scored best.",
        r.main
    );
    if let Some(m) = main.filter(|m| m.number != r.main) {
        what += &format!(" From the index alone (what Play movie uses) the pick is title {}.", m.number);
    }
    job.add(
        Finding::new(Severity::Info, "How the main title was chosen", what).details(det).more(r.candidates.len().saturating_sub(SHOWN)),
    );
    if !r.decoys.is_empty() || !r.warnings.is_empty() {
        let sev = if r.candidate(r.main).is_some_and(|c| c.flags.has(Flag::OUT_OF_RANGE)) { Severity::Warn } else { Severity::Info };
        let mut det: Vec<String> = r.warnings.clone();
        if !r.decoys.is_empty() {
            let list: Vec<String> = r.decoys.iter().map(|n| n.to_string()).collect();
            let (l, more) = clip(list, 40);
            let mut line = format!("Decoy titles: {}", l.join(", "));
            if more > 0 {
                line += &format!(" and {more} more");
            }
            det.push(line);
        }
        let title = if r.decoys.is_empty() {
            "Notes on the disc's titles".to_string()
        } else {
            format!("This disc has {}", plural(r.decoys.len(), "decoy title", "decoy titles"))
        };
        job.add(Finding::new(sev, title, "Copy-protection layouts add titles that aren't the film. They're recognised from the index alone and skipped; nothing is decrypted.").details(det));
    }
}

// ---------------------------------------------------------------------------
// The crawl
// ---------------------------------------------------------------------------

/// A sector reader that stops when the check does or its time is up, and rests when the host is busy.
struct SlowReader<'a> {
    job: &'a dyn Job,
    deadline: Instant,
    rd: Arc<dyn SectorReader>,
}

impl SectorReader for SlowReader<'_> {
    fn read_sectors(&self, first: u32, count: i64) -> Result<Vec<u8>, DvdError> {
        if self.job.stopped() || Instant::now() >= self.deadline {
            return Err(DvdError::Msg("the check stopped".into()));
        }
        let start = Instant::now();
        let b = self.rd.read_sectors(first, count);
        self.job.rest(start.elapsed());
        b
    }
}

struct Button {
    n: i64,
    cmd: Command,
    text: String,
    inert: bool,
}

/// What a crawl keeps of a menu: its buttons, and none of its pictures.
struct CrawlMenu {
    buttons: Vec<Button>,
    scrambled: bool,
}

#[derive(PartialEq, Eq, Hash)]
struct MenuKey {
    sp: Space,
    first: u32,
    last: u32,
    subp: Option<(i64, i64, i64, i64)>,
}

/// Where pressing something ended up.
#[derive(Default)]
struct Settled {
    menu: Option<Arc<CrawlMenu>>,
    step: Option<Arc<Step>>,
    /// A dead end, in words.
    bad: String,
    /// Where it went when it is neither a menu nor a problem (the film started).
    fine: String,
}

/// The different dead ends a crawl finds. One broken button can be reached along many paths, and the
/// first path says all there is to say.
#[derive(Default)]
struct DeadEnds {
    index: HashMap<String, usize>,
    lines: Vec<String>,
    counts: Vec<usize>,
    total: usize,
}

impl DeadEnds {
    fn add(&mut self, key: String, line: String) {
        if let Some(&i) = self.index.get(&key) {
            self.counts[i] += 1;
            return;
        }
        self.total += 1;
        if self.lines.len() >= MAX_DEAD_ENDS {
            return;
        }
        self.index.insert(key, self.lines.len());
        self.lines.push(line);
        self.counts.push(0);
    }

    fn report(&self) -> Vec<String> {
        self.lines
            .iter()
            .zip(&self.counts)
            .map(
                |(l, &n)| {
                    if n > 0 { format!("{l} ({} to the same end)", plural(n, "other path leads", "other paths lead")) } else { l.clone() }
                },
            )
            .collect()
    }
}

struct Crawler<'a> {
    job: &'a dyn Job,
    d: &'a Opened,
    deadline: Instant,
    menus: HashMap<MenuKey, Arc<CrawlMenu>>,
    pressed: usize,
    crashes: usize,
    dead: DeadEnds,
}

fn path_words(p: &[i64]) -> String {
    if p.is_empty() {
        return "Starting the disc".to_string();
    }
    format!("Buttons {}", p.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(" > "))
}

impl Crawler<'_> {
    fn ended(&self) -> bool {
        self.job.stopped() || Instant::now() >= self.deadline
    }

    /// Reads a cell's buttons, once per cell. The engine's own cache keeps pictures, which a crawl of
    /// hundreds of screens has no use for.
    fn menu(&mut self, nav: &Nav, s: &Step) -> Result<Arc<CrawlMenu>, String> {
        let sp = space_for(s.domain, s.vts);
        let video = match s.domain {
            Domain::Vtsm | Domain::Vts => {
                let v = self.d.disc.vts.get(&s.vts).ok_or("a title set this cell belongs to is missing")?;
                if s.domain == Domain::Vtsm { v.menu_video.clone() } else { v.video.clone() }
            }
            _ => self.d.disc.vmg.as_ref().map(|v| v.menu_video.clone()).unwrap_or_default(),
        };
        let subc = nav.step_pgc(s).and_then(|p| p.subp_control[0]);
        let key =
            MenuKey { sp, first: s.first_sector, last: s.last_sector, subp: subc.map(|c| (c.narrow, c.wide, c.letterbox, c.pan_scan)) };
        if let Some(m) = self.menus.get(&key) {
            return Ok(m.clone());
        }
        let rd = self.d.reader(sp).map_err(|e| e.to_string())?;
        let slow = SlowReader { job: self.job, deadline: self.deadline, rd };
        let opt = MenuScanOptions {
            palette: s.palette,
            video,
            subp_control: subc,
            wide: true,
            nav_button: s.default_button,
            max_hops: 2000,
            ..Default::default()
        };
        // A cell past the end of the video reads as nothing at all.
        let pic = scan_menu(&slow, s.first_sector, s.last_sector, &opt).map_err(|e| e.to_string())?;
        let m = Arc::new(CrawlMenu {
            scrambled: pic.scrambled,
            buttons: pic.buttons.iter().map(|b| Button { n: b.n, cmd: b.cmd, text: b.cmd_text.clone(), inert: b.inert }).collect(),
        });
        self.menus.insert(key, m.clone());
        Ok(m)
    }

    /// Runs through intros, clips and timed stills until the viewer has something to press, the disc
    /// stops, or a long title starts.
    fn settle(&mut self, nav: &mut Nav, mut s: Arc<Step>) -> Settled {
        for _ in 0..MAX_SETTLE_CELLS {
            if self.ended() {
                return Settled { step: Some(s), fine: "the check stopped".into(), ..Default::default() };
            }
            if s.kind == StepKind::Stop {
                let mut why = "the disc stopped".to_string();
                if !s.reason.is_empty() {
                    why += &format!(": {}", s.reason);
                }
                return Settled { step: Some(s), bad: why, ..Default::default() };
            }
            let m = self.menu(nav, &s);
            if let Ok(m) = &m {
                if m.scrambled {
                    return Settled { step: Some(s), bad: "it reached scrambled video".into(), ..Default::default() };
                }
                if !m.buttons.is_empty() {
                    return Settled { step: Some(s), menu: Some(m.clone()), ..Default::default() };
                }
            }
            if s.kind == StepKind::Title
                && let Some(t) = s.title.as_ref().filter(|t| t.duration > LONG_TITLE_SEC)
            {
                let fine = format!("it plays title {} ({})", t.ttn, hms(t.duration));
                return Settled { step: Some(s), fine, ..Default::default() };
            }
            if s.still_sec.is_infinite() && s.still_sec > 0.0 {
                return Settled {
                    step: Some(s),
                    bad: "it holds on a picture for ever, with no buttons to press".into(),
                    ..Default::default()
                };
            }
            s = nav.cell_ended();
        }
        Settled {
            step: Some(s),
            bad: format!("it gave up after {MAX_SETTLE_CELLS} cells without reaching anything to press"),
            ..Default::default()
        }
    }

    /// Presses one button on a copy of the navigator. A crash on one button doesn't end the crawl: it's
    /// noted, and after a few the crawl gives up.
    fn press(&mut self, nav: &Nav, b: &Button) -> (Settled, Option<Nav>) {
        self.pressed += 1;
        let mut next = nav.clone();
        let r = catch_unwind(AssertUnwindSafe(|| {
            let s = next.press_button(b.n, Some(&b.cmd));
            self.settle(&mut next, s)
        }));
        match r {
            Ok(st) => (st, Some(next)),
            Err(p) => {
                self.crashes += 1;
                (Settled { bad: format!("the engine crashed: {}", panic_text(&p)), ..Default::default() }, None)
            }
        }
    }
}

struct Screen {
    nav: Nav,
    menu: Arc<CrawlMenu>,
    path: Vec<i64>,
}

fn screen_key(s: &Step) -> String {
    format!("{}/{}/{}/{}", s.domain_name, s.vts, s.pgcn, s.cell_n)
}

/// Presses every button of every menu it can reach, breadth first, and says where each ends. The disc's
/// random numbers come from a fixed seed, so two runs agree.
fn crawl(job: &dyn Job, d: &Opened, o: &DiscOptions) {
    let mut c = Crawler {
        job,
        d,
        deadline: Instant::now() + o.crawl_budget,
        menus: HashMap::new(),
        pressed: 0,
        crashes: 0,
        dead: DeadEnds::default(),
    };
    let (mut screens, mut unvisited) = (0usize, 0usize);
    let mut first = String::new();
    let ok = engine(job, "pressing DVD menu buttons", || {
        let ro = RegisterOptions { rand: Some(crate::paths::deterministic_rand()), ..Default::default() };
        let mut nav = Nav::new(d.disc.clone(), NavOptions { register_options: ro });
        let s = nav.start();
        let start = c.settle(&mut nav, s);
        let Some(menu) = start.menu.clone() else {
            first = if start.bad.is_empty() { start.fine.clone() } else { start.bad.clone() };
            if !start.bad.is_empty() {
                c.dead.add(start.bad.clone(), format!("{}: {}", path_words(&[]), start.bad));
            }
            return;
        };
        let mut seen: HashSet<String> = HashSet::new();
        if let Some(s) = &start.step {
            seen.insert(screen_key(s));
        }
        let mut queue = VecDeque::from([Screen { nav, menu, path: Vec::new() }]);
        while let Some(cur) = queue.pop_front() {
            if screens >= MAX_SCREENS || c.ended() || c.crashes >= MAX_CRASHES {
                queue.push_front(cur);
                break;
            }
            screens += 1;
            job.progress(o.from + (o.to - o.from) * screens as f64 / (screens + queue.len() + 1) as f64);
            for b in cur.menu.buttons.iter().filter(|b| !b.inert) {
                if c.ended() || c.crashes >= MAX_CRASHES {
                    break;
                }
                let mut path = cur.path.clone();
                path.push(b.n);
                let (st, nx) = c.press(&cur.nav, b);
                if c.ended() {
                    continue;
                }
                if let (Some(menu), Some(nx)) = (st.menu.clone(), nx) {
                    if let Some(s) = &st.step
                        && seen.insert(screen_key(s))
                    {
                        queue.push_back(Screen { nav: nx, menu, path });
                    }
                } else if !st.bad.is_empty() {
                    c.dead.add(format!("{}{}", b.text, st.bad), format!("{} ({}): {}", path_words(&path), b.text, st.bad));
                }
            }
        }
        unvisited = queue.len();
    });
    if job.stopped() {
        return;
    }
    let out_of_time = Instant::now() >= c.deadline;
    report_crawl(job, ok, &c, screens, unvisited, &first, out_of_time, o.crawl_budget);
}

/// Words what a crawl found.
#[allow(clippy::too_many_arguments)]
fn report_crawl(job: &dyn Job, ok: bool, c: &Crawler, screens: usize, unvisited: usize, first: &str, out_of_time: bool, budget: Duration) {
    if c.crashes > 0 {
        job.add(
            Finding::new(
                Severity::Problem,
                "The engine crashed on this disc",
                "The server's disc engine crashed while pressing a menu button. That's a bug in the server, and is itself a useful result: the same button would probably crash the player's session.",
            )
            .fix("Please send this report (it holds no disc content) with a bug report."),
        );
    }
    let summary =
        vec![format!("{} visited, {} pressed", plural(screens, "menu screen", "menu screens"), plural(c.pressed, "button", "buttons"))];
    if !ok {
        return;
    }
    let total = c.dead.total;
    if screens == 0 && total == 0 {
        job.add(Finding::new(Severity::Ok, "This disc has no menu to press", format!("On starting, {first}.")).details(summary));
        return;
    }
    let all = unvisited == 0 && !out_of_time;
    if !all {
        let why =
            if out_of_time { format!("the time limit of {}", go_duration(budget)) } else { format!("the limit of {MAX_SCREENS} screens") };
        job.add(
            Finding::new(
                Severity::Info,
                "Not every menu was visited",
                format!(
                    "The check stopped at {why}, with {} still to see. Discs with games or many setup menus can go on for a long way.",
                    plural(unvisited, "screen", "screens")
                ),
            )
            .details(summary.clone()),
        );
    }
    if total == 0 {
        let title = if all { "Every menu button leads somewhere" } else { "Every menu button tried leads somewhere" };
        job.add(Finding::new(Severity::Ok, title, "Every button pressed led to another menu or to something playing.").details(summary));
        return;
    }
    let mut det = summary;
    det.extend(c.dead.report());
    job.add(
        Finding::new(
            Severity::Warn,
            plural(total, "menu button leads nowhere", "menu buttons lead nowhere"),
            "These paths end with nothing to do. A disc can do this on purpose (a button that ends the disc), but it's also how a problem in the engine or the copy shows up.",
        )
        .fix("If one of these is a button you need, send this report (it holds no disc content) with a bug report. DVD buttons are numbered by the disc.")
        .details(det)
        .more(total - c.dead.lines.len()),
    );
}

// ---------------------------------------------------------------------------
// Where a place in a file is used
// ---------------------------------------------------------------------------

/// Words which title or menu a place in a VOB belongs to.
fn where_words(sizes: HashMap<String, i64>, titles: Vec<TitleSummary>, main_no: i64) -> WhereFn {
    Box::new(move |name: &str, off: i64| {
        let (dir, base) = name.rsplit_once('/').map_or(("", name), |(d, b)| (d, b));
        let up = base.to_uppercase();
        if up == "VIDEO_TS.VOB" {
            return "the main menu".to_string();
        }
        let b = up.as_bytes();
        let digit = |i: usize| b[i].is_ascii_digit();
        if b.len() != 12 || !up.starts_with("VTS_") || !up.ends_with(".VOB") || !digit(4) || !digit(5) || b[6] != b'_' || !digit(7) {
            return String::new();
        }
        let vts: i64 = up[4..6].parse().unwrap_or(0);
        let k: i64 = up[7..8].parse().unwrap_or(0);
        if k == 0 {
            return format!("the menus of title set {vts}");
        }
        // A title's sectors count through the numbered files, one after another.
        let mut off = off;
        for n in 1..k {
            let f = if dir.is_empty() { format!("VTS_{vts:02}_{n}.VOB") } else { format!("{dir}/VTS_{vts:02}_{n}.VOB") };
            if let Some(sz) = sizes.get(&f.to_uppercase()) {
                off += sz;
            }
        }
        let sector = (off / SECTOR as i64).clamp(0, i64::from(u32::MAX)) as u32;
        let mut hit = Vec::new();
        for t in titles.iter().filter(|t| t.vts == vts) {
            if t.cells.iter().any(|c| sector >= c.cell.first_sector && sector <= c.cell.last_sector) {
                if t.number == main_no {
                    return "the main title".to_string();
                }
                if hit.len() < 3 {
                    hit.push(t.number.to_string());
                }
            }
        }
        if hit.is_empty() { "not used by any title".to_string() } else { format!("title {}", hit.join(", ")) }
    })
}

pub mod damage;

#[cfg(test)]
mod tests;
