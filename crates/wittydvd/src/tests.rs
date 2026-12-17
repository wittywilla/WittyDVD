// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The module's routes and store with a stand-in for the host that answers as the Host API does, and a
//! stand-in for the engine. The Go tests of 0.9 each have their twin here (docs/port-notes/module.md).

use crate::{
    disckey::{self, Cache},
    engine_glue::{Engine, Rows, Want},
    host::{Server, Who},
    model::*,
    prefs::Prefs,
    reader::{Fetch, Reader, open_with},
    routes::{self, ChooseBody, RankBody},
    sources, store,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io,
    sync::{Arc, Mutex},
};
use witty::{
    Problem,
    host::{Item, ItemFile},
    module::{SourceAnswer, SourceRequest},
};
use witty_disc_fs::{DiscFs, Image};

/// The host: item 7 is a DVD that persons 1 (an administrator) and 2 may see and person 3 may not; item 8 is
/// another module's disc.
#[derive(Default)]
struct Fake {
    who: Option<Who>,
    store: Mutex<BTreeMap<String, Value>>,
}

impl Fake {
    fn as_person(id: i64, admin: bool) -> Self {
        Self { who: Some(Who { id, admin }), ..Default::default() }
    }
}

impl Server for Fake {
    fn who(&self) -> Option<Who> {
        self.who
    }
    async fn item(&self, id: &str) -> Result<Item, Problem> {
        let kind = match id {
            "7" => "dvd-iso",
            "8" => "bluray-iso",
            _ => return Err(Problem::new(404, "WM4001", "No such item", id)),
        };
        if self.who.is_some_and(|w| w.id == 3) {
            return Err(Problem::new(404, "WM4001", "No such item", id));
        }
        Ok(Item { id: id.into(), kind: kind.into(), title: "Film".into(), ..Default::default() })
    }
    async fn stored(&self, key: &str) -> Result<Option<Value>, Problem> {
        Ok(self.store.lock().unwrap().get(key).cloned())
    }
    async fn store(&self, key: &str, value: Value) -> Result<(), Problem> {
        self.store.lock().unwrap().insert(key.into(), value);
        Ok(())
    }
    async fn forget(&self, key: &str) -> Result<(), Problem> {
        self.store.lock().unwrap().remove(key);
        Ok(())
    }
    async fn keys(&self, prefix: &str) -> Result<Vec<String>, Problem> {
        Ok(self.store.lock().unwrap().keys().filter(|k| k.starts_with(prefix)).cloned().collect())
    }
}

fn title(ttn: i64, secs: f64, chapters: &[(i64, f64)]) -> Title {
    Title {
        ttn,
        duration_sec: secs,
        chapters: chapters.iter().map(|&(n, start)| Chapter { n, start, label: String::new() }).collect(),
        ..Default::default()
    }
}

/// An engine that knows one disc, 7.
struct Fixed;

impl Fixed {
    fn info(want: Want) -> DiscInfo {
        DiscInfo {
            kind: "dvd".into(),
            engine_main: 2,
            rank: Some(Rank {
                main: 2,
                confidence: 0.9,
                level: "high".into(),
                why: "Title 2 is the film.".into(),
                decoys: 3,
                candidates: vec![
                    Candidate { ttn: 2, duration_sec: 5400.0, class: "main".into(), chapters: 12 },
                    Candidate { ttn: 1, duration_sec: 300.0, class: "extra".into(), chapters: 0 },
                ],
                ..Default::default()
            }),
            page: want.page.then(|| Page {
                main: Some(title(2, 5400.0, &[(1, 0.0), (2, 600.0)])),
                extras: vec![title(1, 300.0, &[])],
                menus: vec![Menu { kind: "root".into(), vts: 1, label: "Main menu".into() }],
                hidden: 3,
            }),
            ..Default::default()
        }
    }
}

impl Engine for Fixed {
    async fn disc(&self, _: &Item, want: Want) -> Result<DiscInfo, Problem> {
        Ok(Self::info(want))
    }
    async fn rank_again(&self, _: &Item) -> Result<DiscInfo, Problem> {
        Ok(Self::info(Want::default()))
    }
    fn rows(&self, r: &Rows<'_>) -> Result<SourceAnswer, Problem> {
        let mut row = BTreeMap::new();
        row.insert("title".to_owned(), json!(r.source));
        Ok(SourceAnswer { items: vec![row], ..Default::default() })
    }
}

/// An engine that isn't there yet, as the real one is for now.
struct Absent;

impl Engine for Absent {
    async fn disc(&self, _: &Item, _: Want) -> Result<DiscInfo, Problem> {
        Err(Problem::new(501, "WD0501", "not wired", ""))
    }
    async fn rank_again(&self, _: &Item) -> Result<DiscInfo, Problem> {
        Err(Problem::new(501, "WD0501", "not wired", ""))
    }
    fn rows(&self, _: &Rows<'_>) -> Result<SourceAnswer, Problem> {
        Err(Problem::new(501, "WD0501", "not wired", ""))
    }
}

fn names(titles: &[(&str, &str)], chapters: &[(&str, &str, &str)]) -> Labels {
    let mut l = Labels::default();
    for (k, v) in titles {
        l.titles.insert((*k).into(), (*v).into());
    }
    for (t, k, v) in chapters {
        l.chapters.entry((*t).into()).or_default().insert((*k).into(), (*v).into());
    }
    l
}

// TestLabelsClean
#[tokio::test]
async fn labels_clean() {
    let l = names(&[("1", " a "), ("x", "b"), ("2", &"é".repeat(300))], &[("1", "1", ""), ("1", "2", "c"), ("y", "1", "d")]).clean();
    assert_eq!(l.titles.len(), 2);
    assert_eq!(l.titles["1"], "a");
    assert_eq!(l.titles["2"].chars().count(), MAX_LABEL);
    assert_eq!(l.chapters.len(), 1);
    assert_eq!(l.chapters["1"]["2"], "c");
    let s = Fake::default();
    store::set_labels(&s, "7", &l).await.unwrap();
    let got = store::labels(&s, "7").await.unwrap();
    assert_eq!(got.titles["1"], "a");
    assert_eq!(got.chapters["1"]["2"], "c");
    let none = store::labels(&s, "8").await.unwrap();
    assert!(none.titles.is_empty() && none.chapters.is_empty());
    // Empty names remove: nothing is kept for a disc with none.
    store::set_labels(&s, "7", &names(&[("1", " ")], &[])).await.unwrap();
    assert!(s.store.lock().unwrap().is_empty());
}

// TestPageWithItsNames
#[tokio::test]
async fn page_with_its_names() {
    let admin = Fake::as_person(1, true);
    let viewer = Fake::as_person(2, false);
    let outsider = Fake::as_person(3, false);
    let body = names(&[("1", "  Making of "), ("x", "no")], &[("2", "2", "The dragon"), ("2", "1", "")]);
    assert_eq!(routes::do_labels(&viewer, "7", body.clone()).await.unwrap_err().status, 403, "a viewer named a title");
    let mut hidden = Fake::as_person(3, true);
    hidden.store = Mutex::default();
    assert_eq!(routes::do_labels(&hidden, "7", body.clone()).await.unwrap_err().status, 404, "a disc the person can't see");
    assert_eq!(routes::do_labels(&admin, "8", body.clone()).await.unwrap_err().status, 404, "another module's disc");
    routes::do_labels(&admin, "7", body).await.unwrap();
    // The names are the module's own, so every viewer's page has them.
    viewer.store.lock().unwrap().extend(admin.store.lock().unwrap().clone());
    let page = routes::do_page(&viewer, &Fixed, "7").await.unwrap().0;
    assert_eq!(page["main"]["ttn"], 2);
    assert_eq!(page["main"]["chapters"][1]["label"], "The dragon");
    assert_eq!(page["extras"][0]["label"], "Making of");
    assert_eq!(page["hidden"], 3);
    assert_eq!(page["rank"]["why"], "Title 2 is the film.");
    assert_eq!(page["menus"][0]["kind"], "root");
    assert_eq!(routes::do_page(&outsider, &Fixed, "7").await.unwrap_err().status, 404);
    assert_eq!(routes::do_page(&Fake::default(), &Fixed, "7").await.unwrap_err().status, 401);
}

#[tokio::test]
async fn an_encrypted_disc_is_refused_and_a_missing_engine_says_so() {
    struct Scrambled;
    impl Engine for Scrambled {
        async fn disc(&self, _: &Item, _: Want) -> Result<DiscInfo, Problem> {
            Ok(DiscInfo { scrambled: true, ..Default::default() })
        }
        async fn rank_again(&self, i: &Item) -> Result<DiscInfo, Problem> {
            self.disc(i, Want::default()).await
        }
        fn rows(&self, _: &Rows<'_>) -> Result<SourceAnswer, Problem> {
            Ok(SourceAnswer::default())
        }
    }
    let s = Fake::as_person(2, false);
    assert_eq!(routes::do_page(&s, &Scrambled, "7").await.unwrap_err().status, 403);
    assert_eq!(routes::do_page(&s, &Absent, "7").await.unwrap_err().status, 501);
    assert!(routes::do_analysis(&s, &Scrambled, "7").await.unwrap().0.protected);
}

// TestAnalysisAndChoice
#[tokio::test]
async fn analysis_and_choice() {
    let admin = Fake::as_person(1, true);
    let viewer = Fake::as_person(2, false);
    let v = routes::do_analysis(&viewer, &Fixed, "7").await.unwrap().0;
    assert!(v.ranked && v.main == 2 && !v.can_choose && v.kind == "dvd");
    assert_eq!(routes::do_choose(&viewer, &Fixed, "7", ChooseBody { ttn: Some(1) }).await.unwrap_err().status, 403, "a viewer chose");
    let v = routes::do_choose(&admin, &Fixed, "7", ChooseBody { ttn: Some(1) }).await.unwrap().0;
    assert!(v.main == 1 && v.chosen_by == "admin" && v.can_choose);
    assert_eq!(v.chosen, Some(Choice { ttn: 1, by: 1 }));
    // A viewer reads the choice but isn't told who chose.
    admin.store.lock().unwrap().clone().into_iter().for_each(|(k, val)| {
        viewer.store.lock().unwrap().insert(k, val);
    });
    let seen = routes::do_analysis(&viewer, &Fixed, "7").await.unwrap().0;
    assert_eq!((seen.main, seen.chosen_by.as_str()), (1, ""));
    // The page's film follows the choice.
    let page = routes::do_page(&viewer, &Fixed, "7").await.unwrap().0;
    assert_eq!(page["main"]["ttn"], 1);
    assert_eq!(page["extras"][0]["ttn"], 2);
    assert_eq!(page["rank"]["chosen"], 1);
    let v = routes::do_clear_choice(&admin, &Fixed, "7").await.unwrap().0;
    assert!(v.main == 2 && v.chosen.is_none());
    assert_eq!(serde_json::to_value(&v).unwrap()["chosen"], Value::Null);
    routes::do_rank(&admin, &Fixed, "7", RankBody::default()).await.unwrap();
    assert_eq!(routes::do_rank(&viewer, &Fixed, "7", RankBody::default()).await.unwrap_err().status, 403);
    // No such title, or none said.
    assert_eq!(routes::do_choose(&admin, &Fixed, "7", ChooseBody { ttn: Some(9) }).await.unwrap_err().status, 400);
    assert_eq!(routes::do_choose(&admin, &Fixed, "7", ChooseBody { ttn: Some(-1) }).await.unwrap_err().status, 400);
    assert_eq!(routes::do_choose(&admin, &Fixed, "7", ChooseBody { ttn: None }).await.unwrap_err().status, 400);
    // A Blu-ray is another module's.
    assert_eq!(routes::do_analysis(&viewer, &Fixed, "8").await.unwrap_err().status, 404);
    // Without the engine the choice is kept, and the answer says why it can't be more.
    assert_eq!(routes::do_choose(&admin, &Absent, "7", ChooseBody { ttn: Some(4) }).await.unwrap_err().status, 501);
    assert_eq!(store::choice(&admin, "7").await.unwrap(), Some(Choice { ttn: 4, by: 1 }));
}

#[tokio::test]
async fn bodies_are_limited() {
    let big = vec![b' '; 10].into_iter().chain(b"{}".iter().copied()).collect::<Vec<u8>>();
    let r = routes::read_json::<RankBody>(axum::body::Body::from(big.clone()), 8, "x").await;
    assert_eq!(r.unwrap_err().status, 413);
    assert!(routes::read_json::<RankBody>(axum::body::Body::from(big), 64, "x").await.unwrap().is_some());
    assert!(routes::read_json::<RankBody>(axum::body::Body::empty(), 8, "x").await.unwrap().is_none());
    assert_eq!(routes::read_json::<ChooseBody>(axum::body::Body::from("nope"), 64, "x").await.unwrap_err().status, 400);
    assert!(!store::valid_id("a/b") && !store::valid_id("") && store::valid_id("7"));
}

#[tokio::test]
async fn sources_answer_for_dvds_the_person_may_see() {
    let ask = |item: &str| SourceRequest { params: BTreeMap::from([("item".into(), json!(item))]), ..Default::default() };
    let viewer = Fake::as_person(2, false);
    let rows = sources::answer(&viewer, &Fixed, "wittydvd.why", &ask("7")).await.unwrap();
    assert_eq!(rows.items.len(), 1);
    for nothing in [
        sources::answer(&Fake::as_person(3, false), &Fixed, "wittydvd.why", &ask("7")).await.unwrap(),
        sources::answer(&viewer, &Fixed, "wittydvd.why", &ask("8")).await.unwrap(),
        sources::answer(&viewer, &Fixed, "wittydvd.why", &ask("no/such")).await.unwrap(),
        sources::answer(&viewer, &Fixed, "wittydvd.why", &SourceRequest::default()).await.unwrap(),
        sources::answer(&Fake::default(), &Fixed, "wittydvd.why", &ask("7")).await.unwrap(),
    ] {
        assert!(nothing.items.is_empty());
    }
    assert_eq!(sources::answer(&viewer, &Absent, "wittydvd.why", &ask("7")).await.unwrap_err().status, 501);
}

// TestDual: what the module keeps goes with it only when its data is not kept.
#[tokio::test]
async fn data_goes_with_the_module_only_when_not_kept() {
    let s = Fake::as_person(1, true);
    store::set_labels(&s, "7", &names(&[("1", "a")], &[])).await.unwrap();
    store::set_choice(&s, "7", &Choice { ttn: 2, by: 1 }).await.unwrap();
    store::set_labels(&s, "9", &names(&[("1", "b")], &[])).await.unwrap();
    s.store.lock().unwrap().insert("other/x".into(), json!(1));
    store::forget_item(&s, "7").await.unwrap();
    assert_eq!(s.store.lock().unwrap().len(), 2, "an item that went took its names and choice");
    store::forget_all(&s).await.unwrap();
    assert_eq!(s.store.lock().unwrap().keys().collect::<Vec<_>>(), ["other/x"], "uninstalling removes the module's names and choices");
}

// TestKeyFollowsTheDisc
#[test]
fn key_follows_the_disc() {
    let dir = tempfile::tempdir().unwrap();
    let img = dir.path().join("disc.iso");
    std::fs::write(&img, "one").unwrap();
    let a = disckey::of(&img, "v1").expect("an image that is there has a key");
    assert_eq!(disckey::of(&img, "v1").unwrap(), a, "the same disc has two keys");
    assert_ne!(disckey::of(&img, "v2").unwrap(), a, "another module version shares the key");
    std::fs::write(&img, "longer").unwrap();
    assert_ne!(disckey::of(&img, "v1").unwrap(), a, "a disc that changed size kept its key");
    assert!(disckey::of(&dir.path().join("gone.iso"), "").is_none(), "a disc that isn't there has a key");

    // A folder: replacing its index changes the key though the folder's own time doesn't.
    let ts = dir.path().join("film").join("VIDEO_TS");
    std::fs::create_dir_all(&ts).unwrap();
    let ifo = ts.join("VIDEO_TS.IFO");
    std::fs::write(&ifo, "index").unwrap();
    let f1 = disckey::of(&dir.path().join("film"), "").unwrap();
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(3600);
    std::fs::File::options().write(true).open(&ifo).unwrap().set_modified(later).unwrap();
    assert_ne!(disckey::of(&dir.path().join("film"), "").unwrap(), f1, "a folder whose index changed kept its key");
    // An item's files are told apart by what they are.
    let k = disckey::of_item("7", &[(0, "a.iso", 10)], "t", "v1");
    assert_ne!(k, disckey::of_item("7", &[(0, "a.iso", 11)], "t", "v1"));
    assert_eq!(k, disckey::of_item("7", &[(0, "a.iso", 10)], "t", "v1"));
}

// TestCacheIsBounded
#[test]
fn cache_is_bounded() {
    let c = Cache::new(3);
    for i in 0..10 {
        c.put(&i.to_string(), i);
    }
    assert_eq!(c.len(), 3);
    assert!(c.get("6").is_none(), "the oldest wasn't forgotten");
    assert_eq!(c.get("9"), Some(9));
    c.put("9", 90);
    assert_eq!((c.get("9"), c.len()), (Some(90), 3), "putting again didn't replace");
    c.clear();
    assert!(c.is_empty());
}

/// A file made of bytes in memory, which counts what is asked of it.
struct Mem(Vec<u8>, Arc<Mutex<Vec<(u64, usize)>>>);

impl Fetch for Mem {
    fn fetch(&self, offset: u64, length: usize) -> io::Result<Vec<u8>> {
        self.1.lock().unwrap().push((offset, length));
        let from = (offset as usize).min(self.0.len());
        Ok(self.0[from..(from + length).min(self.0.len())].to_vec())
    }
}

#[test]
fn the_reader_reads_by_range() {
    let data: Vec<u8> = (0..=255u8).cycle().take(3_000_000).collect();
    let asked = Arc::new(Mutex::new(vec![]));
    let r = Reader::new(Mem(data.clone(), asked.clone()), data.len() as u64);
    let mut buf = vec![0u8; 2_500_000];
    assert_eq!(r.read_at(&mut buf, 1000).unwrap(), 2_500_000);
    assert_eq!(buf[..], data[1000..2_501_000]);
    assert!(asked.lock().unwrap().iter().all(|&(_, l)| l <= crate::reader::MAX_PIECE), "a request asked for too much");
    // Past the end gives what is left, then nothing.
    let mut tail = [0u8; 64];
    assert_eq!(r.read_at(&mut tail, 2_999_990).unwrap(), 10);
    assert_eq!(r.read_at(&mut tail, 3_000_000).unwrap(), 0);
    assert!(r.read_at(&mut tail, -1).is_err());
}

#[test]
fn an_items_files_are_a_disc() {
    let file = |index, name: &str, size| ItemFile { index, name: name.into(), size, mime: None };
    let item = |files| Item { id: "7".into(), title: "Film".into(), files, ..Default::default() };
    let make = |_: i64, size: u64| -> Arc<dyn Image> { Arc::new(Reader::new(Mem(vec![7; size as usize], Arc::default()), size)) };
    // A folder: the item's own folder name is taken off, and files are found ignoring case.
    let d = open_with(&item(vec![file(0, "Film/VIDEO_TS/VIDEO_TS.IFO", 4), file(1, "Film/VIDEO_TS/VTS_01_1.VOB", 8)]), make).unwrap();
    assert_eq!(d.label(), "Film");
    assert!(d.find("video_ts/video_ts.ifo").is_some() && !d.is_image());
    assert_eq!(d.read_file("VIDEO_TS/VIDEO_TS.IFO", 100).unwrap(), vec![7; 4]);
    assert!(d.read_file("VIDEO_TS/VTS_01_1.VOB", 4).is_err(), "a file over the limit was read");
    // One image file is an image.
    let d = open_with(&item(vec![file(0, "film.iso", 4096)]), make);
    assert!(d.is_err() || d.as_ref().is_ok_and(|d| d.is_image()), "the image's bytes aren't a disc, but it was tried as one");
    assert!(open_with(&item(vec![]), make).is_err());
}

#[test]
fn settings_are_read_in_range() {
    let v = |pairs: &[(&str, Value)]| pairs.iter().map(|(k, v)| ((*k).to_owned(), v.clone())).collect::<BTreeMap<_, _>>();
    assert_eq!(Prefs::from_values(&BTreeMap::new()), Prefs::default());
    let p = Prefs::from_values(&v(&[
        ("dvdRegion", json!(2)),
        ("dvdParental", json!(9)),
        ("discCountry", json!("de")),
        ("menuLanguage", json!("")),
        ("audioLanguage", json!(" fr ")),
        ("lowPower", json!(true)),
    ]));
    assert_eq!((p.region, p.parental, p.country.as_str()), (2, 0, "DE"));
    assert_eq!((p.menu_language.as_str(), p.audio_language.as_str(), p.low_power), ("", "fr", true));
    assert_eq!(Prefs::from_values(&v(&[("discCountry", json!("Deutschland"))])).country, "");
}

fn file(name: &str) -> Value {
    serde_json::from_str(&std::fs::read_to_string(format!("{}/../../{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()).unwrap()
}

#[test]
fn the_manifest_matches_the_program() {
    let m = file("witty.json");
    assert_eq!(m["id"], "wittydvd");
    assert_eq!(m["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(m["build"]["main"]["main"], env!("CARGO_PKG_NAME"));
    assert!(m["permissions"].as_array().unwrap().iter().all(|p| !p["why"].as_str().unwrap_or("").is_empty()));
    let caps: Vec<_> = m["permissions"].as_array().unwrap().iter().map(|p| p["capability"].as_str().unwrap()).collect();
    for c in ["media.read", "transcode", "store", "library.read"] {
        assert!(caps.contains(&c), "{c} isn't asked for");
    }
    // Every operation of api.json has its auth, and what changes things is for administrators.
    let api = file("api.json");
    let mut seen = vec![];
    for (path, ops) in api["paths"].as_object().unwrap() {
        for (method, op) in ops.as_object().unwrap() {
            let want = if method == "get" { "user" } else { "admin" };
            if path.contains("/sessions") {
                continue;
            }
            assert_eq!(op["x-witty-auth"], want, "{method} {path}");
            seen.push(format!("{method} {path}"));
        }
    }
    seen.sort();
    assert_eq!(
        seen,
        [
            "delete /discs/{item}/choice",
            "get /discs/{item}",
            "get /discs/{item}/analysis",
            "post /discs/{item}/analysis",
            "put /discs/{item}/choice",
            "put /discs/{item}/labels"
        ]
    );
    // The settings are the ones the program reads.
    let settings = file("settings.json");
    let mut keys: Vec<_> = settings["properties"].as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(
        keys,
        ["audioLanguage", "dvdParental", "dvdRegion", "discCountry", "lowPower", "menuLanguage", "subtitleLanguage"]
            .map(String::from)
            .iter()
            .cloned()
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>()
    );
    // Every source has a source in the screens file.
    let screens = file("screens.json");
    let declared: Vec<_> = screens["sources"].as_array().unwrap().iter().map(|s| s["type"].as_str().unwrap().to_owned()).collect();
    for n in sources::NAMES {
        assert!(declared.iter().any(|d| d == n), "{n} isn't declared in screens.json");
    }
}
