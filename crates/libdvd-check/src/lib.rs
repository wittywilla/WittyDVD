// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! Tests only: an installed libdvdread and libdvdnav, loaded at run time by path, read the DVDs the
//! engine's test kit makes, so the tests can hold the engine's reading against theirs
//! (`tests/cross_check.rs`).
//!
//! Nothing links them and the module never loads them: this crate is a test's. It refuses to run where a
//! libdvdcss sits beside them (libdvdread opens one by itself when it finds it), and the discs it reads are
//! the test kit's own, which nothing has scrambled.
//!
//! libdvdread hands its tables over as C structs. They are read here by their offsets in the packed
//! layout its headers declare for GCC and Clang (`ATTRIBUTE_PACKED`, libdvdread 6 and 7). A build that
//! isn't packed (MSVC's, as vcpkg makes on Windows) lays them out otherwise, so there [`Dvdread::read`]
//! says it can't, and only libdvdnav's functions are compared.
#![allow(unsafe_code)]

use std::{
    ffi::{CStr, CString, c_char, c_int, c_void},
    path::{Path, PathBuf},
};

use libloading::{Library, Symbol};

/// Where an installed library is, if the machine has one: `WITTY_<NAME>` (a path) first, then the usual
/// places on Linux and macOS, then vcpkg's `installed/x64-windows/bin` under `VCPKG_ROOT`.
pub fn find(name: &str) -> Option<PathBuf> {
    if let Some(p) = std::env::var_os(format!("WITTY_{}", name.to_uppercase())) {
        return Some(PathBuf::from(p));
    }
    let so = match name {
        "libdvdread" => ["libdvdread.so.8", "libdvdread.8.dylib"],
        _ => ["libdvdnav.so.4", "libdvdnav.4.dylib"],
    };
    let unix = ["/usr/lib/x86_64-linux-gnu", "/usr/lib/aarch64-linux-gnu", "/usr/lib64", "/usr/lib", "/opt/homebrew/lib", "/usr/local/lib"]
        .into_iter()
        .flat_map(|d| so.iter().map(move |f| Path::new(d).join(f)))
        .find(|p| p.exists());
    unix.or_else(|| {
        let bin = vcpkg_bin()?;
        let short = name.trim_start_matches("lib");
        std::fs::read_dir(bin).ok()?.filter_map(Result::ok).map(|e| e.path()).find(|p| {
            let f = p.file_name().and_then(|f| f.to_str()).unwrap_or_default().to_lowercase();
            f.ends_with(".dll") && (f.starts_with(name) || f.starts_with(short))
        })
    })
}

fn vcpkg_bin() -> Option<PathBuf> {
    let root = std::env::var_os("VCPKG_ROOT").or_else(|| std::env::var_os("VCPKG_INSTALLATION_ROOT"))?;
    Some(PathBuf::from(root).join("installed").join("x64-windows").join("bin"))
}

/// The libdvdcss this process has loaded, if any: libdvdread opens one by itself when it finds one, and a
/// build that names it as a dependency (vcpkg's default features) loads it with libdvdread. Reading a disc
/// says so as an error, so a test fails rather than read with it. Only the `[core]` builds are used.
pub fn dvdcss_loaded() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string("/proc/self/maps").ok()?.lines().find(|l| l.to_lowercase().contains("dvdcss")).map(str::to_owned)
    }
    #[cfg(windows)]
    {
        ["libdvdcss-2.dll", "libdvdcss.dll", "dvdcss-2.dll", "dvdcss.dll"]
            .into_iter()
            // SAFETY: only asks whether a module of that name is already in the process; nothing is run.
            .find(|n| {
                #[allow(unused_unsafe)]
                let loaded = unsafe { libloading::os::windows::Library::open_already_loaded(n) };
                loaded.is_ok()
            })
            .map(str::to_owned)
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        None
    }
}

fn refuse_dvdcss(who: &str) -> Result<(), String> {
    match dvdcss_loaded() {
        Some(css) => Err(format!("{who} loaded a libdvdcss ({css}); these tests use none in any form: install the [core] build")),
        None => Ok(()),
    }
}

/// A libdvdcss libdvdread could open by itself: beside it, or where the system loader looks. The tests
/// refuse to run with one there rather than risk it being loaded.
pub fn dvdcss_near(read: &Path) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = read.parent().map(Path::to_path_buf).into_iter().collect();
    dirs.extend(
        ["/usr/lib/x86_64-linux-gnu", "/usr/lib/aarch64-linux-gnu", "/usr/lib64", "/usr/lib", "/usr/local/lib", "/opt/homebrew/lib"]
            .map(PathBuf::from),
    );
    dirs.extend(vcpkg_bin());
    dirs.into_iter().filter_map(|d| std::fs::read_dir(d).ok()).flatten().filter_map(Result::ok).map(|e| e.path()).find(|p| {
        let f = p.file_name().and_then(|f| f.to_str()).unwrap_or_default().to_lowercase();
        f.starts_with("libdvdcss") || f.starts_with("dvdcss")
    })
}

fn load(path: &Path) -> Result<Library, String> {
    // SAFETY: the library is the one the caller named; loading runs its initialisers, which for these two
    // libraries set nothing up beyond their own state.
    #[cfg(windows)]
    let lib = unsafe {
        // Its own folder is searched for what it needs (libdvdnav needs libdvdread).
        libloading::os::windows::Library::load_with_flags(path, libloading::os::windows::LOAD_WITH_ALTERED_SEARCH_PATH).map(Library::from)
    };
    #[cfg(not(windows))]
    let lib = unsafe { Library::new(path) };
    lib.map_err(|e| format!("{} couldn't be loaded: {e}", path.display()))
}

fn path_c(p: &Path) -> Result<CString, String> {
    CString::new(p.to_string_lossy().as_bytes()).map_err(|_| format!("{} has a NUL in it", p.display()))
}

/// Reads a `T` at `off` bytes into a struct, however it is aligned.
///
/// # Safety
/// `p` points at a struct at least `off + size_of::<T>()` bytes long.
unsafe fn at<T: Copy>(p: *const u8, off: usize) -> T {
    // SAFETY: the caller's.
    unsafe { std::ptr::read_unaligned(p.add(off).cast::<T>()) }
}

/// A title of the video manager's title table (`title_info_t`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TitleInfo {
    /// The playback type byte.
    pub playback_type: u8,
    /// Its angles.
    pub angles: u8,
    /// Its chapters (parts of title).
    pub chapters: u16,
    /// Its parental id.
    pub parental: u16,
    /// Its title set.
    pub title_set: u8,
    /// Its number inside the title set.
    pub vts_ttn: u8,
    /// Where the title set starts.
    pub title_set_sector: u32,
}

/// A cell of a program chain (`cell_playback_t` and `cell_position_t`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CellInfo {
    /// Block mode (0 not in a block, 1 first, 2 inside, 3 last).
    pub block_mode: u8,
    /// Block type (1: an angle block).
    pub block_type: u8,
    /// Seamless play.
    pub seamless: bool,
    /// Interleaved.
    pub interleaved: bool,
    /// The play time as the disc stores it (BCD hours, minutes, seconds, frames).
    pub playback_time: [u8; 4],
    /// First sector.
    pub first_sector: u32,
    /// Last sector of the first interleaved unit.
    pub first_ilvu_end: u32,
    /// Start of the last VOBU.
    pub last_vobu_start: u32,
    /// Last sector.
    pub last_sector: u32,
    /// VOB id.
    pub vob_id: u16,
    /// Cell id.
    pub cell_id: u8,
}

/// A program chain of a title set (`pgc_t`) with its search pointer's entry byte.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PgcInfo {
    /// The search pointer's entry id: 0x80 an entry PGC, the low seven bits its title.
    pub entry_id: u8,
    /// The play time as the disc stores it.
    pub playback_time: [u8; 4],
    /// The first cell of each program.
    pub programs: Vec<u8>,
    /// The cells.
    pub cells: Vec<CellInfo>,
    /// Next PGC.
    pub next: u16,
    /// Previous PGC.
    pub prev: u16,
    /// Go-up PGC.
    pub go_up: u16,
}

/// A title set: its chapter table and its program chains.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VtsInfo {
    /// Per title, each chapter's (PGC, program).
    pub ptt: Vec<Vec<(u16, u16)>>,
    /// The program chains, in order.
    pub pgcs: Vec<PgcInfo>,
}

/// What libdvdread read of a disc.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReadDisc {
    /// The title sets the video manager says there are.
    pub title_sets: u16,
    /// The title table.
    pub titles: Vec<TitleInfo>,
    /// The title sets, from 1.
    pub vts: Vec<VtsInfo>,
}

type DvdOpen = unsafe extern "C" fn(*const c_char) -> *mut c_void;
type DvdClose = unsafe extern "C" fn(*mut c_void);
type IfoOpen = unsafe extern "C" fn(*mut c_void, c_int) -> *mut c_void;
type IfoClose = unsafe extern "C" fn(*mut c_void);

/// An installed libdvdread.
pub struct Dvdread {
    lib: Library,
    /// Where it was loaded from.
    pub path: PathBuf,
}

impl Dvdread {
    /// Loads the library at `path`.
    pub fn load(path: &Path) -> Result<Dvdread, String> {
        Ok(Dvdread { lib: load(path)?, path: path.to_owned() })
    }

    fn sym<T>(&self, name: &[u8]) -> Result<Symbol<'_, T>, String> {
        // SAFETY: every name asked for is a libdvdread function whose C signature `T` copies.
        unsafe { self.lib.get(name) }.map_err(|e| format!("libdvdread has no {}: {e}", String::from_utf8_lossy(name)))
    }

    /// Reads the disc's video manager and every title set (a VIDEO_TS folder's parent, or an image).
    pub fn read(&self, disc: &Path) -> Result<ReadDisc, String> {
        if cfg!(target_env = "msvc") {
            return Err("libdvdread's tables are laid out unpacked in an MSVC build; only its packed layout is read".into());
        }
        let (open, close) = (self.sym::<DvdOpen>(b"DVDOpen\0")?, self.sym::<DvdClose>(b"DVDClose\0")?);
        let (ifo_open, ifo_close) = (self.sym::<IfoOpen>(b"ifoOpen\0")?, self.sym::<IfoClose>(b"ifoClose\0")?);
        let c = path_c(disc)?;
        // SAFETY: a NUL-ended path; the reader is closed below and nothing it gave outlives it.
        let dvd = unsafe { open(c.as_ptr()) };
        if dvd.is_null() {
            return Err(format!("libdvdread couldn't open {}", disc.display()));
        }
        if let Err(e) = refuse_dvdcss("libdvdread") {
            // SAFETY: opened above.
            unsafe { close(dvd) };
            return Err(e);
        }
        let out = (|| {
            // SAFETY: an open reader; each handle is read while open and closed once.
            let vmg = unsafe { ifo_open(dvd, 0) };
            if vmg.is_null() {
                return Err("libdvdread couldn't read VIDEO_TS.IFO".to_owned());
            }
            // SAFETY: `vmg` is an `ifo_handle_t` libdvdread filled.
            let mut d = unsafe { read_vmg(vmg.cast()) };
            unsafe { ifo_close(vmg) };
            for n in 1..=d.title_sets {
                // SAFETY: as for the video manager.
                let h = unsafe { ifo_open(dvd, c_int::from(n)) };
                if h.is_null() {
                    return Err(format!("libdvdread couldn't read VTS_{n:02}_0.IFO"));
                }
                d.vts.push(unsafe { read_vts(h.cast()) });
                unsafe { ifo_close(h) };
            }
            Ok(d)
        })();
        // SAFETY: opened above.
        unsafe { close(dvd) };
        out
    }
}

// ifo_handle_t: fifteen pointers, the video manager's first.
const H_VMGI_MAT: usize = 0;
const H_TT_SRPT: usize = 8;
const H_VTS_PTT_SRPT: usize = 80;
const H_VTS_PGCIT: usize = 88;

/// # Safety
/// `h` is an `ifo_handle_t` of the video manager.
unsafe fn read_vmg(h: *const u8) -> ReadDisc {
    let mut d = ReadDisc::default();
    unsafe {
        let mat: *const u8 = at(h, H_VMGI_MAT);
        if !mat.is_null() {
            d.title_sets = at(mat, 62);
        }
        let tt: *const u8 = at(h, H_TT_SRPT);
        if tt.is_null() {
            return d;
        }
        let n: u16 = at(tt, 0);
        let titles: *const u8 = at(tt, 8);
        for i in 0..usize::from(n) {
            let t = titles.add(12 * i);
            d.titles.push(TitleInfo {
                playback_type: at(t, 0),
                angles: at(t, 1),
                chapters: at(t, 2),
                parental: at(t, 4),
                title_set: at(t, 6),
                vts_ttn: at(t, 7),
                title_set_sector: at(t, 8),
            });
        }
    }
    d
}

/// # Safety
/// `h` is an `ifo_handle_t` of a title set.
unsafe fn read_vts(h: *const u8) -> VtsInfo {
    let mut v = VtsInfo::default();
    unsafe {
        let ptt: *const u8 = at(h, H_VTS_PTT_SRPT);
        if !ptt.is_null() {
            let n: u16 = at(ptt, 0);
            let ttus: *const u8 = at(ptt, 8);
            for i in 0..usize::from(n) {
                // ttu_t: a u16 count and a pointer, packed (10 bytes).
                let u = ttus.add(10 * i);
                let parts: u16 = at(u, 0);
                let list: *const u8 = at(u, 2);
                v.ptt.push((0..usize::from(parts)).map(|p| (at(list, 4 * p), at(list, 4 * p + 2))).collect());
            }
        }
        let it: *const u8 = at(h, H_VTS_PGCIT);
        if !it.is_null() {
            let n: u16 = at(it, 0);
            let srps: *const u8 = at(it, 8);
            for i in 0..usize::from(n) {
                // pgci_srp_t: entry id, a bit-field byte, the parental mask, the start, the PGC (16 bytes).
                let s = srps.add(16 * i);
                let pgc: *const u8 = at(s, 8);
                if !pgc.is_null() {
                    v.pgcs.push(read_pgc(at(s, 0), pgc));
                }
            }
        }
    }
    v
}

/// # Safety
/// `p` is a `pgc_t` libdvdread filled.
unsafe fn read_pgc(entry_id: u8, p: *const u8) -> PgcInfo {
    unsafe {
        let (programs, cells): (u8, u8) = (at(p, 2), at(p, 3));
        let map: *const u8 = at(p, 244);
        let play: *const u8 = at(p, 252);
        let pos: *const u8 = at(p, 260);
        let programs = if map.is_null() { Vec::new() } else { (0..usize::from(programs)).map(|i| at(map, i)).collect() };
        let cells = if play.is_null() || pos.is_null() {
            Vec::new()
        } else {
            (0..usize::from(cells))
                .map(|i| {
                    let c = play.add(24 * i);
                    // GCC lays bit-fields out from the low bit: block mode, block type, seamless, interleaved.
                    let flags: u8 = at(c, 0);
                    CellInfo {
                        block_mode: flags & 3,
                        block_type: (flags >> 2) & 3,
                        seamless: flags & 0x10 != 0,
                        interleaved: flags & 0x20 != 0,
                        playback_time: at(c, 4),
                        first_sector: at(c, 8),
                        first_ilvu_end: at(c, 12),
                        last_vobu_start: at(c, 16),
                        last_sector: at(c, 20),
                        vob_id: at(pos, 4 * i),
                        cell_id: at(pos, 4 * i + 3),
                    }
                })
                .collect()
        };
        PgcInfo { entry_id, playback_time: at(p, 4), programs, cells, next: at(p, 156), prev: at(p, 158), go_up: at(p, 160) }
    }
}

type NavOpen = unsafe extern "C" fn(*mut *mut c_void, *const c_char) -> i32;
type NavClose = unsafe extern "C" fn(*mut c_void) -> i32;
type NavVersion = unsafe extern "C" fn() -> *const c_char;
type NavCount = unsafe extern "C" fn(*mut c_void, *mut i32) -> i32;
type NavCountOf = unsafe extern "C" fn(*mut c_void, i32, *mut i32) -> i32;
type NavChapters = unsafe extern "C" fn(*mut c_void, i32, *mut *mut u64, *mut u64) -> u32;
type NavPartPlay = unsafe extern "C" fn(*mut c_void, i32, i32) -> i32;
type NavNextBlock = unsafe extern "C" fn(*mut c_void, *mut u8, *mut i32, *mut i32) -> i32;
type NavSkip = unsafe extern "C" fn(*mut c_void) -> i32;
type NavTitleProgram = unsafe extern "C" fn(*mut c_void, *mut i32, *mut i32, *mut i32) -> i32;
type NavError = unsafe extern "C" fn(*mut c_void) -> *const c_char;

const OK: i32 = 1;
const EV_STILL_FRAME: i32 = 2;
const EV_CELL_CHANGE: i32 = 6;
const EV_STOP: i32 = 8;
const EV_WAIT: i32 = 13;

/// An installed libdvdnav.
pub struct Dvdnav {
    lib: Library,
    /// Where it was loaded from.
    pub path: PathBuf,
}

impl Dvdnav {
    /// Loads the library at `path`.
    pub fn load(path: &Path) -> Result<Dvdnav, String> {
        Ok(Dvdnav { lib: load(path)?, path: path.to_owned() })
    }

    fn sym<T>(&self, name: &[u8]) -> Result<Symbol<'_, T>, String> {
        // SAFETY: every name asked for is a libdvdnav function whose C signature `T` copies.
        unsafe { self.lib.get(name) }.map_err(|e| format!("libdvdnav has no {}: {e}", String::from_utf8_lossy(name)))
    }

    /// Its version, as it says.
    pub fn version(&self) -> String {
        self.sym::<NavVersion>(b"dvdnav_version\0")
            // SAFETY: a static string.
            .map(|f| unsafe { CStr::from_ptr(f()) }.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    /// Opens a disc (a VIDEO_TS folder's parent, or an image).
    pub fn open(&self, disc: &Path) -> Result<Nav<'_>, String> {
        let c = path_c(disc)?;
        let mut h = std::ptr::null_mut();
        // SAFETY: a NUL-ended path and a place for the handle, closed when the `Nav` drops.
        if unsafe { self.sym::<NavOpen>(b"dvdnav_open\0")?(&mut h, c.as_ptr()) } != OK || h.is_null() {
            return Err(format!("libdvdnav couldn't open {}", disc.display()));
        }
        let n = Nav { nav: self, h };
        refuse_dvdcss("libdvdnav")?;
        Ok(n)
    }
}

/// A disc libdvdnav has open.
pub struct Nav<'a> {
    nav: &'a Dvdnav,
    h: *mut c_void,
}

impl Nav<'_> {
    fn error(&self) -> String {
        self.nav
            .sym::<NavError>(b"dvdnav_err_to_string\0")
            // SAFETY: the handle is open; the string is libdvdnav's own, copied at once.
            .map(|f| unsafe { CStr::from_ptr(f(self.h)) }.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    fn count(&self, name: &[u8], title: Option<i32>) -> Result<i32, String> {
        let mut n = 0;
        // SAFETY: the handle is open and `n` is the out parameter.
        let st = unsafe {
            match title {
                None => self.nav.sym::<NavCount>(name)?(self.h, &mut n),
                Some(t) => self.nav.sym::<NavCountOf>(name)?(self.h, t, &mut n),
            }
        };
        if st == OK { Ok(n) } else { Err(format!("{}: {}", String::from_utf8_lossy(name), self.error())) }
    }

    /// How many titles.
    pub fn titles(&self) -> Result<i32, String> {
        self.count(b"dvdnav_get_number_of_titles\0", None)
    }

    /// How many chapters a title has.
    pub fn parts(&self, title: i32) -> Result<i32, String> {
        self.count(b"dvdnav_get_number_of_parts\0", Some(title))
    }

    /// How many angles a title has.
    pub fn angles(&self, title: i32) -> Result<i32, String> {
        self.count(b"dvdnav_get_number_of_angles\0", Some(title))
    }

    /// A title's chapters: where each ends and how long the title is, in 90 kHz ticks.
    pub fn chapters(&self, title: i32) -> Result<(Vec<u64>, u64), String> {
        let (mut times, mut duration) = (std::ptr::null_mut(), 0u64);
        // SAFETY: the handle is open; libdvdnav fills `times` with `n` values it allocated.
        let n = unsafe { self.nav.sym::<NavChapters>(b"dvdnav_describe_title_chapters\0")?(self.h, title, &mut times, &mut duration) };
        if times.is_null() {
            return Err(format!("dvdnav_describe_title_chapters({title}): {}", self.error()));
        }
        // SAFETY: `n` values. The array is the C library's to free with its own `free`, which a test leaves
        // to the end of the process (a few bytes per title).
        let out = unsafe { std::slice::from_raw_parts(times, n as usize) }.to_vec();
        Ok((out, duration))
    }

    /// Plays a title's chapter as a player would and says where it is once the first cell starts:
    /// (title, PGC, program).
    pub fn play_part(&mut self, title: i32, part: i32) -> Result<(i32, i32, i32), String> {
        let play = self.nav.sym::<NavPartPlay>(b"dvdnav_part_play\0")?;
        let next = self.nav.sym::<NavNextBlock>(b"dvdnav_get_next_block\0")?;
        let still = self.nav.sym::<NavSkip>(b"dvdnav_still_skip\0")?;
        let wait = self.nav.sym::<NavSkip>(b"dvdnav_wait_skip\0")?;
        let at = self.nav.sym::<NavTitleProgram>(b"dvdnav_current_title_program\0")?;
        // SAFETY: the handle is open; each block lands in a buffer of the sector's size.
        unsafe {
            if play(self.h, title, part) != OK {
                return Err(format!("dvdnav_part_play({title}, {part}): {}", self.error()));
            }
            let mut buf = vec![0u8; 2048];
            for _ in 0..4096 {
                let (mut ev, mut len) = (0, 0);
                if next(self.h, buf.as_mut_ptr(), &mut ev, &mut len) != OK {
                    return Err(format!("dvdnav_get_next_block: {}", self.error()));
                }
                match ev {
                    EV_CELL_CHANGE => {
                        let (mut t, mut pgcn, mut pgn) = (0, 0, 0);
                        if at(self.h, &mut t, &mut pgcn, &mut pgn) != OK {
                            return Err(format!("dvdnav_current_title_program: {}", self.error()));
                        }
                        return Ok((t, pgcn, pgn));
                    }
                    EV_STILL_FRAME => {
                        still(self.h);
                    }
                    EV_WAIT => {
                        wait(self.h);
                    }
                    EV_STOP => return Err("libdvdnav stopped before a cell started".into()),
                    _ => {}
                }
            }
        }
        Err("no cell started within 4096 blocks".into())
    }
}

impl Drop for Nav<'_> {
    fn drop(&mut self) {
        if let Ok(close) = self.nav.sym::<NavClose>(b"dvdnav_close\0") {
            // SAFETY: opened in `Dvdnav::open`, closed once.
            unsafe { close(self.h) };
        }
    }
}
