// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The player's tests (Go: `session_test.go`, `synth_test.go`), and tests for the parts the Go tests
//! did not reach: angles, the remote's keys, pictures, sub-pictures and refused discs.

use std::io::{Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Arc;

use witty_disc_fs::{DiscFs, Entry, Extent as IsoExtent, Place};
use witty_disc_session::{
    Action, CODE_MISSING, CODE_PROTECTED, MSG_DVD_PROTECTED, Prefs, Presentation, RefusalError, Session, Start, TitleView, is_protected,
};

use super::media::Placer;
use super::*;
use crate::navpack::{BTN_SIZE, PCI_BTNCOLIT, PCI_BTNIT, PCI_HLISS};
use crate::open::{FileExtent, Opened};
use crate::rank_tests::export_discs;
use crate::spu::test_support::{spu_pix, spu_setup, spu_unit};
use crate::testkit::*;

type Sp = (TempDir, DvdSession, SynthDisc);

fn near(a: f64, b: f64) -> bool {
    (a - b).abs() < 1.0
}

fn open_folder(path: &Path, prefs: Prefs) -> DvdSession {
    let fs = witty_disc_fs::open_path(path).unwrap();
    open_session(fs, false, prefs).unwrap()
}

/// Exports the scenario discs named (by the start of their folder names) and opens one.
fn export(only: &[&str]) -> (TempDir, Vec<SynthDisc>) {
    let dir = TempDir::new().unwrap();
    let list = export_discs(dir.path(), Some(only));
    (dir, list)
}

fn open_synth(only: &str, path: &str) -> Sp {
    let (dir, list) = export(&[only]);
    let d = list.into_iter().find(|d| d.path == path).unwrap_or_else(|| panic!("the engine exported no disc called {path}"));
    let s = open_folder(&dir.path().join(&d.path), Prefs::default());
    (dir, s, d)
}

/// What a presentation hands the player: seconds and bytes.
fn stream_sec(p: &Presentation) -> (f64, i64) {
    let m = p.media.as_ref().unwrap();
    (m.segments.iter().map(|s| s.duration).sum(), m.extents.iter().map(|e| e[2]).sum())
}

fn title(ttn: i64, chapter: i64) -> Start {
    Start::Title { ttn, chapter }
}

fn act(kind: &str) -> Action {
    Action { kind: kind.into(), ..Default::default() }
}

fn key(k: &str) -> Action {
    Action { kind: "key".into(), key: k.into(), ..Default::default() }
}

// ---------------------------------------------------------------------------------------------
// session_test.go
// ---------------------------------------------------------------------------------------------

#[test]
fn uop_locks_name_what_is_forbidden() {
    assert_eq!(uop_locks(1 << 0 | 1 << 1 | 1 << 19).join(","), "seek,chapter,pause");
    assert!(uop_locks(0).is_empty(), "nothing forbidden, nothing locked");
    assert_eq!(uop_locks(1 << 5 | 1 << 7 | 1 << 20 | 1 << 21 | 1 << 22).join(","), "seek,skip,audio,subtitle,angle");
}

/// Go's `TestManifest` read the helper's `module.json`. There is no helper any more (the player links
/// the crate in-process) and the manifest belongs to the module, so what replaces it here is the
/// opener the module mounts: it opens a DVD as a session that says what it is.
#[test]
fn manifest() {
    let d = crate::testkit::discs::simple_movie();
    let t = d.write_folder().unwrap();
    let fs = witty_disc_fs::open_path(t.path()).unwrap();
    let s = (opener())(fs, false, Prefs::default()).unwrap();
    let info = s.info();
    assert_eq!(info.kind, "dvd");
    assert_eq!(info.main, 1);
    fn is_send<T: Send>(_: &T) {}
    is_send(&s);
}

/// The sub-picture stream follows the viewer's screen, as 0.9's subs.go did: a wide film on a wide
/// screen shows the wide stream, on a 4:3 screen the letterbox one; a 4:3 film the narrow one; a
/// stream the chain doesn't map is used as it is.
#[test]
fn subpicture_variant_follows_the_screen() {
    use super::pictures::physical_sub;
    use crate::{PGC, SubpControl};
    let mut pgc = PGC::default();
    pgc.subp_control[1] = Some(SubpControl { narrow: 4, wide: 5, letterbox: 6, pan_scan: 7 });
    assert_eq!(physical_sub(Some(&pgc), 1, true, true), 5, "wide film, wide screen");
    assert_eq!(physical_sub(Some(&pgc), 1, true, false), 6, "wide film, 4:3 screen: letterbox");
    assert_eq!(physical_sub(Some(&pgc), 1, false, true), 4, "4:3 film");
    assert_eq!(physical_sub(Some(&pgc), 1, false, false), 4, "4:3 film");
    assert_eq!(physical_sub(Some(&pgc), 2, true, true), 2, "no mapping: the stream as it is");
    assert_eq!(physical_sub(None, 3, true, false), 3, "no chain");
}

/// BIM-207: the disc's locks are obeyed unless the viewer turned them off. A forbidden action changes
/// nothing and the presentation says why; the locks are reported either way.
#[test]
fn disc_locks_are_obeyed_unless_turned_off() {
    let title = |locks: &[&str]| Presentation {
        kind: "title".into(),
        title: Some(TitleView { locks: locks.iter().map(|s| s.to_string()).collect(), ..Default::default() }),
        ..Default::default()
    };
    let act = |kind: &str, key: &str| Action { kind: kind.into(), key: key.into(), ..Default::default() };
    let on = Prefs::default();
    let off = Prefs { ignore_locks: true, ..Default::default() };
    let p = title(&["skip", "audio", "subtitle", "angle"]);
    assert_eq!(locked_by(&act("key", "next"), &p, &on), Some("skip"));
    assert_eq!(locked_by(&act("key", "prev"), &p, &on), Some("skip"));
    assert_eq!(locked_by(&act("chapter", ""), &p, &on), Some("skip"));
    assert_eq!(locked_by(&act("audio", ""), &p, &on), Some("audio"));
    assert_eq!(locked_by(&act("subtitle", ""), &p, &on), Some("subtitle"));
    assert_eq!(locked_by(&act("angle", ""), &p, &on), Some("angle"));
    assert_eq!(locked_by(&act("key", "menu"), &p, &on), None, "the menu key is never locked here");
    assert_eq!(locked_by(&act("audio", ""), &p, &off), None, "the viewer turned the locks off");
    assert_eq!(locked_by(&act("audio", ""), &title(&[]), &on), None, "nothing forbidden");
    let mut jump = act("title", "");
    jump.chapter = 3;
    assert_eq!(locked_by(&jump, &title(&["chapter"]), &on), Some("chapter"));
    let menu = Presentation { kind: "menu".into(), ..p.clone() };
    assert_eq!(locked_by(&act("audio", ""), &menu, &on), None, "locks are a title's");

    // Through a session: a locked audio change keeps the presentation and says why.
    let d = crate::testkit::discs::simple_movie();
    let t = d.write_folder().unwrap();
    let mut s = open_session(witty_disc_fs::open_path(t.path()).unwrap(), false, Prefs::default()).unwrap();
    let mut cur = s.start(&Start::Title { ttn: 1, chapter: 1 });
    if let Some(tv) = cur.title.as_mut() {
        tv.locks = vec!["audio".into()];
    }
    s.current = Some(cur.clone());
    let after = s.do_action(act("audio", ""));
    assert_eq!(after.serial, cur.serial, "nothing changed");
    assert!(after.reason.contains("audio"), "{}", after.reason);
}

// ---------------------------------------------------------------------------------------------
// synth_test.go
// ---------------------------------------------------------------------------------------------

/// Every exported disc: the guide names the engine's film, with its whole length, its episodes and
/// its other cuts, and choosing the feature plays exactly that.
#[test]
fn guide_and_feature_of_every_synthetic_disc() {
    let (dir, list) = export(&[""]);
    assert!(list.len() >= 5);
    for d in &list {
        let mut s = open_folder(&dir.path().join(&d.path), Prefs::default());
        let name = &d.path;
        let info = s.info();
        assert!(
            info.main == d.main && info.titles.len() as i64 == d.titles,
            "{name}: info: main {} of {} titles, want {} of {}",
            info.main,
            info.titles.len(),
            d.main,
            d.titles
        );
        let g = s.guide();
        let f = g.feature.clone().unwrap_or_else(|| panic!("{name}: no feature"));
        assert_eq!(f.title, d.main, "{name}: feature {f:?}");
        assert!(
            !g.why.is_empty() && !g.level.is_empty() && g.confidence > 0.0 && g.confidence <= 1.0,
            "{name}: why {:?}, level {:?}, confidence {}",
            g.why,
            g.level,
            g.confidence
        );
        if d.feature.len() > 1 {
            assert_eq!(f.titles, d.feature, "{name}: feature titles");
        }
        if d.feature_sec > 0.0 {
            assert!(near(f.duration, d.feature_sec), "{name}: feature is {} s, want {}", f.duration, d.feature_sec);
        }
        assert!(g.decoys >= d.min_decoys, "{name}: {} decoys, want at least {}", g.decoys, d.min_decoys);
        for o in &g.others {
            assert!(o.title != d.main && o.kind == "title", "{name}: another choice is {o:?}");
        }
        assert!(
            g.others.len() as i64 + g.hidden + (d.feature.len().max(1) as i64) == d.titles,
            "{name}: {} others and {} hidden don't account for {} titles",
            g.others.len(),
            g.hidden,
            d.titles
        );
        assert_eq!(g.episodes.len(), d.episodes.len(), "{name}: episodes");
        for (i, e) in g.episodes.iter().enumerate() {
            assert!(
                e.title == d.episodes[i] && (i >= d.episode_starts.len() || near(e.start_sec, d.episode_starts[i])),
                "{name}: episode {} is {e:?}, want title {}",
                i + 1,
                d.episodes[i]
            );
        }
        assert!(
            g.play_all.is_none() == (d.play_all == 0) && g.play_all.as_ref().is_none_or(|p| p.title == d.play_all),
            "{name}: play all {:?}, want title {}",
            g.play_all,
            d.play_all
        );
        assert_eq!(g.versions.len(), d.versions.len(), "{name}: versions {:?}, want {:?}", g.versions, d.versions);

        let p = s.choose("feature").unwrap();
        let (media, tv) = (p.media.clone().unwrap(), p.title.clone().unwrap_or_default());
        assert!(p.kind == "title" && tv.ttn == d.main, "{name}: the feature presents as {p:?}");
        if d.feature_sec > 0.0 {
            assert!(
                near(tv.duration, d.feature_sec) && near(media.duration, d.feature_sec),
                "{name}: the feature plays {} s (stream {} s), want {}",
                tv.duration,
                media.duration,
                d.feature_sec
            );
        }
        let (sec, bytes) = stream_sec(&p);
        assert!(
            near(sec, tv.duration) && bytes > 0,
            "{name}: the stream's segments add up to {sec} s and {bytes} bytes for a title of {} s",
            tv.duration
        );
        if d.chapters > 0 && d.feature.len() <= 1 {
            assert_eq!(tv.chapters.len() as i64, d.chapters, "{name}: chapters");
        }
        assert_eq!(
            f.chapters,
            tv.chapters.len() as i64,
            "{name}: the guide says {} chapters, the title has {}",
            f.chapters,
            tv.chapters.len()
        );
        for (i, c) in tv.chapters.iter().enumerate() {
            assert!(
                *c >= 0.0 && *c < tv.duration && (i == 0 || *c > tv.chapters[i - 1]),
                "{name}: chapter {} starts at {c} in a title of {} s",
                i + 1,
                tv.duration
            );
        }
        let e = s.choose("title:999").unwrap_err();
        assert_eq!(e.code, CODE_MISSING, "{name}: a choice the disc doesn't have was played");
        s.close().unwrap();
    }
}

/// A film the disc cuts into four titles and plays in a row is one stream with one timeline,
/// wherever the viewer comes into it, and the disc's navigator follows along.
#[test]
fn chained_feature_plays_as_one_film() {
    let (dir, list) = export(&["chained-fakes"]);
    assert_eq!(list.len(), 2);
    for d in list {
        let mut s = open_folder(&dir.path().join(&d.path), Prefs::default());
        let name = &d.path;
        let g = s.guide();
        let f = g.feature.clone().unwrap();
        assert!(f.one_stream && f.source == "chain", "{name}: feature {f:?}");
        assert_eq!(f.detail, format!("one film in {} titles", f.titles.len()));
        let p = s.choose("feature").unwrap();
        let tv = p.title.clone().unwrap();
        assert!(p.kind == "title" && near(tv.duration, d.feature_sec) && tv.start_sec == 0.0, "{name}: {tv:?}");
        let token = p.media.clone().unwrap().token;
        // The parts lie one after another on the disc, so the stream does too.
        assert!(p.media.as_ref().unwrap().segments.len() >= d.feature.len(), "{name}: segments for {} titles", d.feature.len());
        // Asking for a later part by its own title number lands inside the film.
        let second = s.start(&title(d.feature[1], 1));
        let (stv, smedia) = (second.title.clone().unwrap(), second.media.clone().unwrap());
        assert!(
            second.kind == "title" && stv.ttn == d.main && stv.start_sec > 0.0 && smedia.token == token,
            "{name}: part two presents as title {} from {} s, token {}",
            stv.ttn,
            stv.start_sec,
            smedia.token
        );
        assert!(near(stv.duration, d.feature_sec) && stv.chapter >= 2, "{name}: part two: {} s, chapter {}", stv.duration, stv.chapter);
        // A chapter of the whole film, past the first title's own.
        let last = tv.chapters.len() as i64;
        let q = s.start(&title(d.main, last)).title.unwrap();
        assert!(
            q.ttn == d.main && near(q.start_sec, tv.chapters[last as usize - 1]) && q.chapter == last,
            "{name}: chapter {last} starts at {} (chapter {}), want {}",
            q.start_sec,
            q.chapter,
            tv.chapters[last as usize - 1]
        );
        // A change of sound three quarters through keeps the place, and tells the navigator which
        // title that is.
        let at = d.feature_sec * 0.75;
        let r = s.do_action(Action { kind: "audio".into(), stream: 0, position_sec: at, ..Default::default() });
        let rt = r.title.clone().unwrap();
        assert!(r.kind == "title" && rt.ttn == d.main && near(rt.start_sec, at), "{name}: after an audio change: {rt:?}");
        let cur = s.nav().current().unwrap();
        assert!(cur.title.as_ref().is_some_and(|t| t.ttn != d.main), "{name}: the navigator is still in title {:?}", cur.title);
        // At the end the navigator has walked through every part: what comes next is not another
        // piece of the film.
        s.choose("feature").unwrap();
        let e = s.do_action(act("ended"));
        let et = e.title.as_ref().map(|t| t.ttn);
        assert!(!(e.kind == "title" && et == Some(d.main)), "{name}: the film started again after its end: {et:?}");
        for part in &d.feature[1..] {
            assert!(!(e.kind == "title" && et == Some(*part)), "{name}: part {part} played by itself after the film");
        }
    }
}

/// A film only its commands put together plays whole, not as the fragment its chapter table names.
#[test]
fn linked_feature_plays_whole() {
    let (_dir, mut s, d) = open_synth("linked-decoys-damaged", "linked-decoys-damaged");
    let g = s.guide();
    let f = g.feature.unwrap();
    assert!(f.source == "commands" && !g.warnings.is_empty(), "feature {f:?}, warnings {:?}", g.warnings);
    assert_eq!(f.detail, "put together by the disc's commands");
    let by_table = s.opened().disc.title(d.main).unwrap();
    let p = s.start(&title(d.main, 1));
    let tv = p.title.unwrap();
    assert!(
        p.kind == "title" && near(tv.duration, d.feature_sec) && by_table.duration < tv.duration,
        "plays {} s; the chapter table alone gives {} s, the film is {} s",
        tv.duration,
        by_table.duration,
        d.feature_sec
    );
    for ti in s.info().titles {
        assert!(!ti.main || near(ti.duration, d.feature_sec), "the title list says the film is {} s", ti.duration);
    }
}

/// Episodes that only a play-all title holds start where the engine says they do.
#[test]
fn episodes_of_a_play_all_title() {
    let (_dir, mut s, d) = open_synth("playall", "playall");
    let g = s.guide();
    for (i, e) in g.episodes.iter().enumerate() {
        let p = s.choose(&e.id).unwrap();
        let tv = p.title.unwrap();
        assert!(
            p.kind == "title" && tv.ttn == d.play_all && near(tv.start_sec, d.episode_starts[i]),
            "episode {} presents as title {} from {} s, want title {} from {} s",
            i + 1,
            tv.ttn,
            tv.start_sec,
            d.play_all,
            d.episode_starts[i]
        );
        if i > 0 {
            assert_eq!(p.media.unwrap().start_sec, tv.start_sec, "episode {}: the stream starts elsewhere", i + 1);
        }
    }
    let p = s.choose("playall").unwrap();
    let tv = p.title.unwrap();
    assert!(tv.ttn == d.play_all && tv.start_sec == 0.0, "play all: {tv:?}");
    // The same, asked for as a start of a session.
    let first = &g.episodes[1];
    let c = choose(&g, &first.id).unwrap();
    assert!(matches!(c.start, Start::From { ttn, sec, .. } if ttn == d.play_all && near(sec, d.episode_starts[1])), "{:?}", c.start);
}

/// The cuts parental levels choose are versions, except one that only levels looser than the player's limit choose.
#[test]
fn a_cut_looser_than_the_parental_limit_is_left_out() {
    let t = crate::rank_tests::parental_cuts().write_folder().unwrap();
    // Levels 1 to 5 choose the tame cut, 6 to 8 the uncut one.
    for (limit, ids) in [
        (0, vec!["parental:5", "parental:8"]),
        (8, vec!["parental:5", "parental:8"]),
        (7, vec!["parental:5", "parental:7"]),
        (3, vec!["parental:3"]),
    ] {
        let mut s = open_folder(t.path(), Prefs { dvd_parental: limit, ..Prefs::default() });
        let g = s.guide();
        assert_eq!(g.versions.iter().map(|v| v.id.as_str()).collect::<Vec<_>>(), ids, "limit {limit}");
        for id in ids {
            let p = s.choose(id).unwrap();
            assert_eq!(p.kind, "title", "limit {limit}, {id}");
        }
        assert_eq!(s.choose("parental:8").is_ok(), limit == 0 || limit == 8, "limit {limit}");
    }
}

/// Another cut of the film is a version, and plays as its own title.
#[test]
fn cut_is_a_version() {
    let (_dir, mut s, d) = open_synth("cuts", "cuts");
    let g = s.guide();
    assert!(g.versions.len() == 1 && g.versions[0].title != d.main, "versions {:?}", g.versions);
    let v = g.versions[0].clone();
    assert!(v.detail.starts_with("shares ") && v.detail.ends_with("% of its video with the feature"), "{:?}", v.detail);
    let p = s.choose(&v.id).unwrap();
    let tv = p.title.unwrap();
    assert!(p.kind == "title" && tv.ttn == v.title && near(tv.duration, v.duration), "{tv:?}");
    let back = s.choose("feature").unwrap();
    assert_eq!(back.title.unwrap().ttn, d.main, "back to the feature");
}

/// The calls a window makes, now without a host: the guide of an opened disc, a choice resolved
/// from it and played through a session, and a choice that isn't there.
#[test]
fn host_answers_guide_and_choose() {
    let (dir, list) = export(&["simple"]);
    let d = &list[0];
    let path = dir.path().join(&d.path);
    // The guide of a disc opened on its own (the module's route), as JSON a window reads.
    let o = Opened::open(&path).unwrap();
    let g = guide(&o);
    let j = serde_json::to_value(&g).unwrap();
    assert!(
        j["kind"] == "dvd"
            && j["feature"]["id"] == "feature"
            && j["feature"]["title"] == d.main
            && !j["why"].as_str().unwrap_or("").is_empty(),
        "{j}"
    );
    let c = choose(&g, "feature").unwrap();
    assert_eq!(c.start, title(d.main, 1));
    assert!(c.feature && c.angle == 1);
    let e = choose(&g, "episode:40").unwrap_err();
    assert_eq!(e.code, CODE_MISSING);
    o.close().unwrap();
    // The same through the session, opened as the module's opener opens it.
    let fs = witty_disc_fs::open_path(&path).unwrap();
    let mut s = open_session(fs, false, Prefs::default()).unwrap();
    assert_eq!(s.guide().feature.unwrap().title, d.main);
    let p = s.choose("feature").unwrap();
    assert_eq!(p.kind, "title");
    assert_eq!(s.current(), p);
    let e = s.choose("episode:40").unwrap_err();
    assert_eq!(e.code, CODE_MISSING);
    s.close().unwrap();
}

// ---------------------------------------------------------------------------------------------
// The go-live check on the contract's byte ranges
// ---------------------------------------------------------------------------------------------

#[test]
fn image_extents_name_the_image() {
    let (dir, list) = export(&["chained-fakes"]);
    let d = list.iter().find(|d| d.image).unwrap();
    let mut s = open_folder(&dir.path().join(&d.path), Prefs::default());
    let p = s.choose("feature").unwrap();
    let m = p.media.clone().unwrap();
    let size = std::fs::metadata(dir.path().join(&d.path)).unwrap().len() as i64;
    assert_eq!(m.files.len(), 1, "{:?}", m.files);
    assert!(m.files[0].to_lowercase().ends_with("chained-fakes.iso"), "{:?}", m.files);
    for e in &m.extents {
        assert!(e[1] >= 0 && e[1] + e[2] <= size, "extent {e:?} lies outside the {size} byte image");
    }
    let (_, bytes) = stream_sec(&p);
    assert_eq!(bytes, m.segments.iter().map(|s| s.bytes).sum::<i64>());
}

/// A disc whose files lie in an image with a stretch that is not recorded.
struct HoleFs {
    files: Vec<Entry>,
}

impl DiscFs for HoleFs {
    fn label(&self) -> &str {
        ""
    }
    fn files(&self) -> &[Entry] {
        &self.files
    }
    fn open(&self, _: &str) -> std::io::Result<Arc<dyn witty_disc_fs::Image>> {
        Err(std::io::Error::other("no reads"))
    }
    fn is_image(&self) -> bool {
        true
    }
    fn place(&self, _: &str) -> std::io::Result<Place> {
        Ok(Place { source: "disc.iso".into(), extents: vec![IsoExtent::new(1000, 100), IsoExtent::zeros(50), IsoExtent::new(5000, 200)] })
    }
}

#[test]
fn zero_extents_stay_zero_extents() {
    let fs: Arc<dyn DiscFs> = Arc::new(HoleFs { files: vec![] });
    let mut pl = Placer::new(fs);
    let fe = |offset, length| FileExtent { file: "VIDEO_TS/VTS_01_1.VOB".into(), offset, length };
    let m = pl.media("mpeg", "t", &[vec![fe(60, 200), fe(0, 10)]], &[2.0]).unwrap();
    assert_eq!(m.files, vec!["disc.iso".to_string()]);
    assert_eq!(m.extents, vec![[0, 1060, 40], [0, -1, 50], [0, 5000, 110], [0, 1000, 10]]);
    assert_eq!(m.segments[0].bytes, 210);
    // More than the file holds is refused.
    assert!(pl.media("mpeg", "t", &[vec![fe(300, 200)]], &[1.0]).is_err());
}

// ---------------------------------------------------------------------------------------------
// Protected discs
// ---------------------------------------------------------------------------------------------

fn write_at(path: &Path, at: u64, bytes: &[u8]) {
    let mut f = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    f.seek(SeekFrom::Start(at)).unwrap();
    f.write_all(bytes).unwrap();
}

/// A pack of video whose PES says it is scrambled.
fn scrambled_pack() -> Vec<u8> {
    let mut b = vec![0u8; 2048];
    b[..5].copy_from_slice(&[0, 0, 1, 0xba, 0x44]);
    b[14..20].copy_from_slice(&[0, 0, 1, 0xe0, 0x07, 0xf0]);
    b[20] = 0xb0; // scrambling control bits
    b
}

#[test]
fn scrambled_disc_is_refused() {
    let d = crate::testkit::discs::simple_movie();
    let t = d.write_folder().unwrap();
    let main = Opened::open(t.path()).unwrap().disc.main_title().unwrap();
    let c = &main.cells[0].cell;
    let at = u64::from(c.first_sector + (c.last_sector - c.first_sector) / 2) * 2048;
    write_at(&t.path().join("VIDEO_TS/VTS_01_1.VOB"), at, &scrambled_pack());
    let fs = witty_disc_fs::open_path(t.path()).unwrap();
    let err = open(fs, false, Prefs::default()).err().expect("a scrambled disc was opened");
    let r = err.downcast_ref::<RefusalError>().expect("a refusal");
    assert_eq!((r.code.as_str(), r.message.as_str()), (CODE_PROTECTED, MSG_DVD_PROTECTED));
    assert!(is_protected(&*err));
    // Through the opener, as the module's routes call it.
    let fs = witty_disc_fs::open_path(t.path()).unwrap();
    assert!((opener())(fs, true, Prefs::default()).is_err());
}

/// A disc whose film is clear opens, but a title of it that is scrambled is refused when it is asked for,
/// however it is asked for, and the film still plays after.
#[test]
fn a_scrambled_title_of_a_clear_disc_is_refused() {
    let d = crate::testkit::discs::tv_disc();
    let t = d.write_folder().unwrap();
    let trailer = Opened::open(t.path()).unwrap().disc.title(6).unwrap();
    let at = u64::from(trailer.cells[0].cell.first_sector + 1) * 2048;
    write_at(&t.path().join("VIDEO_TS/VTS_01_1.VOB"), at, &scrambled_pack());
    let mut s = open_folder(t.path(), Prefs::default());
    assert_eq!(s.start(&title(1, 1)).kind, "title");
    for p in [
        s.do_action(Action { kind: "title".into(), ttn: 6, chapter: 1, ..Default::default() }),
        s.start(&title(6, 1)),
        s.start(&title(6, 1)),
    ] {
        assert!(p.kind == "stop" && p.protected && p.title.is_none(), "{p:?}");
        assert_eq!(p.media.unwrap().kind, "none");
    }
    assert_eq!(s.start(&title(1, 1)).kind, "title");
}

// ---------------------------------------------------------------------------------------------
// Angles (DVD-023)
// ---------------------------------------------------------------------------------------------

#[test]
fn angle_switching_during_playback() {
    let d = crate::testkit::discs::multi_angle();
    let t = d.write_folder().unwrap();
    let mut s = open_folder(t.path(), Prefs::default());
    let p = s.start(&title(1, 1));
    let tv = p.title.clone().unwrap();
    let d1 = tv.duration;
    assert!(p.kind == "title" && tv.angle == 1 && tv.angles == 3, "{tv:?}");
    let token1 = p.media.clone().unwrap().token;
    // Halfway through the angle block: three minutes into its first cell.
    let pos = 8.0 * 300.0 + 120.0;
    let q = s.do_action(Action { kind: "angle".into(), stream: 2, position_sec: pos, ..Default::default() });
    let qt = q.title.clone().unwrap();
    assert!(q.kind == "title" && qt.angle == 2 && qt.angles == 3, "{qt:?}");
    assert!(near(qt.start_sec, pos), "the film goes on at {} s, not {pos}", qt.start_sec);
    assert!(near(qt.duration, tv.duration + 60.0), "angle 2 is a minute longer: {} against {}", qt.duration, tv.duration);
    let m = q.media.clone().unwrap();
    assert!(m.token.ends_with("-g2") && m.token != token1, "token {}", m.token);
    assert!(m.start_sec == qt.start_sec && m.start_offset > 0, "start {} at byte {}", m.start_sec, m.start_offset);
    assert_eq!(s.current(), q);
    assert_eq!(s.nav().registers().sprm[crate::vm::SPRM_ANGLE], 2);
    // Back to the first, and a ruling the disc doesn't have is not taken as an angle.
    let r = s.do_action(Action { kind: "angle".into(), stream: 1, position_sec: pos, ..Default::default() });
    assert_eq!(r.title.unwrap().angle, 1);
    let r = s.do_action(Action { kind: "angle".into(), stream: 9, position_sec: pos, ..Default::default() });
    assert_eq!(r.title.unwrap().angle, 1, "an angle the title doesn't have plays the first");

    // The angle remembered for this disc wins when a title is started directly.
    let mut s = open_folder(t.path(), Prefs { angle: 3, ..Default::default() });
    let p = s.start(&title(1, 1));
    let tv = p.title.unwrap();
    assert!(tv.angle == 3 && near(tv.duration, d1 + 120.0), "{tv:?} against {d1}");
    // But an angle chosen by name plays, whatever was remembered.
    let p = s.choose("angle:2").unwrap();
    assert_eq!(p.title.unwrap().angle, 2);
}

/// A viewer's choice of soundtrack and subtitles: the registers the disc's program reads (SPRM 1 and 2)
/// change, the stream handed to the player carries the soundtrack chosen and the title says which subtitles
/// show; a stream the title doesn't have changes nothing; and the choice holds from one chapter to the next.
#[test]
fn audio_and_subtitle_choice_switches_streams() {
    use crate::vm::{SPRM_AUDIO, SPRM_SUBP};
    // Two soundtracks and three subtitle streams, all turned on by the film's chain.
    let mut d = crate::testkit::discs::simple_movie();
    d.vts[0].pgcs[0].streams_on = Some((2, 3));
    let t = d.write_folder().unwrap();
    let mut s = open_folder(t.path(), Prefs::default());
    let p = s.start(&title(1, 1));
    let tv = p.title.clone().unwrap();
    assert!(tv.audio.len() == 2 && tv.subtitles.len() == 3, "{tv:?}");
    assert_eq!(tv.audio_n, 0);
    let first_audio = p.media.as_ref().unwrap().audio;
    let pos = 90.0;

    // The second soundtrack: SPRM 1 says 1, and the stream is played with that soundtrack.
    let q = s.do_action(Action { kind: "audio".into(), stream: 1, position_sec: pos, ..Default::default() });
    assert_eq!(s.nav().registers().sprm[SPRM_AUDIO], 1);
    let qt = q.title.clone().unwrap();
    assert_eq!(qt.audio_n, 1, "{qt:?}");
    let m = q.media.clone().unwrap();
    assert!(m.audio != 0 && m.audio != first_audio, "the stream still has soundtrack {:#x}", m.audio);
    assert!(near(qt.start_sec, pos), "the film goes on at {} s, not {pos}", qt.start_sec);

    // The third subtitle stream shows: SPRM 2 holds it with its show bit.
    let r = s.do_action(Action { kind: "subtitle".into(), stream: 2, on: true, position_sec: pos, ..Default::default() });
    assert_eq!(s.nav().registers().sprm[SPRM_SUBP], 2 | 0x40);
    assert_eq!(r.title.clone().unwrap().sub_n, 2);

    // Streams the title doesn't have, or that no disc can have: nothing changes.
    for (kind, stream) in [("audio", 2), ("audio", 9), ("audio", -1), ("subtitle", 3), ("subtitle", 40), ("subtitle", -1)] {
        let before = s.nav().registers().sprm;
        let u = s.do_action(Action { kind: kind.into(), stream, on: true, position_sec: pos, ..Default::default() });
        assert_eq!(s.nav().registers().sprm, before, "{kind} {stream} changed the registers");
        let ut = u.title.clone().unwrap();
        assert!(ut.audio_n == 1 && ut.sub_n == 2, "{kind} {stream} changed the choice: {ut:?}");
    }

    // The next chapter is another cell: the choice holds.
    let n = s.do_action(Action { kind: "chapter".into(), chapter: 1, ..Default::default() });
    let nt = n.title.clone().unwrap();
    assert!(nt.chapter > 1, "no next chapter: {nt:?}");
    assert!(nt.audio_n == 1 && nt.sub_n == 2, "the choice was lost at the next chapter: {nt:?}");
    assert_eq!(n.media.as_ref().unwrap().audio, m.audio);
    let r = s.nav().registers().sprm;
    assert!(r[SPRM_AUDIO] == 1 && r[SPRM_SUBP] == 2 | 0x40, "{r:?}");

    // Subtitles off: SPRM 2 has no show bit, and the title shows none.
    let o = s.do_action(Action { kind: "subtitle".into(), stream: 2, on: false, ..Default::default() });
    assert_eq!(s.nav().registers().sprm[SPRM_SUBP] & 0x40, 0);
    assert_eq!(o.title.unwrap().sub_n, -1);
}

// ---------------------------------------------------------------------------------------------
// A menu with buttons: the remote's keys (DVD-047), pointers, overlays and highlights (DVD-050)
// ---------------------------------------------------------------------------------------------

fn put_rect(pci: &mut [u8], i: usize, x0: usize, x1: usize, y0: usize, y1: usize) {
    let b = PCI_BTNIT + i * BTN_SIZE;
    pci[b] = pci[b] & 0xc0 | (x0 >> 4) as u8;
    pci[b + 1] = ((x0 & 0x0f) as u8) << 4 | (x1 >> 8) as u8;
    pci[b + 2] = (x1 & 0xff) as u8;
    pci[b + 3] = pci[b + 3] & 0xc0 | (y0 >> 4) as u8;
    pci[b + 4] = ((y0 & 0x0f) as u8) << 4 | (y1 >> 8) as u8;
    pci[b + 5] = (y1 & 0xff) as u8;
}

/// A sector holding one sub-picture unit with a time stamp.
fn spu_pack(pts: u64, unit: &[u8]) -> Vec<u8> {
    let mut b = vec![0u8; 2048];
    b[..5].copy_from_slice(&[0, 0, 1, 0xba, 0x44]);
    let len = 3 + 5 + 1 + unit.len();
    b[14..18].copy_from_slice(&[0, 0, 1, 0xbd]);
    b[18..20].copy_from_slice(&(len as u16).to_be_bytes());
    b[20..23].copy_from_slice(&[0x81, 0x80, 5]);
    b[23] = 0x21 | ((pts >> 30) as u8 & 7) << 1;
    b[24..26].copy_from_slice(&((((pts >> 15) & 0x7fff) as u16) << 1 | 1).to_be_bytes());
    b[26..28].copy_from_slice(&(((pts & 0x7fff) as u16) << 1 | 1).to_be_bytes());
    b[28] = 0x20; // sub-picture stream 0
    b[29..29 + unit.len()].copy_from_slice(unit);
    b
}

/// The disc whose first play is a title menu with two buttons: button 1 (down: 2) lies where the
/// menu's sub-picture draws, button 2 (up: 1) does not. Button 1 plays title 2, button 2 title 1.
fn menu_folder() -> TempDir {
    let t = crate::testkit::discs::guarded_feature().write_folder().unwrap();
    let mut pci = button_pci(&[jump_tt(2), jump_tt(1)]);
    pci[PCI_HLISS + 1] = 1;
    put_rect(&mut pci, 0, 8, 16, 18, 24);
    put_rect(&mut pci, 1, 8, 16, 40, 46);
    pci[PCI_BTNIT + 7] = 2; // button 1: down is 2
    pci[PCI_BTNIT + BTN_SIZE + 6] = 1; // button 2: up is 1
    pci[PCI_BTNCOLIT..PCI_BTNCOLIT + 4].copy_from_slice(&[0x00, 0x11, 0x00, 0xf0]); // selected: code 1 opaque
    pci[PCI_BTNCOLIT + 4..PCI_BTNCOLIT + 8].copy_from_slice(&[0x00, 0x11, 0x00, 0xf0]);
    let mut dsi = vec![0u8; 0x3fa];
    dsi[8..12].copy_from_slice(&3u32.to_be_bytes()); // the VOBU is the cell: four sectors
    let vob = t.path().join("VIDEO_TS/VIDEO_TS.VOB");
    write_at(&vob, 0, &nav_sector(&pci, &dsi));
    write_at(&vob, 2048, &spu_pack(0, &spu_unit(&spu_pix(), &[[&[0u8, 0][..], &spu_setup(&[0x01, 0xff])].concat()])));
    t
}

/// The clip after a menu's intro is known early: the same stream the disc then plays. Asking changes nothing, a menu
/// that waits for the viewer has none, and a scrambled one is never told.
#[test]
fn the_menu_after_an_intro_is_known_early() {
    let mut d = crate::testkit::discs::guarded_feature();
    d.menus[0].cells = vec![
        FxCell { first: 0, last: 3, dur: 5.0, ..Default::default() },
        FxCell { first: 4, last: 7, dur: 10.0, still: 0xff, ..Default::default() },
    ];
    let t = d.write_folder().unwrap();
    let vob = t.path().join("VIDEO_TS/VIDEO_TS.VOB");
    let mut dsi = vec![0u8; 0x3fa];
    dsi[8..12].copy_from_slice(&3u32.to_be_bytes());
    write_at(&vob, 0, &nav_sector(&button_pci(&[]), &dsi));
    write_at(&vob, 4 * 2048, &nav_sector(&button_pci(&[jump_tt(2)]), &dsi));

    let mut s = open_folder(t.path(), Prefs::default());
    let p = s.start(&Start::Disc);
    assert_eq!(p.kind, "menu", "{p:?}");
    let next = s.upcoming().expect("the menu's own cell");
    assert_eq!(s.upcoming(), Some(next.clone()));
    assert_eq!(s.current().serial, p.serial, "asking changes nothing");
    let q = s.do_action(act("ended"));
    assert_eq!((q.kind.as_str(), q.media.as_ref()), ("menu", Some(&next)));
    assert_eq!(s.upcoming(), None, "it waits for the viewer");

    // The next cell's packs are scrambled: it isn't told, so no stream of it is asked for.
    let mut s = open_folder(t.path(), Prefs::default());
    s.start(&Start::Disc);
    write_at(&vob, 5 * 2048, &scrambled_pack());
    assert_eq!(s.upcoming(), None);
}

fn decode_png(b: &[u8]) -> (u32, u32, usize) {
    let mut r = png::Decoder::new(std::io::Cursor::new(b)).read_info().unwrap();
    let mut buf = vec![0u8; r.output_buffer_size().unwrap()];
    let info = r.next_frame(&mut buf).unwrap();
    let opaque = buf[..info.buffer_size()].as_chunks::<4>().0.iter().filter(|p| p[3] != 0).count();
    (info.width, info.height, opaque)
}

#[test]
fn remote_keys_move_and_press() {
    let t = menu_folder();
    let mut s = open_folder(t.path(), Prefs::default());
    let p = s.start(&Start::Disc);
    let m = p.menu.clone().unwrap();
    assert!(p.kind == "menu" && m.buttons.len() == 2 && m.selected == 1, "{p:?}");
    let sel = |p: &Presentation| p.menu.as_ref().map_or(0, |m| m.selected);
    // Arrows follow the buttons' links; a key with no link stays.
    assert_eq!(sel(&s.do_action(key("down"))), 2);
    assert_eq!(sel(&s.do_action(key("down"))), 2);
    assert_eq!(sel(&s.do_action(key("left"))), 2);
    assert_eq!(sel(&s.do_action(key("right"))), 2);
    assert_eq!(sel(&s.do_action(key("up"))), 1);
    assert_eq!(sel(&s.do_action(key("nonsense"))), 1);
    // The tap on a 1920 by 1080 frame lands on a button of the 720 by 480 menu; a miss does nothing.
    let miss = s.do_action(Action { kind: "pointer".into(), x: 1800, y: 1000, ..Default::default() });
    assert_eq!(miss.kind, "menu");
    let tap = s.do_action(Action { kind: "pointer".into(), x: 12 * 1920 / 720, y: 43 * 1080 / 480, ..Default::default() });
    assert!(tap.kind == "title" && tap.title.unwrap().ttn == 1, "a tap on button 2 plays title 1");
    // Enter, ok and select all press the selected button: each from a fresh menu.
    for k in ["enter", "ok", "select"] {
        let mut s = open_folder(t.path(), Prefs::default());
        s.start(&Start::Disc);
        let r = s.do_action(key(k));
        assert!(r.kind == "title" && r.title.unwrap().ttn == 2, "{k} presses button 1");
    }
    // In a title: the menu keys call the disc's menus, resume and return come back.
    let mut s = open_folder(t.path(), Prefs::default());
    assert_eq!(s.start(&title(2, 1)).kind, "title");
    for k in ["menu", "root", "title"] {
        let r = s.do_action(Action { kind: "key".into(), key: k.into(), position_sec: 100.0, ..Default::default() });
        assert!(r.kind == "menu" && r.menu.is_some(), "{k} shows a menu: {r:?}");
        let back = s.do_action(key("resume"));
        assert_eq!(back.kind, "title", "resume after {k}");
    }
    let r = s.do_action(key("title"));
    assert_eq!(r.kind, "menu");
    assert_eq!(s.do_action(key("return")).kind, "title", "return from the menu goes back to the film");
    // Chapter keys stay in the film.
    let n = s.do_action(key("next"));
    assert_eq!(n.kind, "title");
    assert_eq!(s.do_action(key("prev")).kind, "title");
    assert_eq!(s.do_action(Action { kind: "chapter".into(), chapter: 1, ..Default::default() }).kind, "title");
    // The menus by kind.
    let r = s.do_action(Action { kind: "menu".into(), menu: "title".into(), ..Default::default() });
    assert_eq!(r.kind, "menu");
    let r = s.start(&Start::Menu { menu: "title".into(), vts: 0 });
    assert!(r.kind == "menu" && r.menu.is_some(), "{r:?}");
}

#[test]
fn overlays_and_highlight_pictures() {
    let t = menu_folder();
    let mut s = open_folder(t.path(), Prefs::default());
    let p = s.start(&Start::Disc);
    let m = p.menu.unwrap();
    assert!(m.has_overlay && m.has_highlights, "{m:?}");
    assert!(m.buttons[0].lit && !m.buttons[1].lit, "{:?}", m.buttons);
    let overlay = s.art(m.art, "overlay", 0, 0, None).expect("an overlay");
    let (w, h, opaque) = decode_png(&overlay);
    let wide = m.aspect == "16:9";
    assert_eq!((w, h), crate::scale::display_size(m.width, m.height, wide), "square pixels at the menu's own lines");
    assert!(opaque > 0, "the overlay draws something");
    let one = decode_png(&s.art(m.art, "highlight", 1, 0, None).expect("button 1's highlight"));
    assert!(one.2 > 0 && (one.0, one.1) == (w, h), "{one:?}");
    // Asked for a 1080p screen: the menu's aspect fitted inside it, and more drawn.
    let big = decode_png(&s.art_at(m.art, "overlay", 0, Some((1920, 1080))).expect("a large overlay"));
    assert_eq!((big.0, big.1), crate::scale::output_size(m.width, m.height, wide, Some((1920, 1080))));
    assert!(big.2 >= opaque * 2, "{big:?} against {opaque}");
    let lit = decode_png(&s.art_at(m.art, "highlight", 1, Some((1920, 1080))).expect("a large highlight"));
    assert!((lit.0, lit.1) == (big.0, big.1) && lit.2 >= one.2 * 2, "{lit:?}");
    assert_eq!(s.art_at(m.art, "overlay", 0, Some((1920, 1080))), s.art_at(m.art, "overlay", 0, Some((1920, 1080))), "kept");
    // The routes ask through the session's `art` with the size the viewer gives (`?w=&h=`).
    assert_eq!(s.art(m.art, "overlay", 0, 0, Some((1920, 1080))), s.art_at(m.art, "overlay", 0, Some((1920, 1080))));
    let two = decode_png(&s.art(m.art, "highlight", 2, 0, None).expect("button 2's highlight"));
    assert_eq!(two.2, 0, "button 2 is drawn on nothing");
    assert!(s.art(m.art, "highlight", 9, 0, None).is_none());
    assert!(s.art(m.art, "effect", 1, 0, None).is_none());
    assert!(s.art(m.art + 100, "overlay", 0, 0, None).is_none());
    assert!(s.sound(0).is_none());
    // Pressing the button to a title drops the menu's art with it only much later: it stays now.
    assert!(s.art(m.art, "overlay", 0, 0, None).is_some());
}

// ---------------------------------------------------------------------------------------------
// Sub-pictures: colours, timing and movement (BIM-206), a window by time
// ---------------------------------------------------------------------------------------------

#[test]
fn subtitles_change_colour_and_move() {
    let d = crate::testkit::discs::simple_movie();
    let t = d.write_folder().unwrap();
    let o = Opened::open(t.path()).unwrap();
    let main = o.disc.main_title().unwrap();
    let (c0, c1) = (&main.cells[0].cell, &main.cells[1].cell);
    // Shown at once, then recoloured and moved at 1.14 s, stopped at 2.28 s.
    let unit = spu_unit(
        &spu_pix(),
        &[
            [&[0u8, 0][..], &spu_setup(&[0x01, 0xff])].concat(),
            vec![0, 100, 0x03, 0x00, 0x20, 0x05, 0x00, 0xb0, 0x0e, 0x01, 0x40, 0x15, 0xff],
            vec![0, 200, 0x02, 0xff],
        ],
    );
    let vob = t.path().join("VIDEO_TS/VTS_01_1.VOB");
    write_at(&vob, u64::from(c0.first_sector + 1) * 2048, &spu_pack(10 * 90000, &unit));
    // A second one in the second cell, to be left out of a window that doesn't reach it.
    write_at(&vob, u64::from(c1.first_sector + 1) * 2048, &spu_pack(5 * 90000, &unit));
    drop(o);
    let mut s = open_folder(t.path(), Prefs { wide: true, ..Default::default() });
    let p = s.start(&title(1, 1));
    let tv = p.title.unwrap();
    assert!(tv.palette.len() == 16, "{tv:?}");
    assert!(tv.palette.iter().all(|c| c.len() == 6 && c.bytes().all(|b| b.is_ascii_hexdigit())));
    let evs = s.subtitles(1, 0, 0.0, 60.0).unwrap();
    assert_eq!(evs.len(), 2, "{evs:?}");
    let sec = 1024.0 / 90000.0;
    assert!(near(evs[0].start - 10.0, 0.0) && (evs[0].end - (10.0 + 100.0 * sec)).abs() < 0.01, "{:?}", evs[0]);
    assert!((evs[1].start - (10.0 + 100.0 * sec)).abs() < 0.01 && (evs[1].end - (10.0 + 200.0 * sec)).abs() < 0.01, "{:?}", evs[1]);
    // Each event covers its picture with two pixels of clear space around it, on the video's grid.
    assert_eq!((evs[0].x, evs[1].x), (8, 9), "the picture moved");
    assert!(evs[0].forced == evs[1].forced);
    let wide = tv.aspect == "16:9";
    // The picture's size in output pixels: its edges where the frame's scale puts them.
    let span = |a: i64, b: i64, frame: i64, out: u32| {
        let at = |v: i64| (v as f64 * f64::from(out) / frame as f64).round() as u32;
        at(b) - at(a)
    };
    for e in &evs {
        assert_eq!((e.y, e.w, e.h), (18, 8, 6));
        let png = decode_png(&s.sub_pic(&e.pic).expect("a picture"));
        let out = crate::scale::output_size(tv.frame_w, tv.frame_h, wide, None);
        assert_eq!((png.0, png.1), (span(e.x, e.x + e.w, tv.frame_w, out.0), span(e.y, e.y + e.h, tv.frame_h, out.1)));
        assert!(png.2 >= 6, "{png:?}");
        assert!(s.sub_pic(&format!("{}.png", e.pic)).is_some());
        // Asked for a 1080p screen, through the key as the routes pass it.
        let big = decode_png(&s.sub_pic(&format!("{}@1920x1080.png", e.pic)).expect("a large picture"));
        let out = crate::scale::output_size(tv.frame_w, tv.frame_h, wide, Some((1920, 1080)));
        assert_eq!((big.0, big.1), (span(e.x, e.x + e.w, tv.frame_w, out.0), span(e.y, e.y + e.h, tv.frame_h, out.1)));
        assert!(big.2 >= png.2 * 2, "{big:?} against {png:?}");
    }
    assert!(s.sub_pic(&format!("{}@0x0", evs[0].pic)) == s.sub_pic(&evs[0].pic), "a size of nothing is the default");
    // A window by time: later than the first cell's events, earlier than the second cell's.
    assert!(s.subtitles(1, 0, 20.0, 30.0).unwrap().is_empty());
    assert!(s.subtitles(1, 40, 0.0, 10.0).is_err() && s.subtitles(77, 0, 0.0, 10.0).is_err());
    assert!(s.sub_pic("no-such-picture").is_none());
    // The viewer's choices: on, off, and forced pictures shown whichever stream is off.
    let on = s.do_action(Action { kind: "subtitle".into(), stream: 1, on: true, ..Default::default() });
    let tv = on.title.unwrap();
    assert!(tv.sub_n == 1 && tv.forced_stream == 1, "{tv:?}");
    let off = s.do_action(Action { kind: "subtitle".into(), stream: 1, on: false, ..Default::default() });
    let tv = off.title.unwrap();
    assert!(tv.sub_n == -1 && tv.forced_stream == 1, "forced pictures still come: {tv:?}");
    assert_eq!(off.serial, on.serial, "no new stream");
}

/// Go's `TestRealDiscSubtitles`: the first subtitle events of a real, unencrypted image, skipped
/// without one. Set `WMS_TEST_ISO` to its path.
#[test]
fn real_disc_subtitles() {
    let Some(p) = std::env::var_os("WMS_TEST_ISO") else {
        eprintln!("set WMS_TEST_ISO to an unencrypted DVD image");
        return;
    };
    let fs = witty_disc_fs::open_path(Path::new(&p)).unwrap();
    let mut s = open_session(fs, false, Prefs { wide: true, ..Default::default() }).unwrap();
    let main = s.opened().disc.main_title().unwrap();
    let evs = s.subtitles(main.number, 0, 0.0, 600.0).unwrap();
    if evs.is_empty() {
        eprintln!("no subtitles in the first ten minutes");
        return;
    }
    for ev in &evs {
        assert!(s.sub_pic(&ev.pic).is_some_and(|b| !b.is_empty()) && ev.end > ev.start, "event {ev:?}: picture {:?} missing", ev.pic);
    }
    eprintln!("{} subtitle events in the first ten minutes of title {}", evs.len(), main.number);
}
