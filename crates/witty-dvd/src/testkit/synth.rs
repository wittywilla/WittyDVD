// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The rest of the synthetic disc generator (Go: `synth_test.go`, `export_synth_test.go`): the VOBs,
//! and the whole disc as a VIDEO_TS folder or as a disc image.
//!
//! A synthetic VOB holds no video. It is a sparse file of the right size with a NAV pack wherever a
//! VOBU starts, carrying what the engine reads from real NAV packs: the VOB and cell id, how far the
//! VOBU runs, and a menu's buttons. A two-hour "film" is a few kilobytes on disk.
//!
//! The image writer makes UDF 1.02 / ISO 9660 bridge images, the layout of a pressed DVD, or either
//! file system alone, and can cut a file into several extents the way files over 4 GiB are stored.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use witty_disc_fs::Image;

use super::fixture::*;
use super::{TempDir, nav_sector};
use crate::ifo::SECTOR;
use crate::navpack::{BTN_SIZE, PCI_BTNIT, PCI_BTNMD, PCI_BTNNS, PCI_HLISS, PCI_MIN};
use crate::open::{DvdError, FileExtent, Source, SourceError, Space};
use crate::tables::CellRange;
use crate::vm::Command;

fn bad_layout(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, what.to_string())
}

/// A file of a synthetic disc: its size and the bytes that aren't zero.
#[derive(Clone, Debug, Default)]
pub struct VFile {
    /// The name inside VIDEO_TS.
    pub name: String,
    /// The size in bytes.
    pub size: i64,
    /// The non-zero parts by offset.
    pub chunks: BTreeMap<i64, Vec<u8>>,
}

impl VFile {
    /// A file with all its bytes.
    pub fn whole(name: &str, data: &[u8]) -> VFile {
        VFile { name: name.to_string(), size: data.len() as i64, chunks: BTreeMap::from([(0, data.to_vec())]) }
    }

    /// Puts the file's bytes at `base` in `f`, leaving the rest a hole.
    pub fn write(&self, f: &File, base: i64) -> io::Result<()> {
        for (off, data) in &self.chunks {
            write_at(f, data, base + off)?;
        }
        Ok(())
    }
}

fn write_at(f: &File, buf: &[u8], off: i64) -> io::Result<()> {
    let mut f = f;
    f.seek(SeekFrom::Start(off as u64))?;
    f.write_all(buf)
}

/// A VOBU start: where, how many sectors follow, and whose it is.
#[derive(Clone, Debug, Default)]
pub struct NavAt {
    /// The sector of the NAV pack.
    pub sector: u32,
    /// Sectors after the NAV pack that belong to the VOBU.
    pub end: u32,
    /// The VOB id.
    pub vob: i64,
    /// The cell id.
    pub id: i64,
    /// The commands of a menu's buttons.
    pub buttons: Vec<Command>,
    /// The VOBU's start time (PCI `vobu_s_ptm`, 90 kHz).
    pub ptm: u32,
}

/// The PCI of a menu with these button commands (none: a plain PCI).
pub fn button_pci(cmds: &[Command]) -> Vec<u8> {
    let mut pci = vec![0u8; PCI_MIN];
    if cmds.is_empty() {
        return pci;
    }
    pci[PCI_HLISS + 1] = 1;
    pci[PCI_BTNNS] = cmds.len() as u8;
    pci[PCI_BTNMD] = 0x10;
    for (i, cmd) in cmds.iter().enumerate() {
        let b = PCI_BTNIT + i * BTN_SIZE;
        let (x0, x1, y0, y1) = (100usize, 200usize, 50 + 40 * i, 80 + 40 * i);
        pci[b] = 1 << 6 | (x0 >> 4) as u8;
        pci[b + 1] = ((x0 & 0x0f) as u8) << 4 | (x1 >> 8) as u8;
        pci[b + 2] = (x1 & 0xff) as u8;
        pci[b + 3] = (y0 >> 4) as u8;
        pci[b + 4] = ((y0 & 0x0f) as u8) << 4 | (y1 >> 8) as u8;
        pci[b + 5] = (y1 & 0xff) as u8;
        pci[b + 10..b + 18].copy_from_slice(&cmd.0);
    }
    pci
}

impl NavAt {
    /// The NAV pack sector.
    pub fn pack(&self) -> Vec<u8> {
        let mut dsi = vec![0u8; 0x3fa];
        put32(&mut dsi, 4, i64::from(self.sector));
        put32(&mut dsi, 8, i64::from(self.end));
        put16(&mut dsi, 0x18, self.vob);
        dsi[0x1b] = self.id as u8;
        let mut pci = button_pci(&self.buttons);
        put32(&mut pci, 0x0c, i64::from(self.ptm));
        nav_sector(&pci, &dsi)
    }
}

/// navsOf lists the VOBU starts of a VOB: one per piece of every listed cell.
pub fn navs_of(pgcs: &[FxPgc], ids: &CellIds, size: u32) -> Vec<NavAt> {
    navs_split(pgcs, ids, size, 0)
}

/// How far into a cell of `dur` seconds the point `frac` (0 to 1) of its sectors plays, in 90 kHz ticks: the bit
/// rate swings by a quarter either way, as a real film's does, so a seek can't find a time by sectors alone.
fn vobu_ptm(dur: f64, frac: f64) -> u32 {
    let tau = std::f64::consts::TAU;
    (dur * 90000.0 * (frac + 0.25 * (tau * frac).sin() / tau)) as u32
}

/// The VOBU starts of a VOB, as [`navs_of`]; with `every` above 0, a cell that is one piece is cut into VOBUs of
/// that many sectors, each with its start time.
pub fn navs_split(pgcs: &[FxPgc], ids: &CellIds, size: u32, every: u32) -> Vec<NavAt> {
    let mut out: Vec<NavAt> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for p in pgcs {
        for (i, c) in p.cells.iter().enumerate() {
            let k = CellRange { first: c.first, last: c.last };
            let (vob, id) = id_of(ids, c, i);
            // Cells of an angle block share their sectors and differ in id.
            let key = (c.first, c.last, vob, id);
            if seen.contains(&key) || !c.listed(size) {
                continue;
            }
            seen.insert(key);
            if every > 0 && c.pieces.is_none() && c.last > c.first {
                let len = f64::from(c.last - c.first + 1);
                let mut s = c.first;
                while s <= c.last {
                    let end = (every - 1).min(c.last - s);
                    let ptm = vobu_ptm(c.dur, f64::from(s - c.first) / len);
                    out.push(NavAt { sector: s, end, vob, id, buttons: p.buttons.clone(), ptm });
                    s = match s.checked_add(every) {
                        Some(n) => n,
                        None => break,
                    };
                }
                continue;
            }
            let pieces = c.pieces.clone().unwrap_or_else(|| vec![k]);
            for pc in pieces {
                out.push(NavAt { sector: pc.first, end: pc.last.wrapping_sub(pc.first), vob, id, buttons: p.buttons.clone(), ptm: 0 });
            }
        }
    }
    out.sort_by_key(|n| n.sector);
    out
}

/// vobFiles cuts a VOB address space of the given size into files of at most `split` sectors, each
/// holding its NAV packs.
pub fn vob_files(names: impl Fn(usize) -> String, sectors: u32, split: u32, navs: &[NavAt]) -> Vec<VFile> {
    if sectors == 0 {
        return Vec::new();
    }
    let split = if split == 0 { sectors } else { split };
    let mut out = Vec::new();
    let mut at = 0u32;
    let mut k = 0;
    while at < sectors {
        let n = split.min(sectors - at);
        let mut f = VFile { name: names(k), size: i64::from(n) * SECTOR as i64, chunks: BTreeMap::new() };
        for nv in navs {
            if nv.sector >= at && nv.sector < at + n {
                f.chunks.insert(i64::from(nv.sector - at) * SECTOR as i64, nv.pack());
            }
        }
        out.push(f);
        at += split;
        k += 1;
    }
    out
}

/// The usual size of one title VOB file: a gigabyte less a sector.
pub const DEFAULT_SPLIT: u32 = 524287;

impl FxDisc {
    /// vfiles is the whole disc as files: index files, backups and VOBs.
    pub fn vfiles(&self) -> Vec<VFile> {
        let mut out = Vec::new();
        let vmg = encode_vmg(self);
        out.push(VFile::whole("VIDEO_TS.IFO", &vmg));
        out.push(VFile::whole("VIDEO_TS.BUP", &vmg));
        let (menus, sectors) = layout_menus(&self.menus);
        out.extend(vob_files(|_| "VIDEO_TS.VOB".to_string(), sectors, 0, &navs_of(&menus, &ids_for(&menus, 0), 0)));
        let split = if self.split == 0 { DEFAULT_SPLIT } else { self.split };
        for (i, v) in self.vts.iter().enumerate() {
            let b = encode_vts(v);
            let base = format!("VTS_{:02}_", i + 1);
            out.push(VFile::whole(&format!("{base}0.IFO"), &b));
            out.push(VFile::whole(&format!("{base}0.BUP"), &b));
            let (menus, sectors) = layout_menus(&v.menus);
            out.extend(vob_files(|_| format!("{base}0.VOB"), sectors, 0, &navs_of(&menus, &ids_for(&menus, 0), 0)));
            if !v.no_vob {
                out.extend(vob_files(
                    |k| format!("{base}{}.VOB", k + 1),
                    v.title_sectors,
                    split,
                    &navs_split(&v.pgcs, &ids_for(&v.pgcs, v.title_sectors), v.title_sectors, v.vobu_sectors),
                ));
            }
        }
        out
    }

    /// Writes the disc as a VIDEO_TS folder in a new temporary folder and returns its parent.
    pub fn write_folder(&self) -> io::Result<TempDir> {
        let t = TempDir::new()?;
        self.write_folder_at(t.path())?;
        Ok(t)
    }

    /// Writes the disc as a VIDEO_TS folder in `root`.
    pub fn write_folder_at(&self, root: &Path) -> io::Result<()> {
        let dir = root.join("VIDEO_TS");
        std::fs::create_dir_all(&dir)?;
        for v in self.vfiles() {
            let f = File::create(dir.join(&v.name))?;
            f.set_len(v.size as u64)?;
            v.write(&f, 0)?;
        }
        Ok(())
    }

    /// Writes the disc as an image in a new temporary folder.
    pub fn write_image(&self, opt: ImageOptions) -> io::Result<SynthImage> {
        let dir = TempDir::new()?;
        let path = dir.path().join("DISC.ISO");
        self.write_image_at(opt, &path)?;
        Ok(SynthImage { path, _dir: dir })
    }
}

/// An image file of a synthetic disc, removed when dropped.
pub struct SynthImage {
    path: PathBuf,
    _dir: TempDir,
}

impl SynthImage {
    /// The image file.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

// ---------------------------------------------------------------------------
// Disc images
// ---------------------------------------------------------------------------

/// ImageOptions choose the file systems of a synthetic image.
#[derive(Clone, Copy, Debug, Default)]
pub struct ImageOptions {
    /// Write the UDF structures.
    pub udf: bool,
    /// Write the ISO 9660 structures.
    pub iso: bool,
    /// Cuts files into extents of at most this many bytes (0: the most each file system allows), as
    /// files over 4 GiB are stored.
    pub max_extent: i64,
    /// Puts this many empty sectors before the files, to push them past an offset (4 GiB, say)
    /// without writing anything.
    pub pad: i64,
}

struct Placed<'a> {
    f: &'a VFile,
    lba: i64, // absolute sector of its first byte
}

fn le16(b: &mut [u8], v: i64) {
    b[..2].copy_from_slice(&(v as u16).to_le_bytes());
}

fn le32(b: &mut [u8], v: i64) {
    b[..4].copy_from_slice(&(v as u32).to_le_bytes());
}

fn both32(b: &mut [u8], v: i64) {
    b[..4].copy_from_slice(&(v as u32).to_le_bytes());
    b[4..8].copy_from_slice(&(v as u32).to_be_bytes());
}

/// isoDirRecord is one ISO 9660 directory record.
fn iso_dir_record(name: &[u8], lba: i64, size: i64, flags: u8) -> Vec<u8> {
    let mut l = 33 + name.len();
    if l % 2 == 1 {
        l += 1;
    }
    let mut r = vec![0u8; l];
    r[0] = l as u8;
    both32(&mut r[2..], lba);
    both32(&mut r[10..], size);
    r[25] = flags;
    r[28] = 1;
    r[32] = name.len() as u8;
    r[33..33 + name.len()].copy_from_slice(name);
    r
}

/// extentsOf cuts a file of size bytes at lba into extents of at most limit.
fn extents_of(lba: i64, size: i64, limit: i64) -> Vec<[i64; 2]> {
    if size == 0 {
        return vec![[lba, 0]];
    }
    let mut out = Vec::new();
    let mut off = 0;
    while off < size {
        out.push([lba + off / SECTOR as i64, limit.min(size - off)]);
        off += limit;
    }
    out
}

fn copy_into(dst: &mut [u8], src: &[u8]) {
    let n = dst.len().min(src.len());
    dst[..n].copy_from_slice(&src[..n]);
}

fn long_ad(b: &mut [u8], length: i64, blk: i64) {
    le32(b, length);
    le32(&mut b[4..], blk);
}

const ISO_ROOT: i64 = 20; // ISO 9660 root directory
const ISO_VIDEO_TS: i64 = 21; // ISO 9660 VIDEO_TS directory (up to 8 sectors)
const UDF_VDS: i64 = 32; // UDF volume descriptor sequence
const UDF_ANCHOR: i64 = 256;
const UDF_PART: i64 = 272; // UDF partition start
// Inside the partition: block 0 file set descriptor, 1 root entry, 2 root directory, 3 VIDEO_TS
// entry, 4..11 VIDEO_TS directory, then one file entry per file.
const UDF_FIRST_FE: i64 = 12;

fn udf_file_entry(dir: bool, size: i64, ext: &[[i64; 2]]) -> io::Result<Vec<u8>> {
    let mut fe = vec![0u8; SECTOR];
    le16(&mut fe, 261);
    fe[27] = if dir { 4 } else { 5 };
    fe[56..64].copy_from_slice(&(size as u64).to_le_bytes());
    if 176 + 8 * ext.len() > SECTOR {
        return Err(bad_layout("too many extents for one synthetic UDF file entry"));
    }
    le32(&mut fe[172..], 8 * ext.len() as i64);
    for (i, e) in ext.iter().enumerate() {
        le32(&mut fe[176 + 8 * i..], e[1]);
        le32(&mut fe[180 + 8 * i..], e[0] - UDF_PART);
    }
    Ok(fe)
}

fn udf_fid(name: &str, chars: u8, icb: i64) -> Vec<u8> {
    let mut l = 38;
    if !name.is_empty() {
        l += 1 + name.len();
    }
    let mut b = vec![0u8; (l + 3) & !3];
    le16(&mut b, 257);
    b[18] = chars;
    long_ad(&mut b[20..], SECTOR as i64, icb);
    if !name.is_empty() {
        b[19] = (1 + name.len()) as u8;
        b[38] = 8;
        b[39..39 + name.len()].copy_from_slice(name.as_bytes());
    }
    b
}

impl FxDisc {
    /// Writes the disc as an image at `path`: system area, ISO 9660 and UDF structures as asked, then
    /// the files of VIDEO_TS one after another. The file is sparse.
    pub fn write_image_at(&self, opt: ImageOptions, path: &Path) -> io::Result<()> {
        let files = self.vfiles();
        let data_start = UDF_PART + UDF_FIRST_FE + files.len() as i64 + opt.pad;
        let mut put: Vec<Placed> = Vec::new();
        let mut at = data_start;
        for f in &files {
            put.push(Placed { f, lba: at });
            at += (f.size + SECTOR as i64 - 1) / SECTOR as i64;
        }
        let total = at + 300; // room for the closing anchors a real disc has
        let out = File::create(path)?;
        out.set_len((total * SECTOR as i64) as u64)?;
        let sector = |n: i64, b: &[u8]| write_at(&out, b, n * SECTOR as i64);

        if opt.iso {
            let limit = if opt.max_extent > 0 { opt.max_extent } else { 0xffff_f800 }; // the most one ISO 9660 extent holds
            let mut pvd = vec![0u8; SECTOR];
            pvd[0] = 1;
            pvd[1..6].copy_from_slice(b"CD001");
            pvd[6] = 1;
            copy_into(&mut pvd[40..72], format!("{:<32}", "SYNTH_ISO").as_bytes());
            both32(&mut pvd[80..], total);
            let rec = iso_dir_record(b"\x00", ISO_ROOT, SECTOR as i64, 2);
            copy_into(&mut pvd[156..], &rec);
            sector(16, &pvd)?;
            let mut term = vec![0u8; SECTOR];
            term[0] = 255;
            term[1..6].copy_from_slice(b"CD001");
            sector(17, &term)?;
            let mut root = iso_dir_record(b"\x00", ISO_ROOT, SECTOR as i64, 2);
            root.extend(iso_dir_record(b"\x01", ISO_ROOT, SECTOR as i64, 2));
            const DIR_SECTORS: usize = 8;
            root.extend(iso_dir_record(b"VIDEO_TS", ISO_VIDEO_TS, (DIR_SECTORS * SECTOR) as i64, 2));
            sector(ISO_ROOT, &root)?;
            let mut dir: Vec<u8> = Vec::with_capacity(DIR_SECTORS * SECTOR);
            let add = |dir: &mut Vec<u8>, rec: &[u8]| {
                // Records never span sectors.
                if dir.len() % SECTOR + rec.len() > SECTOR {
                    let pad = SECTOR - dir.len() % SECTOR;
                    dir.extend(std::iter::repeat_n(0u8, pad));
                }
                dir.extend_from_slice(rec);
            };
            add(&mut dir, &iso_dir_record(b"\x00", ISO_VIDEO_TS, (DIR_SECTORS * SECTOR) as i64, 2));
            add(&mut dir, &iso_dir_record(b"\x01", ISO_ROOT, SECTOR as i64, 2));
            for f in &put {
                let ext = extents_of(f.lba, f.f.size, limit);
                for (i, e) in ext.iter().enumerate() {
                    let flags = if i + 1 < ext.len() { 0x80 } else { 0 }; // more extents of this file follow
                    add(&mut dir, &iso_dir_record(format!("{};1", f.f.name).as_bytes(), e[0], e[1], flags));
                }
            }
            if dir.len() > DIR_SECTORS * SECTOR {
                return Err(bad_layout("too many files for the synthetic ISO 9660 directory"));
            }
            sector(ISO_VIDEO_TS, &dir)?;
        }

        if opt.udf {
            let limit = if opt.max_extent > 0 { opt.max_extent } else { 0x3fff_f800 }; // the most one UDF short_ad holds
            let mut avdp = vec![0u8; SECTOR];
            le16(&mut avdp, 2);
            le32(&mut avdp[16..], 4 * SECTOR as i64);
            le32(&mut avdp[20..], UDF_VDS);
            sector(UDF_ANCHOR, &avdp)?;
            let mut pv = vec![0u8; SECTOR];
            le16(&mut pv, 1);
            let label = "SYNTH_UDF";
            pv[24] = 8;
            pv[25..25 + label.len()].copy_from_slice(label.as_bytes());
            pv[55] = (label.len() + 1) as u8;
            sector(UDF_VDS, &pv)?;
            let mut pd = vec![0u8; SECTOR];
            le16(&mut pd, 5);
            le32(&mut pd[188..], UDF_PART);
            le32(&mut pd[192..], total - UDF_PART);
            sector(UDF_VDS + 1, &pd)?;
            let mut lvd = vec![0u8; SECTOR];
            le16(&mut lvd, 6);
            le32(&mut lvd[248..], SECTOR as i64); // file set descriptor: one block, block 0, partition 0
            le32(&mut lvd[264..], 6);
            le32(&mut lvd[268..], 1);
            lvd[440] = 1;
            lvd[441] = 6;
            sector(UDF_VDS + 2, &lvd)?;
            let mut td = vec![0u8; SECTOR];
            le16(&mut td, 8);
            sector(UDF_VDS + 3, &td)?;

            let block = |n: i64, b: &[u8]| sector(UDF_PART + n, b);
            let mut fsd = vec![0u8; SECTOR];
            le16(&mut fsd, 256);
            long_ad(&mut fsd[400..], SECTOR as i64, 1);
            block(0, &fsd)?;
            let mut root_dir = udf_fid("", 0x0a, 1);
            root_dir.extend(udf_fid("VIDEO_TS", 0x02, 3));
            block(1, &udf_file_entry(true, root_dir.len() as i64, &[[UDF_PART + 2, root_dir.len() as i64]])?)?;
            block(2, &root_dir)?;
            let mut dir = udf_fid("", 0x0a, 1);
            for (i, f) in put.iter().enumerate() {
                dir.extend(udf_fid(&f.f.name, 0, UDF_FIRST_FE + i as i64));
                block(UDF_FIRST_FE + i as i64, &udf_file_entry(false, f.f.size, &extents_of(f.lba, f.f.size, limit))?)?;
            }
            if dir.len() > 8 * SECTOR {
                return Err(bad_layout("too many files for the synthetic UDF directory"));
            }
            block(3, &udf_file_entry(true, dir.len() as i64, &[[UDF_PART + 4, dir.len() as i64]])?)?;
            write_at(&out, &dir, (UDF_PART + 4) * SECTOR as i64)?;
        }
        for f in &put {
            f.f.write(&out, f.lba * SECTOR as i64)?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Faults
// ---------------------------------------------------------------------------

/// Decides which sectors of which file (by its name inside VIDEO_TS) can't be read.
pub type BadSectors = Arc<dyn Fn(&str, i64) -> bool + Send + Sync>;

/// FaultyImage fails every read that touches one of its bad sectors, the way a drive does on a scratch
/// or on a zone made unreadable on purpose.
pub struct FaultyImage {
    inner: Arc<dyn Image>,
    base: String,
    bad: BadSectors,
    reads: AtomicUsize,
}

impl FaultyImage {
    /// How many reads were made.
    pub fn reads(&self) -> usize {
        self.reads.load(Ordering::Relaxed)
    }
}

impl Image for FaultyImage {
    fn read_at(&self, buf: &mut [u8], off: i64) -> io::Result<usize> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        let mut s = off / SECTOR as i64;
        while s * (SECTOR as i64) < off + buf.len() as i64 {
            if (self.bad)(&self.base, s) {
                return Err(io::Error::other("input/output error"));
            }
            s += 1;
        }
        self.inner.read_at(buf, off)
    }
}

/// The files a [`FaultySource`] has opened (Go's tests kept them in a slice).
#[derive(Default)]
pub struct FaultLog {
    files: Mutex<Vec<Arc<FaultyImage>>>,
}

impl FaultLog {
    /// The files opened so far, in order.
    pub fn files(&self) -> Vec<Arc<FaultyImage>> {
        self.files.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

/// A Source whose VOB files fail on the sectors `bad` names (Go: `withBadSectors`, which replaced a
/// package-wide hook; here the faults belong to the source, so tests don't share state). Sector
/// numbers count from the start of the file.
pub struct FaultySource {
    inner: Arc<dyn Source>,
    bad: BadSectors,
    log: Arc<FaultLog>,
}

impl FaultySource {
    /// Wraps a source; every file it opens is recorded in `log`.
    pub fn new(inner: Arc<dyn Source>, bad: BadSectors, log: Arc<FaultLog>) -> FaultySource {
        FaultySource { inner, bad, log }
    }
}

impl Source for FaultySource {
    fn read_ifo(&self, name: &str) -> Result<Vec<u8>, SourceError> {
        self.inner.read_ifo(name)
    }

    fn vob_extents(&self, sp: Space) -> Result<Vec<FileExtent>, DvdError> {
        self.inner.vob_extents(sp)
    }

    fn open_file(&self, name: &str) -> io::Result<Arc<dyn Image>> {
        let inner = self.inner.open_file(name)?;
        let base = name.rsplit('/').next().unwrap_or(name).to_string();
        let f = Arc::new(FaultyImage { inner, base, bad: self.bad.clone(), reads: AtomicUsize::new(0) });
        self.log.files.lock().unwrap_or_else(PoisonError::into_inner).push(f.clone());
        Ok(f)
    }

    fn close(&self) -> io::Result<()> {
        self.inner.close()
    }

    fn describe(&self) -> String {
        self.inner.describe()
    }
}

// ---------------------------------------------------------------------------
// Export list for other projects' tests
// ---------------------------------------------------------------------------

/// Names the folder the synthetic discs are written to (Go: `EnvSynthOut`).
pub const ENV_SYNTH_OUT: &str = "WITTYDVD_SYNTH_OUT";

/// SynthDisc is one exported disc and its right answer (the entry of `expected.json`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SynthDisc {
    /// The scenario's name.
    pub name: String,
    /// The disc, relative to the list: a folder holding VIDEO_TS, or an image file.
    pub path: String,
    /// Says the path is an image.
    #[serde(default, skip_serializing_if = "is_false")]
    pub image: bool,
    /// The main title.
    pub main: i64,
    /// The titles the film runs through, in order, when the disc cuts it into several or only
    /// commands put it together.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub feature: Vec<i64>,
    /// How long the film is.
    #[serde(rename = "featureSec", default, skip_serializing_if = "is_zero_f")]
    pub feature_sec: f64,
    /// How many chapters.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub chapters: i64,
    /// The titles of the episodes in viewing order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub episodes: Vec<i64>,
    /// Where each episode starts when one title holds them all.
    #[serde(rename = "episodeStartsSec", default, skip_serializing_if = "Vec::is_empty")]
    pub episode_starts: Vec<f64>,
    /// The play-all title.
    #[serde(rename = "playAll", default, skip_serializing_if = "is_zero")]
    pub play_all: i64,
    /// How many decoys at least.
    #[serde(rename = "minDecoys", default, skip_serializing_if = "is_zero")]
    pub min_decoys: i64,
    /// The versions of the film.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub versions: Vec<String>,
    /// How many titles the disc claims to have.
    pub titles: i64,
}

fn is_false(b: &bool) -> bool {
    !*b
}

fn is_zero(n: &i64) -> bool {
    *n == 0
}

fn is_zero_f(n: &f64) -> bool {
    *n == 0.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::open::Opened;

    #[test]
    fn folder_holds_sparse_vobs_with_nav_packs() {
        let d = simple_movie_for_test();
        let t = d.write_folder().unwrap();
        let vob = t.path().join("VIDEO_TS").join("VTS_01_1.VOB");
        assert_eq!(std::fs::metadata(&vob).unwrap().len(), 60000 * SECTOR as u64);
        let bytes = std::fs::read(&vob).unwrap();
        let nav = crate::navpack::scan_sectors(&bytes[..SECTOR], 0).navs;
        assert_eq!(nav.len(), 1);
        assert_eq!(nav[0].dsi.as_ref().unwrap().vobu_end, 999);
    }

    fn simple_movie_for_test() -> FxDisc {
        super::super::simple_movie()
    }

    #[test]
    fn images_open_and_read_the_same_disc() {
        let d = simple_movie_for_test();
        for opt in [
            ImageOptions { udf: true, iso: true, ..Default::default() },
            ImageOptions { udf: true, ..Default::default() },
            ImageOptions { iso: true, ..Default::default() },
            ImageOptions { udf: true, iso: true, max_extent: 1000 * SECTOR as i64, pad: 5000 },
        ] {
            let img = d.write_image(opt).unwrap();
            let o = Opened::open(img.path()).unwrap();
            // A bridge disc reads as UDF, which witty-isofs picks first.
            let want = if opt.udf { "udf" } else { "iso9660" };
            assert_eq!(o.format, want, "{opt:?}");
            assert_eq!(o.disc.vmg.as_ref().unwrap().titles.len(), 3);
            let rd = o.reader(Space { domain: crate::vm::Domain::Vts, vts: 1 }).unwrap();
            let buf = rd.read_sectors(1000, 1).unwrap();
            let nav = crate::navpack::scan_sectors(&buf, 1000).navs;
            assert_eq!(nav.len(), 1, "{opt:?}");
        }
    }

    #[test]
    fn synth_disc_json_names() {
        let s = SynthDisc { name: "n".into(), path: "p".into(), main: 1, feature_sec: 60.0, titles: 3, ..Default::default() };
        let j = serde_json::to_string(&s).unwrap();
        assert_eq!(j, r#"{"name":"n","path":"p","main":1,"featureSec":60.0,"titles":3}"#);
    }
}
