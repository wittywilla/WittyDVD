// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The damage scan (Go: `diagnose/damage.go`). It reads everything on the disc from start to end, once. It
//! works on raw bytes and looks at structure only: which sectors can't be read, and whether the stream's
//! framing is where it should be. Bytes of a scrambled stream are read the same way and never decrypted, and
//! nothing read is kept: one 1 MiB buffer is reused for the whole scan.
//!
//! A disc that is one image is read file by file in the order the files lie in the image (a file's extents
//! come from [`DiscFs::place`]); a folder is read file by file. Either way the scan reads through the same
//! [`Image`] readers the engine uses, so it needs nothing the engine does not already have.

use std::collections::BTreeSet;
use std::io;
use std::time::Instant;

use witty_disc_fs::{DiscFs, Extent, Image};

use super::{Finding, Job, Severity, WhereFn, bytes_text, clip, plural};

/// How much is read at once.
const CHUNK: usize = 1 << 20;
const SECTOR: i64 = 2048;
/// The size of a Blu-ray transport stream unit: a 4-byte timestamp and a 188-byte packet.
const TS_UNIT: i64 = 192;
/// The most spots a finding lists.
const MAX_SPOTS: usize = 50;
/// Sectors of nothing: 32 KB. A disc's video never has that.
const ZERO_RUN_MIN: i64 = 16;
/// Sectors. Past this (2 GB), carrying on tells nothing new.
const MAX_UNREADABLE: i64 = 1 << 20;
const ZERO: [u8; SECTOR as usize] = [0; SECTOR as usize];

/// What shapes a scan.
#[derive(Default)]
pub struct DamageOptions<'a> {
    /// Where on the progress bar it starts.
    pub from: f64,
    /// What a place in a file is used for ("the main title").
    pub where_fn: Option<&'a WhereFn>,
    /// Check that every sector of a VOB starts an MPEG pack.
    pub packs: bool,
    /// The video is scrambled: its framing says nothing.
    pub scrambled: bool,
    /// Check the framing of Blu-ray stream files.
    pub ts: bool,
}

impl<'a> DamageOptions<'a> {
    /// The options for a disc that was just checked: what it is, whether its video is scrambled, and what its
    /// places are used for.
    pub fn after_check(fs: &dyn DiscFs, out: &'a super::CheckOutcome, from: f64) -> DamageOptions<'a> {
        let kind = witty_disc_fs::kind(fs);
        DamageOptions {
            from,
            where_fn: Some(&out.where_fn),
            packs: kind == Some(witty_disc_fs::Kind::Dvd),
            scrambled: out.scrambled,
            ts: kind == Some(witty_disc_fs::Kind::Bluray),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Other,
    Vob,
    Ts,
}

fn kind_of(name: &str) -> Kind {
    let up = name.to_uppercase();
    if up.ends_with(".VOB") {
        Kind::Vob
    } else if up.contains("/STREAM/") && !up.contains("/SSIF/") && [".M2TS", ".MTS", ".M2T"].iter().any(|e| up.ends_with(e)) {
        Kind::Ts
    } else {
        Kind::Other
    }
}

/// A stretch of something wrong in a file.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Spot {
    file: String,
    place: String,
    at: i64,
    count: i64,
}

/// Keeps the first few spots, merged when they touch, and counts the rest.
#[derive(Default, Debug)]
struct Tally {
    total: i64,
    stretches: i64,
    spots: Vec<Spot>,
    last_file: String,
    last_end: i64,
}

impl Tally {
    fn add(&mut self, file: &str, at: i64, count: i64, place: &dyn Fn() -> String) {
        self.total += count;
        if self.last_file == file && at == self.last_end {
            self.last_end = at + count;
            if let Some(s) = self.spots.last_mut()
                && s.file == file
                && s.at + s.count == at
            {
                s.count += count;
            }
            return;
        }
        self.stretches += 1;
        self.last_file = file.to_string();
        self.last_end = at + count;
        if self.spots.len() < MAX_SPOTS {
            self.spots.push(Spot { file: file.to_string(), place: place(), at, count });
        }
    }

    fn lines(&self, unit: &str) -> Vec<String> {
        self.spots
            .iter()
            .map(|s| {
                let base = s.file.rsplit('/').next().unwrap_or(&s.file);
                let mut line = format!("{base}, at {unit} {}: {}", s.at, plural(s.count as usize, unit, &format!("{unit}s")));
                if !s.place.is_empty() {
                    line += &format!(" ({})", s.place);
                }
                line
            })
            .collect()
    }

    fn more(&self) -> usize {
        (self.stretches as usize).saturating_sub(self.spots.len())
    }
}

/// Where a file's data lies in an image.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Region {
    start: i64,
    end: i64,
    /// Where in the file this stretch starts.
    logical: i64,
    name: String,
}

/// Turns files' extents into stretches of an image in disc order. Files on crafted discs can overlap: the
/// first to claim a byte keeps it. Stretches past `size` are left out (or cut).
fn image_regions(files: &[(String, Vec<Extent>)], size: i64) -> Vec<Region> {
    let mut out = Vec::new();
    for (name, exts) in files {
        let mut logical = 0;
        for e in exts {
            if !e.zero && e.offset >= 0 {
                let end = (e.offset + e.length).min(size);
                if e.offset < size && end > e.offset {
                    out.push(Region { start: e.offset, end, logical, name: name.clone() });
                }
            }
            logical += e.length;
        }
    }
    out.sort_by_key(|r| r.start);
    let mut kept: Vec<Region> = Vec::new();
    let mut edge = 0;
    for mut r in out {
        if r.end <= edge {
            continue;
        }
        if r.start < edge {
            r.logical += edge - r.start;
            r.start = edge;
        }
        edge = r.end;
        kept.push(r);
    }
    kept
}

/// What the scan has found so far, and the zero run it is in.
struct Marks<'a> {
    o: &'a DamageOptions<'a>,
    unread: Tally,
    zeros: Tally,
    packs: Tally,
    unsync: Tally,
    zero_file: String,
    zero_start: i64,
    zero_len: i64,
}

impl<'a> Marks<'a> {
    fn new(o: &'a DamageOptions<'a>) -> Marks<'a> {
        Marks {
            o,
            unread: Tally::default(),
            zeros: Tally::default(),
            packs: Tally::default(),
            unsync: Tally::default(),
            zero_file: String::new(),
            zero_start: 0,
            zero_len: 0,
        }
    }

    fn place(&self, name: &str, off: i64) -> String {
        self.o.where_fn.map(|f| f(name, off)).unwrap_or_default()
    }

    /// Records a run of empty sectors once it's over.
    fn end_zero_run(&mut self) {
        if self.zero_len >= ZERO_RUN_MIN {
            let place = self.place(&self.zero_file, self.zero_start * SECTOR);
            self.zeros.add(&self.zero_file.clone(), self.zero_start, self.zero_len, &|| place.clone());
        }
        self.zero_len = 0;
    }

    fn bad(&mut self, name: &str, off: i64) {
        let place = self.place(name, off);
        self.unread.add(name, off / SECTOR, 1, &|| place.clone());
    }

    /// Looks at data from a file, which starts at a place in the file.
    fn feed(&mut self, name: &str, kind: Kind, logical: i64, data: &[u8]) {
        if kind == Kind::Other {
            return;
        }
        if kind == Kind::Ts && !self.o.scrambled {
            // A unit's sync byte is 4 bytes in, after its timestamp. In a scrambled stream most of them are
            // noise, so it's checked only on clear ones.
            let mut i = (TS_UNIT + 4 - logical % TS_UNIT) % TS_UNIT;
            while (i as usize) < data.len() {
                if data[i as usize] != 0x47 {
                    let place = self.place(name, logical + i);
                    self.unsync.add(name, (logical + i) / TS_UNIT, 1, &|| place.clone());
                }
                i += TS_UNIT;
            }
        }
        // Sector by sector: whole empty sectors, and on a DVD each sector's pack start.
        let mut i = (SECTOR - logical % SECTOR) % SECTOR;
        while i + SECTOR <= data.len() as i64 {
            let sector = (logical + i) / SECTOR;
            let b = &data[i as usize..(i + SECTOR) as usize];
            i += SECTOR;
            if b == &ZERO[..] {
                if self.zero_len > 0 && (self.zero_file != name || self.zero_start + self.zero_len != sector) {
                    self.end_zero_run();
                }
                if self.zero_len == 0 {
                    self.zero_file = name.to_string();
                    self.zero_start = sector;
                }
                self.zero_len += 1;
                continue;
            }
            if self.zero_len > 0 {
                self.end_zero_run();
            }
            if kind == Kind::Vob && self.o.packs && b[..4] != [0, 0, 1, 0xba] {
                let place = self.place(name, sector * SECTOR);
                self.packs.add(name, sector, 1, &|| place.clone());
            }
        }
    }
}

/// Reads what is asked in order, with one buffer, and keeps the books of the progress.
struct Reader<'a> {
    job: &'a dyn Job,
    from: f64,
    buf: Vec<u8>,
    done: i64,
    total: i64,
    bytes_read: i64,
    gave_up: bool,
}

/// Reads until the buffer is full or the image ends; says how much it got.
fn read_full(h: &dyn Image, buf: &mut [u8], off: i64) -> io::Result<usize> {
    let mut got = 0;
    while got < buf.len() {
        match h.read_at(&mut buf[got..], off + got as i64) {
            Ok(0) => break,
            Ok(n) => got += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(got)
}

impl<'a> Reader<'a> {
    fn new(job: &'a dyn Job, from: f64) -> Reader<'a> {
        Reader { job, from, buf: vec![0; CHUNK], done: 0, total: 0, bytes_read: 0, gave_up: false }
    }

    /// Reads a stretch of an open file in order. A chunk that fails is read again a sector at a time, to find
    /// out exactly what can't be read. Says whether the file ended before the stretch did.
    fn read_all(
        &mut self,
        h: &dyn Image,
        start: i64,
        end: i64,
        marks: &mut Marks,
        data: &mut dyn FnMut(&mut Marks, i64, &[u8]),
        bad: &mut dyn FnMut(&mut Marks, i64),
    ) -> bool {
        let mut off = start;
        while off < end {
            if self.job.stopped() || self.gave_up {
                return false;
            }
            let began = Instant::now();
            let n = (CHUNK as i64).min(end - off);
            match read_full(h, &mut self.buf[..n as usize], off) {
                Ok(got) => {
                    if got > 0 {
                        self.bytes_read += got as i64;
                        data(marks, off, &self.buf[..got]);
                    }
                    if (got as i64) < n {
                        self.done += end - off;
                        return true; // the file is shorter than it should be
                    }
                }
                Err(_) => {
                    let mut at = off;
                    while at < off + n {
                        if self.job.stopped() {
                            return false;
                        }
                        let m = SECTOR.min(off + n - at);
                        match read_full(h, &mut self.buf[..m as usize], at) {
                            Err(_) => bad(marks, at),
                            Ok(g) => {
                                if g > 0 {
                                    self.bytes_read += g as i64;
                                    data(marks, at, &self.buf[..g]);
                                }
                            }
                        }
                        at += SECTOR;
                    }
                    if marks.unread.total >= MAX_UNREADABLE {
                        self.gave_up = true;
                    }
                }
            }
            off += n;
            self.done += n;
            if self.total > 0 {
                self.job.progress(self.from + (1.0 - self.from) * 0.98 * self.done as f64 / self.total as f64);
            }
            if !self.job.rest(began.elapsed()) {
                return false;
            }
        }
        false
    }
}

/// Reads the whole disc and reports what it found.
pub fn scan(job: &dyn Job, fs: &dyn DiscFs, o: &DamageOptions) {
    job.step("Reading the whole disc to look for damage", o.from);
    let mut rd = Reader::new(job, o.from);
    let mut marks = Marks::new(o);
    let began = Instant::now();
    let mut past = BTreeSet::new();
    if fs.is_image() {
        scan_image(fs, &mut rd, &mut marks, &mut past);
    } else {
        scan_folder(fs, &mut rd, &mut marks);
    }
    marks.end_zero_run();

    if job.stopped() {
        job.add(
            Finding::new(
                Severity::Info,
                "The damage scan stopped early",
                format!("You stopped it after reading {} of {}. Nothing can be said about the rest.", bytes_text(rd.done), bytes_text(rd.total)),
            )
            .details(vec![format!("{} read", bytes_text(rd.bytes_read))]),
        );
        return;
    }
    report(job, &rd, &marks, &past, began);
}

fn scan_folder(fs: &dyn DiscFs, rd: &mut Reader, marks: &mut Marks) {
    rd.total = fs.files().iter().map(|f| f.size).sum();
    for f in fs.files() {
        if rd.job.stopped() || rd.gave_up {
            break;
        }
        let Ok(h) = fs.open(&f.path) else {
            marks.unread.add(&f.path, 0, (f.size / SECTOR).max(1), &String::new);
            rd.done += f.size;
            continue;
        };
        let name = f.path.as_str();
        let kind = kind_of(name);
        rd.read_all(h.as_ref(), 0, f.size, marks, &mut |m, off, b| m.feed(name, kind, off, b), &mut |m, off| m.bad(name, off));
        marks.end_zero_run();
    }
}

fn scan_image(fs: &dyn DiscFs, rd: &mut Reader, marks: &mut Marks, past: &mut BTreeSet<String>) {
    let mut files = Vec::new();
    for f in fs.files() {
        match fs.place(&f.path) {
            Ok(p) => files.push((f.path.clone(), p.extents)),
            Err(_) => {
                marks.unread.add(&f.path, 0, (f.size / SECTOR).max(1), &String::new);
            }
        }
    }
    let regions = image_regions(&files, i64::MAX);
    drop(files);
    rd.total = regions.iter().map(|r| r.end - r.start).sum();
    for r in &regions {
        if rd.job.stopped() || rd.gave_up {
            break;
        }
        let len = r.end - r.start;
        let Ok(h) = fs.open(&r.name) else {
            marks.unread.add(&r.name, r.logical / SECTOR, (len / SECTOR).max(1), &String::new);
            rd.done += len;
            continue;
        };
        let name = r.name.as_str();
        let kind = kind_of(name);
        if rd.read_all(h.as_ref(), r.logical, r.logical + len, marks, &mut |m, off, b| m.feed(name, kind, off, b), &mut |m, off| m.bad(name, off))
        {
            past.insert(name.rsplit('/').next().unwrap_or(name).to_string());
        }
    }
}

fn report(job: &dyn Job, rd: &Reader, s: &Marks, past: &BTreeSet<String>, began: Instant) {
    let mut bad = false;
    if !past.is_empty() {
        bad = true;
        job.add(
            Finding::new(
                Severity::Problem,
                "This disc image is incomplete",
                "Its own file system lists data beyond the end of the image file. The copy stopped early, or the file was cut short.",
            )
            .fix("Make a new copy of the disc, and check there's room for all of it on the drive."),
        );
        let list: Vec<String> = past.iter().cloned().collect();
        let n = list.len();
        let (list, more) = clip(list, MAX_SPOTS);
        job.add(
            Finding::new(
                Severity::Problem,
                plural(n, "file runs past the end of the image", "files run past the end of the image"),
                "These files run past the end of the image, because the copy is incomplete. They won't play right.",
            )
            .details(list)
            .more(more),
        );
    }
    if s.unread.total > 0 {
        bad = true;
        let mut what = format!(
            "{} ({}) couldn't be read at all. Those parts of the picture or the menus won't play.",
            plural(s.unread.total as usize, "sector", "sectors"),
            bytes_text(s.unread.total * SECTOR)
        );
        if rd.gave_up {
            what += " So much failed that the scan stopped early.";
        }
        job.add(
            Finding::new(Severity::Problem, "Parts of this disc can't be read", what)
                .fix("This is usually the drive itself. Copy what you can to another drive soon and check the drive under Storage. For an optical disc, clean it and try again.")
                .details(s.unread.lines("sector"))
                .more(s.unread.more()),
        );
    }
    if s.zeros.total > 0 {
        bad = true;
        job.add(
            Finding::new(
                Severity::Warn,
                "Long stretches of the video are empty",
                format!(
                    "{} hold nothing but zeros, in {}. Copying tools often write zeros where they couldn't read the disc, so a picture may break up there. Some discs carry filler in places that never play, so what matters is whether it's used.",
                    plural(s.zeros.total as usize, "sector", "sectors"),
                    plural(s.zeros.stretches as usize, "stretch", "stretches")
                ),
            )
            .fix("If it plays badly at those places, make a new copy from a clean disc.")
            .details(s.zeros.lines("sector"))
            .more(s.zeros.more()),
        );
    }
    if s.packs.total > 0 {
        bad = true;
        job.add(
            Finding::new(
                Severity::Warn,
                "Parts of the DVD video aren't in the right format",
                format!(
                    "{} of the video files don't start the way MPEG data must (in {}). A broken copy looks like this, and so does the filler some copy protection adds.",
                    plural(s.packs.total as usize, "sector", "sectors"),
                    plural(s.packs.stretches as usize, "stretch", "stretches")
                ),
            )
            .fix("If it plays badly at those places, make a new copy.")
            .details(s.packs.lines("sector"))
            .more(s.packs.more()),
        );
    }
    if s.unsync.total > 0 {
        bad = true;
        job.add(
            Finding::new(
                Severity::Warn,
                "Parts of the Blu-ray video have lost their rhythm",
                format!(
                    "{} of the stream files don't carry the mark each one must, in {}. That means a damaged or badly made copy.",
                    plural(s.unsync.total as usize, "packet", "packets"),
                    plural(s.unsync.stretches as usize, "stretch", "stretches")
                ),
            )
            .fix("If it plays badly at those places, make a new copy.")
            .details(s.unsync.lines("packet"))
            .more(s.unsync.more()),
        );
    }
    if !bad {
        let took = began.elapsed().as_secs_f64();
        let mut det = vec![format!("{} read", bytes_text(rd.bytes_read))];
        if took > 1.0 {
            det.push(format!("Read at {:.0} MB/s", rd.bytes_read as f64 / (1 << 20) as f64 / took));
        }
        job.add(
            Finding::new(Severity::Ok, "No damage found", "Every sector could be read, and the video has the structure it should.").details(det),
        );
    }
}

#[cfg(test)]
mod tests;
