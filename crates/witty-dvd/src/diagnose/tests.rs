// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The disc check's tests. Go had none; each one checks what its parity row says, on the testkit's
//! synthetic discs (DVD-030, DVD-069 to DVD-073).

use std::io::{Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::testkit::*;

fn fs_of(p: &Path) -> Arc<dyn DiscFs> {
    Arc::from(witty_disc_fs::open_path(p).unwrap())
}

fn run(p: &Path, o: &DiscOptions) -> (Vec<Finding>, CheckOutcome, Collector) {
    let c = Collector::default();
    let out = check(&c, &NoRest, fs_of(p), o);
    (c.findings(), out, c)
}

fn find<'a>(f: &'a [Finding], title: &str) -> &'a Finding {
    f.iter()
        .find(|x| x.title == title)
        .unwrap_or_else(|| panic!("no finding {title:?} in {:?}", f.iter().map(|x| &x.title).collect::<Vec<_>>()))
}

fn has(f: &[Finding], title: &str) -> bool {
    f.iter().any(|x| x.title == title)
}

fn write_at(path: &Path, at: u64, bytes: &[u8]) {
    let mut f = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    f.seek(SeekFrom::Start(at)).unwrap();
    f.write_all(bytes).unwrap();
}

/// A pack of video; its PES says it is scrambled when `scrambled`.
fn video_pack(scrambled: bool) -> Vec<u8> {
    let mut b = vec![0u8; 2048];
    b[..5].copy_from_slice(&[0, 0, 1, 0xba, 0x44]);
    b[14..20].copy_from_slice(&[0, 0, 1, 0xe0, 0x07, 0xf0]);
    b[20] = if scrambled { 0xb0 } else { 0x80 };
    b
}

/// Puts video packs where the check samples the main title of `simple_movie` (30 cells of 1000
/// sectors, 32 evenly spaced points); every point for which `scrambled(i)` says so is scrambled.
fn pack_samples(dir: &Path, scrambled: impl Fn(i64) -> bool) {
    let vob = dir.join("VIDEO_TS/VTS_01_1.VOB");
    for i in 0..32i64 {
        let at = 30000 * i / 32;
        for k in 2..8 {
            write_at(&vob, (at as u64 + k) * 2048, &video_pack(scrambled(i)));
        }
    }
}

// DVD-030
#[test]
fn sampled_packs_tell_whether_the_video_is_scrambled() {
    let t = discs::simple_movie().write_folder().unwrap();
    // Nothing but navigation packs: nothing to say about the video.
    let (f, out, _) = run(t.path(), &DiscOptions::default());
    assert_eq!(find(&f, "No video could be sampled").severity, Severity::Warn);
    assert!(!out.scrambled);
    // Clear packs across the disc.
    pack_samples(t.path(), |_| false);
    let (f, out, _) = run(t.path(), &DiscOptions::default());
    let clear = find(&f, "The video isn't scrambled");
    assert_eq!(clear.severity, Severity::Ok);
    assert!(clear.details[0].starts_with("Main title: 0 of 192 sampled packs scrambled (0%)"), "{:?}", clear.details);
    assert!(!out.scrambled);
    // Part of it scrambled.
    pack_samples(t.path(), |i| i % 2 == 0);
    let (f, out, _) = run(t.path(), &DiscOptions::default());
    let part = find(&f, "This DVD is scrambled");
    assert_eq!(part.severity, Severity::Problem);
    assert!(part.what.contains("Only part of it is"), "{}", part.what);
    assert_eq!(part.fix, ENCRYPTED_ADVICE);
    assert!(out.scrambled);
    // All of it.
    pack_samples(t.path(), |_| true);
    let (f, out, _) = run(t.path(), &DiscOptions::default());
    let all = find(&f, "This DVD is scrambled");
    assert!(
        all.what.starts_with("100% of the sound and picture sampled is CSS-scrambled. The whole disc looks scrambled."),
        "{}",
        all.what
    );
    assert!(out.scrambled);
    // Nothing was decrypted: the disc is as it was written.
    assert_eq!(&std::fs::read(t.path().join("VIDEO_TS/VTS_01_1.VOB")).unwrap()[(2 * 2048 + 20)..][..1], &[0xb0]);
}

// DVD-069
#[test]
fn a_disc_whose_main_index_cannot_be_reached_says_so() {
    let t = discs::simple_movie().write_folder().unwrap();
    for n in ["VIDEO_TS.IFO", "VIDEO_TS.BUP"] {
        std::fs::write(t.path().join("VIDEO_TS").join(n), b"not an index file at all").unwrap();
    }
    let (f, out, _) = run(t.path(), &DiscOptions::default());
    let p = find(&f, "The DVD can't be opened");
    assert_eq!(p.severity, Severity::Problem);
    assert_eq!(p.what, "The engine couldn't get as far as the disc's main index. Without it nothing on the disc can be found.");
    assert_eq!(p.fix, "If the damage scan was on, it follows below. Otherwise make a new copy of the disc.");
    assert!(p.details[0].starts_with("The engine said: "), "{:?}", p.details);
    // The index files report came first and names the file.
    let bad = find(&f, "Index files of this DVD are damaged");
    assert!(bad.details[0].starts_with("VIDEO_TS.IFO and its backup: "), "{:?}", bad.details);
    // Nothing else was said about a disc that could not be opened, and nothing can be located on it.
    assert!(!has(&f, "This is a DVD") && !has(&f, "What's on this DVD"));
    assert_eq!((out.where_fn)("VIDEO_TS/VTS_01_1.VOB", 0), "");
}

/// The check answers the disc's own name: an image's volume label.
#[test]
fn a_disc_check_names_the_disc() {
    let img = discs::simple_movie().write_image(crate::testkit::ImageOptions { udf: true, ..Default::default() }).unwrap();
    let (f, out, _) = run(img.path(), &DiscOptions::default());
    assert!(has(&f, "This is a DVD"));
    assert_eq!(out.label, "SYNTH_UDF");
}

// DVD-070
#[test]
fn index_files_and_structure_are_reported() {
    let t = discs::simple_movie().write_folder().unwrap();
    let (f, out, _) = run(t.path(), &DiscOptions::default());
    assert_eq!(find(&f, "This is a DVD").what.split(',').next().unwrap(), "A folder");
    assert_eq!(out.label, fs_of(t.path()).label(), "a folder is known by the name its files give it");
    let s = find(&f, "What's on this DVD");
    assert_eq!(s.severity, Severity::Info);
    assert!(s.details[0].starts_with("1 title set, 3 titles, "), "{:?}", s.details);
    assert_eq!(s.details[1], "Plays in any region");
    assert!(
        s.details
            .iter()
            .any(|l| l.starts_with("Title 1 (main): 2:00:00, 30 chapters, 1 angle, 2 audio tracks, 3 subtitle tracks, NTSC 16:9")),
        "{:?}",
        s.details
    );
    assert!(!has(&f, "Index files of this DVD are damaged") && !has(&f, "The disc's index needed mending"));

    // One index file damaged, its backup fine: the disc plays from the backup, and the check says which.
    std::fs::write(t.path().join("VIDEO_TS/VTS_01_0.IFO"), b"scratched").unwrap();
    let (f, _, _) = run(t.path(), &DiscOptions::default());
    let w = find(&f, "Index files are damaged, but their backups work");
    assert_eq!(w.severity, Severity::Warn);
    assert!(w.details[0].starts_with("VTS_01_0.IFO: "), "{:?}", w.details);
    let mended = find(&f, "The disc's index needed mending");
    assert!(mended.details[0].starts_with("VTS_01_0: read from the BUP."), "{:?}", mended.details);

    // A missing backup is only information.
    let t = discs::simple_movie().write_folder().unwrap();
    std::fs::remove_file(t.path().join("VIDEO_TS/VTS_01_0.BUP")).unwrap();
    let (f, _, _) = run(t.path(), &DiscOptions::default());
    let i = find(&f, "Some backup index files are missing or unreadable");
    assert_eq!((i.severity, i.details.clone()), (Severity::Info, vec!["VTS_01_0.BUP".to_string()]));

    // Video the index names that isn't there.
    let t = discs::simple_movie().write_folder().unwrap();
    std::fs::remove_file(t.path().join("VIDEO_TS/VTS_01_1.VOB")).unwrap();
    let (f, _, _) = run(t.path(), &DiscOptions::default());
    let m = find(&f, "Video files of this DVD are missing");
    assert_eq!((m.severity, m.details.clone()), (Severity::Problem, vec!["VTS_01_1.VOB".to_string()]));
}

// DVD-071
#[test]
fn the_ranking_is_reported_with_its_reasons() {
    let t = discs::simple_movie().write_folder().unwrap();
    let (f, _, _) = run(t.path(), &DiscOptions::default());
    let r = find(&f, "How the main title was chosen");
    assert_eq!(r.severity, Severity::Info);
    assert!(r.what.ends_with("Title 1 scored best."), "{}", r.what);
    assert!(r.details[0].starts_with("Confidence: 99% (high). Title 1 is the main feature"), "{:?}", r.details);
    assert!(r.details[1].starts_with("1. Title 1 (title set 1, PGC 1): 2:00:00, score 123.0, main [main]"), "{:?}", r.details);
    assert!(r.details[2].starts_with("    +120.0 distinct video"), "{:?}", r.details);
    // Decoys are counted and named.
    let t = discs::decoy99().write_folder().unwrap();
    let (f, _, _) = run(t.path(), &DiscOptions::default());
    let d = f.iter().find(|x| x.title.starts_with("This disc has ") && x.title.ends_with("decoy titles")).expect("a finding about decoys");
    assert!(d.details.iter().any(|l| l.starts_with("Decoy titles: ")), "{:?}", d.details);
    // Every title is listed: nothing is held back as "and N more".
    let chosen = find(&f, "How the main title was chosen");
    assert_eq!(chosen.more, 0);
    assert_eq!(
        chosen.details.iter().filter(|l| l.split_once(". Title ").is_some_and(|(n, _)| n.parse::<u32>().is_ok())).count(),
        99,
        "{:?}",
        chosen.details
    );
    let on = find(&f, "What's on this DVD");
    assert_eq!(on.more, 0);
}

/// A disc with a menu of three buttons: the first plays the film, the other two go to a title that
/// isn't there.
fn menu_disc() -> FxDisc {
    let mut d = discs::guarded_feature();
    d.menus[0].buttons = vec![jump_tt(2), jump_tt(50), jump_tt(51)];
    d
}

// DVD-072
#[test]
fn the_crawl_reports_screens_dead_ends_and_stays_on_its_part_of_the_bar() {
    let t = menu_disc().write_folder().unwrap();
    let seen = Arc::new(Mutex::new(Vec::<(f64, String)>::new()));
    let s2 = seen.clone();
    let c = Reporting::new(move |f, p| s2.lock().unwrap().push((f, p.to_string())));
    let o = DiscOptions { crawl: true, from: 0.4, to: 0.9, ..Default::default() };
    check(&c, &NoRest, fs_of(t.path()), &o);
    let f = c.collector().findings();
    let dead = f
        .iter()
        .find(|x| x.title.ends_with("menu buttons lead nowhere"))
        .unwrap_or_else(|| panic!("{:?}", f.iter().map(|x| (&x.title, &x.details)).collect::<Vec<_>>()));
    assert_eq!(dead.title, "2 menu buttons lead nowhere");
    assert_eq!(dead.severity, Severity::Warn);
    assert_eq!(dead.details[0], "1 menu screen visited, 3 buttons pressed");
    assert!(dead.details[1].starts_with("Buttons 2 ("), "{:?}", dead.details);
    assert!(dead.details[1].contains(": the disc stopped"), "{:?}", dead.details);
    assert!(dead.details[1].ends_with("(1 other path leads to the same end)") || dead.details.len() == 3, "{:?}", dead.details);
    assert_eq!(
        dead.fix,
        "If one of these is a button you need, send this report (it holds no disc content) with a bug report. DVD buttons are numbered by the disc."
    );
    // Every progress report from the crawl on lies between its from and to points.
    let seen = seen.lock().unwrap();
    let at = seen.iter().position(|(_, p)| p == "Pressing every menu button").expect("the crawl's step");
    assert_eq!(seen[at].0, 0.4);
    for (fr, _) in &seen[at..] {
        assert!((0.4..=0.9).contains(fr), "{fr}");
    }
    assert!(seen.len() > at + 1, "the crawl reported no progress of its own");

    // A disc whose buttons all lead somewhere.
    let t = discs::guarded_feature().write_folder().unwrap();
    let (f, _, _) = run(t.path(), &DiscOptions { crawl: true, ..Default::default() });
    let ok = find(&f, "Every menu button leads somewhere");
    assert_eq!(ok.severity, Severity::Ok);
    assert_eq!(ok.details, vec!["1 menu screen visited, 2 buttons pressed"]);

    // A disc with no menu to press.
    let t = discs::simple_movie().write_folder().unwrap();
    let (f, _, _) = run(t.path(), &DiscOptions { crawl: true, ..Default::default() });
    assert!(find(&f, "This disc has no menu to press").what.starts_with("On starting, "));
}

/// A rest that is slow, as a busy server makes reads.
struct Slow;

impl Rest for Slow {
    fn rest(&self, _spent: Duration) {
        std::thread::sleep(Duration::from_millis(60));
    }
}

// DVD-072, out of time
#[test]
fn a_crawl_that_runs_out_of_time_says_so() {
    let t = menu_disc().write_folder().unwrap();
    let d = Opened::open(t.path()).unwrap();
    let job = Collector::default();
    crawl(&job, &Slow, &d, &DiscOptions { crawl: true, crawl_budget: Duration::from_millis(30), ..Default::default() });
    let f = job.findings();
    let n = find(&f, "Not every menu was visited");
    assert_eq!(n.severity, Severity::Info);
    assert!(n.what.starts_with("The check stopped at the time limit of 0 s, with 0 screens still to see."), "{}", n.what);
    // A check that was told to stop reports nothing more.
    let job = Collector::default();
    job.stop();
    crawl(&job, &NoRest, &d, &DiscOptions::default());
    assert!(job.findings().is_empty());
}

// DVD-072, crashes counted
#[test]
fn engine_crashes_are_counted_and_end_the_crawl() {
    let t = menu_disc().write_folder().unwrap();
    let real = Arc::new(Opened::open(t.path()).unwrap());
    let calls = Arc::new(AtomicUsize::new(0));
    let (r, c2) = (real.clone(), calls.clone());
    // The first read (the menu itself) works; every later one crashes.
    let d = Opened::open(t.path())
        .unwrap()
        .with_vob_reader(move |sp| if c2.fetch_add(1, Ordering::SeqCst) == 0 { r.reader(sp) } else { panic!("a fault in the engine") });
    let job = Collector::default();
    crawl(&job, &NoRest, &d, &DiscOptions { crawl: true, ..Default::default() });
    let f = job.findings();
    let p = find(&f, "The engine crashed on this disc");
    assert_eq!(p.severity, Severity::Problem);
    assert!(p.what.starts_with("The server's disc engine crashed while pressing a menu button."));
    let dead = f.iter().find(|x| x.title.contains("lead nowhere")).expect("the dead ends");
    assert!(dead.details.iter().any(|l| l.contains("the engine crashed: a fault in the engine")), "{:?}", dead.details);
    assert_eq!(dead.details[0], "1 menu screen visited, 3 buttons pressed");
    // A crash outside a button (here: the first read) is one finding and the check goes on.
    let d = Opened::open(t.path()).unwrap().with_vob_reader(|_| panic!("a fault at the start"));
    let job = Collector::default();
    crawl(&job, &NoRest, &d, &DiscOptions { crawl: true, ..Default::default() });
    assert!(has(&job.findings(), "The engine crashed on this disc"));
}

// DVD-073
#[test]
fn a_place_in_a_file_is_worded() {
    let t = discs::simple_movie().write_folder().unwrap();
    let (_, out, _) = run(t.path(), &DiscOptions::default());
    let w = &out.where_fn;
    let at = |sector: i64| sector * 2048;
    assert_eq!(w("VIDEO_TS/VIDEO_TS.VOB", 0), "the main menu");
    assert_eq!(w("VIDEO_TS/VTS_01_0.VOB", at(3)), "the menus of title set 1");
    assert_eq!(w("VIDEO_TS/VTS_01_1.VOB", at(5)), "the main title");
    assert_eq!(w("video_ts/vts_01_1.vob", at(29999)), "the main title");
    assert_eq!(w("VIDEO_TS/VTS_01_1.VOB", at(40500)), "title 2");
    assert_eq!(w("VIDEO_TS/VTS_01_1.VOB", at(41500)), "title 3");
    assert_eq!(w("VIDEO_TS/VTS_01_1.VOB", at(35000)), "not used by any title");
    assert_eq!(w("VIDEO_TS/VTS_01_1.VOB", at(5_000_000)), "not used by any title");
    assert_eq!(w("VIDEO_TS/VTS_01_1.TXT", 0), "");
    assert_eq!(w("VIDEO_TS/notes.txt", 0), "");
    // The sectors of a title count through its numbered files one after another.
    assert_eq!(w("VIDEO_TS/VTS_01_2.VOB", 0), "not used by any title");
}

#[test]
fn sizes_and_times_are_worded() {
    assert_eq!(bytes_text(12), "12 bytes");
    assert_eq!(bytes_text(2048), "2 KB");
    assert_eq!(bytes_text(5 << 20), "5 MB");
    assert_eq!(bytes_text(3 << 30), "3.0 GB");
    assert_eq!(hms(5400.4), "1:30:00");
    assert_eq!(limit_words(Duration::from_secs(600)), "10 min");
    assert_eq!(limit_words(Duration::from_secs(150)), "2 min 30 s");
    assert_eq!(limit_words(Duration::from_secs(45)), "45 s");
    assert_eq!(region_text(0), "any region");
    assert_eq!(region_text(0b1111_1110), "region 1");
    assert_eq!(region_text(0xff), "no region at all, which is usually a damaged index");
}

/// One broken menu may be reached in thousands of ways: the report stays readable, and says how many more there are.
#[test]
fn a_report_lists_fifty_dead_ends_and_counts_the_rest() {
    let mut d = DeadEnds::default();
    for n in 0..80 {
        d.add(n.to_string(), format!("end {n}"));
        d.add("0".into(), "end 0".into());
    }
    assert_eq!((d.total, d.report().len()), (80, MAX_DEAD_ENDS));
    assert_eq!(d.report()[0], "end 0 (80 other paths lead to the same end)");
}
