// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The damage scan (Go: `diagnose/damage.go`). It reads everything on the disc from start to end, once.
//! It works on raw bytes and looks at structure only: which sectors can't be read, and whether the
//! stream's framing is where it should be. Bytes of a scrambled stream are read the same way and never
//! decrypted, and nothing read is kept: one buffer of 1 MiB is all the memory it uses besides a few
//! counters and the first 50 places of each kind of trouble.
//!
//! A disc image the check can read as one file is read whole, and what is found is placed in the files
//! the image holds. Any other disc (a folder, or an image a host serves) is read file by file.

use std::io;
use std::path::Path;
use std::sync::Mutex;
use std::time::Instant;

use witty_disc_fs::{DiscFs, Extent, Image};

use super::{Finding, Job, Severity, WhereFn, bytes_text, plural};

/// How much is read at a time.
pub const SCAN_CHUNK: usize = 1 << 20;
/// A disc sector.
pub const SCAN_SECTOR: usize = 2048;
/// A Blu-ray stream's unit: a 4-byte timestamp and a 188-byte transport packet.
pub const TS_UNIT: usize = 192;
/// How many places of each kind are kept; the rest are counted.
pub const MAX_SPOTS: usize = 50;
/// Sectors of nothing in a row, in video: 32 KB. A disc's video never has that.
pub const ZERO_RUN_MIN: i64 = 16;
/// Past this many unreadable sectors (2 GB) carrying on tells nothing new.
pub const MAX_UNREADABLE: i64 = 1 << 20;

const SECTOR: i64 = SCAN_SECTOR as i64;
const UNIT: i64 = TS_UNIT as i64;

/// What shapes a scan.
pub struct DamageOptions<'a> {
    /// Where on the progress bar it starts.
    pub from: f64,
    /// Says what a place in a file is used for ("the main title").
    pub where_fn: Option<&'a WhereFn>,
    /// Check the packs of DVD video files.
    pub packs: bool,
    /// The streams are scrambled: their framing says nothing then.
    pub scrambled: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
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
pub struct Spot {
    /// The file.
    pub file: String,
    /// What the place is used for.
    pub place: String,
    /// Where it starts, in sectors (or units) of the file.
    pub at: i64,
    /// How many.
    pub count: i64,
}

/// Keeps the first few spots, merged when they touch, and counts the rest.
#[derive(Default, Debug)]
pub struct Tally {
    /// Everything counted.
    pub total: i64,
    /// How many stretches (touching spots are one).
    pub stretches: i64,
    /// The first of the stretches.
    pub spots: Vec<Spot>,
    last_file: String,
    last_end: i64,
}

impl Tally {
    fn add(&mut self, file: &str, at: i64, count: i64, place: impl FnOnce() -> String) {
        self.total += count;
        if file == self.last_file && at == self.last_end {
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
        self.last_file.clear();
        self.last_file.push_str(file);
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

/// Where a file's data lies in what is being read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Region {
    /// The first byte, in the image.
    pub start: i64,
    /// Past the last byte.
    pub end: i64,
    /// Where in the file this stretch starts.
    pub logical: i64,
    /// The file.
    pub name: String,
    kind: Kind,
}

/// A file of an image, and where its bytes lie in it.
#[derive(Clone, Debug)]
pub struct Placed {
    /// The file's path on the disc.
    pub name: String,
    /// Its byte ranges in the image.
    pub extents: Vec<Extent>,
}

/// Turns files' extents into stretches of an image in disc order. Files on crafted discs can overlap: the
/// first to claim a byte keeps it. Bytes the disc doesn't record (`zero` extents) are not in the image.
pub fn image_regions(files: &[Placed], size: i64) -> Vec<Region> {
    let mut out = Vec::new();
    for f in files {
        let mut logical = 0i64;
        for e in &f.extents {
            if !e.zero && e.offset >= 0 {
                let end = e.offset.saturating_add(e.length).min(size);
                if e.offset < size && end > e.offset {
                    out.push(Region { start: e.offset, end, logical, name: f.name.clone(), kind: kind_of(&f.name) });
                }
            }
            logical = logical.saturating_add(e.length);
        }
    }
    out.sort_by_key(|r| r.start);
    let mut kept: Vec<Region> = Vec::with_capacity(out.len());
    let mut edge = 0i64;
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

/// What the scan found, and where it is in the current run of empty sectors.
#[derive(Default)]
struct Found<'a> {
    where_fn: Option<&'a WhereFn>,
    packs_on: bool,
    scrambled: bool,
    unread: Tally,
    zeros: Tally,
    packs: Tally,
    unsync: Tally,
    zero_file: String,
    zero_start: i64,
    zero_len: i64,
    cursor: usize,
    regions: Vec<Region>,
}

impl<'a> Found<'a> {
    fn new(o: &DamageOptions<'a>) -> Found<'a> {
        Found { where_fn: o.where_fn, packs_on: o.packs, scrambled: o.scrambled, ..Default::default() }
    }

    /// Records a run of empty sectors once it is over.
    fn end_zero_run(&mut self) {
        if self.zero_len >= ZERO_RUN_MIN {
            let (name, start, w) = (std::mem::take(&mut self.zero_file), self.zero_start, self.where_fn);
            self.zeros.add(&name, start, self.zero_len, || words(w, &name, start * SECTOR));
        }
        self.zero_len = 0;
    }

    /// Looks at data from a file, which starts at a place in the file.
    fn feed(&mut self, name: &str, kind: Kind, logical: i64, data: &[u8]) {
        if kind == Kind::Other {
            return;
        }
        let w = self.where_fn;
        if kind == Kind::Ts && !self.scrambled {
            // A unit's sync byte is 4 bytes in, after its timestamp. In a scrambled stream most of them
            // are noise, so it is checked only on clear ones.
            let mut i = ((UNIT + 4 - logical % UNIT) % UNIT) as usize;
            while i < data.len() {
                if data[i] != 0x47 {
                    let at = logical + i as i64;
                    self.unsync.add(name, at / UNIT, 1, || words(w, name, at));
                }
                i += TS_UNIT;
            }
        }
        // Sector by sector: whole empty sectors, and on a DVD each sector's pack start.
        let mut i = ((SECTOR - logical % SECTOR) % SECTOR) as usize;
        while i + SCAN_SECTOR <= data.len() {
            let sector = (logical + i as i64) / SECTOR;
            let b = &data[i..i + SCAN_SECTOR];
            i += SCAN_SECTOR;
            if b.iter().all(|&c| c == 0) {
                if self.zero_len > 0 && (self.zero_file != name || self.zero_start + self.zero_len != sector) {
                    self.end_zero_run();
                }
                if self.zero_len == 0 {
                    self.zero_file.clear();
                    self.zero_file.push_str(name);
                    self.zero_start = sector;
                }
                self.zero_len += 1;
                continue;
            }
            if self.zero_len > 0 {
                self.end_zero_run();
            }
            if kind == Kind::Vob && self.packs_on && b[..4] != [0, 0, 1, 0xba] {
                self.packs.add(name, sector, 1, || words(w, name, sector * SECTOR));
            }
        }
    }

    /// Shares a chunk of an image out to the files it holds.
    fn feed_image(&mut self, off: i64, data: &[u8]) {
        let end = off + data.len() as i64;
        while self.cursor < self.regions.len() && self.regions[self.cursor].end <= off {
            self.cursor += 1;
        }
        let mut i = self.cursor;
        while i < self.regions.len() {
            let (start, rend, logical, kind) = {
                let r = &self.regions[i];
                (r.start, r.end, r.logical, r.kind)
            };
            if start >= end {
                break;
            }
            let (a, b) = (off.max(start), end.min(rend));
            let name = std::mem::take(&mut self.regions[i].name);
            self.feed(&name, kind, logical + a - start, &data[(a - off) as usize..(b - off) as usize]);
            self.regions[i].name = name;
            i += 1;
        }
    }

    /// Records the sector of an image that can't be read, in the file it belongs to.
    fn bad_image_sector(&mut self, off: i64) {
        let w = self.where_fn;
        match self.regions.binary_search_by(|r| {
            if r.end <= off {
                std::cmp::Ordering::Less
            } else if r.start > off {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        }) {
            Err(_) => self.unread.add("outside any file", off / SECTOR, 1, String::new),
            Ok(i) => {
                let r = &self.regions[i];
                let logical = r.logical + off - r.start;
                let name = r.name.clone();
                self.unread.add(&name, logical / SECTOR, 1, || words(w, &name, logical));
            }
        }
    }
}

fn words(w: Option<&WhereFn>, name: &str, off: i64) -> String {
    w.map_or_else(String::new, |f| f(name, off))
}

/// Takes what [`Reader::read_all`] reads.
trait Sink {
    /// Data that was read, from a place in what is being read.
    fn data(&mut self, off: i64, b: &[u8]);
    /// A sector that can't be read.
    fn bad(&mut self, off: i64);
    /// How many sectors have been found unreadable so far.
    fn unread(&self) -> i64;
}

/// One file of a disc, read as a whole.
struct FileSink<'a, 'b> {
    found: &'a mut Found<'b>,
    name: &'a str,
    kind: Kind,
}

impl Sink for FileSink<'_, '_> {
    fn data(&mut self, off: i64, b: &[u8]) {
        self.found.feed(self.name, self.kind, off, b);
    }
    fn bad(&mut self, off: i64) {
        let w = self.found.where_fn;
        let name = self.name;
        self.found.unread.add(name, off / SECTOR, 1, || words(w, name, off));
    }
    fn unread(&self) -> i64 {
        self.found.unread.total
    }
}

/// A whole image, read as one file.
struct ImageSink<'a, 'b>(&'a mut Found<'b>);

impl Sink for ImageSink<'_, '_> {
    fn data(&mut self, off: i64, b: &[u8]) {
        self.0.feed_image(off, b);
    }
    fn bad(&mut self, off: i64) {
        self.0.bad_image_sector(off);
    }
    fn unread(&self) -> i64 {
        self.0.unread.total
    }
}

/// Reads as much as there is of `buf.len()` bytes at `off`: what it got, and the fault that stopped it.
fn fill(h: &dyn Image, buf: &mut [u8], off: i64) -> (usize, Option<io::Error>) {
    let mut got = 0;
    while got < buf.len() {
        match h.read_at(&mut buf[got..], off + got as i64) {
            Ok(0) => break,
            Ok(n) => got += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return (got, Some(e)),
        }
    }
    (got, None)
}

/// The reading: one buffer, and how far along it is.
struct Reader<'a> {
    job: &'a dyn Job,
    from: f64,
    buf: Vec<u8>,
    done: i64,
    total: i64,
    gave_up: bool,
    bytes_read: i64,
}

impl<'a> Reader<'a> {
    fn new(job: &'a dyn Job, from: f64) -> Reader<'a> {
        Reader { job, from, buf: vec![0; SCAN_CHUNK], done: 0, total: 0, gave_up: false, bytes_read: 0 }
    }

    /// Reads a stretch of an open file in order. A chunk that fails is read again a sector at a time, to
    /// find out exactly what can't be read. Says whether the file ended before `end`.
    fn read_all(&mut self, h: &dyn Image, start: i64, end: i64, sink: &mut dyn Sink) -> bool {
        let mut off = start;
        while off < end {
            if self.job.stopped() || self.gave_up {
                return false;
            }
            let began = Instant::now();
            let n = (SCAN_CHUNK as i64).min(end - off) as usize;
            let (got, fault) = fill(h, &mut self.buf[..n], off);
            if fault.is_none() {
                if got > 0 {
                    self.bytes_read += got as i64;
                    sink.data(off, &self.buf[..got]);
                }
                if got < n {
                    // The file is shorter than it should be.
                    self.done += end - off;
                    return true;
                }
            } else {
                let mut at = off;
                while at < off + n as i64 {
                    if self.job.stopped() {
                        return false;
                    }
                    let m = SECTOR.min(off + n as i64 - at) as usize;
                    let (g, e) = fill(h, &mut self.buf[..m], at);
                    if e.is_some() && g < m {
                        sink.bad(at);
                    } else if g > 0 {
                        self.bytes_read += g as i64;
                        sink.data(at, &self.buf[..g]);
                    }
                    at += SECTOR;
                }
                if sink.unread() >= MAX_UNREADABLE {
                    self.gave_up = true;
                }
            }
            off += n as i64;
            self.done += n as i64;
            if self.total > 0 {
                self.job.progress(self.from + (1.0 - self.from) * 0.98 * self.done as f64 / self.total as f64);
            }
            if !self.job.rest(began.elapsed()) {
                return false;
            }
        }
        false
    }

    fn details(&self) -> Vec<String> {
        vec![format!("{} read", bytes_text(self.bytes_read))]
    }
}

/// A local file read at positions.
struct RawImage(Mutex<std::fs::File>);

impl Image for RawImage {
    fn read_at(&self, buf: &mut [u8], offset: i64) -> io::Result<usize> {
        use std::io::{Read, Seek, SeekFrom};
        let off = u64::try_from(offset).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "negative offset"))?;
        let mut f = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        f.seek(SeekFrom::Start(off))?;
        let mut got = 0;
        while got < buf.len() {
            match f.read(&mut buf[got..]) {
                Ok(0) => break,
                Ok(n) => got += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) if got > 0 => break,
                Err(e) => return Err(e),
            }
        }
        Ok(got)
    }
}

/// Fills `buf` from `off`, and says whether all of it was there.
fn read_exactly(h: &dyn Image, buf: &mut [u8], off: i64) -> bool {
    off >= 0 && matches!(fill(h, buf, off), (n, None) if n == buf.len())
}

/// Reads how many sectors an image says it has, from its file system's own words: the ISO 9660 volume size,
/// and the end of the UDF partition. It reads only those structures. 0 when neither says.
pub fn volume_sectors(h: &dyn Image, image_size: i64) -> i64 {
    let mut b = vec![0u8; SCAN_SECTOR];
    let u32_at = |b: &[u8], i: usize| i64::from(u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]));
    let u16_at = |b: &[u8], i: usize| u16::from_le_bytes([b[i], b[i + 1]]);
    let mut claim = 0;
    if read_exactly(h, &mut b, 16 * SECTOR) && &b[1..6] == b"CD001" && b[0] == 1 {
        claim = u32_at(&b, 80);
    }
    for at in [256, image_size / SECTOR - 1, image_size / SECTOR - 257] {
        if at < 0 || !read_exactly(h, &mut b, at * SECTOR) || u16_at(&b, 0) != 2 {
            continue;
        }
        let mvds = u32_at(&b, 20);
        let count = u32_at(&b, 16) / SECTOR;
        for i in 0..count.min(64) {
            if !read_exactly(h, &mut b, (mvds + i) * SECTOR) {
                break;
            }
            let tag = u16_at(&b, 0);
            if tag == 8 {
                break;
            }
            if tag == 5 {
                claim = claim.max(u32_at(&b, 188) + u32_at(&b, 192));
            }
        }
        break;
    }
    claim
}

/// Opens the disc's image as one local file, when it is one: the first file's first sector read both ways
/// has to agree, so that a name which only looks like a path is not taken for the image.
fn raw_image(fs: &dyn DiscFs) -> Option<(RawImage, i64)> {
    if !fs.is_image() {
        return None;
    }
    let e = fs.files().iter().find(|e| e.size > 0)?;
    let place = fs.place(&e.path).ok()?;
    let first = place.extents.first().filter(|x| !x.zero && x.offset >= 0 && x.length > 0)?;
    let path = Path::new(&place.source);
    let meta = path.metadata().ok().filter(|m| m.is_file())?;
    let raw = RawImage(Mutex::new(std::fs::File::open(path).ok()?));
    let n = first.length.min(SECTOR) as usize;
    let (mut a, mut b) = (vec![0u8; n], vec![0u8; n]);
    let theirs = fs.open(&e.path).ok()?;
    if read_exactly(&raw, &mut a, first.offset) && read_exactly(theirs.as_ref(), &mut b, 0) && a == b {
        return Some((raw, i64::try_from(meta.len()).unwrap_or(i64::MAX)));
    }
    None
}

/// Reads the whole disc and reports what it found.
pub fn scan_damage(job: &dyn Job, fs: &dyn DiscFs, o: &DamageOptions) {
    job.step("Reading the whole disc to look for damage", o.from);
    let began = Instant::now();
    let mut rd = Reader::new(job, o.from);
    let mut found = Found::new(o);
    let (mut short, mut claim) = (0i64, 0i64);
    let mut past: Vec<String> = Vec::new();
    let base = |p: &str| p.rsplit('/').next().unwrap_or(p).to_string();
    if let Some((raw, size)) = raw_image(fs) {
        rd.total = size;
        let mut placed = Vec::new();
        for e in fs.files() {
            if let Ok(p) = fs.place(&e.path) {
                placed.push(Placed { name: e.path.clone(), extents: p.extents });
            }
        }
        found.regions = image_regions(&placed, size);
        claim = volume_sectors(&raw, size);
        let have = size / SECTOR;
        if claim > have {
            short = claim - have;
        }
        for f in &placed {
            let far = f.extents.iter().filter(|x| !x.zero).map(|x| x.offset.saturating_add(x.length)).max().unwrap_or(0);
            if far > size {
                past.push(base(&f.name));
            }
        }
        rd.read_all(&raw, 0, size, &mut ImageSink(&mut found));
        found.end_zero_run();
    } else {
        rd.total = fs.files().iter().map(|e| e.size).sum();
        for e in fs.files() {
            if job.stopped() || rd.gave_up {
                break;
            }
            let h = match fs.open(&e.path) {
                Ok(h) => h,
                Err(_) => {
                    found.unread.add(&e.path, 0, (e.size / SECTOR).max(1), String::new);
                    rd.done += e.size;
                    continue;
                }
            };
            let kind = kind_of(&e.path);
            let ended_short = rd.read_all(h.as_ref(), 0, e.size, &mut FileSink { found: &mut found, name: &e.path, kind });
            found.end_zero_run();
            if ended_short && !job.stopped() {
                past.push(base(&e.path));
            }
        }
    }
    if job.stopped() {
        job.add(
            Finding::new(
                Severity::Info,
                "The damage scan stopped early",
                format!(
                    "You stopped it after reading {} of {}. Nothing can be said about the rest.",
                    bytes_text(rd.done),
                    bytes_text(rd.total)
                ),
            )
            .details(rd.details()),
        );
        return;
    }
    let mut bad = false;
    if short > 0 {
        bad = true;
        job.add(
            Finding::new(
                Severity::Problem,
                "This disc image is incomplete",
                format!(
                    "Its own file system says it has {}, but the file holds only {}. The copy stopped early, or the file was cut short.",
                    bytes_text(claim * SECTOR),
                    bytes_text(rd.total)
                ),
            )
            .fix("Make a new copy of the disc, and check there's room for all of it on the drive."),
        );
    }
    if !past.is_empty() {
        bad = true;
        let (sev, what) = if short > 0 {
            (Severity::Problem, "These files run past the end of the image, because the copy is incomplete. They won't play right.")
        } else {
            (
                Severity::Warn,
                "These files run past the end of the image. Files with impossible sizes are sometimes added on purpose as copy protection; if the disc plays, ignore this.",
            )
        };
        let total = past.len();
        past.truncate(MAX_SPOTS);
        let more = total - past.len();
        job.add(
            Finding::new(sev, plural(total, "file runs past the end of the image", "files run past the end of the image"), what)
                .details(past)
                .more(more),
        );
    }
    let u = &found.unread;
    if u.total > 0 {
        bad = true;
        let mut what = format!(
            "{} ({}) couldn't be read at all. Those parts of the picture or the menus won't play.",
            plural(u.total as usize, "sector", "sectors"),
            bytes_text(u.total * SECTOR)
        );
        if rd.gave_up {
            what += " So much failed that the scan stopped early.";
        }
        job.add(
            Finding::new(Severity::Problem, "Parts of this disc can't be read", what)
                .fix("This is usually the drive itself. Copy what you can to another drive soon and check the drive under Storage. For an optical disc, clean it and try again.")
                .details(u.lines("sector"))
                .more(u.more()),
        );
    }
    let z = &found.zeros;
    if z.total > 0 {
        bad = true;
        job.add(
            Finding::new(
                Severity::Warn,
                "Long stretches of the video are empty",
                format!(
                    "{} hold nothing but zeros, in {}. Copying tools often write zeros where they couldn't read the disc, so a picture may break up there. Some discs carry filler in places that never play, so what matters is whether it's used.",
                    plural(z.total as usize, "sector", "sectors"),
                    plural(z.stretches as usize, "stretch", "stretches")
                ),
            )
            .fix("If it plays badly at those places, make a new copy from a clean disc.")
            .details(z.lines("sector"))
            .more(z.more()),
        );
    }
    let p = &found.packs;
    if p.total > 0 {
        bad = true;
        job.add(
            Finding::new(
                Severity::Warn,
                "Parts of the DVD video aren't in the right format",
                format!(
                    "{} of the video files don't start the way MPEG data must (in {}). A broken copy looks like this, and so does the filler some copy protection adds.",
                    plural(p.total as usize, "sector", "sectors"),
                    plural(p.stretches as usize, "stretch", "stretches")
                ),
            )
            .fix("If it plays badly at those places, make a new copy.")
            .details(p.lines("sector"))
            .more(p.more()),
        );
    }
    let t = &found.unsync;
    if t.total > 0 {
        bad = true;
        job.add(
            Finding::new(
                Severity::Warn,
                "Parts of the Blu-ray video have lost their rhythm",
                format!(
                    "{} of the stream files don't carry the mark each one must, in {}. That means a damaged or badly made copy.",
                    plural(t.total as usize, "packet", "packets"),
                    plural(t.stretches as usize, "stretch", "stretches")
                ),
            )
            .fix("If it plays badly at those places, make a new copy.")
            .details(t.lines("packet"))
            .more(t.more()),
        );
    }
    if !bad {
        let took = began.elapsed();
        let mut det = rd.details();
        if took.as_secs_f64() > 1.0 {
            det.push(format!("Read at {:.0} MB/s", rd.bytes_read as f64 / (1u64 << 20) as f64 / took.as_secs_f64()));
        }
        job.add(
            Finding::new(Severity::Ok, "No damage found", "Every sector could be read, and the video has the structure it should.")
                .details(det),
        );
    }
}

#[cfg(test)]
mod tests;
