// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The engine reads the test kit's DVDs as a real libdvdread and libdvdnav do: the title table, every title
//! set's chapter table, program chains, programs and cells (libdvdread), and the titles, chapters, angles,
//! chapter times and where playing a chapter starts (libdvdnav). Each disc is read as a VIDEO_TS folder and
//! as a UDF/ISO 9660 image.
//!
//! The libraries are found where the machine installed them (see `witty_dvd_libdvd_check::find`); without
//! them each test says so and passes, unless `WITTY_LIBDVD_REQUIRED` is set, as on the build PC. A
//! libdvdcss beside them stops the tests: libdvdread would load it by itself, and nothing here may.

use std::{path::Path, sync::Arc};

use witty_dvd::{Disc, Nav, NavOptions, Opened, StepKind, dvd_time, testkit};
use witty_dvd_libdvd_check::{Dvdnav, Dvdread, ReadDisc, dvdcss_loaded, dvdcss_near, find};

/// The test kit's discs: a film, a series, a multi-angle film, a guarded feature and 99 decoy titles.
fn discs() -> Vec<(&'static str, testkit::FxDisc)> {
    let mut d: Vec<_> = ["simple movie", "tv disc", "multi angle", "guarded feature"].into_iter().zip(testkit::seed_discs()).collect();
    d.push(("99 decoys", testkit::decoy99()));
    // Pressed discs always have a first-play program chain; the test kit's leave it out where a test doesn't need
    // one. libdvdnav starts every disc with it, and without it or a disc menu it crashes (6.1.1 and 7.0.0), so each disc
    // here starts its first title, as most discs without a menu do.
    for (_, disc) in &mut d {
        disc.first_play.get_or_insert_with(|| vec![testkit::jump_tt(1)]);
    }
    d
}

/// The libraries, or None (and why) where this machine has none.
fn libraries() -> Option<(Dvdread, Dvdnav)> {
    let required = std::env::var_os("WITTY_LIBDVD_REQUIRED").is_some();
    let (Some(read), Some(nav)) = (find("libdvdread"), find("libdvdnav")) else {
        assert!(!required, "WITTY_LIBDVD_REQUIRED is set, but no libdvdread and libdvdnav are installed");
        eprintln!("skipped: no libdvdread and libdvdnav installed on this machine");
        return None;
    };
    if let Some(css) = dvdcss_near(&read) {
        panic!("{} is installed: libdvdread would load it by itself, and these tests use no libdvdcss in any form", css.display());
    }
    let libs = (Dvdread::load(&read).unwrap(), Dvdnav::load(&nav).unwrap());
    // A build that names libdvdcss as a dependency has loaded it with itself by now.
    assert_eq!(dvdcss_loaded(), None, "a libdvdcss came in with libdvdread or libdvdnav: only their [core] builds are used");
    eprintln!("{} and {} (libdvdnav {})", read.display(), nav.display(), libs.1.version());
    Some(libs)
}

/// Set in a child: the one disc (its index in `discs`) and how it is written (`folder` or `image`) it reads.
const ONE: &str = "WITTY_LIBDVD_ONE";

/// Each disc as a folder and as an image, with the engine's reading of it, for `f`. Each runs in a child
/// process of its own (this test again, with `ONE` set), as WittyBluray runs libbluray: a C library that
/// crashes on a disc takes only that child down, and the failure names the disc and the last step the child
/// said it was on.
fn each_disc(test: &str, mut f: impl FnMut(&str, &Path, &Arc<Disc>)) {
    if let Ok(one) = std::env::var(ONE) {
        let (i, how) = one.split_once('/').expect("index/how");
        let (name, d) = discs().swap_remove(i.parse().expect("an index"));
        let folder = d.write_folder().unwrap();
        let image = d.write_image(testkit::ImageOptions { udf: true, iso: true, ..Default::default() }).unwrap();
        let path = if how == "folder" { folder.path() } else { image.path() };
        let o = Opened::open(path).unwrap_or_else(|e| panic!("{name} ({how}): the engine can't open it: {e}"));
        f(&format!("{name} ({how})"), path, &o.disc);
        return;
    }
    let exe = std::env::current_exe().unwrap();
    for (i, (name, _)) in discs().into_iter().enumerate() {
        for how in ["folder", "image"] {
            let out = std::process::Command::new(&exe)
                .args(["--exact", test, "--nocapture", "--test-threads=1"])
                .env(ONE, format!("{i}/{how}"))
                .output()
                .unwrap();
            let said = String::from_utf8_lossy(&out.stderr).into_owned() + &String::from_utf8_lossy(&out.stdout);
            // libdvdread's own warnings about the synthetic tables are left out.
            let ours: Vec<&str> =
                said.lines().filter(|l| !l.starts_with("libdvdread:") && !l.starts_with("libdvdnav:") && !l.starts_with("**")).collect();
            for l in
                ours.iter().filter(|l| l.contains("obeys the guard") || l.contains("libdvdnav counts") || l.contains("stops on a decoy"))
            {
                eprintln!("{l}");
            }
            assert!(out.status.success(), "{name} ({how}): {}\n{}", out.status, ours[ours.len().saturating_sub(20)..].join("\n"));
        }
    }
}

/// libdvdread's tables are the engine's: titles, chapter tables, program chains, programs and cells.
#[test]
fn libdvdread_reads_the_tables_as_the_engine_does() {
    let Some((read, _)) = libraries() else { return };
    if cfg!(target_env = "msvc") {
        eprintln!("skipped: an MSVC libdvdread lays its tables out unpacked (libdvdnav is compared on every build)");
        return;
    }
    each_disc("libdvdread_reads_the_tables_as_the_engine_does", |name, path, disc| {
        let lib = read.read(path).unwrap_or_else(|e| panic!("{name}: {e}"));
        compare_tables(name, &lib, disc);
    });
}

fn compare_tables(name: &str, lib: &ReadDisc, disc: &Disc) {
    let vmg = disc.vmg.as_ref().expect("a video manager");
    assert_eq!(i64::from(lib.title_sets), vmg.num_title_sets, "{name}: title sets");
    assert_eq!(lib.titles.len(), vmg.titles.len(), "{name}: titles");
    for (i, (l, t)) in lib.titles.iter().zip(&vmg.titles).enumerate() {
        let got = (i64::from(l.angles), i64::from(l.chapters), i64::from(l.title_set), i64::from(l.vts_ttn), l.title_set_sector);
        assert_eq!(got, (t.angles, t.chapters, t.vts, t.vts_title, t.vts_sector), "{name}: title {}", i + 1);
        assert_eq!(i64::from(l.parental), t.parental, "{name}: title {}'s parental id", i + 1);
    }
    assert_eq!(lib.vts.len(), disc.vts.len(), "{name}: title sets read");
    for (n, (l, v)) in lib.vts.iter().zip(disc.vts.values()).enumerate() {
        let at = format!("{name}: VTS {}", n + 1);
        let ptt: Vec<Vec<(i64, i64)>> = v.ptt.iter().map(|t| t.iter().map(|p| (p.pgcn, p.pgn)).collect()).collect();
        let lib_ptt: Vec<Vec<(i64, i64)>> = l.ptt.iter().map(|t| t.iter().map(|&(c, g)| (i64::from(c), i64::from(g))).collect()).collect();
        assert_eq!(lib_ptt, ptt, "{at}: chapter table");
        assert_eq!(l.pgcs.len(), v.pgcs.len(), "{at}: program chains");
        for (k, (lp, e)) in l.pgcs.iter().zip(&v.pgcs).enumerate() {
            let at = format!("{at} PGC {}", k + 1);
            assert_eq!((lp.entry_id & 0x80 != 0, i64::from(lp.entry_id & 0x7f)), (e.entry, e.title_number), "{at}: entry");
            let p = e.pgc.as_ref().unwrap_or_else(|| panic!("{at}: the engine has no PGC"));
            assert_eq!(dvd_time(&lp.playback_time), p.duration, "{at}: play time");
            assert_eq!(lp.programs.iter().map(|&c| i64::from(c)).collect::<Vec<_>>(), p.programs, "{at}: programs");
            assert_eq!(
                (i64::from(lp.next), i64::from(lp.prev), i64::from(lp.go_up)),
                (p.next_pgcn, p.prev_pgcn, p.go_up_pgcn),
                "{at}: links"
            );
            assert_eq!(lp.cells.len(), p.cells.len(), "{at}: cells");
            for (j, (lc, c)) in lp.cells.iter().zip(&p.cells).enumerate() {
                let at = format!("{at} cell {}", j + 1);
                let lib_cell = (i64::from(lc.block_mode), i64::from(lc.block_type), lc.seamless, lc.interleaved);
                assert_eq!(lib_cell, (c.block_mode, c.block_type, c.seamless, c.interleaved), "{at}: flags");
                assert_eq!(dvd_time(&lc.playback_time), c.duration, "{at}: play time");
                let lib_sectors = (lc.first_sector, lc.first_ilvu_end, lc.last_vobu_start, lc.last_sector);
                assert_eq!(lib_sectors, (c.first_sector, c.first_ilvu_end, c.last_vobu_start, c.last_sector), "{at}: sectors");
                assert_eq!((i64::from(lc.vob_id), i64::from(lc.cell_id)), (c.vob_id, c.cell_id), "{at}: position");
            }
        }
    }
}

/// 90 kHz ticks as seconds.
fn secs(ticks: u64) -> f64 {
    ticks as f64 / 90_000.0
}

/// libdvdnav's titles, chapters, angles and chapter times are the engine's, and playing a chapter starts at the
/// PGC and program the engine's chapter table names.
#[test]
fn libdvdnav_navigates_as_the_engine_does() {
    let Some((_, nav)) = libraries() else { return };
    each_disc("libdvdnav_navigates_as_the_engine_does", |name, path, disc| {
        eprintln!("step: opening {name}");
        let mut n = nav.open(path).unwrap_or_else(|e| panic!("{name}: {e}"));
        let vmg = disc.vmg.as_ref().expect("a video manager");
        assert_eq!(n.titles().unwrap() as usize, vmg.titles.len(), "{name}: titles");
        for t in &vmg.titles {
            let at = format!("{name}: title {}", t.number);
            let tn = t.number as i32;
            eprintln!("step: {at}: its chapters, angles and times");
            assert_eq!(i64::from(n.parts(tn).unwrap()), t.chapters, "{at}: chapters");
            assert_eq!(i64::from(n.angles(tn).unwrap()), t.angles, "{at}: angles");
            let summary = disc.title_angle(t.number, 1).unwrap_or_else(|| panic!("{at}: the engine can't flatten it"));
            let (ends, duration) = n.chapters(tn).unwrap_or_else(|e| panic!("{at}: {e}"));
            // libdvdnav gives where each chapter ends; the engine where each starts.
            let starts: Vec<f64> = std::iter::once(0.0).chain(ends.iter().map(|&e| secs(e))).take(ends.len()).collect();
            assert_eq!(starts.len(), summary.chapters.len(), "{at}: chapter times {ends:?} against {:?}", summary.chapters);
            for (i, (a, b)) in starts.iter().zip(&summary.chapters).enumerate() {
                assert!((a - b).abs() < 0.05, "{at}: chapter {} starts at {a} s for libdvdnav, {b} s for the engine", i + 1);
            }
            // libdvdnav (6.1.1 and 7.0.0, dvdnav_describe_title_chapters) counts only the first cell of a title's last
            // chapter: its loop's end for the last program is 0. So its length is the last chapter's start and
            // that cell; the engine's is every cell's. Either it agrees, or it is short by exactly that.
            let nav_len = secs(duration);
            let last = summary.chapters.last().copied().unwrap_or(0.0);
            let first_of_last = summary.cells.iter().find(|c| c.start >= last - 0.01).map_or(0.0, |c| c.cell.duration);
            if (nav_len - summary.duration).abs() >= 0.05 {
                assert!(
                    (nav_len - (last + first_of_last)).abs() < 0.05,
                    "{at}: {nav_len} s for libdvdnav, {} s for the engine, and not its last-chapter count either",
                    summary.duration
                );
                eprintln!(
                    "{at}: libdvdnav counts {nav_len} s (only the first cell of the last chapter), the engine {} s",
                    summary.duration
                );
            }
            // Playing each chapter starts where the engine's navigator starts it. The engine enters a title asked
            // for by number without the guard of its pre-commands (a disc's "Play movie" button sets the flag
            // they check); libdvdnav obeys the guard, so on the guarded disc it may land elsewhere.
            let v = &disc.vts[&t.vts];
            for p in 1..=t.chapters {
                let step = Nav::new(Arc::clone(disc), NavOptions::default()).play_title(t.number, p);
                // The decoys are junk made to look like the film (zero-length cells, cells past the files): the
                // engine stops on them rather than play junk, so there is no start to compare.
                if step.kind == StepKind::Stop && name.starts_with("99 decoys") {
                    eprintln!("{at} chapter {p}: the engine stops on a decoy: {}", step.reason);
                    continue;
                }
                assert_eq!(step.kind, StepKind::Title, "{at} chapter {p}: the engine doesn't play it: {}", step.reason);
                let pgc = v.pgcs[(step.pgcn - 1) as usize].pgc.as_ref().expect("the PGC played");
                let program = pgc.programs.iter().filter(|&&first| first <= step.cell_n).count() as i32;
                let want = (tn, step.pgcn as i32, program);
                eprintln!("step: {at} chapter {p}: playing it");
                match n.play_part(tn, p as i32) {
                    Ok(got) if got == want => {}
                    Ok(got) if name.starts_with("guarded") && got.0 != tn => {
                        eprintln!("{at} chapter {p}: libdvdnav obeys the guard: {got:?}")
                    }
                    Err(e) if name.starts_with("guarded") => eprintln!("{at} chapter {p}: libdvdnav obeys the guard: {e}"),
                    other => panic!("{at} chapter {p}: libdvdnav {other:?}, the engine {want:?} (title, PGC, program)"),
                }
            }
        }
    });
}
