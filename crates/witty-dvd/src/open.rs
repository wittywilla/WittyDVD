// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! Opening a disc: reading the index files (IFO, with their BUP copies, table by table), the VOB
//! address spaces and their extents, and the tolerant sector reader with its read statistics.
//! (Go: `open.go`.)
//!
//! The disc is read only through [`witty_disc_fs::DiscFs`]. One [`DiscSource`] stands for what Go
//! had as `imageSource` and `folderSource`; the [`Source`] trait stays so tests can feed in-memory
//! index files.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use witty_disc_fs::{DiscFs, Image};

use crate::consistency::bad_range;
use crate::ifo::*;
use crate::interleave::{RangesKey, SectorRange};
use crate::menu::{MenuPicture, MenuScanOptions, SectorReader, scan_menu};
use crate::subtitles::{CellSubs, SubsKey};
use crate::tables::*;
use crate::vm::Domain;

/// MaxIFOBytes bounds how much of an IFO we read.
pub const MAX_IFO_BYTES: i64 = 16 << 20;

/// The errors of opening and reading a disc. The texts are Go's.
#[derive(Debug, Error)]
pub enum DvdError {
    /// There is no NAV pack where a cell starts (Go: `ErrNoNav`).
    #[error("dvd: no NAV pack at cell start")]
    NoNav,
    /// A menu's sectors could not be read at all (Go returned a nil picture and no error).
    #[error("dvd: the menu's sectors could not be read")]
    ShortRead,
    /// The disc has no VOB for the space asked for.
    #[error("dvd: VOB missing")]
    VobMissing,
    /// There is no VIDEO_TS folder.
    #[error("dvd: no VIDEO_TS folder in {0}")]
    NoVideoTs(String),
    /// A read failed.
    #[error("{0}")]
    Io(#[from] io::Error),
    /// Anything else, as the text Go's error carried.
    #[error("{0}")]
    Msg(String),
}

/// Space names a VOB address space.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Space {
    /// The domain (VMGM, VTSM or VTS).
    pub domain: Domain,
    /// The title set (0 for the video manager).
    pub vts: i64,
}

/// FileExtent is a byte range in a named file. `file` is the file's path on the disc
/// (`VIDEO_TS/VTS_01_1.VOB`, as the disc spells it) and `offset` lies in that file, not in an image.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FileExtent {
    /// The file.
    pub file: String,
    /// The first byte.
    pub offset: i64,
    /// How many bytes.
    pub length: i64,
}

/// A failed index file read: the text of the error, and what was read before the fault (a read
/// that fails part-way still gives the tables before it).
#[derive(Clone, Debug, Default)]
pub struct SourceError {
    /// What went wrong.
    pub message: String,
    /// The bytes read before the fault.
    pub partial: Vec<u8>,
}

impl SourceError {
    /// An error with no data.
    pub fn new(message: impl Into<String>) -> SourceError {
        SourceError { message: message.into(), partial: Vec::new() }
    }
}

impl std::fmt::Display for SourceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl From<io::Error> for SourceError {
    fn from(e: io::Error) -> SourceError {
        SourceError::new(e.to_string())
    }
}

/// Source abstracts a disc as the engine needs it: the index files and the VOB address spaces.
pub trait Source: Send + Sync {
    /// ReadIFO reads an index file by its name in VIDEO_TS (`VTS_01_0.IFO`).
    fn read_ifo(&self, name: &str) -> Result<Vec<u8>, SourceError>;
    /// VOBExtents returns the byte extents (in the files of the disc) of the VOB address space, in
    /// order. Each extent names its file.
    fn vob_extents(&self, sp: Space) -> Result<Vec<FileExtent>, DvdError>;
    /// A reader for a file an extent names. Go opened these with a package hook (`openBlockFile`)
    /// that tests replaced; here a test wraps the source instead.
    fn open_file(&self, name: &str) -> io::Result<Arc<dyn Image>>;
    /// Releases what the source holds.
    fn close(&self) -> io::Result<()>;
    /// Says where the disc is (a path, or a label).
    fn describe(&self) -> String;
}

/// A key as the disc's file names are compared: upper case, `/` between parts.
fn name_key(path: &str) -> String {
    witty_disc_fs::key(path)
}

/// The Source over a [`DiscFs`]: a folder, an image, a drive or files a host serves.
pub struct DiscSource {
    fs: Box<dyn DiscFs>,
    /// Where VIDEO_TS.IFO lies: `VIDEO_TS/`, or `` when the folder holds the files itself.
    prefix: String,
    describe: String,
    /// Upper-cased path -> (path on the disc, size). The disc is listed once: a disc of 99 title sets
    /// asks for a thousand names.
    index: HashMap<String, (String, i64)>,
}

impl DiscSource {
    /// Looks for the VIDEO_TS files in a disc: in its VIDEO_TS folder, or (for a folder of loose
    /// files) in the folder itself. Names are matched without regard to case.
    pub fn new(fs: Box<dyn DiscFs>, describe: &str) -> Result<DiscSource, DvdError> {
        let mut index = HashMap::new();
        for e in fs.files() {
            index.entry(name_key(&e.path)).or_insert_with(|| (e.path.clone(), e.size));
        }
        let has = |p: &str| index.contains_key(&name_key(p));
        let prefix = if has("VIDEO_TS/VIDEO_TS.IFO") || has("VIDEO_TS/VIDEO_TS.BUP") || fs.is_image() {
            "VIDEO_TS/"
        } else if has("VIDEO_TS.IFO") || has("VIDEO_TS.BUP") {
            ""
        } else if fs.has_dir("VIDEO_TS") {
            "VIDEO_TS/"
        } else {
            return Err(DvdError::NoVideoTs(describe.to_string()));
        };
        Ok(DiscSource { prefix: prefix.to_string(), fs, describe: describe.to_string(), index })
    }

    fn find(&self, name: &str) -> Option<&(String, i64)> {
        self.index.get(&name_key(&format!("{}{}", self.prefix, name)))
    }

    /// The disc the source reads.
    pub fn fs(&self) -> &dyn DiscFs {
        self.fs.as_ref()
    }
}

/// vobNames lists the VOB files of an address space, in order.
fn vob_names(sp: Space) -> Vec<String> {
    match sp.domain {
        Domain::Vmgm => vec!["VIDEO_TS.VOB".to_string()],
        Domain::Vtsm => vec![format!("VTS_{:02}_0.VOB", sp.vts)],
        _ => (1..=9).map(|k| format!("VTS_{:02}_{}.VOB", sp.vts, k)).collect(),
    }
}

impl Source for DiscSource {
    fn read_ifo(&self, name: &str) -> Result<Vec<u8>, SourceError> {
        // What was read before a fault is kept, so tables that lie before a bad sector can still be used.
        let read = |n: &str| -> Result<Vec<u8>, SourceError> {
            let path = format!("{}{}", self.prefix, n);
            match self.fs.read_file_partial(&path, MAX_IFO_BYTES) {
                Ok((b, None)) => Ok(b),
                Ok((b, Some(e))) => Err(SourceError { message: e.to_string(), partial: b }),
                Err(e) => Err(e.into()),
            }
        };
        match read(name) {
            Ok(b) => Ok(b),
            Err(e) => match name.strip_suffix(".IFO") {
                // Fall back to the backup copy.
                Some(stem) => read(&format!("{stem}.BUP")).map_err(|_| e),
                None => Err(e),
            },
        }
    }

    fn vob_extents(&self, sp: Space) -> Result<Vec<FileExtent>, DvdError> {
        let mut out = Vec::new();
        for name in vob_names(sp) {
            let Some((path, size)) = self.find(&name) else {
                break;
            };
            out.push(FileExtent { file: path.clone(), offset: 0, length: *size });
        }
        Ok(out)
    }

    fn open_file(&self, name: &str) -> io::Result<Arc<dyn Image>> {
        self.fs.open(name)
    }

    fn close(&self) -> io::Result<()> {
        Ok(())
    }

    fn describe(&self) -> String {
        self.describe.clone()
    }
}

/// ReadStats counts what reading the VOBs of an opened disc has cost so far.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadStats {
    /// BadSectors is how many sectors could not be read and were handed on
    /// as zeros, the way a copying tool pads what a scratched disc won't give.
    #[serde(rename = "badSectors")]
    pub bad_sectors: i64,
    /// Retries is how many reads were tried again after a fault.
    pub retries: i64,
}

#[derive(Default)]
pub(crate) struct ReadCounters {
    bad: AtomicI64,
    retries: AtomicI64,
}

/// readRetries is how often a failed read is tried again before its sectors are given up one by one.
pub const READ_RETRIES: i64 = 2;
/// badRunLimit is how many unreadable sectors in a row are tried one by one. Past it the rest of the
/// request is padded without trying: a drive can take seconds over each sector of a deliberately
/// unreadable zone.
pub const BAD_RUN_LIMIT: i64 = 32;
/// maxReadSectors is the most one ReadSectors call returns.
pub const MAX_READ_SECTORS: i64 = 1 << 15;

/// A VOB address space as the sector reader holds it.
pub(crate) struct SpaceReader {
    ext: Vec<FileExtent>,
    files: Mutex<HashMap<String, Arc<dyn Image>>>,
    source: Arc<dyn Source>,
    stats: Arc<ReadCounters>,
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl SpaceReader {
    fn file(&self, name: &str) -> io::Result<Arc<dyn Image>> {
        let mut files = locked(&self.files);
        if let Some(f) = files.get(name) {
            return Ok(f.clone());
        }
        let f = self.source.open_file(name)?;
        files.insert(name.to_string(), f.clone());
        Ok(f)
    }

    /// readTolerant fills buf from off and returns how much of it holds data or padding; less than
    /// buf.len() only at the end of the file.
    fn read_tolerant(&self, f: &dyn Image, buf: &mut [u8], off: i64) -> usize {
        if let Ok(n) = f.read_at(buf, off) {
            return n;
        }
        for _ in 0..READ_RETRIES {
            self.count(0, 1);
            if let Ok(n) = f.read_at(buf, off) {
                return n;
            }
        }
        // Sector by sector: keep what reads, pad what doesn't.
        let mut run = 0;
        let mut at = 0usize;
        while at < buf.len() {
            let end = (at + SECTOR).min(buf.len());
            if run >= BAD_RUN_LIMIT {
                buf[at..].fill(0);
                self.count(((buf.len() - at).div_ceil(SECTOR)) as i64, 0);
                break;
            }
            match f.read_at(&mut buf[at..end], off + at as i64) {
                Ok(k) if k < end - at => return at + k,
                Ok(_) => run = 0,
                Err(_) => {
                    buf[at..end].fill(0);
                    self.count(1, 0);
                    run += 1;
                }
            }
            at += SECTOR;
        }
        buf.len()
    }

    fn count(&self, bad: i64, retries: i64) {
        self.stats.bad.fetch_add(bad, Ordering::Relaxed);
        self.stats.retries.fetch_add(retries, Ordering::Relaxed);
    }

    fn close(&self) {
        locked(&self.files).clear();
    }
}

impl SectorReader for SpaceReader {
    /// ReadSectors reads count sectors from first. Reading past the end of the VOB gives what there
    /// is. Sectors that can't be read (a scratch, or the unreadable zones some discs carry on
    /// purpose) are tried again, then given as zeros and counted: one bad sector never fails a read,
    /// and a zeroed sector is no NAV pack, so whoever scans for one simply moves on.
    fn read_sectors(&self, first: u32, count: i64) -> Result<Vec<u8>, DvdError> {
        if count <= 0 {
            return Ok(Vec::new());
        }
        // One read is at most 64 MiB, whatever is asked: a count worked out from a cell that ends
        // before it starts would otherwise ask for the whole VOB at once. A longer request comes back
        // short, like a read at the end of the VOB.
        let count = count.min(MAX_READ_SECTORS);
        let want = count * SECTOR as i64;
        let parts = slice_extents(&self.ext, i64::from(first) * SECTOR as i64, want);
        let have: i64 = parts.iter().map(|p| p.length).sum();
        let mut out = vec![0u8; have as usize];
        let mut got = 0usize;
        for p in &parts {
            let f = self.file(&p.file)?;
            // Read straight into the result: no intermediate copy per extent.
            let n = self.read_tolerant(f.as_ref(), &mut out[got..got + p.length as usize], p.offset);
            got += n;
            if (n as i64) < p.length {
                break; // the file is shorter than its directory entry says
            }
        }
        out.truncate(got);
        Ok(out)
    }
}

/// sliceExtents maps a byte range of a space onto its extents.
pub fn slice_extents(all: &[FileExtent], mut off: i64, mut length: i64) -> Vec<FileExtent> {
    let mut out = Vec::new();
    for e in all {
        if length <= 0 {
            break;
        }
        if off >= e.length {
            off -= e.length;
            continue;
        }
        let take = (e.length - off).min(length);
        out.push(FileExtent { file: e.file.clone(), offset: e.offset + off, length: take });
        length -= take;
        off = 0;
    }
    out
}

/// scanKey identifies a menu scan whose result does not depend on viewer state (the default button
/// is applied afterwards with `with_default`).
#[derive(Clone, PartialEq, Eq, Hash)]
struct ScanKey {
    sp: Space,
    first: u32,
    last: u32,
    palette: [u32; 16],
    video: (i64, String, bool, bool, i64),
    subp: Option<(i64, i64, i64, i64)>,
    wide: bool,
    max_hops: i64,
}

#[derive(Default)]
pub(crate) struct State {
    spaces: HashMap<Space, Vec<FileExtent>>,
    readers: HashMap<Space, Arc<SpaceReader>>,
    scans: HashMap<ScanKey, Arc<MenuPicture>>,
    pub(crate) subs: HashMap<SubsKey, Arc<CellSubs>>,
    pub(crate) ranges: HashMap<RangesKey, Vec<SectorRange>>,
}

/// What stands in for the VOB files (tests, and callers that hold a VOB in memory).
pub type VobReader = Box<dyn Fn(Space) -> Result<Arc<dyn SectorReader>, DvdError> + Send + Sync>;

/// Opened is a DVD ready for navigation and playback. It is `Send + Sync`: the caches sit behind
/// one lock, and the readers are shared.
pub struct Opened {
    /// The parsed index files.
    pub disc: Arc<Disc>,
    /// Where the disc is read from.
    pub source: Arc<dyn Source>,
    /// The volume label, or the name of the folder or file.
    pub label: String,
    /// `folder` or `image`.
    pub format: String,
    pub(crate) state: Mutex<State>,
    stats: Arc<ReadCounters>,
    vob_reader: Option<VobReader>,
    pub(crate) rank: std::sync::OnceLock<crate::heuristics::Ranking>,
}

impl Opened {
    /// Builds an `Opened` from parts (a disc made by hand, or a source made for a test).
    pub fn new(disc: impl Into<Arc<Disc>>, source: Arc<dyn Source>, label: &str, format: &str) -> Opened {
        Opened {
            disc: disc.into(),
            source,
            label: label.to_string(),
            format: format.to_string(),
            state: Mutex::new(State::default()),
            stats: Arc::new(ReadCounters::default()),
            vob_reader: None,
            rank: std::sync::OnceLock::new(),
        }
    }

    /// Puts a reader in the place of the VOB files: whatever it returns is what `reader` gives.
    pub fn with_vob_reader(mut self, f: impl Fn(Space) -> Result<Arc<dyn SectorReader>, DvdError> + Send + Sync + 'static) -> Opened {
        self.vob_reader = Some(Box::new(f));
        self
    }

    /// Open opens an ISO/IMG image, a VIDEO_TS folder, or a drive.
    pub fn open(path: impl AsRef<Path>) -> Result<Opened, DvdError> {
        Opened::open_wrapped(path, |s| s)
    }

    /// Opens like `open`, with `wrap` between the engine and the disc's source (a read cache, or
    /// the faults of a test).
    pub fn open_wrapped(path: impl AsRef<Path>, wrap: impl FnOnce(Arc<dyn Source>) -> Arc<dyn Source>) -> Result<Opened, DvdError> {
        let p = path.as_ref();
        std::fs::metadata(p)?;
        let mut label = p.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string();
        let fs = witty_disc_fs::open_path(p)?;
        if fs.is_image() && !fs.label().is_empty() {
            label = fs.label().to_string();
        }
        let format = fs.format();
        let src = DiscSource::new(fs, &p.to_string_lossy())?;
        open_source(wrap(Arc::new(src)), &label, format)
    }

    /// Opens a disc a [`DiscFs`] gives (the module's way: files the host serves).
    pub fn from_fs(fs: Box<dyn DiscFs>, label: &str) -> Result<Opened, DvdError> {
        let format = fs.format();
        let label = if label.is_empty() { fs.label().to_string() } else { label.to_string() };
        let src = DiscSource::new(fs, &label)?;
        open_source(Arc::new(src), &label, format)
    }

    /// Close releases the reader file handles and the source.
    pub fn close(&self) -> io::Result<()> {
        {
            let mut st = locked(&self.state);
            for r in st.readers.values() {
                r.close();
            }
            st.readers.clear();
        }
        self.source.close()
    }

    /// Extents returns the VOB address space extents (cached).
    pub fn extents(&self, sp: Space) -> Result<Vec<FileExtent>, DvdError> {
        let mut st = locked(&self.state);
        self.extents_locked(&mut st, sp)
    }

    fn extents_locked(&self, st: &mut State, sp: Space) -> Result<Vec<FileExtent>, DvdError> {
        if let Some(e) = st.spaces.get(&sp) {
            return Ok(e.clone());
        }
        let e = self.source.vob_extents(sp)?;
        st.spaces.insert(sp, e.clone());
        Ok(e)
    }

    /// RangeExtents maps sectors [first,last] of a space onto file byte extents.
    pub fn range_extents(&self, sp: Space, first: u32, last: u32) -> Result<Vec<FileExtent>, DvdError> {
        let all = self.extents(sp)?;
        if last < first {
            return Ok(Vec::new()); // a cell that ends before it starts holds nothing
        }
        Ok(slice_extents(&all, i64::from(first) * SECTOR as i64, (i64::from(last) - i64::from(first) + 1) * SECTOR as i64))
    }

    /// Reader returns a SectorReader over a space. Readers are shared and keep their file handles
    /// open until the disc is closed.
    pub fn reader(&self, sp: Space) -> Result<Arc<dyn SectorReader>, DvdError> {
        if let Some(f) = &self.vob_reader {
            return f(sp);
        }
        let mut st = locked(&self.state);
        if let Some(r) = st.readers.get(&sp) {
            return Ok(r.clone());
        }
        let ext = self.extents_locked(&mut st, sp)?;
        if ext.is_empty() {
            return Err(DvdError::VobMissing);
        }
        let r = Arc::new(SpaceReader { ext, files: Mutex::new(HashMap::new()), source: self.source.clone(), stats: self.stats.clone() });
        st.readers.insert(sp, r.clone());
        Ok(r)
    }

    /// Menu scans a cell for its highlight information, caching the result per disc so revisiting a
    /// menu (or moving the highlight) never touches the disk.
    pub fn menu(&self, sp: Space, first: u32, last: u32, opt: &MenuScanOptions) -> Result<MenuPicture, DvdError> {
        let k = ScanKey {
            sp,
            first,
            last,
            palette: opt.palette,
            video: (opt.video.mpeg, opt.video.standard.clone(), opt.video.wide, opt.video.letterbox, opt.video.picture_size),
            subp: opt.subp_control.map(|s| (s.narrow, s.wide, s.letterbox, s.pan_scan)),
            wide: opt.wide,
            max_hops: opt.max_hops,
        };
        let cached = locked(&self.state).scans.get(&k).cloned();
        let pic = match cached {
            Some(p) => p,
            None => {
                let rd = self.reader(sp)?;
                let pic = Arc::new(scan_menu(rd.as_ref(), first, last, opt)?);
                let mut st = locked(&self.state);
                if st.scans.len() > 512 {
                    st.scans.clear();
                }
                st.scans.insert(k, pic.clone());
                pic
            }
        };
        Ok(pic.with_default(opt.nav_button))
    }

    /// ReadStats says how many sectors have been unreadable so far.
    pub fn read_stats(&self) -> ReadStats {
        ReadStats { bad_sectors: self.stats.bad.load(Ordering::Relaxed), retries: self.stats.retries.load(Ordering::Relaxed) }
    }
}

/// SpaceFor maps a step to its VOB address space.
pub fn space_for(domain: Domain, vts: i64) -> Space {
    match domain {
        Domain::Fp | Domain::Vmgm => Space { domain: Domain::Vmgm, vts: 0 },
        Domain::Vtsm => Space { domain: Domain::Vtsm, vts },
        Domain::Vts => Space { domain: Domain::Vts, vts },
    }
}

/// openSource reads the IFOs of an opened source. It closes the source when the disc can't be read.
pub fn open_source(src: Arc<dyn Source>, label: &str, format: &str) -> Result<Opened, DvdError> {
    let mut bud = Budget::new();
    let (vmg, rep) = match read_ifo_pair(src.as_ref(), "VIDEO_TS", &VMG_TABLES, |b| parse_vmg_with(b, &mut bud)) {
        Ok(x) => x,
        Err(e) => {
            let _ = src.close();
            return Err(e);
        }
    };
    let mut count = vmg.num_title_sets;
    for t in &vmg.titles {
        count = count.max(t.vts);
    }
    count = count.min(MAX_TITLE_SETS);
    let mut d = Disc { vmg: Some(vmg), vts: Default::default(), ifo_reports: vec![rep], repairs: Vec::new() };
    for n in 1..=count {
        let Ok((v, mut rep)) = read_ifo_pair(src.as_ref(), &format!("VTS_{n:02}_0"), &VTS_TABLES, |b| parse_vts_with(b, n, &mut bud))
        else {
            continue;
        };
        rep.vts = n;
        d.ifo_reports.push(rep);
        d.vts.insert(n, v);
    }
    d.repairs = d.cross_check();
    Ok(Opened::new(d, src, label, format))
}

/// ifoFile is what readIFO needs of a parsed index file.
trait IfoFile: Sized {
    fn diag(&self) -> Option<&IfoDiag>;
    fn problems(&self) -> i64;
    fn adopt(&mut self, table: &'static str, from: &Self);
    fn set_diag(&mut self, table: &'static str, d: TableDiag);
}

fn usable(d: Option<&IfoDiag>, name: &str) -> bool {
    d.is_some_and(|d| d.usable(name))
}

/// readIFO reads and parses an index file and its backup copy (.BUP), and answers with the best of
/// the two, table by table.
///
/// Damaged discs and images made from them often have a broken IFO and an intact backup, and a
/// player reads the backup too. When only one copy can be read, it is used. When both parse but
/// differ, the copy whose tables hang together better (fewer problems) is the base, the IFO on a
/// tie. Then every table that is missing or damaged in the base and whole in the other copy is
/// taken from the other copy: a scratch through one table of the IFO and another table of the BUP
/// still leaves a whole index.
fn read_ifo_pair<T: IfoFile>(
    src: &dyn Source,
    base: &str,
    names: &[&'static str],
    mut parse: impl FnMut(&[u8]) -> Result<T, IfoError>,
) -> Result<(T, IFOReport), DvdError> {
    let mut rep = IFOReport { name: base.to_string(), used: "IFO".to_string(), ..Default::default() };
    // A read that fails part-way still gives the tables before the fault.
    let (b, mut err) = match src.read_ifo(&format!("{base}.IFO")) {
        Ok(b) => (b, None),
        Err(e) => (e.partial, Some(e.message)),
    };
    let mut v: Option<T> = None;
    if err.is_none() || !b.is_empty() {
        match parse(&b) {
            Ok(x) => v = Some(x),
            Err(e) => {
                if err.is_none() {
                    err = Some(e.to_string());
                }
            }
        }
    }
    let (bb, berr) = match src.read_ifo(&format!("{base}.BUP")) {
        Ok(b) => (b, None),
        Err(e) => (e.partial, Some(e.message)),
    };
    let mut bv: Option<T> = None;
    // Two copies with the same bytes say the same thing: parse one.
    let same = v.is_some() && err.is_none() && berr.is_none() && b == bb;
    if !same
        && (berr.is_none() || !bb.is_empty())
        && let Ok(x) = parse(&bb)
    {
        bv = Some(x);
    }
    let report = |rep: &mut IFOReport, v: &T, used: &str, other: &str, adopted: &HashSet<&'static str>| {
        let Some(d) = v.diag() else {
            return;
        };
        for name in names {
            let Some(t) = d.0.get(name) else {
                continue;
            };
            let from = if adopted.contains(name) { other } else { used };
            rep.tables.push(TableReport {
                name: (*name).to_string(),
                state: t.state.to_string(),
                from: from.to_string(),
                note: t.note.clone(),
            });
        }
    };
    let none = HashSet::new();
    match (v, bv) {
        (Some(v), _) if same => {
            report(&mut rep, &v, "IFO", "BUP", &none);
            Ok((v, rep))
        }
        (None, None) => {
            let e = err.or(berr).unwrap_or_default();
            Err(DvdError::Msg(format!("dvd: {base}: {e}")))
        }
        (Some(v), None) => {
            if berr.is_none() {
                rep.mismatch = true;
                rep.note = "the backup doesn't parse".to_string();
            }
            report(&mut rep, &v, "IFO", "BUP", &none);
            Ok((v, rep))
        }
        (None, Some(bv)) => {
            rep.used = "BUP".to_string();
            rep.mismatch = true;
            rep.note = format!("the IFO is missing or damaged ({})", plain_ifo_err(&err.unwrap_or_else(|| "unknown".to_string())));
            report(&mut rep, &bv, "BUP", "IFO", &none);
            Ok((bv, rep))
        }
        (Some(v), Some(bv)) => {
            rep.mismatch = true;
            let (pi, pb) = (v.problems(), bv.problems());
            let (mut use_, other, used_name, other_name);
            if pb < pi {
                (use_, other, used_name, other_name) = (bv, v, "BUP", "IFO");
                rep.used = "BUP".to_string();
                rep.note = format!(
                    "the IFO and its backup differ, and the backup's tables are consistent where the IFO's aren't ({pb} problems against {pi})"
                );
            } else {
                (use_, other, used_name, other_name) = (v, bv, "IFO", "BUP");
                rep.note = format!("the IFO and its backup differ; the IFO is used ({pi} problems against the backup's {pb})");
            }
            let mut adopted = HashSet::new();
            let mut took: Vec<&str> = Vec::new();
            for &name in names {
                if !usable(use_.diag(), name) && usable(other.diag(), name) {
                    use_.adopt(name, &other);
                    adopted.insert(name);
                    took.push(name);
                }
            }
            if !took.is_empty() {
                rep.note.push_str(&format!(
                    "; {} taken from the {}, where the {}'s copy is missing or damaged",
                    took.join(", "),
                    other_name,
                    used_name
                ));
            }
            report(&mut rep, &use_, used_name, other_name, &adopted);
            Ok((use_, rep))
        }
    }
}

impl IfoFile for VMG {
    fn diag(&self) -> Option<&IfoDiag> {
        self.diag.as_ref()
    }

    /// problems counts what doesn't hang together in a VMG.
    fn problems(&self) -> i64 {
        let mut n = 0;
        if self.titles.is_empty() {
            n += 5;
        }
        if let Some(d) = &self.diag {
            n += 5 * d.0.values().filter(|t| t.state == TableState::Damaged).count() as i64;
        }
        for t in &self.titles {
            if t.vts < 1 || t.vts > MAX_TITLE_SETS || (self.num_title_sets > 0 && t.vts > self.num_title_sets) || t.vts_title < 1 {
                n += 1;
            }
        }
        n
    }

    fn set_diag(&mut self, table: &'static str, d: TableDiag) {
        self.diag.get_or_insert_with(IfoDiag::new).0.insert(table, d);
    }

    fn adopt(&mut self, table: &'static str, from: &VMG) {
        match table {
            TBL_TTSRPT => self.titles = from.titles.clone(),
            TBL_FIRST_PLAY => self.first_play = from.first_play.clone(),
            TBL_PTLMAIT => self.parental = from.parental.clone(),
            TBL_VMGM_PGCIUT => self.menus = from.menus.clone(),
            TBL_VMGM_CADT => self.menu_cell_addrs = from.menu_cell_addrs.clone(),
            TBL_VMGM_ADMAP => self.menu_vobus = from.menu_vobus.clone(),
            _ => {}
        }
        let d = from.diag.as_ref().map(|d| d.get(table)).unwrap_or_default();
        self.set_diag(table, d);
        if self.num_title_sets == 0 {
            self.num_title_sets = from.num_title_sets;
        }
        if self.menu_vob_sectors == 0 {
            self.menu_vob_sec = from.menu_vob_sec;
            self.menu_vob_sectors = from.menu_vob_sectors;
        }
    }
}

impl IfoFile for VTS {
    fn diag(&self) -> Option<&IfoDiag> {
        self.diag.as_ref()
    }

    /// problems counts what doesn't hang together in a VTS: missing or damaged tables, chapters
    /// naming PGCs that don't exist, cells outside the title VOB.
    fn problems(&self) -> i64 {
        let mut n = 0;
        if self.pgcs.is_empty() {
            n += 5;
        }
        if self.ptt.is_empty() {
            n += 5;
        }
        if let Some(d) = &self.diag {
            n += 5 * d.0.values().filter(|t| t.state == TableState::Damaged).count() as i64;
        }
        for list in &self.ptt {
            for p in list {
                if p.pgcn < 1 || p.pgcn > self.pgcs.len() as i64 {
                    n += 1;
                }
            }
        }
        let mut done: HashSet<*const PGC> = HashSet::new();
        for e in &self.pgcs {
            let Some(pgc) = e.pgc.as_ref().filter(|_| !e.damaged) else {
                n += 1;
                continue;
            };
            if !done.insert(Arc::as_ptr(pgc)) {
                continue;
            }
            for c in &pgc.cells {
                if bad_range(c, self.title_vob_sectors) {
                    n += 1;
                }
            }
        }
        n
    }

    fn set_diag(&mut self, table: &'static str, d: TableDiag) {
        self.diag.get_or_insert_with(IfoDiag::new).0.insert(table, d);
    }

    fn adopt(&mut self, table: &'static str, from: &VTS) {
        match table {
            TBL_PTT => self.ptt = from.ptt.clone(),
            TBL_PGCIT => self.pgcs = from.pgcs.clone(),
            TBL_VTSM_PGCIUT => self.menus = from.menus.clone(),
            TBL_TMAPTI => self.time_maps = from.time_maps.clone(),
            TBL_VTSM_CADT => self.menu_cell_addrs = from.menu_cell_addrs.clone(),
            TBL_VTSM_ADMAP => self.menu_vobus = from.menu_vobus.clone(),
            TBL_CADT => self.cell_addrs = from.cell_addrs.clone(),
            TBL_ADMAP => {
                self.vobus = from.vobus.clone();
                self.vobu_count = from.vobu_count;
            }
            _ => {}
        }
        let d = from.diag.as_ref().map(|d| d.get(table)).unwrap_or_default();
        self.set_diag(table, d);
        // A header whose sizes were wiped along with the table's pointer.
        if self.title_vob_sectors == 0 {
            self.title_vob_sec = from.title_vob_sec;
            self.title_vob_sectors = from.title_vob_sectors;
        }
        if self.menu_vob_sectors == 0 {
            self.menu_vob_sec = from.menu_vob_sec;
            self.menu_vob_sectors = from.menu_vob_sectors;
        }
    }
}

// ---------------------------------------------------------------------------
// Title summaries (for the library and the "Play main feature" shortcut)
// ---------------------------------------------------------------------------

/// TitleSummary is a flattened view of one title.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TitleSummary {
    /// The title number.
    pub number: i64,
    /// The title set.
    pub vts: i64,
    /// The title's number inside its title set.
    #[serde(rename = "vtsTitle")]
    pub vts_title: i64,
    /// The play time in seconds.
    #[serde(rename = "durationSec")]
    pub duration: f64,
    /// Chapter start offsets in seconds.
    pub chapters: Vec<f64>,
    /// The number of angles.
    pub angles: i64,
    /// The audio streams.
    pub audio: Vec<AudioAttr>,
    /// The sub-picture streams.
    #[serde(rename = "subtitles")]
    pub subp: Vec<SubpAttr>,
    /// The video.
    pub video: VideoAttr,
    /// The cells, in play order.
    #[serde(skip)]
    pub cells: Vec<TitleCell>,
    /// ChapterSource says where the chapter times come from: "chapterTable"
    /// (VTS_PTT_SRPT), "programs" (the table names nothing this title plays,
    /// so each program is a chapter) or "" (no chapters).
    #[serde(rename = "chapterSource", default, skip_serializing_if = "String::is_empty")]
    pub chapter_source: String,
    /// Estimated says some cells give no play time of their own, and theirs
    /// was worked out from the time map or their share of the sectors.
    #[serde(rename = "timesEstimated", default, skip_serializing_if = "is_false")]
    pub estimated: bool,
    /// Truncated says the title lists more cells than any real title has, and
    /// only the first of them were read.
    #[serde(default, skip_serializing_if = "is_false")]
    pub truncated: bool,
    /// Path says how the cells were found: "chapters" (the chapter table and
    /// next-PGC links) or "commands" (a dry run of the title's own commands).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub path: String,
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// TitleCell is one cell of a flattened title with its PGC.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TitleCell {
    /// The program chain number.
    pub pgcn: i64,
    /// The cell number in the chain (1-based).
    pub cell_n: i64,
    /// The cell.
    pub cell: Cell,
    /// Where it starts in the title, in seconds.
    pub start: f64,
}

impl Disc {
    /// Titles flattens every title (following PGC chains in program order).
    pub fn titles(&self) -> Vec<TitleSummary> {
        let Some(vmg) = &self.vmg else {
            return Vec::new();
        };
        vmg.titles.iter().filter_map(|t| self.title(t.number)).collect()
    }

    /// Title flattens one title by number.
    pub fn title(&self, number: i64) -> Option<TitleSummary> {
        self.title_angle(number, 1)
    }

    /// MainTitle guesses the feature with the title scoring engine (see `Opened::analyze`): the title
    /// with the most distinct, readable video, marked down for the signs of decoys (cells replayed
    /// many times over or in scrambled order, cells outside the title VOB, zero-length cell spam,
    /// looping PGC chains) and up for what the disc's own first play reaches. It reads the IFOs only.
    pub fn main_title(&self) -> Option<TitleSummary> {
        self.ranked_main_title()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::*;
    use std::fs;

    /// A damaged IFO with an intact backup, and a broken VMG with an intact backup, both open.
    #[test]
    fn open_falls_back_to_bup() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().join("VIDEO_TS");
        fs::create_dir(&dir).unwrap();
        let write = |name: &str, b: &[u8]| fs::write(dir.join(name), b).unwrap();
        let vts = hand_vts(&[[2, 0, 0]]);
        write("VIDEO_TS.IFO", &hand_vmg());
        // A damaged IFO: readable, but its header is gone (zeroed sectors).
        write("VTS_01_0.IFO", &vec![0u8; vts.len()]);
        write("VTS_01_0.BUP", &vts);
        let o = Opened::open(&dir).unwrap();
        assert!(o.disc.vts.get(&1).is_some_and(|v| v.pgcs.len() == 1), "title set from the backup: {:?}", o.disc.vts.get(&1));
        o.close().unwrap();
        // A broken VMG with an intact backup opens too.
        write("VIDEO_TS.IFO", b"DVDVIDEO-VMG");
        write("VIDEO_TS.BUP", &hand_vmg());
        let o2 = Opened::open(&dir).unwrap();
        o2.close().unwrap();
    }

    #[test]
    fn opened_is_send_and_sync() {
        fn is<T: Send + Sync>() {}
        is::<Opened>();
    }

    #[test]
    fn slice_extents_cuts_across_files() {
        let all = vec![FileExtent { file: "a".into(), offset: 0, length: 100 }, FileExtent { file: "b".into(), offset: 10, length: 50 }];
        let got = slice_extents(&all, 90, 30);
        assert_eq!(
            got,
            vec![FileExtent { file: "a".into(), offset: 90, length: 10 }, FileExtent { file: "b".into(), offset: 10, length: 20 }]
        );
        assert!(slice_extents(&all, 0, 0).is_empty());
        assert!(slice_extents(&all, 500, 10).is_empty());
    }

    #[test]
    fn folder_without_video_ts_is_refused() {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("README.TXT"), b"x").unwrap();
        match Opened::open(tmp.path()) {
            Err(DvdError::NoVideoTs(_)) => {}
            other => panic!("expected no VIDEO_TS, got {:?}", other.err()),
        }
    }

    /// Both copies of an index agree after one is wiped and the other is whole: tables come from the
    /// copy that has them (the part of Go's TestTableByTableFallback that does not need the ranking).
    #[test]
    fn table_by_table_fallback() {
        let mut files = decoy99().files();
        wipe_table(files.get_mut(VTS_IFO).unwrap(), 0xcc); // VTS_PGCIT
        wipe_table(files.get_mut(VTS_BUP).unwrap(), 0xc8); // VTS_PTT_SRPT
        wipe_table(files.get_mut(VTS_BUP).unwrap(), 0xe0); // VTS_C_ADT
        let o = open_fs(files);
        let rep = vts_report(&o, 1);
        assert!(rep.mismatch && !rep.tables.is_empty(), "report {rep:?}");
        for (name, want) in [(TBL_PGCIT, "BUP"), (TBL_PTT, "IFO"), (TBL_CADT, "IFO")] {
            let got = table_of(&rep, name);
            assert!(got.state == "ok" && got.from == want, "{name}: {got:?}, want it whole from the {want} (base copy {})", rep.used);
        }
        let r = o.disc.analyze(&crate::heuristics::RankOptions::default());
        assert!(r.main == 37 && r.decoys.len() >= 98, "main {}, {} decoys\n{}", r.main, r.decoys.len(), r.explain());
    }

    /// The same table gone from both copies: what the other tables say is used (without the ranking).
    #[test]
    fn chapter_table_rebuilt() {
        let mut d = simple_movie();
        d.vts[0].pgcs[0].programs = Some(vec![1, 11, 21]);
        let mut files = d.files();
        for name in [VTS_IFO, VTS_BUP] {
            wipe_table(files.get_mut(name).unwrap(), 0xc8);
        }
        let o = open_fs(files);
        let fixed: Vec<&crate::consistency::Repair> = o.disc.repairs.iter().filter(|r| r.fixed && r.table == TBL_PTT).collect();
        assert!(fixed.len() == 3 && fixed[0].from == TBL_PGCIT, "repairs {:?}", o.disc.repairs);
        let m = o.disc.main_title().unwrap();
        assert!(m.number == 1 && m.chapters.len() == 3 && m.chapters[1] == 40.0 * MIN && m.chapter_source == "chapterTable", "title {m:?}");
        // The navigator plays from the mended table too.
        let mut nav = crate::nav::Nav::new(o.disc.clone(), Default::default());
        let st = nav.play_title(1, 2);
        assert!(st.kind == crate::nav::StepKind::Title && st.cell_n == 11, "chapter 2 of the mended title: {st:?}");
    }

    /// Cells that give no play time: the time map says how long they are, and without it the chain's
    /// play time is shared out by size (without the ranking's decision check).
    #[test]
    fn cell_times_estimated() {
        for no_map in [false, true] {
            let mut d = simple_movie();
            d.vts[0].no_tmap = no_map;
            d.vts[0].pgcs[0].programs = Some(vec![1, 11, 21]);
            let mut files = d.files();
            for name in [VTS_IFO, VTS_BUP] {
                each_cell(files.get_mut(name).unwrap(), 1, |_, e| e[4..8].fill(0));
            }
            let o = open_fs(files);
            let m = o.disc.main_title().unwrap();
            assert!(m.number == 1 && m.estimated, "no map {no_map}: main {m:?}");
            assert!(
                (m.duration - 120.0 * MIN).abs() <= 5.0
                    && m.chapters.len() == 3
                    && (m.chapters[1] - 40.0 * MIN).abs() <= 5.0
                    && (m.chapters[2] - 80.0 * MIN).abs() <= 5.0,
                "no map {no_map}: {} long, chapters {:?}",
                m.duration,
                m.chapters
            );
            let r = o.disc.analyze(&crate::heuristics::RankOptions::default());
            let ch = r.decisions.iter().find(|d| d.kind == "chapters");
            assert!(
                ch.is_some_and(|c| c.level != "high" && !c.against.is_empty()),
                "the chapters decision doesn't say the times are estimates: {ch:?}"
            );
        }
    }

    /// Titles of every seed disc flatten, and a run of the disc's own commands reaches the same
    /// cells (the paths half of Go's scenario checks).
    #[test]
    fn titles_by_chapters_and_by_commands() {
        let d = simple_movie();
        let o = open_fs(d.files());
        let ts = o.disc.titles();
        assert_eq!(ts.len(), 3);
        assert_eq!(ts[0].cells.len(), 30);
        assert_eq!(ts[0].path, "chapters");
        let p = crate::paths::played_title(&o.disc, 1, Default::default(), None, 30).unwrap();
        assert_eq!(p.ts.path, "commands");
        assert!(crate::paths::same_path(&p.ts, &ts[0]), "{} cells by commands", p.ts.cells.len());
    }

    /// The film's cells point at sectors that don't exist, in both copies; the cell address table
    /// still knows where each cell is (the mending half of Go's test).
    #[test]
    fn cells_mended_from_address_table() {
        let mut files = simple_movie().files();
        for name in [VTS_IFO, VTS_BUP] {
            each_cell(files.get_mut(name).unwrap(), 1, |i, e| {
                if i % 3 == 1 {
                    e[8..12].copy_from_slice(&0xfff0_0000u32.to_be_bytes());
                    e[20..24].copy_from_slice(&0x10u32.to_be_bytes());
                }
            });
        }
        let o = open_fs(files);
        let cells = &o.disc.vts[&1].pgcs[0].pgc.as_ref().unwrap().cells;
        assert_eq!(cells.len(), 30);
        for (i, c) in cells.iter().enumerate() {
            assert_eq!((c.first_sector, c.last_sector), (i as u32 * 1000, i as u32 * 1000 + 999), "cell {i}");
        }
        assert!(o.disc.repairs.iter().any(|r| r.fixed && r.table == TBL_PGCIT && r.from == TBL_CADT), "repairs {:?}", o.disc.repairs);
        let r = o.disc.analyze(&crate::heuristics::RankOptions::default());
        let c = r.candidate(1).unwrap();
        assert!(
            r.main == 1 && !c.flags.has(crate::heuristics::Flag::OUT_OF_RANGE) && c.distinct == 120.0 * MIN,
            "main {}, {}, {} distinct\n{}",
            r.main,
            c.flags,
            c.distinct,
            r.explain()
        );
        assert!(r.warnings.join(" ").contains("mended"), "warnings {:?}", r.warnings);
        // A decoy's junk cells stay junk: ids that aren't in the table, or that would make the chain play backwards.
        let r2 = open_fs(decoy99().files()).disc.analyze(&crate::heuristics::RankOptions::default());
        assert!(
            r2.main == 37 && r2.candidate(7).unwrap().flags.has(crate::heuristics::Flag::OUT_OF_RANGE),
            "a decoy was mended into video\n{}",
            r2.explain()
        );
    }

    /// A header that gives no size for the title VOBs: the address table does.
    #[test]
    fn vob_size_from_address_table() {
        let mut files = decoy99().files();
        for name in [VTS_IFO, VTS_BUP] {
            files.get_mut(name).unwrap()[0x0c..0x10].fill(0);
        }
        let o = open_fs(files);
        assert_eq!(o.disc.vts[&1].title_vob_sectors, 28000, "the sectors the cell address table reaches");
        let r = o.disc.analyze(&crate::heuristics::RankOptions::default());
        assert!(
            r.main == 37 && r.candidate(7).unwrap().flags.has(crate::heuristics::Flag::OUT_OF_RANGE),
            "main {}\n{}",
            r.main,
            r.explain()
        );
    }

    /// An index cut off at any length, with or without a whole backup, opens or is refused; it
    /// never crashes, and with the backup the disc still has its titles.
    #[test]
    fn truncated_index_files() {
        let good = tv_disc().files();
        for name in ["VIDEO_TS/VIDEO_TS.IFO", VTS_IFO] {
            let whole = good[name].clone();
            let mut cut = 0;
            while cut <= whole.len() {
                let mut files = good.clone();
                files.insert(name.to_string(), whole[..cut].to_vec());
                let o = open_source(Arc::new(MemSource::new(files.clone())), "cut", "folder")
                    .unwrap_or_else(|e| panic!("{name} cut at {cut} with a whole backup: {e}"));
                assert_eq!(o.disc.vmg.as_ref().unwrap().titles.len(), 6, "{name} cut at {cut}");
                assert_eq!(o.disc.vts[&1].pgcs.len(), 6, "{name} cut at {cut}");
                let r = o.disc.analyze(&crate::heuristics::RankOptions::default());
                assert!(
                    r.main == 1 && r.episodes.len() == 4,
                    "{name} cut at {cut}: main {}, {} episodes\n{}",
                    r.main,
                    r.episodes.len(),
                    r.explain()
                );
                // And with no backup at all: whatever is left must not crash.
                files.remove(&name.replace(".IFO", ".BUP"));
                if let Ok(o) = open_source(Arc::new(MemSource::new(files)), "cut", "folder") {
                    let _ = o.disc.analyze(&crate::heuristics::RankOptions::default()).explain();
                    let _ = o.disc.titles();
                    let mut n = crate::nav::Nav::new(o.disc.clone(), Default::default());
                    n.start();
                    n.play_title(1, 1);
                }
                cut += 97;
            }
        }
    }

    /// What the engine would read of a disc, without the ranking: the tables' cells and the first
    /// sector of each of the first title's cells.
    fn sample(path: &Path) -> String {
        let o = Opened::open(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let mut b = String::new();
        let r = o.analyze();
        b.push_str(&serde_json::to_string(r).unwrap());
        let main = r.candidate(r.main).and_then(|c| c.summary()).unwrap_or_else(|| panic!("{}: no main title", path.display()));
        let sp = Space { domain: Domain::Vts, vts: main.vts };
        let rd = o.reader(sp).unwrap();
        for tc in &main.cells {
            let c = &tc.cell;
            let buf = rd.read_sectors(c.first_sector, 1).unwrap();
            assert_eq!(buf.len(), SECTOR, "{}: cell at {}", path.display(), c.first_sector);
            let nav = crate::navpack::scan_sectors(&buf, c.first_sector).navs;
            assert!(
                nav.len() == 1 && nav[0].dsi.as_ref().is_some_and(|d| i64::from(d.vob_id) == c.vob_id && i64::from(d.cell_id) == c.cell_id),
                "{}: no NAV pack of cell {}/{} at sector {}",
                path.display(),
                c.vob_id,
                c.cell_id,
                c.first_sector
            );
            let rs = o.cell_ranges(sp, c).unwrap();
            let ext = o.cell_extents(sp, c).unwrap();
            let bytes_in: i64 = ext.iter().map(|e| e.length).sum();
            let hex: String = buf[..64].iter().map(|x| format!("{x:02x}")).collect();
            b.push_str(&format!("\n{} {:?} {} {}", c.first_sector, rs, bytes_in, hex));
        }
        b.push_str(&format!("\n{:?}", o.read_stats()));
        b
    }

    /// A disc reads the same from a folder, from the VIDEO_TS folder itself, with its VOBs split
    /// small, and from every kind of image.
    #[test]
    fn same_from_folder_and_images() {
        for disc in [guarded_feature as fn() -> FxDisc, multi_angle, tv_disc] {
            let d = disc();
            let folder = d.write_folder().unwrap();
            let want = sample(folder.path());
            assert!(want.contains("\"main\":"), "nothing sampled");
            let check = |what: &str, path: &Path| {
                let got = sample(path);
                assert_eq!(got, want, "{what} reads differently from the folder");
            };
            check("the VIDEO_TS folder itself", &folder.path().join("VIDEO_TS"));
            let mut small = d.clone();
            small.split = 4000; // VTS_01_1.VOB to VTS_01_8.VOB
            let small_dir = small.write_folder().unwrap();
            check("split VOBs", small_dir.path());
            let opts = |udf, iso, max_extent| ImageOptions { udf, iso, max_extent, pad: 0 };
            for (what, o) in [
                ("a bridge image", opts(true, true, 0)),
                ("a UDF image", opts(true, false, 0)),
                ("an ISO 9660 image", opts(false, true, 0)),
                ("an image with files in many extents", opts(true, true, 1000 * SECTOR as i64)),
                ("an ISO 9660 image with files in many extents", opts(false, true, 1500 * SECTOR as i64)),
            ] {
                let img = d.write_image(o).unwrap();
                check(what, img.path());
            }
            // Lower-case names, as copies made on other systems have. On a file system that ignores
            // case this is the same folder again.
            let lower = TempDir::new().unwrap();
            let src = folder.path().join("VIDEO_TS");
            let dst = lower.path().join("video_ts");
            fs::create_dir(&dst).unwrap();
            for e in fs::read_dir(&src).unwrap() {
                let e = e.unwrap();
                let name = e.file_name().to_string_lossy().to_lowercase();
                if fs::hard_link(e.path(), dst.join(&name)).is_err() {
                    fs::copy(e.path(), dst.join(&name)).unwrap();
                }
            }
            check("a lower-case folder", lower.path());
        }
    }

    /// An image over 4 GiB: the files lie past what 32 bits of byte offset reach, and the film's VOBs
    /// are a gigabyte each. The image is sparse, so this writes a few kilobytes. (Go also checked that
    /// one VOB of 4.6 GiB came back as two extents; `Opened::extents` names files and file-relative
    /// offsets, so it is one extent here, and the total is what is checked.)
    #[test]
    #[cfg(not(windows))]
    fn image_over_four_gigabytes() {
        let f = cells_at(0, 30, 4.0 * MIN, 80000); // 2.4 million sectors: 4.6 GiB of title VOBs
        let d = FxDisc {
            titles: titles_for(1, 2),
            vts: vec![FxVts {
                title_sectors: 2450000,
                audio: 2,
                pgcs: vec![
                    FxPgc { title: 1, cells: f, ..Default::default() },
                    FxPgc { title: 2, cells: cells_at(2400000, 2, 2.0 * MIN, 20000), ..Default::default() },
                ],
                ..Default::default()
            }],
            ..Default::default()
        };
        let folder = d.write_folder().unwrap();
        let want = sample(folder.path());
        for (what, opt) in [
            ("a bridge image past 4 GiB", ImageOptions { udf: true, iso: true, pad: 1100000, ..Default::default() }),
            ("an ISO 9660 image past 4 GiB", ImageOptions { iso: true, pad: 1100000, ..Default::default() }),
            ("a UDF image of one VOB in two extents", ImageOptions { udf: true, max_extent: 0x3fff_f800, ..Default::default() }),
        ] {
            let img = d.write_image(opt).unwrap();
            let size = fs::metadata(img.path()).unwrap().len();
            assert!(size > 4 << 30, "{what}: image of {size} bytes");
            assert_eq!(sample(img.path()), want, "{what} reads differently from the folder");
        }
        // One VOB of 4.6 GiB, as some copying tools write: ISO 9660 stores it in two extents.
        let mut one = d.clone();
        one.split = 2450000;
        let img = one.write_image(ImageOptions { iso: true, ..Default::default() }).unwrap();
        let o = Opened::open(img.path()).unwrap();
        let ext = o.extents(Space { domain: Domain::Vts, vts: 1 }).unwrap();
        assert_eq!(ext.iter().map(|e| e.length).sum::<i64>(), 2450000 * SECTOR as i64, "extents of the one big VOB: {ext:?}");
        let got = sample(img.path());
        let first = |s: &str| s.split('\n').next().unwrap().to_string();
        assert_eq!(first(&got), first(&want), "one big VOB ranks differently from the folder");
    }

    fn faulty_open(d: &FxDisc, bad: impl Fn(&str, i64) -> bool + Send + Sync + 'static) -> (TempDir, Opened, Arc<FaultLog>) {
        let folder = d.write_folder().unwrap();
        let log = Arc::new(FaultLog::default());
        let l2 = log.clone();
        let o = Opened::open_wrapped(folder.path(), move |s| Arc::new(FaultySource::new(s, Arc::new(bad), l2))).unwrap();
        (folder, o, log)
    }

    /// Unreadable sectors don't stop a read: they come back as zeros and are counted, and an
    /// interleaved cell carries on from its next VOBU.
    #[test]
    fn bad_sectors_are_padded() {
        for no_map in [false, true] {
            let mut d = multi_angle();
            d.vts[0].no_admap = no_map;
            // Angle 2's cell: ten interleaved units of 100 sectors from 8100. The NAV packs of its
            // third and fourth units can't be read, and neither can a stretch inside its sixth.
            let mut bad: HashSet<i64> = [8700, 9000].into_iter().collect();
            bad.extend(9650..9690);
            let (_folder, o, _log) = faulty_open(&d, move |name, s| name == "VTS_01_1.VOB" && bad.contains(&s));
            let sp = Space { domain: Domain::Vts, vts: 1 };
            let cell = o.disc.vts[&1].pgcs[0].pgc.as_ref().unwrap().cells[9].clone();
            assert!(cell.vob_id == 2 && cell.cell_id == 2 && cell.interleaved, "not the cell this test is about: {cell:?}");
            let rs = o.cell_ranges(sp, &cell).unwrap();
            let mut want = Vec::new();
            for u in 0..10u32 {
                if u == 2 || u == 3 {
                    continue; // their NAV packs are gone: the units are left out
                }
                want.push(SectorRange { first: 8100 + 300 * u, last: 8199 + 300 * u });
            }
            assert_eq!(rs, want, "no map {no_map}");
            let st = o.read_stats();
            assert!(st.bad_sectors >= 2 && st.retries > 0, "no map {no_map}: stats {st:?}");
            // A read across the dead stretch gives every sector, zeros where the disc gave nothing.
            let rd = o.reader(sp).unwrap();
            let buf = rd.read_sectors(9600, 200).unwrap();
            assert_eq!(buf.len(), 200 * SECTOR, "read across bad sectors");
            assert!(buf[50 * SECTOR..90 * SECTOR].iter().all(|&x| x == 0), "unreadable sectors aren't zeros");
            let nav = crate::navpack::scan_sectors(&buf[..SECTOR], 9600).navs;
            assert!(nav.len() == 1 && nav[0].dsi.as_ref().unwrap().cell_id == 2, "the readable sectors around them were lost");
            assert!(o.read_stats().bad_sectors >= st.bad_sectors + 40, "bad sectors not counted: {:?}", o.read_stats());
            // The ranking doesn't need the title VOBs at all.
            let r = o.analyze();
            assert!(r.main == 1 && r.versions.len() == 3, "main {}\n{}", r.main, r.explain());
            o.close().unwrap();
        }
    }

    /// A zone of thousands of unreadable sectors is given up on quickly: after a run of failures the
    /// rest of a read is padded without asking the drive.
    #[test]
    fn dead_zone_is_bounded() {
        let d = simple_movie();
        let (_folder, o, log) = faulty_open(&d, |_, s| (20000..30000).contains(&s));
        let rd = o.reader(Space { domain: Domain::Vts, vts: 1 }).unwrap();
        let buf = rd.read_sectors(19990, 4000).unwrap();
        assert_eq!(buf.len(), 4000 * SECTOR);
        let n = log.files()[0].reads();
        assert!(n as i64 <= 10 + READ_RETRIES + BAD_RUN_LIMIT + 1, "{n} reads for one request across a dead zone");
        assert_eq!(o.read_stats().bad_sectors, 3990, "bad sectors counted");
    }

    /// Menus that can't be read are no reason to fail opening or reading the titles.
    #[test]
    fn unreadable_menu_still_opens() {
        let d = guarded_feature();
        let (_folder, o, _log) = faulty_open(&d, |name, _| name == "VIDEO_TS.VOB");
        let rd = o.reader(Space { domain: Domain::Vmgm, vts: 0 }).unwrap();
        let buf = rd.read_sectors(0, 4).unwrap();
        assert_eq!(buf.len(), 4 * SECTOR);
        assert!(buf.iter().all(|&x| x == 0));
        assert!(o.read_stats().bad_sectors >= 4);
        assert!(o.disc.vts.contains_key(&1));
        // Menus that can't be read are no reason to call a title unreachable.
        let r = o.analyze();
        for c in &r.candidates {
            assert!(
                !c.flags.has(crate::heuristics::Flag::UNREACHABLE) && !c.flags.has(crate::heuristics::Flag::MENU_PLAY),
                "title {}: {}, from a menu that can't be read\n{}",
                c.title_num,
                c.flags,
                r.explain()
            );
        }
        assert!(r.main != 0 && !r.buttons_read, "main {}, buttons read {}", r.main, r.buttons_read);
    }

    /// Reads past the end of a space give what there is, a space with no VOB is refused, and a
    /// request is bounded.
    #[test]
    fn reader_limits() {
        let mut d = simple_movie();
        d.vts[0].no_vob = true;
        let folder = d.write_folder().unwrap();
        let o = Opened::open(folder.path()).unwrap();
        assert!(matches!(o.reader(Space { domain: Domain::Vts, vts: 1 }), Err(DvdError::VobMissing)));
        let d = simple_movie();
        let folder = d.write_folder().unwrap();
        let o = Opened::open(folder.path()).unwrap();
        let rd = o.reader(Space { domain: Domain::Vts, vts: 1 }).unwrap();
        assert_eq!(rd.read_sectors(59990, 100).unwrap().len(), 10 * SECTOR);
        assert!(rd.read_sectors(60000, 5).unwrap().is_empty());
        assert!(rd.read_sectors(0, 0).unwrap().is_empty());
        assert!(rd.read_sectors(0, -3).unwrap().is_empty());
        assert_eq!(rd.read_sectors(0, 1 << 40).unwrap().len(), (MAX_READ_SECTORS as usize) * SECTOR);
        let ext = o.range_extents(Space { domain: Domain::Vts, vts: 1 }, 10, 19).unwrap();
        assert_eq!(ext.iter().map(|e| e.length).sum::<i64>(), 10 * SECTOR as i64);
        assert!(o.range_extents(Space { domain: Domain::Vts, vts: 1 }, 20, 10).unwrap().is_empty());
    }

    /// Opening through a `DiscFs` that holds loose files (the module's way) reads the same disc.
    #[test]
    fn from_fs_reads_a_folder_disc() {
        let folder = guarded_feature().write_folder().unwrap();
        let fs = witty_disc_fs::open_path(folder.path()).unwrap();
        let o = Opened::from_fs(fs, "item").unwrap();
        assert_eq!(o.label, "item");
        assert_eq!(o.format, "folder");
        assert_eq!(o.disc.vmg.as_ref().unwrap().titles.len(), 2);
        let ext = o.extents(Space { domain: Domain::Vts, vts: 1 }).unwrap();
        assert_eq!(ext.len(), 1);
        assert_eq!(ext[0].file, "VIDEO_TS/VTS_01_1.VOB");
    }

    /// TestRealDisc exercises the open path against an unencrypted DVD image when WMS_TEST_ISO
    /// points at one (skipped otherwise; the navigator half waits for nav.go).
    #[test]
    fn real_disc() {
        let Ok(p) = std::env::var("WMS_TEST_ISO") else {
            eprintln!("set WMS_TEST_ISO to an unencrypted DVD image");
            return;
        };
        let o = Opened::open(&p).unwrap();
        assert!(!o.disc.titles().is_empty(), "no titles");
        let mut nav = crate::nav::Nav::new(o.disc.clone(), Default::default());
        let mut st = nav.start();
        for _ in 0..200 {
            if st.kind == crate::nav::StepKind::Stop {
                break;
            }
            if st.kind == crate::nav::StepKind::Menu {
                let rd = o.reader(space_for(st.domain, st.vts)).unwrap();
                let opt =
                    MenuScanOptions { palette: st.palette, video: o.disc.vmg.as_ref().unwrap().menu_video.clone(), ..Default::default() };
                if let Ok(pic) = crate::menu::scan_menu(rd.as_ref(), st.first_sector, st.last_sector, &opt)
                    && !pic.buttons.is_empty()
                {
                    eprintln!("menu {} pgc {}: {} buttons, highlights={}", st.domain_name, st.pgcn, pic.buttons.len(), pic.has_highlights);
                    break;
                }
            }
            if st.still_sec > 1e9 {
                break;
            }
            st = nav.cell_ended();
        }
        o.close().unwrap();
    }

    fn table_of(rep: &IFOReport, name: &str) -> TableReport {
        rep.tables.iter().find(|t| t.name == name).cloned().unwrap_or_default()
    }

    fn vts_report(o: &Opened, n: i64) -> IFOReport {
        o.disc.ifo_reports.iter().find(|r| r.vts == n).cloned().unwrap_or_default()
    }

    /// A thousand random scratches through the index files of every synthetic disc: each must open
    /// (or be refused) without a crash (the opening half of Go's TestScratchedIndexFiles).
    #[test]
    fn scratched_index_files() {
        let mut rng = Rng::new(99);
        let rounds = std::env::var("WITTYDVD_SCRATCH_ROUNDS").ok().and_then(|s| s.parse().ok()).filter(|&n| n > 0).unwrap_or(40);
        for d in crate::rank_tests::seed_discs_all() {
            let good = d.files();
            for _ in 0..rounds {
                let mut files = good.clone();
                for b in files.values_mut() {
                    match rng.below(4) {
                        0 => {
                            // a burst of noise
                            let at = rng.below(b.len());
                            let n = rng.below(600);
                            for k in at..b.len().min(at + n) {
                                b[k] = rng.below(256) as u8;
                            }
                        }
                        1 => {
                            // a zeroed sector
                            let at = rng.below(b.len() / SECTOR) * SECTOR;
                            b[at..at + SECTOR].fill(0);
                        }
                        2 => {
                            // single flipped bytes
                            for _ in 0..8 {
                                let k = rng.below(b.len());
                                b[k] ^= 1 << rng.below(8);
                            }
                        }
                        _ => {}
                    }
                }
                if let Ok(o) = open_source(Arc::new(MemSource::new(files)), "scratched", "folder") {
                    for r in &o.disc.ifo_reports {
                        for t in &r.tables {
                            assert!(t.from == "IFO" || t.from == "BUP", "{} {} read from {:?}", r.name, t.name, t.from);
                        }
                    }
                    let _ = serde_json::to_string(&o.disc.ifo_reports).unwrap();
                    for t in o.disc.titles() {
                        assert!(t.cells.len() as i64 <= crate::paths::MAX_TITLE_CELLS && !t.duration.is_nan(), "title {}", t.number);
                    }
                    crate::rank_tests::check_ranking(o.analyze());
                    let mut n = crate::nav::Nav::new(o.disc.clone(), Default::default());
                    n.start();
                    n.cell_ended();
                }
            }
        }
    }

    /// FuzzNavPack's `navAt{...}.pack()` seed, and FuzzVOB's seeds.
    #[test]
    fn fuzz_nav_pack_and_vob_seeds() {
        let pack = NavAt { sector: 5, end: 99, vob: 2, id: 3, buttons: vec![jump_tt(1), jump_title_menu()], ptm: 0 }.pack();
        let _ = crate::navpack::parse_pci(&pack);
        let _ = crate::navpack::parse_dsi(&pack);
        let _ = crate::navpack::pack_scrambled(&pack);
        let sc = crate::navpack::scan_sectors(&pack, 7);
        assert_eq!(sc.navs.len(), 1);
        assert_eq!(sc.navs[0].pci.as_ref().unwrap().buttons.len(), 2);
        let mut ps = crate::navpack::PackScanner::new();
        for at in (0..pack.len()).step_by(3 * SECTOR) {
            ps.feed(&pack[at..(at + 3 * SECTOR).min(pack.len())], (at / SECTOR) as u32);
        }

        let d = guarded_feature();
        let (menus, _) = layout_menus(&d.menus);
        let mut vob: Vec<u8> = Vec::new();
        for n in navs_of(&menus, &ids_for(&menus, 0), 0) {
            while vob.len() < n.sector as usize * SECTOR {
                vob.extend(vec![0u8; SECTOR]);
            }
            vob.extend(n.pack());
            vob.extend(vec![0u8; 3 * SECTOR]);
        }
        struct Bytes(Vec<u8>);
        impl SectorReader for Bytes {
            fn read_sectors(&self, first: u32, count: i64) -> Result<Vec<u8>, DvdError> {
                let a = i64::from(first) * SECTOR as i64;
                if a >= self.0.len() as i64 || count <= 0 {
                    return Ok(Vec::new());
                }
                Ok(self.0[a as usize..(a + count * SECTOR as i64).min(self.0.len() as i64) as usize].to_vec())
            }
        }
        let inputs: Vec<(Vec<u8>, u32, u32)> = vec![(vob, 0, 3), (vec![0u8; 4 * SECTOR], 1, 900), (b"0".to_vec(), 84, 2)];
        for (b, first, last) in inputs {
            let rd = Arc::new(Bytes(b.clone()));
            if let Ok(pic) =
                crate::menu::scan_menu(rd.as_ref(), first, last, &MenuScanOptions { max_hops: 64, read_ahead: 16, ..Default::default() })
            {
                let _ = pic.with_default(1);
            }
            for vobus in [&[][..], &[2, 9, 40][..]] {
                if let Some(next) = crate::interleave::resync_vobu(rd.as_ref(), vobus, first, last) {
                    assert!(next > first && next <= last, "resync from {first} to {next}, cell ends at {last}");
                }
            }
            let r2 = rd.clone();
            let o = Opened::new(
                Disc { vmg: Some(Default::default()), ..Default::default() },
                Arc::new(MemSource::new(MemFiles::new())),
                "",
                "",
            )
            .with_vob_reader(move |_| Ok(r2.clone()));
            let c = Cell { first_sector: first, last_sector: last, interleaved: true, vob_id: 1, cell_id: 1, ..Default::default() };
            let sp = Space { domain: Domain::Vts, vts: 1 };
            if let Ok(rs) = o.cell_ranges(sp, &c)
                && last >= first
            {
                for r in rs {
                    assert!(r.last >= r.first && r.first >= first && r.last <= last, "range {r:?} outside cell {first}..{last}");
                }
            }
            let (_, hops, _) = crate::analyze_open::cell_buttons(rd.as_ref(), first, last, 64);
            assert!(hops <= 64, "{hops} hops, limit 64");
            let _ = crate::runs::nav_ptm(rd.as_ref(), first);
            let _ = crate::runs::scan_lead(&b, first);
        }
    }

    /// FuzzOpenDisc's seeds: both copies of both index files, one table gone from each copy.
    #[test]
    fn fuzz_open_disc() {
        for d in crate::rank_tests::seed_discs_all() {
            let vmg = encode_vmg(&d);
            let vts = encode_vts(&d.vts[0]);
            let mut a = vts.clone();
            let mut b = vts.clone();
            wipe_table(&mut a, 0xcc);
            wipe_table(&mut b, 0xc8);
            for (v1, v2) in [(&vts, &vts), (&a, &b)] {
                let files: MemFiles = [
                    ("VIDEO_TS/VIDEO_TS.IFO", vmg.clone()),
                    ("VIDEO_TS/VIDEO_TS.BUP", vmg.clone()),
                    ("VIDEO_TS/VTS_01_0.IFO", v1.clone()),
                    ("VIDEO_TS/VTS_01_0.BUP", v2.clone()),
                    ("VIDEO_TS/VTS_02_0.IFO", v2.clone()),
                ]
                .into_iter()
                .map(|(k, v)| (k.to_string(), v))
                .collect();
                let Ok(o) = open_source(Arc::new(MemSource::new(files)), "fuzz", "folder") else {
                    continue;
                };
                for rep in &o.disc.ifo_reports {
                    for tb in &rep.tables {
                        assert!(tb.from == "IFO" || tb.from == "BUP", "{} {} read from {:?}", rep.name, tb.name, tb.from);
                    }
                }
                let r = o.analyze();
                crate::rank_tests::check_ranking(r);
                assert_eq!(
                    o.disc.main_title().is_none(),
                    r.candidates.is_empty(),
                    "main_title and the ranking disagree about whether there is a title"
                );
                let mut n = crate::nav::Nav::new(
                    o.disc.clone(),
                    crate::nav::NavOptions {
                        register_options: crate::vm::RegisterOptions {
                            rand: Some(crate::paths::deterministic_rand()),
                            ..Default::default()
                        },
                    },
                );
                let mut st = n.start();
                n.set_fuel(Some(Arc::new(std::sync::atomic::AtomicI64::new(200000))));
                for _ in 0..50 {
                    if st.kind == crate::nav::StepKind::Stop {
                        break;
                    }
                    st = n.cell_ended();
                }
                n.play_title(r.main, 1);
            }
        }
    }

    /// FuzzParseVMG's and FuzzParseVTS's seeds.
    #[test]
    fn fuzz_parse_seeds() {
        use crate::heuristics::RankOptions;
        use crate::rank_tests::check_ranking;
        for d in crate::rank_tests::seed_discs_all() {
            let v = parse_vmg(&encode_vmg(&d)).unwrap();
            let mut disc = Disc { vmg: Some(v), ..Default::default() };
            let _ = disc.cross_check();
            let _ = disc.region();
            let _ = disc.parental_mask(0x5553, 8, 1);
            check_ranking(&disc.analyze(&RankOptions::default()));
            let v = parse_vts(&encode_vts(&d.vts[0]), 1).unwrap();
            for e in &v.pgcs {
                assert!(e.pgc.is_some(), "a row of the PGCIT without a program chain");
            }
            // As title set 1 of a disc whose every title is in it.
            let titles = (0..v.ptt.len().clamp(3, 99) as i64)
                .map(|i| TitleSearch { number: i + 1, vts: 1, vts_title: i + 1, angles: 1, ..Default::default() })
                .collect();
            let mut disc = Disc {
                vmg: Some(VMG { num_title_sets: 1, titles, ..Default::default() }),
                vts: [(1, v)].into_iter().collect(),
                ..Default::default()
            };
            let _ = disc.cross_check();
            for r in disc.cross_check() {
                assert!(!(r.fixed && r.table != TBL_TTSRPT), "mended twice: {r:?}");
            }
            for ts in disc.titles() {
                assert!(ts.cells.len() as i64 <= crate::paths::MAX_TITLE_CELLS && !ts.duration.is_nan(), "title {}", ts.number);
                for i in 1..=3 {
                    let _ = disc.title_angle(ts.number, i);
                }
            }
            let opt = RankOptions {
                files_known: true,
                file_sectors: [(1, 5000u32)].into_iter().collect(),
                buttons_complete: true,
                ..Default::default()
            };
            check_ranking(&disc.analyze(&opt));
        }
        let v = parse_vts(&hand_vts(&[[2, 1, 1 << 2 | 1], [1, 2, 3 << 2 | 1]]), 1).unwrap();
        assert!(!v.pgcs.is_empty());
        assert!(parse_vmg(&[b"DVDVIDEO-VMG".to_vec(), vec![0; 0x200]].concat()).is_ok());
    }
}
