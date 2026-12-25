// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The module's routes and store with a stand-in for the host that answers as the Host API does, and a
//! stand-in for the engine. The Go tests of 0.9 each have their twin here.

use crate::{
    check::{self, CheckAnswer, CheckBody, Checks},
    disckey::{self, Cache},
    engine_glue::{self, Engine, Want},
    host::{Server, Who},
    model::*,
    prefs::{Defaults, Prefs},
    reader::{Fetch, Reader, open_with},
    routes::{self, ChooseBody, RankBody},
    sections::{self, Rows},
    sources, store,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    sync::{Arc, Mutex},
};
use witty::{
    Problem,
    host::{Item, ItemFile},
    module::SourceRequest,
};
use witty_disc_fs::Image;
use witty_dvd::testkit;

/// The host: item 7 is a DVD that persons 1 (an administrator) and 2 may see and person 3 may not; item 8 is
/// another module's disc.
#[derive(Default)]
struct Fake {
    who: Option<Who>,
    store: Mutex<BTreeMap<String, Value>>,
    /// The play routes set, by item.
    routes: Mutex<BTreeMap<String, String>>,
    /// The items the host lets this module set a route on, as witty-host's `Options::identified` does.
    identified: Vec<String>,
    /// The module's settings, as an administrator set them.
    settings: Mutex<BTreeMap<String, Value>>,
}

impl Fake {
    fn as_person(id: i64, admin: bool) -> Self {
        Self { who: Some(Who { id: id.to_string(), admin }), ..Default::default() }
    }
}

impl Server for Fake {
    fn who(&self) -> Option<Who> {
        self.who.clone()
    }
    async fn set_play_route(&self, item: &str, route: &str) -> Result<(), Problem> {
        if !self.identified.iter().any(|i| i == item) {
            return Err(Problem::new(403, "WM4009", "The module doesn't hold it", item));
        }
        route_fits(route)?;
        self.routes.lock().unwrap().insert(item.into(), route.into());
        Ok(())
    }
    async fn item(&self, id: &str) -> Result<Item, Problem> {
        let kind = match id {
            "7" => "dvd-iso",
            "8" => "bluray-iso",
            _ => return Err(Problem::new(404, "WM4001", "No such item", id)),
        };
        if self.who.as_ref().is_some_and(|w| w.id == "3") {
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
    async fn settings(&self) -> Result<BTreeMap<String, Value>, Problem> {
        Ok(self.settings.lock().unwrap().clone())
    }
    async fn save_settings(&self, values: BTreeMap<String, Value>) -> Result<(), Problem> {
        // As putSettings: a person who isn't an administrator is refused.
        if self.who.as_ref().is_some_and(|w| !w.admin) {
            return Err(Problem::new(403, "WM2007", "This account may not do that", "putSettings"));
        }
        self.settings.lock().unwrap().extend(values);
        Ok(())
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
        let kit = PageKit {
            titles: vec![title(2, 5400.0, &[(1, 0.0), (2, 600.0)]), title(1, 300.0, &[])],
            listed: vec![1],
            vts: BTreeMap::from([(1, 1), (2, 1)]),
            menus: BTreeMap::from([(1, vec![Menu { kind: "root".into(), vts: 1, label: "Main menu".into() }])]),
            title_menu: None,
            engine_main: 2,
            hidden: 3,
        };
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
            page: want.page.then(|| kit.page(2)),
            kit: Some(Arc::new(kit)),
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
    async fn guide(&self, _: &Item) -> Result<witty_dvd::player::Guide, Problem> {
        Ok(witty_dvd::player::Guide::default())
    }
}

/// An engine that can't read the disc.
struct Absent;

impl Engine for Absent {
    async fn disc(&self, _: &Item, _: Want) -> Result<DiscInfo, Problem> {
        Err(Problem::new(422, "WD0422", "can't read", ""))
    }
    async fn rank_again(&self, _: &Item) -> Result<DiscInfo, Problem> {
        Err(Problem::new(422, "WD0422", "can't read", ""))
    }
    async fn guide(&self, _: &Item) -> Result<witty_dvd::player::Guide, Problem> {
        Err(Problem::new(422, "WD0422", "can't read", ""))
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

/// Keeps a disc's names as WittyDisc's "Name titles and scenes" dialog does.
fn put_names(s: &Fake, item: &str, l: &Labels) {
    s.store.lock().unwrap().insert(witty_disc_routes::names_key(item), json!({"titles": l.titles, "chapters": l.chapters}));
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
    // Whatever is kept is cleaned again when it is read.
    put_names(&s, "7", &names(&[("1", " a "), ("x", "b")], &[("1", "2", "c"), ("y", "1", "d")]));
    let got = store::labels(&s, "7").await.unwrap();
    assert_eq!(got.titles.len(), 1);
    assert_eq!(got.titles["1"], "a");
    assert_eq!(got.chapters["1"]["2"], "c");
    let none = store::labels(&s, "8").await.unwrap();
    assert!(none.titles.is_empty() && none.chapters.is_empty());
    // Something that isn't names reads as none.
    s.store.lock().unwrap().insert(witty_disc_routes::names_key("9"), json!("x"));
    assert_eq!(store::labels(&s, "9").await.unwrap(), Labels::default());
}

// TestPageWithItsNames
#[tokio::test]
async fn page_with_its_names() {
    let admin = Fake::as_person(1, true);
    let viewer = Fake::as_person(2, false);
    let outsider = Fake::as_person(3, false);
    // Named in WittyDisc's dialog (whose save is for administrators, tested there).
    put_names(&admin, "7", &names(&[("1", "  Making of "), ("x", "no")], &[("2", "2", "The dragon"), ("2", "1", "")]));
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
async fn an_encrypted_disc_is_refused_and_an_unreadable_one_says_so() {
    struct Scrambled;
    impl Engine for Scrambled {
        async fn disc(&self, _: &Item, _: Want) -> Result<DiscInfo, Problem> {
            Ok(DiscInfo { scrambled: true, ..Default::default() })
        }
        async fn rank_again(&self, i: &Item) -> Result<DiscInfo, Problem> {
            self.disc(i, Want::default()).await
        }
        async fn guide(&self, _: &Item) -> Result<witty_dvd::player::Guide, Problem> {
            Ok(witty_dvd::player::Guide::default())
        }
    }
    let s = Fake::as_person(2, false);
    assert_eq!(routes::do_page(&s, &Scrambled, "7").await.unwrap_err().status, 403);
    assert_eq!(routes::do_page(&s, &Absent, "7").await.unwrap_err().status, 422);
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
    assert_eq!(v.chosen, Some(Choice { ttn: 1, by: "1".into() }));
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
    let _ = routes::do_rank(&admin, &Fixed, "7", RankBody::default()).await.unwrap();
    assert_eq!(routes::do_rank(&viewer, &Fixed, "7", RankBody::default()).await.unwrap_err().status, 403);
    // No such title, or none said.
    assert_eq!(routes::do_choose(&admin, &Fixed, "7", ChooseBody { ttn: Some(9) }).await.unwrap_err().status, 400);
    assert_eq!(routes::do_choose(&admin, &Fixed, "7", ChooseBody { ttn: Some(-1) }).await.unwrap_err().status, 400);
    assert_eq!(routes::do_choose(&admin, &Fixed, "7", ChooseBody { ttn: None }).await.unwrap_err().status, 400);
    // A Blu-ray is another module's.
    assert_eq!(routes::do_analysis(&viewer, &Fixed, "8").await.unwrap_err().status, 404);
    // When the engine can't read the disc the choice is kept, and the answer says why it can't be more.
    assert_eq!(routes::do_choose(&admin, &Absent, "7", ChooseBody { ttn: Some(4) }).await.unwrap_err().status, 422);
    assert_eq!(store::choice(&admin, "7").await.unwrap(), Some(Choice { ttn: 4, by: "1".into() }));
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
    assert!(rows.items.len() >= 3, "{rows:?}");
    for nothing in [
        sources::answer(&Fake::as_person(3, false), &Fixed, "wittydvd.why", &ask("7")).await.unwrap(),
        sources::answer(&viewer, &Fixed, "wittydvd.why", &ask("8")).await.unwrap(),
        sources::answer(&viewer, &Fixed, "wittydvd.why", &ask("no/such")).await.unwrap(),
        sources::answer(&viewer, &Fixed, "wittydvd.why", &SourceRequest::default()).await.unwrap(),
        sources::answer(&Fake::default(), &Fixed, "wittydvd.why", &ask("7")).await.unwrap(),
    ] {
        assert!(nothing.items.is_empty());
    }
    assert_eq!(sources::answer(&viewer, &Absent, "wittydvd.why", &ask("7")).await.unwrap_err().status, 422);
}

// TestDual: what the module keeps goes with it only when its data is not kept.
#[tokio::test]
async fn data_goes_with_the_module_only_when_not_kept() {
    let s = Fake::as_person(1, true);
    put_names(&s, "7", &names(&[("1", "a")], &[]));
    s.store.lock().unwrap().insert(witty_disc_routes::settings_key("7"), json!({"insertFx": "off"}));
    store::set_choice(&s, "7", &Choice { ttn: 2, by: "1".into() }).await.unwrap();
    put_names(&s, "9", &names(&[("1", "b")], &[]));
    s.store.lock().unwrap().insert("other/x".into(), json!(1));
    store::forget_item(&s, "7").await.unwrap();
    assert_eq!(s.store.lock().unwrap().len(), 2, "an item that went took its names, settings and choice");
    store::forget_all(&s).await.unwrap();
    assert_eq!(s.store.lock().unwrap().keys().collect::<Vec<_>>(), ["other/x"], "uninstalling removes the module's names and choices");
}

// TestKeyFollowsTheDisc
#[test]
fn key_follows_the_disc() {
    // An item's files are told apart by what they are, and the item by when the host says it changed.
    let k = disckey::of_item("7", &[(0, "a.iso", 10)], "t", "v1");
    assert_eq!(k, disckey::of_item("7", &[(0, "a.iso", 10)], "t", "v1"), "the same disc has two keys");
    assert_ne!(k, disckey::of_item("7", &[(0, "a.iso", 11)], "t", "v1"), "a disc that changed size kept its key");
    assert_ne!(k, disckey::of_item("7", &[(0, "a.iso", 10)], "t", "v2"), "another module version shares the key");
    assert_ne!(k, disckey::of_item("7", &[(0, "a.iso", 10)], "u", "v1"), "a disc that changed kept its key");
    assert_ne!(k, disckey::of_item("8", &[(0, "a.iso", 10)], "t", "v1"));
    let mut item = Item { id: "7".into(), ..Default::default() };
    item.files.push(ItemFile {
        index: 0,
        name: "VIDEO_TS/VIDEO_TS.IFO".into(),
        size: 4,
        mime: None,
        path: "VIDEO_TS/VIDEO_TS.IFO".into(),
        ..Default::default()
    });
    let a = engine_glue::key(&item);
    item.files[0].size = 5;
    assert_ne!(engine_glue::key(&item), a);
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
    c.forget("9");
    assert_eq!(c.len(), 2);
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
    let file = |index, name: &str, size| ItemFile { index, name: name.into(), size, mime: None, path: name.into(), ..Default::default() };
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
            if path.contains("/image/") {
                assert_eq!(op["x-witty-auth"], "host", "{method} {path}");
                seen.push(format!("{method} {path}"));
                continue;
            }
            // The setup step and a disc's settings are an administrator's, reading too.
            let admins = path.ends_with("/disc-setup") || path.starts_with("/dialogs/disc-settings/");
            let want = if (method == "get" && !admins) || path.ends_with("/play") { "user" } else { "admin" };
            if path.contains("/sessions") {
                continue;
            }
            assert_eq!(op["x-witty-auth"], want, "{method} {path}");
            seen.push(format!("{method} {path}"));
        }
    }
    seen.sort();
    // The image route is declared when it is switched on, and only then.
    let image = "get /discs/{item}/image/{key}".to_string();
    assert_eq!(seen.contains(&image), crate::image_route::BY_ROUTE);
    seen.retain(|s| *s != image);
    assert_eq!(
        seen,
        [
            "delete /discs/{item}/choice",
            "get /dialogs/disc-names/{item}",
            "get /dialogs/disc-settings/{item}",
            "get /dialogs/disc-setup",
            "get /discs/{item}",
            "get /discs/{item}/analysis",
            "get /discs/{item}/guide",
            "get /discs/{item}/scene/{ttn}/{n}/{v}",
            "get /discs/{item}/thumb/{ttn}/{n}",
            "post /discs/{item}/analysis",
            "post /discs/{item}/check",
            "post /discs/{item}/play",
            "put /dialogs/disc-names/{item}",
            "put /dialogs/disc-settings/{item}",
            "put /dialogs/disc-setup",
            "put /discs/{item}/choice",
        ]
    );
    // The settings are the ones the program reads.
    let settings = file("settings.json");
    let mut keys: Vec<_> = settings["properties"].as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(
        keys,
        [
            "audioLanguage",
            "dvdParental",
            "dvdRegion",
            "dvdStart",
            "discCountry",
            "insertFx",
            "lowPower",
            "menuLanguage",
            "subtitleLanguage"
        ]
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

// ---------------------------------------------------------------------------------------------
// The rows of the sections (api/sources.go), the same inputs as the 0.9 tests
// ---------------------------------------------------------------------------------------------

fn rows_of(info: &DiscInfo, labels: &Labels, choice: Option<&Choice>, who: Who, source: &str) -> Vec<Value> {
    let req = SourceRequest { params: BTreeMap::from([("item".into(), json!("7"))]), limit: Some(5000), ..Default::default() };
    let mut info = info.clone();
    if let Some(c) = choice {
        info = info.with_main(c.ttn);
    }
    if let Some(p) = info.page.as_mut() {
        labels.apply(p);
    }
    let r =
        Rows { source, item: "7", info: &info, labels, choice, who, req: &req, play_extra: "", parental: 0, pictures: &BTreeMap::new() };
    sections::answer(&r).items.into_iter().map(|m| json!(m)).collect()
}

/// The rows of one source asked with a resume point `t`.
fn rows_from(info: &DiscInfo, source: &str, t: Value) -> Vec<Value> {
    let req =
        SourceRequest { params: BTreeMap::from([("item".into(), json!("7")), ("t".into(), t)]), limit: Some(5000), ..Default::default() };
    let none = Labels::default();
    let r = Rows {
        source,
        item: "7",
        info,
        labels: &none,
        choice: None,
        who: VIEWER,
        req: &req,
        play_extra: "",
        parental: 0,
        pictures: &BTreeMap::new(),
    };
    sections::answer(&r).items.into_iter().map(|m| json!(m)).collect()
}

// DSC-026: playing goes to the module's disc player, from the resume point for the film.
#[test]
fn play_goes_to_the_disc_player() {
    let info = Fixed::info(Want { page: true });
    let none = Labels::default();
    for source in ["wittydvd.feature", "wittydvd.scenes", "wittydvd.bonus", "wittydvd.menus", "wittydvd.episodes", "wittydvd.versions"] {
        for r in rows_of(&info, &none, None, VIEWER, source) {
            match r["route"].as_str() {
                Some(route) if route.starts_with("/play/") => {
                    assert!(route.starts_with("/play/disc/wittydvd/7?"), "{source}: {r}");
                    assert_eq!(r["playRoute"], route, "{source}: {r}");
                }
                _ => assert!(r.get("playRoute").is_none(), "{source}: {r}"),
            }
        }
    }
    // The candidates in "why" play; the diagnosis rows don't.
    for source in ["wittydvd.why", "wittydvd.copy"] {
        for r in rows_of(&info, &none, None, ADMIN, source) {
            let plays = r["route"].as_str().is_some_and(|x| x.starts_with("/play/disc/wittydvd/7?"));
            assert_eq!(r.get("playRoute").is_some(), plays, "{source}: {r}");
        }
    }
    assert!(rows_of(&info, &none, None, ADMIN, "wittydvd.copy").iter().all(|r| r.get("playRoute").is_none()));
    let f = rows_from(&info, "wittydvd.feature", json!(1200));
    assert_eq!(f[0]["playRoute"], "/play/disc/wittydvd/7?mode=title&ttn=2&t=1200");
    assert_eq!(f[0]["route"], "/play/disc/wittydvd/7?mode=title");
    // The scenes keep their own start; only the film resumes.
    assert_eq!(f[1]["playRoute"], f[1]["route"]);
    assert_eq!(rows_from(&info, "wittydvd.feature", json!("90.5"))[0]["playRoute"], "/play/disc/wittydvd/7?mode=title&ttn=2&t=90");
    for none in [json!(0), json!(-5), json!("soon"), json!(null)] {
        assert_eq!(rows_from(&info, "wittydvd.feature", none)[0]["playRoute"], "/play/disc/wittydvd/7?mode=title");
    }
}

// WittyDisc's per-disc dialogs: witty.json carries their fragment for this module's kinds, and the build wrote them.
#[test]
fn the_disc_dialogs_are_in_the_manifest_and_on_disk() {
    let w = file("witty.json");
    let f = witty_disc_routes::manifest_fragment("views", &engine_glue::KINDS);
    for (name, view) in f["views"].as_object().unwrap() {
        assert_eq!(&w["views"][name], view, "view {name}");
        let index = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(view["root"].as_str().unwrap()).join("index.html");
        assert!(index.is_file(), "{} was not written", index.display());
    }
    let actions = w["extends"]["actions"].as_array().unwrap();
    for a in f["extends"]["actions"].as_array().unwrap() {
        assert!(actions.contains(a), "action {a}");
        assert_eq!(a["admin"], true, "a viewer is offered neither");
    }
}

/// What witty-host checks of a play route: this module's own player, `/play/<kind>/wittydvd/<what>`.
fn route_fits(route: &str) -> Result<(), Problem> {
    let mut p = route.strip_prefix("/play/").unwrap_or_default().splitn(3, '/');
    let ok = p.next().is_some_and(|k| !k.is_empty()) && p.next() == Some("wittydvd") && p.next().is_some_and(|w| !w.is_empty());
    if ok { Ok(()) } else { Err(Problem::mismatch(format!("not this module's player: {route}"))) }
}

// DSC-026: describing a DVD the host found sets its play route to the disc player; other kinds, and items
// another module owns, are left alone, and the description stays the host's.
#[tokio::test]
async fn describing_a_dvd_sets_its_play_route() {
    let s = Fake { identified: vec!["7".into(), "8".into(), "10".into()], ..Default::default() };
    let d = |item: &str, kind: &str| witty::module::Describe {
        item: item.into(),
        library: "1".into(),
        kind: kind.into(),
        ..Default::default()
    };
    for (item, kind) in [("7", "dvd-iso"), ("8", "dvd-folder"), ("10", "movie"), ("9", "dvd-iso")] {
        let got = crate::scan::describe(&s, &d(item, kind), Defaults::default()).await.unwrap();
        assert_eq!(got, witty::module::Described::default(), "{item}: the description is the host's");
    }
    let routes = s.routes.lock().unwrap().clone();
    assert_eq!(
        routes,
        BTreeMap::from([("7".to_owned(), "/play/disc/wittydvd/7".to_owned()), ("8".to_owned(), "/play/disc/wittydvd/8".to_owned())]),
        "only DVDs; item 9 belongs to another module, which is not an error"
    );
    // DSC-024: what an administrator said is on the disc is told with it, and nothing for automatic.
    for (content, want) in [("movie", Some("Movie")), ("tv", Some("TV series")), ("", None)] {
        let own = witty_disc_routes::DiscSettings { content: content.into(), ..Default::default() };
        s.store(&witty_disc_routes::settings_key("7"), json!(own)).await.unwrap();
        let got = crate::scan::describe(&s, &d("7", "dvd-iso"), Defaults::default()).await.unwrap();
        assert_eq!(got.fields.get("content").and_then(Value::as_str), want, "{content:?}");
    }
    // The manifest asks for the scan hook and the capability it needs.
    let w = file("witty.json");
    assert_eq!(
        w["extends"]["scan"],
        json!({"libraryKinds": ["movies", "shows", "anime", "videos", "discs"], "itemKinds": ["movie", "show"], "process": "main", "identify": true,
            "extensions": [".iso", ".img", ".bin", ".nrg", ".chd", ".cue", ".ccd", ".toc", ".mds"], "describe": true, "facets": [witty_disc_routes::content_facet()]})
    );
    assert!(w["permissions"].as_array().unwrap().iter().any(|p| p["capability"] == "library.write"));
}

// disc.playback.dvd: witty.json offers it as WittyDisc says, and the build wrote its contract.
#[test]
fn disc_playback_is_offered_with_its_contract() {
    let w = file("witty.json");
    let f = witty_disc_routes::playback::manifest_fragment(witty_disc_routes::playback::DVD);
    assert_eq!(w["provides"], f["provides"]);
    for p in f["permissions"].as_array().unwrap() {
        assert!(w["permissions"].as_array().unwrap().iter().any(|q| q["capability"] == p["capability"]), "{p}");
    }
    let contract = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(witty_disc_routes::playback::contract_file(witty_disc_routes::playback::DVD));
    let c: Value = serde_json::from_str(&std::fs::read_to_string(&contract).expect("the build wrote the contract")).unwrap();
    assert_eq!(c["name"], "disc.playback.dvd");
}

/// The module as the SDK's made-up host sees it, for setPlayRoute: only the play route is asked for.
struct OnHost(witty::host::HostClient);

impl Server for OnHost {
    fn who(&self) -> Option<Who> {
        None
    }
    async fn item(&self, _: &str) -> Result<Item, Problem> {
        unreachable!("describe reads no item")
    }
    async fn stored(&self, _: &str) -> Result<Option<Value>, Problem> {
        Ok(None)
    }
    async fn store(&self, _: &str, _: Value) -> Result<(), Problem> {
        unreachable!("describe keeps nothing")
    }
    async fn forget(&self, _: &str) -> Result<(), Problem> {
        unreachable!("describe keeps nothing")
    }
    async fn keys(&self, _: &str) -> Result<Vec<String>, Problem> {
        unreachable!("describe keeps nothing")
    }
    async fn set_play_route(&self, item: &str, route: &str) -> Result<(), Problem> {
        self.0.set_play_route(item, &witty::host::PlayRoute { route: route.into() }).await
    }
    async fn settings(&self) -> Result<BTreeMap<String, Value>, Problem> {
        Ok(self.0.get_settings().await?.values)
    }
    async fn save_settings(&self, values: BTreeMap<String, Value>) -> Result<(), Problem> {
        self.0.put_settings(&witty::host::SettingsPut { values }).await
    }
}

/// WittyDVD's package in a folder of its own, started on the SDK's made-up host.
fn made_up_host(o: impl FnOnce(witty_host::Options) -> witty_host::Options) -> (tempfile::TempDir, witty_host::WittyHost) {
    made_up_host_with(vec!["true".to_owned()], o)
}

/// A made-up host whose main process is `command`: the module itself, for a test that calls it.
fn made_up_host_running(command: Vec<String>) -> (tempfile::TempDir, witty_host::WittyHost) {
    made_up_host_with(command, |o| o)
}

fn made_up_host_with(
    command: Vec<String>,
    o: impl FnOnce(witty_host::Options) -> witty_host::Options,
) -> (tempfile::TempDir, witty_host::WittyHost) {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let dir = tempfile::tempdir().unwrap();
    for f in [
        "witty.json",
        "api.json",
        "settings.json",
        "screens.json",
        "icon.svg",
        &witty_disc_routes::playback::contract_file(witty_disc_routes::playback::DVD),
    ] {
        std::fs::copy(root.join(f), dir.path().join(f)).unwrap();
    }
    std::fs::create_dir_all(dir.path().join("docs")).unwrap();
    std::fs::copy(root.join("docs/description.md"), dir.path().join("docs/description.md")).unwrap();
    witty_disc_routes::views::write_to(dir.path().join("views")).unwrap();
    let setup = dir.path().join("views/disc-setup");
    std::fs::create_dir_all(&setup).unwrap();
    for f in std::fs::read_dir(root.join("views/disc-setup")).unwrap() {
        let f = f.unwrap();
        std::fs::copy(f.path(), setup.join(f.file_name())).unwrap();
    }
    let c = witty_manifest::check(dir.path(), None);
    // A warning or an error means a server may refuse a part of the module; a note does not.
    let wrong: String = c.found.iter().filter(|f| f.severity.to_string() != "info").map(ToString::to_string).collect();
    assert!(wrong.is_empty(), "{wrong}");
    let commands = BTreeMap::from([("main".to_owned(), command)]);
    let h =
        witty_host::WittyHost::start(o(witty_host::Options::new(dir.path(), c.manifest.expect("witty.json reads"), c.routes, commands)))
            .unwrap();
    (dir, h)
}

// SET-105, RT4-204: `dvdStart` says how a disc starts. The disc's own settings come first; `menu` (the default) is
// the disc's own start and needs nothing in the address.
#[test]
fn dvd_start_goes_into_the_play_route() {
    use crate::scan::play_route;
    use witty_disc_routes::DiscSettings;
    let own = |mode: &str, fx: &str| DiscSettings { play_mode: mode.into(), insert_fx: fx.into(), ..Default::default() };
    let title = |start_title| Defaults { start_title, ..Default::default() };
    for (stored, d, want) in [
        (own("", ""), title(false), "/play/disc/wittydvd/1"),
        (own("", ""), title(true), "/play/disc/wittydvd/1?mode=title"),
        (own("menu", ""), title(true), "/play/disc/wittydvd/1?mode=menu"),
        (own("title", ""), title(false), "/play/disc/wittydvd/1?mode=title"),
        (own("", "off"), title(true), "/play/disc/wittydvd/1?mode=title&fx=off"),
    ] {
        assert_eq!(play_route("1", &stored, d), want, "{stored:?} {d:?}");
    }
    let p = |v: Value| Prefs::from_values(&serde_json::from_value(v).unwrap()).start.start_title;
    assert!(p(json!({"dvdStart": "title"})));
    assert!(!p(json!({"dvdStart": "menu"})));
    assert!(!p(json!({"dvdStart": "chapter"})));
    assert!(!p(json!({})));
    let s = file("settings.json");
    assert_eq!(s["properties"]["dvdStart"]["default"], "menu");
    let choices: Vec<&Value> = s["properties"]["dvdStart"]["oneOf"].as_array().unwrap().iter().map(|c| &c["const"]).collect();
    assert_eq!(choices, [&json!("menu"), &json!("title")]);
}

// SET-105: describing reads the disc's own settings, and a new `dvdStart` sets every DVD's route again; other
// settings leave the routes be.
#[tokio::test]
async fn a_new_dvd_start_sets_every_dvds_route_again() {
    let s = Fake { identified: vec!["1".into(), "2".into()], ..Default::default() };
    s.store.lock().unwrap().insert(witty_disc_routes::settings_key("2"), json!({"playMode": "menu"}));
    let d = witty::module::Describe { item: "1".into(), library: "lib-1".into(), kind: "dvd-iso".into(), ..Default::default() };
    crate::scan::describe(&s, &d, Defaults { start_title: true, ..Default::default() }).await.unwrap();
    assert_eq!(s.routes.lock().unwrap()["1"], "/play/disc/wittydvd/1?mode=title");

    let discs = ["1".to_owned(), "2".to_owned()];
    crate::scan::settings_changed(&s, &["lowPower".into()], &discs, Defaults::default()).await.unwrap();
    assert_eq!(s.routes.lock().unwrap()["1"], "/play/disc/wittydvd/1?mode=title", "another setting");
    assert!(!s.routes.lock().unwrap().contains_key("2"));

    crate::scan::settings_changed(&s, &["dvdStart".into()], &discs, Defaults::default()).await.unwrap();
    let r = s.routes.lock().unwrap().clone();
    assert_eq!(r["1"], "/play/disc/wittydvd/1");
    assert_eq!(r["2"], "/play/disc/wittydvd/2?mode=menu", "the disc's own choice");
    assert!(file("witty.json")["events"]["subscribe"].as_array().unwrap().contains(&json!("settings.changed")));
}

// DSC-024: saving a disc's settings in its dialog sets its play route again, with the module's `dvdStart` under
// it. WittyDisc calls `Config::settings_saved` after the save.
#[tokio::test]
async fn saving_a_discs_settings_sets_its_play_route_again() {
    use witty_disc_routes::DiscSettings;
    assert!(crate::engine_glue::disc_config().settings_saved.is_some());
    let s = Fake { identified: vec!["3".into()], ..Default::default() };
    let saved = DiscSettings { play_mode: "menu".into(), insert_fx: "off".into(), ..Default::default() };
    let title = Defaults { start_title: true, ..Default::default() };
    crate::scan::set_route_with(&s, "3", &saved, title).await.unwrap();
    assert_eq!(s.routes.lock().unwrap()["3"], "/play/disc/wittydvd/3?mode=menu&fx=off");
    crate::scan::set_route_with(&s, "3", &DiscSettings::default(), title).await.unwrap();
    assert_eq!(s.routes.lock().unwrap()["3"], "/play/disc/wittydvd/3?mode=title", "back to the module's start");
    // Another module's disc is refused by the host, which is no error; a made-up id isn't tried.
    crate::scan::set_route_with(&s, "4", &saved, Defaults::default()).await.unwrap();
    crate::scan::set_route_with(&s, "../x", &saved, Defaults::default()).await.unwrap();
    assert_eq!(s.routes.lock().unwrap().len(), 1);
}

// DSC-026 on the SDK's host: describing a disc sets its route; over another module's route the host refuses,
// and the module leaves it be.
#[tokio::test]
async fn the_host_takes_the_route_of_a_described_disc_and_keeps_another_modules() {
    let d = witty::module::Describe { item: "7".into(), library: "lib-1".into(), kind: "dvd-folder".into(), ..Default::default() };
    let caps = ["library.read".to_owned(), "library.write".to_owned()];
    let route = |c: &witty::host::HostClient| {
        let c = c.clone();
        async move { c.get_item("7", &witty::host::GetItemParams::default()).await.unwrap().play_route }
    };

    let (_dir, h) = made_up_host(|o| o.described(&["7"]));
    let c = h.client_with(None, &caps);
    crate::scan::describe(&OnHost(c.clone()), &d, Defaults::default()).await.unwrap();
    assert_eq!(route(&c).await.as_deref(), Some("/play/disc/wittydvd/7"));

    let theirs = "/play/disc/wittybluray/7";
    let (_dir, h) = made_up_host(|o| o.described(&["7"]).play_route_by("7", "wittybluray", theirs));
    let c = h.client_with(None, &caps);
    let refused = c.set_play_route("7", &witty::host::PlayRoute { route: "/play/disc/wittydvd/7".into() }).await.unwrap_err();
    assert_eq!((refused.status, refused.code.as_str()), (403, "WM4009"));
    crate::scan::describe(&OnHost(c.clone()), &d, Defaults::default()).await.expect("a refusal is someone else's link, not an error");
    assert_eq!(route(&c).await.as_deref(), Some(theirs));
}

// The disc's own insert-animation setting (WittyDisc's per-disc dialog) goes into every play address.
#[tokio::test]
async fn play_addresses_take_the_discs_own_animation_setting() {
    let s = Fake::default();
    assert_eq!(crate::sources::play_extra(&s, "7").await.unwrap(), "");
    s.store.lock().unwrap().insert(witty_disc_routes::settings_key("7"), json!({"playMode": "menu", "insertFx": "off"}));
    let extra = crate::sources::play_extra(&s, "7").await.unwrap();
    // The start mode stays each row's own.
    assert_eq!(extra, "&fx=off");
    let info = Fixed::info(Want { page: true });
    let req = SourceRequest { params: BTreeMap::from([("item".into(), json!("7"))]), limit: Some(5000), ..Default::default() };
    let none = Labels::default();
    let r = Rows {
        source: "wittydvd.feature",
        item: "7",
        info: &info,
        labels: &none,
        choice: None,
        who: VIEWER,
        req: &req,
        play_extra: &extra,
        parental: 0,
        pictures: &BTreeMap::new(),
    };
    let f: Vec<Value> = sections::answer(&r).items.into_iter().map(|m| json!(m)).collect();
    assert_eq!(f[0]["route"], "/play/disc/wittydvd/7?mode=title&fx=off");
    assert_eq!(f[0]["playRoute"], f[0]["route"]);
    // Another disc's settings are its own.
    assert_eq!(crate::sources::play_extra(&s, "8").await.unwrap(), "");
}

// WEB-623, SET-105: the module's `insertFx` (on by default) is the animation of every DVD whose own settings don't
// say; off, it goes into the play route and every section's play address, and a change sets the routes again.
#[tokio::test]
async fn the_disc_animation_setting_goes_into_every_play_address() {
    use crate::scan::play_route;
    use witty_disc_routes::DiscSettings;
    let fx = |on: &str| DiscSettings { insert_fx: on.into(), ..Default::default() };
    let off = Defaults { insert_fx: false, ..Default::default() };
    assert_eq!(play_route("1", &fx(""), Defaults::default()), "/play/disc/wittydvd/1");
    assert_eq!(play_route("1", &fx(""), off), "/play/disc/wittydvd/1?fx=off");
    assert_eq!(play_route("1", &fx("on"), off), "/play/disc/wittydvd/1?fx=on", "the disc's own choice");
    let p = |v: Value| Prefs::from_values(&serde_json::from_value(v).unwrap()).start.insert_fx;
    assert!(p(json!({})));
    assert!(p(json!({"insertFx": true})));
    assert!(!p(json!({"insertFx": false})));
    assert!(p(json!({"insertFx": "0"})), "not a boolean is the default");
    assert_eq!(file("settings.json")["properties"]["insertFx"]["default"], true);

    let s = Fake { identified: vec!["7".into()], ..Default::default() };
    s.settings.lock().unwrap().insert("insertFx".into(), json!(false));
    assert_eq!(crate::sources::play_extra(&s, "7").await.unwrap(), "&fx=off");
    s.store.lock().unwrap().insert(witty_disc_routes::settings_key("7"), json!({"insertFx": "on"}));
    assert_eq!(crate::sources::play_extra(&s, "7").await.unwrap(), "&fx=on", "the disc's own choice");

    assert!(crate::scan::changes_routes(&["insertFx".into()]));
    assert!(!crate::scan::changes_routes(&["menuLanguage".into()]));
    crate::scan::settings_changed(&s, &["insertFx".into()], &["7".into()], off).await.unwrap();
    assert_eq!(s.routes.lock().unwrap()["7"], "/play/disc/wittydvd/7?fx=on");

    // A disc with no settings of its own gets the module's: its play route turns the animation off.
    let s = Fake { identified: vec!["8".into()], ..Default::default() };
    s.settings.lock().unwrap().insert("insertFx".into(), json!(false));
    let d = crate::prefs::defaults(&s).await.unwrap();
    assert!(!d.insert_fx);
    crate::scan::settings_changed(&s, &["insertFx".into()], &["8".into()], d).await.unwrap();
    assert_eq!(s.routes.lock().unwrap()["8"], "/play/disc/wittydvd/8?fx=off");
}

// SET-105: the module's parental level and country reach a disc session's registers, where the disc's program
// reads them (SPRM 13 and 12); levels out of range and countries that aren't two letters leave the player's own.
#[test]
fn parental_level_and_country_reach_the_disc() {
    use witty_dvd::vm::{SPRM_COUNTRY, SPRM_PARENTAL, code2};
    let t = testkit::discs::simple_movie().write_folder().unwrap();
    let open = |v: Value| {
        let s = witty::host::Settings { values: serde_json::from_value(v).unwrap(), ..Default::default() };
        let prefs = crate::engine_glue::session_prefs(&s);
        let fs = witty_disc_fs::open_path(t.path()).unwrap();
        let session = witty_dvd::player::open_session(fs, false, prefs).unwrap();
        let r = session.registers().sprm;
        (r[SPRM_PARENTAL], r[SPRM_COUNTRY])
    };
    assert_eq!(open(json!({"dvdParental": 5, "discCountry": "gb"})), (5, code2("GB")));
    assert_eq!(open(json!({"dvdParental": 1, "discCountry": "NL"})), (1, code2("NL")));
    assert_eq!(open(json!({})), (15, code2("US")), "no limit, and the player's own country");
    assert_eq!(open(json!({"dvdParental": 9, "discCountry": "GBR"})), (15, code2("US")), "out of range is left out");
}

// WEB-623: the Discs setup step reads and saves `dvdStart` and `insertFx`, for administrators only.
#[tokio::test]
async fn the_setup_step_reads_and_saves_how_dvds_start() {
    use crate::routes::{DiscSetup, do_setup, do_setup_save};
    let s = Fake::as_person(1, true);
    let now = do_setup(&s).await.unwrap().0;
    assert_eq!(now, DiscSetup { dvd_start: "menu".into(), insert_fx: true }, "the defaults");
    let want = DiscSetup { dvd_start: "title".into(), insert_fx: false };
    assert_eq!(do_setup_save(&s, want.clone()).await.unwrap().0, want, "it answers what it saved");
    assert_eq!(*s.settings.lock().unwrap(), BTreeMap::from([("dvdStart".into(), json!("title")), ("insertFx".into(), json!(false))]));
    assert_eq!(do_setup(&s).await.unwrap().0, want);

    let bad = do_setup_save(&s, DiscSetup { dvd_start: "chapter".into(), insert_fx: true }).await.unwrap_err();
    assert_eq!(bad.status, 400);
    let viewer = Fake::as_person(2, false);
    assert_eq!(do_setup(&viewer).await.unwrap_err().status, 403);
    assert_eq!(do_setup_save(&viewer, want).await.unwrap_err().status, 403);
    assert!(viewer.settings.lock().unwrap().is_empty());
    // The body is exactly the two fields.
    assert!(serde_json::from_value::<DiscSetup>(json!({"dvdStart": "menu", "insertFx": true, "x": 1})).is_err());
}

// WEB-623 on the SDK's host: the step is in the manifest, its view is there with the dialogs' shared files, and
// what it saves the host keeps (and validates against settings.json).
#[tokio::test]
async fn the_setup_step_is_offered_and_saves_on_the_host() {
    let w = file("witty.json");
    assert_eq!(
        w["extends"]["setup"],
        json!([{"id": "discs", "label": "DVDs", "run": {"view": "disc-setup"}, "later": "In Settings, under WittyDVD."}])
    );
    assert_eq!(w["views"]["disc-setup"]["root"], "views/disc-setup");
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../views/disc-setup");
    for f in ["index.html", "app.js", "setup.css", "style.css", "dialog.js", "witty.js"] {
        assert!(root.join(f).is_file(), "{f}");
    }
    let app = std::fs::read_to_string(root.join("app.js")).unwrap();
    for op in ["discSetupDialog", "discSetupSave"] {
        assert!(app.contains(op), "{op}");
    }

    let (_dir, h) = made_up_host(|o| o);
    let c = h.client_with(None, &[]);
    let s = OnHost(c);
    assert_eq!(crate::prefs::defaults(&s).await.unwrap(), Defaults::default());
    s.save_settings(BTreeMap::from([("dvdStart".into(), json!("title")), ("insertFx".into(), json!(false))])).await.unwrap();
    assert_eq!(crate::prefs::defaults(&s).await.unwrap(), Defaults { start_title: true, insert_fx: false });
    let wrong = s.save_settings(BTreeMap::from([("dvdStart".into(), json!("chapter"))])).await.unwrap_err();
    assert_eq!(wrong.status, 400, "settings.json says what dvdStart may be");
}

/// Asks whether the file `i` names is a DVD, with `f` as its bytes and nothing beside it.
fn scan_one(i: &witty::module::Identify, f: Scanned) -> witty::module::Identified {
    let n = f.0.len() as u64;
    let file: Arc<dyn Image> = Arc::new(Reader::new(f, n));
    crate::identify::identify(i, Arc::new(crate::images::Files::new([(i.path.clone(), file, n)])))
}

/// An image's bytes, as readScanFile will give them; it counts what was asked for.
#[derive(Clone)]
struct Scanned(Arc<Vec<u8>>, Arc<Mutex<u64>>);

impl Fetch for Scanned {
    fn fetch(&self, offset: u64, length: usize) -> io::Result<Vec<u8>> {
        assert!(length <= crate::reader::MAX_PIECE, "a call asked for more than readScanFile gives");
        *self.1.lock().unwrap() += length as u64;
        let from = (offset as usize).min(self.0.len());
        Ok(self.0[from..(from + length).min(self.0.len())].to_vec())
    }
}

// LIB-022: an ISO or IMG holding a DVD is claimed as `dvd-iso`, read only as far as its file systems need; any
// other image, file or library is left alone, and what isn't wanted isn't read.
#[test]
fn a_dvd_image_is_claimed_and_nothing_else_is() {
    use crate::identify::{MIN_SIZE, wanted};
    let img = testkit::simple_movie().write_image(testkit::ImageOptions { udf: true, iso: true, ..Default::default() }).unwrap();
    let bytes = Arc::new(std::fs::read(img.path()).unwrap());
    let size = bytes.len() as i64;
    let ask = |path: &str, kind: &str, size: i64| witty::module::Identify {
        library: "lib-1".into(),
        kind: kind.into(),
        path: path.into(),
        size: Some(size),
        modified: None,
        ..Default::default()
    };
    let reads = Arc::new(Mutex::new(0u64));
    let fetch = Scanned(bytes.clone(), reads.clone());

    let got = scan_one(&ask("Films/My Film (2001).ISO", "movies", size), fetch.clone());
    assert!(got.claim);
    assert_eq!((got.kind.as_deref(), got.title.as_deref()), (Some("dvd-iso"), Some("My Film (2001)")));
    let read = *reads.lock().unwrap();
    assert!(read > 0 && read < bytes.len() as u64, "read {read} of {} bytes", bytes.len());
    assert!(scan_one(&ask("Discs/film.img", "discs", size), fetch.clone()).claim, "an IMG is read the same way");

    // Not a disc at all: the same size of noise.
    let noise = Scanned(Arc::new((0..bytes.len()).map(|i| (i * 7 % 251) as u8).collect()), Arc::default());
    assert_eq!(scan_one(&ask("Films/noise.iso", "movies", size), noise), witty::module::Identified::default());
    // An image with no VIDEO_TS (a data disc): the DVD's own bytes with its folder's name spoiled.
    let mut data = (*bytes).clone();
    let mut at = 0;
    while let Some(i) = data[at..].windows(8).position(|w| w.eq_ignore_ascii_case(b"VIDEO_TS")) {
        data[at + i..at + i + 8].copy_from_slice(b"DATA_DIR");
        at += i + 8;
    }
    assert!(at > 0, "the image names its folder");
    assert!(!scan_one(&ask("Films/data.iso", "movies", size), Scanned(Arc::new(data), Arc::default())).claim);

    // Not wanted, so not read.
    *reads.lock().unwrap() = 0;
    for (path, kind, size) in [
        ("Music/album.iso", "music", size),
        ("Films/film.mkv", "movies", size),
        ("Films/._film.iso", "movies", size),
        ("Films/tiny.iso", "movies", MIN_SIZE - 1),
    ] {
        assert!(!wanted(&ask(path, kind, size)), "{path}");
        assert!(!scan_one(&ask(path, kind, size), fetch.clone()).claim, "{path}");
    }
    assert_eq!(*reads.lock().unwrap(), 0, "a file not wanted was read");
    // A sheet is small and still read; an Alcohol image is read through its sheet, the .mds, and not alone.
    for path in ["Films/film.cue", "Films/film.ccd", "Films/film.toc", "Films/film.mds"] {
        assert!(wanted(&ask(path, "movies", 300)), "{path}");
    }
    assert!(!wanted(&ask("Films/film.mdf", "movies", size)));
    assert!(!wanted(&ask("Films/empty.cue", "movies", 0)));
    // The scan sends the module exactly the images it reads.
    let scan = &file("witty.json")["extends"]["scan"];
    assert_eq!(scan["identify"], true);
    assert_eq!(scan["extensions"], json!([".iso", ".img", ".bin", ".nrg", ".chd", ".cue", ".ccd", ".toc", ".mds"]));
}

/// A DVD image's 2048-byte sectors as a CD-style image stores them: raw 2352-byte Mode 1 sectors, each with its
/// sync and header (and its error correction left empty).
pub(crate) fn raw_mode1(iso: &[u8]) -> Vec<u8> {
    let bcd = |v: usize| (((v / 10) << 4) | (v % 10)) as u8;
    let mut out = Vec::with_capacity(iso.len() / 2048 * 2352);
    for (lba, data) in iso.chunks(2048).enumerate() {
        let at = lba + 150;
        out.push(0);
        out.extend([0xff; 10]);
        out.push(0);
        out.extend([bcd(at / 4500), bcd(at / 75 % 60), bcd(at % 75), 1]);
        out.extend_from_slice(data);
        out.resize(out.len() + 2048 - data.len(), 0);
        out.extend([0; 288]);
    }
    out
}

// LIB-022: a DVD inside a CD-style image (raw 2352-byte sectors) is found through its data track, claimed, and
// plays: the scan and the player read it the same way. The same image with no DVD in it is neither.
#[test]
fn a_dvd_in_a_raw_sector_image_is_claimed_and_plays() {
    let img = testkit::simple_movie().write_image(testkit::ImageOptions { udf: true, iso: true, ..Default::default() }).unwrap();
    let raw = Arc::new(raw_mode1(&std::fs::read(img.path()).unwrap()));
    let size = raw.len() as i64;
    let ask = |path: &str| witty::module::Identify {
        library: "lib-1".into(),
        kind: "movies".into(),
        path: path.into(),
        size: Some(size),
        modified: None,
        ..Default::default()
    };
    for path in ["Films/Film.bin", "Films/Film.img", "Films/Film.iso"] {
        let got = scan_one(&ask(path), Scanned(raw.clone(), Arc::default()));
        assert!(got.claim, "{path}");
        assert!(got.files.is_empty(), "one file is the whole item");
        assert_eq!((got.kind.as_deref(), got.title.as_deref()), (Some("dvd-iso"), Some("Film")));
    }

    let files = vec![ItemFile { index: 0, name: "Film.bin".into(), size, mime: None, path: "Films/Film.bin".into(), ..Default::default() }];
    let item = Item { id: "9".into(), kind: "dvd-iso".into(), title: "Film".into(), files, ..Default::default() };
    let bytes = raw.clone();
    let make = move |_: i64, size: u64| -> Arc<dyn Image> { Arc::new(Reader::new(Scanned(bytes.clone(), Arc::default()), size)) };
    let o = witty_dvd::Opened::from_fs(open_with(&item, make).unwrap(), &item.title).unwrap();
    let (info, g) = engine_glue::analyze(&o);
    o.close().unwrap();
    assert_eq!((info.kind.as_str(), info.engine_main), ("dvd", 1));
    assert_eq!(g.feature.as_ref().unwrap().title, 1, "the film plays");

    // The same container with its folder's name spoiled holds data, not a DVD.
    let mut data = (*raw).clone();
    let mut at = 0;
    while let Some(i) = data[at..].windows(8).position(|w| w.eq_ignore_ascii_case(b"VIDEO_TS")) {
        data[at + i..at + i + 8].copy_from_slice(b"DATA_DIR");
        at += i + 8;
    }
    assert!(!scan_one(&ask("Films/Data.bin"), Scanned(Arc::new(data), Arc::default())).claim);
}

/// A cue sheet for one raw Mode 1 data file.
pub(crate) fn cue_for(bin: &str) -> Vec<u8> {
    format!("FILE \"{bin}\" BINARY\n  TRACK 01 MODE1/2352\n    INDEX 01 00:00:00\n").into_bytes()
}

// LIB-022: a DVD in an image whose sheet (here a cue) names the data file beside it is claimed through the sheet
// and plays from the item's two files; a sheet whose file isn't there, or holds no DVD, is not claimed.
#[test]
fn a_dvd_behind_a_cue_sheet_is_claimed_and_plays() {
    use crate::images::Files;
    let img = testkit::simple_movie().write_image(testkit::ImageOptions { udf: true, iso: true, ..Default::default() }).unwrap();
    let raw = Arc::new(raw_mode1(&std::fs::read(img.path()).unwrap()));
    let cue = Arc::new(cue_for("Film.bin"));
    let file = |b: &Arc<Vec<u8>>| -> Arc<dyn Image> { Arc::new(Reader::new(Scanned(b.clone(), Arc::default()), b.len() as u64)) };
    let both = || {
        Arc::new(Files::new([
            ("Films/Film.cue".to_owned(), file(&cue), cue.len() as u64),
            ("Films/Film.bin".to_owned(), file(&raw), raw.len() as u64),
        ]))
    };
    let ask = witty::module::Identify {
        library: "lib-1".into(),
        kind: "movies".into(),
        path: "Films/Film.cue".into(),
        size: Some(cue.len() as i64),
        modified: None,
        ..Default::default()
    };
    let got = crate::identify::identify(&ask, both());
    assert!(got.claim);
    assert_eq!((got.kind.as_deref(), got.title.as_deref()), (Some("dvd-iso"), Some("Film")));
    assert_eq!(got.files, ["Films/Film.bin"], "the item is the sheet and the file it names");
    // Without the file it names, it is nothing.
    assert!(!crate::identify::identify(&ask, Arc::new(Files::new([("Films/Film.cue".to_owned(), file(&cue), cue.len() as u64)]))).claim);

    let files = vec![
        ItemFile {
            index: 0,
            name: "Film.cue".into(),
            size: cue.len() as i64,
            mime: None,
            path: "Films/Film.cue".into(),
            ..Default::default()
        },
        ItemFile {
            index: 1,
            name: "Film.bin".into(),
            size: raw.len() as i64,
            mime: None,
            path: "Films/Film.bin".into(),
            ..Default::default()
        },
    ];
    let item = Item { id: "9".into(), kind: "dvd-iso".into(), title: "Film".into(), files, ..Default::default() };
    let parts = [cue.clone(), raw.clone()];
    let make = move |index: i64, size: u64| -> Arc<dyn Image> {
        Arc::new(Reader::new(Scanned(parts[index as usize].clone(), Arc::default()), size))
    };
    let o = witty_dvd::Opened::from_fs(open_with(&item, make).unwrap(), &item.title).unwrap();
    let (info, g) = engine_glue::analyze(&o);
    o.close().unwrap();
    assert_eq!((info.kind.as_str(), info.engine_main), ("dvd", 1));
    assert_eq!(g.feature.as_ref().unwrap().title, 1, "the film plays");

    // A sheet that names its file in other letters finds it, as the host does; two files that differ only so are
    // neither.
    let loud = Arc::new(cue_for("FILM.BIN"));
    let with = |extra: Option<&str>| {
        let mut f = vec![
            ("Films/Film.cue".to_owned(), file(&loud), loud.len() as u64),
            ("Films/film.bin".to_owned(), file(&raw), raw.len() as u64),
        ];
        if let Some(p) = extra {
            f.push((p.to_owned(), file(&raw), raw.len() as u64));
        }
        Arc::new(Files::new(f))
    };
    assert!(crate::identify::identify(&ask, with(None)).claim);
    assert!(!crate::identify::identify(&ask, with(Some("Films/Film.Bin"))).claim);
    assert!(crate::identify::identify(&ask, with(Some("Other/FILM.BIN"))).claim, "another folder's file is no rival");
}

/// Not a test: WittyDVD itself, as the made-up host's process. Without the variable it does nothing.
#[tokio::test(flavor = "multi_thread")]
async fn child() {
    if std::env::var(witty::env::PROCESS).is_err() {
        return;
    }
    assert_eq!(crate::module().run().await, std::process::ExitCode::SUCCESS);
}

// LIB-022 on a host: the scan sends WittyDVD each image, and WittyDVD reads it through readScanFile, by range,
// to claim the DVDs and nothing else.
#[tokio::test(flavor = "multi_thread")]
async fn the_scan_claims_dvd_images_it_reads_on_the_host() {
    let img = testkit::simple_movie().write_image(testkit::ImageOptions { udf: true, iso: true, ..Default::default() }).unwrap();
    let iso = std::fs::read(img.path()).unwrap();
    let raw = raw_mode1(&iso);
    let noise: Vec<u8> = (0..iso.len()).map(|i| (i * 7 % 251) as u8).collect();
    let exe = std::env::current_exe().unwrap().to_string_lossy().into_owned();
    let (_dir, h) = made_up_host_running(vec![exe, "--exact".into(), "tests::child".into(), "--nocapture".into()]);
    let got = h
        .scan_identify("lib-1", "movies", &[("Films/My Film.iso", &iso), ("Films/Raw Film.bin", &raw), ("Films/noise.img", &noise)])
        .await
        .unwrap();
    let claims: Vec<_> = got.iter().map(|i| (i.claim, i.kind.as_deref(), i.title.as_deref())).collect();
    assert_eq!(claims, [(true, Some("dvd-iso"), Some("My Film")), (true, Some("dvd-iso"), Some("Raw Film")), (false, None, None)]);
    // A sheet is read with the file it names beside it, which the scan doesn't send on its own.
    h.scan_folder_file("lib-1", "Films/Sheet/Sheet Film.bin", &raw);
    let sheet = cue_for("Sheet Film.bin");
    let got = h.scan_identify("lib-1", "movies", &[("Films/Sheet/Sheet Film.cue", &sheet)]).await.unwrap();
    assert_eq!((got[0].claim, got[0].title.as_deref()), (true, Some("Sheet Film")));
    assert_eq!(got[0].files, ["Films/Sheet/Sheet Film.bin"]);
    let lost = cue_for("Elsewhere.bin");
    assert!(!h.scan_identify("lib-1", "movies", &[("Films/Sheet/Lost.cue", &lost)]).await.unwrap()[0].claim);
    // A music library's images are another module's, and aren't read.
    assert!(!h.scan_identify("lib-2", "music", &[("Albums/album.iso", &iso)]).await.unwrap()[0].claim);
    h.stop().await;
}

// SYS-168: while anyone plays something on the server, a running check rests after each read, as long as the
// read took (at most 5 s); when they stop, it goes on at full speed. The module asks the host once as it starts
// (getActivity) and hears each change (activity.changed, `{"playing": n}`).
#[tokio::test]
async fn checks_rest_while_someone_is_watching() {
    let line = witty_disc_check::Line::new();
    let read = std::time::Duration::from_millis(40);
    let (_dir, h) = made_up_host(|o| o.playing(2));
    let c = h.client_with(None, &[]);
    check::read_activity(&c, &line).await.unwrap();
    assert!(line.is_busy(), "two people are watching");
    assert_eq!(line.rest_for(read), read);

    h.set_playing(0);
    check::activity_changed(&line, &json!({"playing": 0}));
    assert!(!line.is_busy());
    assert_eq!(line.rest_for(read), std::time::Duration::ZERO, "nobody watching: no rest");
    check::read_activity(&c, &line).await.unwrap();
    assert!(!line.is_busy(), "the host says the same");

    h.set_playing(1);
    check::activity_changed(&line, &json!({"playing": 1}));
    assert!(line.is_busy());
    check::activity_changed(&line, &json!({}));
    assert!(line.is_busy(), "an event with no count changes nothing");
    let subscribed = file("witty.json")["events"]["subscribe"].clone();
    assert!(subscribed.as_array().unwrap().contains(&json!("activity.changed")), "{subscribed}");
}

const ADMIN: Who = Who { id: String::new(), admin: true };
const VIEWER: Who = Who { id: String::new(), admin: false };

// TestSources
#[test]
fn sources() {
    let info = Fixed::info(Want { page: true });
    let none = Labels::default();
    let f = rows_of(&info, &none, None, VIEWER, "wittydvd.feature");
    assert!(f.len() == 2 && f[0]["title"] == "Play the movie" && f[0]["route"] == "/play/disc/wittydvd/7?mode=title", "feature: {f:?}");
    assert_eq!(f[0]["subtitle"], "1 hr 30 min");
    assert_eq!(f[1]["subtitle"], "2 chapters");
    let s = rows_of(&info, &none, None, VIEWER, "wittydvd.scenes");
    // No picture is made yet: the cards go without.
    assert!(s.len() == 2 && s.iter().all(|r| r["images"].is_null()), "scenes: {s:?}");
    assert_eq!(s[0]["title"], "Scene 1");
    assert_eq!(s[1]["route"], "/play/disc/wittydvd/7?mode=title&ttn=2&chapter=2");
    let why = rows_of(&info, &none, None, ADMIN, "wittydvd.why");
    assert!(why.len() >= 3 && why[0]["title"] == "Title 2 is the film", "why: {why:?}");
    let op = |r: &Value| r["action"]["op"].as_str().unwrap_or("").to_owned();
    assert!(why.iter().any(|r| op(r) == "wittydvd:choose" && r["action"]["params"]["ttn"] == 1), "no choose: {why:?}");
    assert!(why.iter().any(|r| op(r) == "wittydvd:rank"), "no rank: {why:?}");
    assert!(why.iter().all(|r| r["action"]["item"].is_null() || r["action"]["item"] == "7"));
    for r in rows_of(&info, &none, None, VIEWER, "wittydvd.why") {
        assert!(r["action"].is_null(), "a viewer's row runs {}", op(&r));
    }
    assert!(rows_of(&info, &none, None, VIEWER, "wittydvd.refusal").is_empty(), "a refusal of a disc that plays");
    // The bonus feature and the menu, with the names given.
    let names = names(&[("1", "Making of")], &[("2", "2", "The dragon")]);
    let b = rows_of(&info, &names, None, VIEWER, "wittydvd.bonus");
    assert!(b.len() == 1 && b[0]["title"] == "Making of" && b[0]["subtitle"] == "5 min · title 1", "{b:?}");
    assert_eq!(rows_of(&info, &names, None, VIEWER, "wittydvd.scenes")[1]["title"], "The dragon");
    let m = rows_of(&info, &none, None, VIEWER, "wittydvd.menus");
    assert!(m.len() == 1 && m[0]["route"] == "/play/disc/wittydvd/7?mode=menu&menu=root&menuVts=1", "{m:?}");
    // A chosen title is the film: the engine's pick is another version to see in Why.
    let c = Choice { ttn: 1, by: "1".into() };
    let why = rows_of(&info, &none, Some(&c), ADMIN, "wittydvd.why");
    assert_eq!(why[0]["title"], "Title 1 was chosen as the film");
    assert!(why.iter().any(|r| op(r) == "wittydvd:clearChoice"), "{why:?}");
    // Paging.
    let req = SourceRequest { limit: Some(1), ..Default::default() };
    let r = Rows {
        source: "wittydvd.why",
        item: "7",
        info: &info,
        labels: &none,
        choice: None,
        who: ADMIN,
        req: &req,
        play_extra: "",
        parental: 0,
        pictures: &BTreeMap::new(),
    };
    let a = sections::answer(&r);
    assert!(a.items.len() == 1 && a.next.as_deref() == Some("1") && a.total.is_some_and(|t| t >= 3));
}

// TestCommands: the module's commands are `wittydvd:<op>`, run by its `uiCommand` (no `call`, no `path`), one
// for each name it registers.
#[test]
fn commands() {
    let screens = file("screens.json");
    let cmds = screens["commands"].as_array().unwrap();
    let mut ops: Vec<_> = cmds.iter().map(|c| c["op"].as_str().unwrap_or("?").to_owned()).collect();
    ops.sort();
    assert_eq!(ops, ["wittydvd:choose", "wittydvd:clearChoice", "wittydvd:rank"]);
    for c in cmds {
        assert!(c.get("call").is_none() && c.get("path").is_none() && c.get("body").is_none(), "{c} goes to a route");
        let name = c["op"].as_str().unwrap().strip_prefix("wittydvd:").unwrap();
        assert!(crate::commands::NAMES.contains(&name), "{name} isn't registered");
    }
}

// The commands answer SDUI Answers: `{"refresh": true}` when done, `errors.ttn` for a title the form got wrong.
// Failures are Problems: a viewer, no item, a command WittyDVD doesn't have.
#[tokio::test]
async fn commands_answer_what_the_app_shows_next() {
    use crate::commands::run;
    use witty::module::CommandRequest;
    let admin = Fake::as_person(1, true);
    let viewer = Fake::as_person(2, false);
    let ask = |ttn: Option<Value>| CommandRequest {
        screen: "detail".into(),
        item: Some("7".into()),
        params: ttn.map(|t| BTreeMap::from([("ttn".to_owned(), t)])).unwrap_or_default(),
        ..Default::default()
    };
    let refresh = witty::Answer::refresh();
    assert_eq!(run(&admin, &Fixed, "choose", &ask(Some(json!(1)))).await.unwrap(), refresh);
    assert_eq!(store::choice(&admin, "7").await.unwrap(), Some(Choice { ttn: 1, by: "1".into() }));
    assert_eq!(run(&admin, &Fixed, "clearChoice", &ask(None)).await.unwrap(), refresh);
    assert_eq!(store::choice(&admin, "7").await.unwrap(), None);
    // A form sends the digits.
    assert_eq!(run(&admin, &Fixed, "choose", &ask(Some(json!("1")))).await.unwrap(), refresh);
    assert_eq!(run(&admin, &Fixed, "rank", &ask(None)).await.unwrap(), refresh);
    for (ttn, says) in
        [(None, "Say which title."), (Some(json!("x")), "Say which title."), (Some(json!(9)), "This disc has no such title.")]
    {
        let a = run(&admin, &Fixed, "choose", &ask(ttn)).await.unwrap();
        assert_eq!(a, witty::Answer::errors([("ttn", says)]));
    }
    assert_eq!(run(&viewer, &Fixed, "rank", &ask(None)).await.unwrap_err().status, 403);
    assert_eq!(run(&viewer, &Fixed, "choose", &ask(Some(json!(1)))).await.unwrap_err().status, 403);
    let no_item = CommandRequest { screen: "detail".into(), ..Default::default() };
    assert_eq!(run(&admin, &Fixed, "rank", &no_item).await.unwrap_err().status, 400);
    let p = run(&admin, &Fixed, "play", &ask(None)).await.unwrap_err();
    assert_eq!((p.status, p.code.as_str()), (404, "WM4001"));
}

// On a host: the server calls `uiCommand` with the name, WittyDVD's own process answers with an Answer, and a
// command it doesn't have is 404 WM4001.
#[tokio::test(flavor = "multi_thread")]
async fn a_command_runs_in_the_module_on_the_host() {
    let exe = std::env::current_exe().unwrap().to_string_lossy().into_owned();
    let (_dir, h) = made_up_host_running(vec![exe, "--exact".into(), "tests::child".into(), "--nocapture".into()]);
    let admin = witty_host::people().into_iter().find(|p| p.admin).expect("an administrator");
    let req = witty::module::CommandRequest { screen: "detail".into(), item: Some("dvd-1".into()), ..Default::default() };
    let a = h.command(Some(&admin), "choose", &req).await.unwrap();
    assert_eq!(a, witty::Answer::errors([("ttn", "Say which title.")]));
    let p = h.command(Some(&admin), "eject", &req).await.unwrap_err();
    assert_eq!((p.status, p.code.as_str()), (404, "WM4001"));
    h.stop().await;
}

// sdui_test.go: the file belongs to this module and its sections are the sources it answers.
#[test]
fn the_screens_match_the_manifest() {
    let m = file("witty.json");
    let ui = file("screens.json");
    assert_eq!(ui["module"].as_str().unwrap_or("wittydvd"), m["id"].as_str().unwrap());
    assert!(m["ui"]["documents"].as_array().unwrap().iter().any(|d| d == "screens.json"));
    assert_eq!(m["api"], "7");
    assert!(ui["settings"].as_array().is_none_or(Vec::is_empty), "screens.json declares settings: the module reads none of its own");
    let sources = ui["sources"].as_array().unwrap();
    for s in sources {
        let t = s["type"].as_str().unwrap();
        assert!(t.starts_with("wittydvd."), "{t}");
        assert_eq!(s["pageKinds"], json!(["detail"]), "{t}: a disc's section is on a title's page only");
        assert_eq!(s["params"][0]["name"], "item", "{t} takes its page's title");
    }
    assert_eq!(ui["inserts"].as_array().unwrap().len(), sources.len(), "a section for every source");
}

// DVD-001..006 on discs the engine really reads: its page, ranking and guide, as the module shows them.
fn synth(d: &witty_dvd::testkit::FxDisc) -> (DiscInfo, witty_dvd::player::Guide, testkit::TempDir) {
    let dir = testkit::TempDir::new().unwrap();
    d.write_folder_at(dir.path()).unwrap();
    let o = witty_dvd::Opened::open(dir.path()).unwrap();
    let (info, g) = engine_glue::analyze(&o);
    o.close().unwrap();
    (info, g, dir)
}

#[test]
fn a_real_disc_is_a_page_a_ranking_and_a_guide() {
    let (info, g, _d) = synth(&testkit::simple_movie());
    let rank = info.rank.as_ref().unwrap();
    assert_eq!((info.kind.as_str(), info.engine_main, rank.main), ("dvd", 1, 1));
    assert!(!info.scrambled && rank.confidence > 0.0 && !rank.level.is_empty());
    let page = info.page.as_ref().unwrap();
    let main = page.main.as_ref().unwrap();
    assert_eq!(main.ttn, 1);
    assert_eq!(main.chapters.len(), 30);
    assert_eq!(main.audio.len(), 2);
    assert_eq!(main.subtitles.len(), 3);
    assert_eq!(g.feature.as_ref().unwrap().title, 1);
    // The film is the page's film; a chosen title takes its place and the film is one of the others.
    let chosen = info.clone().with_main(3).page.unwrap();
    assert_eq!(chosen.main.as_ref().unwrap().ttn, 3);
    assert!(chosen.extras.iter().any(|t| t.ttn == 1), "the engine's pick isn't among the others");
    assert!(chosen.extras.windows(2).all(|w| w[0].duration_sec >= w[1].duration_sec), "the others aren't longest first");
    // The Rows of a real disc's sections all answer.
    let none = Labels::default();
    for n in sources::NAMES {
        let _ = rows_of(&info, &none, None, ADMIN, n);
    }
    assert_eq!(rows_of(&info, &none, None, VIEWER, "wittydvd.feature").len(), 2);
    assert_eq!(rows_of(&info, &none, None, VIEWER, "wittydvd.scenes").len(), 30);
    assert!(rows_of(&info, &none, None, VIEWER, "wittydvd.copy").is_empty(), "a viewer is told of mending only when there is some");
    let copy = rows_of(&info, &none, None, ADMIN, "wittydvd.copy");
    assert_eq!(copy.last().unwrap()["id"], "diagnose", "an administrator may check the disc");
}

/// A file on this computer, read by range as the host's `readItemFile` would give it.
struct OnDisk(std::path::PathBuf);

impl Fetch for OnDisk {
    fn fetch(&self, offset: u64, length: usize) -> io::Result<Vec<u8>> {
        use std::io::{Read, Seek, SeekFrom};
        let mut f = std::fs::File::open(&self.0)?;
        f.seek(SeekFrom::Start(offset))?;
        let mut out = Vec::with_capacity(length);
        f.take(length as u64).read_to_end(&mut out)?;
        Ok(out)
    }
}

// LIB-021: a disc folder is one disc whatever the case of its names. The library's scan finds `video_ts` in any
// case (wms-scan names/discs.rs); the module then reads and plays a disc whose folder and files are all lower case.
#[test]
fn a_lower_case_video_ts_folder_opens_and_plays() {
    let dir = testkit::TempDir::new().unwrap();
    testkit::simple_movie().write_folder_at(dir.path()).unwrap();
    let low = dir.path().join("video_ts");
    std::fs::rename(dir.path().join("VIDEO_TS"), &low).unwrap();
    let mut names: Vec<String> = std::fs::read_dir(&low).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    for n in &names {
        std::fs::rename(low.join(n), low.join(n.to_lowercase())).unwrap();
    }
    let paths: Vec<std::path::PathBuf> = names.iter().map(|n| low.join(n.to_lowercase())).collect();
    assert!(paths.iter().any(|p| p.ends_with("video_ts.ifo")) && paths.iter().any(|p| p.ends_with("vts_01_1.vob")));
    let files = paths
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            ItemFile {
                index: i as i64,
                name: name.clone(),
                size: std::fs::metadata(p).unwrap().len() as i64,
                mime: None,
                path: format!("Film/video_ts/{name}"),
                ..Default::default()
            }
        })
        .collect();
    let item = Item { id: "7".into(), kind: "dvd-folder".into(), title: "Film".into(), files, ..Default::default() };
    let make = |index: i64, size: u64| -> Arc<dyn Image> { Arc::new(Reader::new(OnDisk(paths[index as usize].clone()), size)) };
    let fs = open_with(&item, make).unwrap();
    assert!(!fs.is_image());
    let o = witty_dvd::Opened::from_fs(fs, &item.title).unwrap();
    let (info, g) = engine_glue::analyze(&o);
    o.close().unwrap();
    assert_eq!((info.kind.as_str(), info.engine_main), ("dvd", 1));
    assert_eq!(info.page.as_ref().unwrap().main.as_ref().unwrap().chapters.len(), 30);
    assert_eq!(g.feature.as_ref().unwrap().title, 1, "the film plays");
}

#[test]
fn episodes_versions_and_decoys_of_real_discs() {
    let none = Labels::default();
    let (tv, _, _d) = synth(&testkit::tv_disc());
    let eps = rows_of(&tv, &none, None, VIEWER, "wittydvd.episodes");
    assert!(eps.len() >= 2, "{eps:?}");
    assert_eq!(eps[0]["title"], "Episode 1");
    // Each row says which title the episode is, and where in it one starts that has no title of its own.
    for (r, e) in eps.iter().zip(&tv.rank.as_ref().unwrap().episodes) {
        let from = if e.part { format!("&chapter={}&t={}", e.chapter, e.start_sec) } else { String::new() };
        assert_eq!(r["route"], format!("/play/disc/wittydvd/7?mode=title&ttn={}{from}", e.ttn));
    }
    let mut part = tv.clone();
    part.rank.as_mut().unwrap().episodes =
        vec![crate::model::Episode { index: 1, ttn: 3, start_sec: 1500.5, chapter: 6, part: true, ..Default::default() }];
    let eps = rows_of(&part, &none, None, VIEWER, "wittydvd.episodes");
    assert_eq!(eps[0]["route"], "/play/disc/wittydvd/7?mode=title&ttn=3&chapter=6&t=1500.5");
    // The cuts parental levels choose are in the film's own title, each played at its level.
    let cut = |levels: [i64; 2]| crate::model::Version {
        kind: "parental".into(),
        ttn: tv.engine_main,
        levels: levels.into(),
        ..Default::default()
    };
    part.rank.as_mut().unwrap().versions = vec![cut([2, 3]), cut([7, 8])];
    let cuts = rows_of(&part, &none, None, VIEWER, "wittydvd.versions");
    assert_eq!(cuts.len(), 2, "{cuts:?}");
    assert_eq!(cuts[0]["route"], format!("/play/disc/wittydvd/7?mode=title&ttn={}&parental=3", tv.engine_main));
    // Under a limit, a cut plays at a level the limit allows, and one that only looser levels choose isn't offered.
    let req = SourceRequest::default();
    for (parental, ends) in [(8, vec!["=3", "=8"]), (7, vec!["=3", "=7"]), (6, vec!["=3"]), (2, vec!["=2"]), (1, vec![])] {
        let r = Rows {
            source: "wittydvd.versions",
            item: "7",
            info: &part,
            labels: &none,
            choice: None,
            who: VIEWER,
            req: &req,
            play_extra: "",
            parental,
            pictures: &BTreeMap::new(),
        };
        let rows = r.rows();
        assert_eq!(rows.len(), ends.len(), "limit {parental}");
        assert!(rows.iter().zip(ends).all(|(r, e)| r["route"].as_str().unwrap().ends_with(e)), "limit {parental}: {rows:?}");
    }
    let (multi, _, _e) = synth(&testkit::multi_angle());
    let v = rows_of(&multi, &none, None, VIEWER, "wittydvd.versions");
    assert!(v.iter().all(|r| r["route"].as_str().unwrap().starts_with("/play/disc/wittydvd/7?mode=title&ttn=")), "{v:?}");
    let (decoys, _, _f) = synth(&testkit::decoy99());
    assert!(decoys.rank.as_ref().unwrap().decoys > 0);
    let why = rows_of(&decoys, &none, None, VIEWER, "wittydvd.why");
    assert!(why.iter().any(|r| r["id"] == "decoys"), "{why:?}");
    assert!(decoys.page.as_ref().unwrap().hidden > 0, "the decoys aren't counted as hidden");
    assert!(decoys.page.as_ref().unwrap().extras.len() < 90, "decoys are listed as extras");
}

/// Under the film, Why says in full why the engine picked it and which title came next, when it isn't sure or the
/// next best is close; a sure pick far ahead shows no such row.
#[test]
fn why_names_the_next_best_when_it_matters() {
    let none = Labels::default();
    let detail = |info: &DiscInfo| rows_of(info, &none, None, VIEWER, "wittydvd.why").into_iter().find(|r| r["id"] == "why-detail");
    let mut info = Fixed::info(Want::default());
    assert!(detail(&info).is_none(), "a sure pick gets no detail row");
    let rk = info.rank.as_mut().unwrap();
    rk.level = "medium".into();
    rk.confidence = 0.6;
    rk.runner_up = 1;
    rk.margin = 8.0;
    rk.reason = "Title 2 is the main feature because it has the most distinct video. Title 1 comes second, 8.0 points behind.".into();
    let r = detail(&info).expect("a detail row");
    assert_eq!(r["title"], "Next best: Title 1");
    assert_eq!(r["subtitle"], info.rank.as_ref().unwrap().reason.as_str());
    let why = rows_of(&info, &none, None, VIEWER, "wittydvd.why");
    assert_eq!(why[1]["id"], "why-detail", "the detail sits right under the film: {why:?}");
    assert!(why[0]["subtitle"].as_str().unwrap().contains("60% sure"), "{why:?}");
    // A chosen film is the administrator's word: no engine detail.
    let c = Choice { ttn: 1, by: "1".into() };
    assert!(!rows_of(&info, &none, Some(&c), VIEWER, "wittydvd.why").iter().any(|r| r["id"] == "why-detail"));
    // A real disc: three variants of the film a second apart; the next best is close behind.
    let (info, _, _d) = synth(&testkit::credit_variants());
    let rk = info.rank.as_ref().unwrap();
    assert!(rk.runner_up > 0 && rk.reason.contains("is the main feature because"), "{rk:?}");
    let r = detail(&info).expect("a detail row on a close call");
    assert!(r["title"].as_str().unwrap().starts_with("Next best: Title "), "{r:?}");
    assert_eq!(r["subtitle"], rk.reason.as_str());
}

#[test]
fn an_encrypted_disc_gets_a_plain_refusal() {
    let mut info = Fixed::info(Want { page: true });
    info.scrambled = true;
    info.label = "FILM_DISC".into();
    info.page = None;
    let none = Labels::default();
    let r = rows_of(&info, &none, None, VIEWER, "wittydvd.refusal");
    assert_eq!(r.iter().map(|r| r["id"].as_str().unwrap()).collect::<Vec<_>>(), ["refused", "disc", "film"]);
    assert_eq!(r[0]["badges"][0], "Encrypted");
    assert_eq!(r[1]["title"], "Disc · FILM_DISC");
    for s in ["wittydvd.feature", "wittydvd.scenes", "wittydvd.bonus", "wittydvd.menus", "wittydvd.episodes", "wittydvd.versions"] {
        assert!(rows_of(&info, &none, None, ADMIN, s).is_empty(), "{s} of a disc that can't play");
    }
}

/// An engine that has analyzed one real disc.
struct Synth(DiscInfo, witty_dvd::player::Guide);

impl Engine for Synth {
    async fn disc(&self, _: &Item, _: Want) -> Result<DiscInfo, Problem> {
        Ok(self.0.clone())
    }
    async fn rank_again(&self, _: &Item) -> Result<DiscInfo, Problem> {
        Ok(self.0.clone())
    }
    async fn guide(&self, _: &Item) -> Result<witty_dvd::player::Guide, Problem> {
        Ok(self.1.clone())
    }
}

#[tokio::test]
async fn the_guide_and_a_chosen_title_open_the_disc() {
    let (info, g, _d) = synth(&testkit::multi_angle());
    let e = Synth(info, g);
    let s = Fake::as_person(2, false);
    let guide = routes::do_guide(&s, &e, "7").await.unwrap().0;
    assert_eq!(guide["kind"], "dvd");
    assert_eq!(guide["feature"]["id"], "feature");
    let play = routes::do_play(&s, &e, "7", routes::PlayBody { id: "feature".into() }).await.unwrap().0;
    assert_eq!(play["start"]["mode"], "title");
    let angle =
        guide["versions"].as_array().unwrap().iter().find_map(|v| v["id"].as_str().filter(|i| i.starts_with("angle:") && *i != "angle:1"));
    let angle = angle.expect("a multi-angle disc has angle versions");
    let play = routes::do_play(&s, &e, "7", routes::PlayBody { id: angle.into() }).await.unwrap().0;
    assert!(play["angle"].as_i64().unwrap() > 1, "{play}");
    assert_eq!(routes::do_play(&s, &e, "7", routes::PlayBody { id: "episode:40".into() }).await.unwrap_err().status, 404);
    assert_eq!(routes::do_guide(&Fake::as_person(3, false), &e, "7").await.unwrap_err().status, 404);
    assert_eq!(routes::do_guide(&Fake::default(), &e, "7").await.unwrap_err().status, 401);
}

#[test]
fn chapter_names_and_the_host_requests() {
    let media = witty_disc_session::Media {
        kind: "clip".into(),
        token: "t1".into(),
        container: "mpeg".into(),
        files: vec!["VIDEO_TS/VTS_01_1.VOB".into()],
        extents: vec![[0, 0, 2048], [0, -1, 0]],
        video: 0xe0,
        audio: 0x80,
        ..Default::default()
    };
    let opts = witty_disc_routes::StreamOptions {
        audio: 0x80,
        aspect: "16:9".into(),
        low_power: true,
        start: 12.5,
        angle: 2,
        ..Default::default()
    };
    let b = engine_glue::transcode_body("7", &media, &opts);
    assert_eq!((b["item"].as_str(), b["profile"].as_str(), b["start"].as_f64()), (Some("7"), Some("video-hls"), Some(12.5)));
    assert_eq!(b["media"]["extents"], json!([[0, 0, 2048], [0, -1, 0]]), "the extents went as they are");
    assert_eq!((b["aspect"].as_str(), b["lowPower"].as_bool(), b["angle"].as_i64()), (Some("16:9"), Some(true), Some(2)));
    assert_eq!(b["output"], json!({"format": "hls", "to": "stream"}));
    assert!(b.get("maxHeight").is_none(), "no limit unless one is asked for");
    // disc.playback 1.2: a preview asks for a smaller picture, and the host is told the tallest to make.
    let small = witty_disc_routes::StreamOptions { max_height: 360, ..opts.clone() };
    assert_eq!(engine_glue::transcode_body("7", &media, &small)["maxHeight"].as_i64(), Some(360));
    // Its `to`: a cut ends by itself, and the SDK's request has the length.
    assert!(b.get("length").is_none(), "the whole title unless a cut is asked for");
    let cut = witty_disc_routes::StreamOptions { length: 8.5, ..opts.clone() };
    let cut = engine_glue::typed(engine_glue::transcode_body("7", &media, &cut)).unwrap();
    assert_eq!(serde_json::to_value(cut).unwrap()["length"].as_f64(), Some(8.5));
    let st = engine_glue::still_body("7", &media, 30.0, "thumbs/7/t1-30000.jpg");
    assert_eq!(st["still"], true);
    assert_eq!(st["output"], json!({"format": "jpeg", "to": "data:thumbs/7/t1-30000.jpg"}));
    assert!(st["maxHeight"].as_i64().unwrap() > 0);
}

// ---------------------------------------------------------------------------------------------
// The disc check as a route and as the host's `disc` check (the 0.9 helper's `diagnose` call)
// ---------------------------------------------------------------------------------------------

/// Checks discs from folders on disk instead of the host: item 7 and 9 are the discs the library holds.
struct Folders(BTreeMap<String, std::path::PathBuf>);

impl Checks for Folders {
    async fn check(&self, item: &Item, o: witty_dvd::diagnose::DiscOptions, run: Option<String>) -> Result<CheckAnswer, Problem> {
        let path = self.0.get(&item.id).ok_or_else(|| Problem::new(422, "WD0422", "This disc can't be read", "no such folder"))?;
        let fs: Arc<dyn witty_disc_fs::DiscFs> = Arc::from(witty_disc_fs::open_path(path).unwrap());
        let seen = Arc::new(Mutex::new(vec![]));
        let s2 = seen.clone();
        let a = check::check_fs(fs, &o, move |f, _| s2.lock().unwrap().push(f));
        // With a run the host is told how far along the check is, always forward and never past the end.
        let fr = seen.lock().unwrap().clone();
        assert!(
            run.is_none() || (!fr.is_empty() && fr.windows(2).all(|w| w[0] <= w[1]) && fr.iter().all(|f| (0.0..=1.0).contains(f))),
            "{fr:?}"
        );
        Ok(a)
    }

    async fn discs(&self) -> Result<Vec<Item>, Problem> {
        Ok(self
            .0
            .keys()
            .map(|id| Item { id: id.clone(), kind: "dvd-iso".into(), title: format!("Disc {id}"), ..Default::default() })
            .collect())
    }
}

/// A check whose request goes away stops instead of reading the rest of the disc.
#[tokio::test]
async fn a_check_stops_when_its_request_goes_away() {
    let job = Arc::new(witty_dvd::diagnose::Reporting::new(|_, _| {}));
    let j = job.clone();
    let asked = async move {
        let _stop = check::StopOnDrop(move || j.collector().stop());
        std::future::pending::<()>().await;
    };
    assert!(tokio::time::timeout(std::time::Duration::from_millis(10), asked).await.is_err());
    assert!(witty_disc_check::Job::stopped(&*job));
}

#[tokio::test]
async fn a_disc_is_checked_by_an_administrator() {
    let t = testkit::simple_movie().write_folder().unwrap();
    let k = Folders(BTreeMap::from([("7".to_string(), t.path().to_path_buf())]));
    let body = || CheckBody { crawl: false, damage: false, run: Some("run-1".into()) };
    let a = check::do_check(&Fake::as_person(1, true), &k, "7", body()).await.unwrap().0;
    assert!(a.ok && !a.scrambled);
    assert!(a.findings.iter().any(|f| f.title == "This is a DVD") && a.findings.iter().any(|f| f.title == "How the main title was chosen"));
    // Not for people who aren't administrators, nor for nobody, nor for another module's disc.
    assert_eq!(check::do_check(&Fake::as_person(2, false), &k, "7", body()).await.err().unwrap().status, 403);
    assert_eq!(check::do_check(&Fake::default(), &k, "7", body()).await.err().unwrap().status, 401);
    assert_eq!(check::do_check(&Fake::as_person(1, true), &k, "8", body()).await.err().unwrap().status, 404);
    // The answer is JSON the host and the apps can read.
    let json = serde_json::to_value(&a).unwrap();
    assert_eq!(json["findings"][0]["severity"], "ok");
    assert_eq!(serde_json::from_value::<CheckAnswer>(json).unwrap(), a);
}

// SYS-168: one check at a time, eight more may wait, and the next is told to try again; a check that gives up
// leaves the line.
#[tokio::test]
async fn checks_wait_in_a_short_line() {
    use std::{future::Future, pin::pin, task::Poll};
    use witty_disc_check::{Line, MAX_WAITING};
    let line = Line::new();
    let first = check::turn_in(&line).await.unwrap();
    let mut waiting: Vec<_> = (0..MAX_WAITING).map(|_| Box::pin(check::turn_in(&line))).collect();
    for w in &mut waiting {
        assert!(std::future::poll_fn(|cx| Poll::Ready(w.as_mut().poll(cx).is_pending())).await);
    }
    let full = check::turn_in(&line).await.err().unwrap();
    assert_eq!((full.status, full.code.as_str(), full.title.as_str()), (429, "WD0429", "Too many checks are already waiting"));
    assert_eq!(full.fix, "Try again when one has finished.");
    waiting.pop();
    let mut next = pin!(check::turn_in(&line));
    assert!(std::future::poll_fn(|cx| Poll::Ready(next.as_mut().poll(cx).is_pending())).await, "room again");
    drop(first);
    let _second = waiting.remove(0).await.unwrap();
}

// A line that was closed because the module is stopping turns checks away with 503.
#[tokio::test]
async fn a_closed_line_says_the_checks_have_stopped() {
    let line = witty_disc_check::Line::new();
    line.close();
    let e = check::turn_in(&line).await.err().unwrap();
    assert_eq!((e.status, e.code.as_str(), e.title.as_str()), (503, "WD0503", "Checks have stopped"));
}

#[tokio::test]
async fn a_check_can_read_everything_to_look_for_damage() {
    // The made-up disc's video files hold only navigation packs and empty stretches, which is what a
    // damage scan reports as empty stretches.
    let t = testkit::simple_movie().write_folder().unwrap();
    let k = Folders(BTreeMap::from([("7".to_string(), t.path().to_path_buf())]));
    let asked = |damage| CheckBody { crawl: false, damage, run: Some("run-1".into()) };
    let plain = check::do_check(&Fake::as_person(1, true), &k, "7", asked(false)).await.unwrap().0;
    assert!(!plain.findings.iter().any(|f| f.title == "Long stretches of the video are empty" || f.title == "No damage found"));
    let a = check::do_check(&Fake::as_person(1, true), &k, "7", asked(true)).await.unwrap().0;
    let titles: Vec<&str> = a.findings.iter().map(|f| f.title.as_str()).collect();
    assert!(titles.contains(&"Long stretches of the video are empty"), "{titles:?}");
    // The scan comes after the check's own findings, and says where in the film: the main title.
    assert_eq!(titles[0], "This is a DVD");
    let empty = a.findings.iter().find(|f| f.title == "Long stretches of the video are empty").unwrap();
    assert_eq!(empty.severity, witty_dvd::diagnose::Severity::Warn);
    assert!(empty.details.iter().any(|d| d.contains("VTS_01_1.VOB, at sector") && d.contains("(the main title)")), "{:?}", empty.details);
    // The check's other findings are as they were.
    assert_eq!(a.findings[..plain.findings.len()], plain.findings[..]);
    assert_eq!(a.ok, plain.ok);
}

#[tokio::test]
async fn the_hosts_disc_check_says_which_discs_have_problems() {
    let good = testkit::simple_movie().write_folder().unwrap();
    let bad = testkit::simple_movie().write_folder().unwrap();
    for n in ["VIDEO_TS.IFO", "VIDEO_TS.BUP"] {
        std::fs::write(bad.path().join("VIDEO_TS").join(n), b"scratched").unwrap();
    }
    let none = Folders(BTreeMap::new());
    let r = check::do_library_check(&none).await.unwrap();
    assert!(r.ok && r.detail.as_deref() == Some("The library has no DVDs to check."));
    let k = Folders(BTreeMap::from([("7".to_string(), good.path().to_path_buf())]));
    let r = check::do_library_check(&k).await.unwrap();
    assert_eq!((r.ok, r.detail.as_deref(), r.fix), (true, Some("1 DVD checked, none has a problem."), None));
    let k = Folders(BTreeMap::from([("7".to_string(), good.path().to_path_buf()), ("9".to_string(), bad.path().to_path_buf())]));
    let r = check::do_library_check(&k).await.unwrap();
    assert!(!r.ok);
    let d = r.detail.unwrap();
    assert!(d.contains("Disc 9: The DVD can't be opened") && !d.contains("Disc 7"), "{d}");
    assert_eq!(r.fix.as_deref(), Some("Make a new copy of the disc. If the disc itself is scratched, clean it first."));
}

#[test]
fn the_manifest_declares_the_check() {
    let m = file("witty.json");
    assert_eq!(m["extends"]["checks"], json!([{"id": "disc", "label": "DVD discs", "process": "main"}]));
    // Diagnosing takes every image the shared check opens, and is told to stop.
    let endings: Vec<String> = witty_disc_check::DISC_ENDINGS.iter().map(|e| format!(".{e}")).collect();
    let kind = json!({"name": "dvd", "title": "DVD", "markers": ["VIDEO_TS"], "extensions": endings});
    assert_eq!(m["extends"]["diagnose"]["kinds"], json!([kind]));
    assert_eq!(m["extends"]["diagnose"]["options"], format!("views/{}", witty_disc_routes::views::DIAGNOSE_OPTIONS));
    assert!(m["events"]["subscribe"].as_array().unwrap().contains(&json!("task.cancelled")));
}

/// `wittydvd:diagnose` on a host: a folder and an image picked by their paths, and what isn't a DVD.
#[tokio::test(flavor = "multi_thread")]
async fn a_picked_folder_or_image_is_diagnosed_on_the_host() {
    use witty::host::DiagnoseCheckStatus as Status;
    let img = testkit::simple_movie().write_image(testkit::ImageOptions { udf: true, iso: true, ..Default::default() }).unwrap();
    let folder = testkit::simple_movie().write_folder().unwrap();
    let exe = std::env::current_exe().unwrap().to_string_lossy().into_owned();
    let (_dir, h) = made_up_host_running(vec![exe, "--exact".into(), "tests::child".into(), "--nocapture".into()]);
    for path in [img.path(), folder.path()] {
        let r = h.diagnose("dvd", path, json!({"damage": true, "crawl": true})).await.unwrap();
        assert!(r.checks.iter().any(|c| c.id == "this-is-a-dvd" && c.status == Status::Ok), "{r:?}");
        assert!(!r.summary.is_empty());
    }
    let other = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(other.path().join("BDMV")).unwrap();
    std::fs::write(other.path().join("BDMV/index.bdmv"), b"INDX0200").unwrap();
    let r = h.diagnose("dvd", other.path(), json!({})).await.unwrap();
    assert_eq!((r.checks.len(), r.checks[0].status, r.summary.as_str()), (1, Status::Fail, "This isn't a DVD."));
    let r = h.diagnose("dvd", &other.path().join("gone.iso"), json!({})).await.unwrap();
    assert_eq!(r.checks[0].id, "nothing-is-there");
    h.stop().await;
}

// ---------------------------------------------------------------------------------------------
// The Scenes shelf's pictures (pictures.rs)
// ---------------------------------------------------------------------------------------------

#[test]
fn a_scene_picture_is_taken_past_a_fade() {
    use crate::pictures::point;
    assert_eq!(point(100.0, 400.0), 105.0, "5 s into a long chapter");
    assert_eq!(point(0.0, 20.0), 2.0, "10% into a short one");
    assert_eq!(point(30.0, 30.0), 30.0, "a chapter with no length: its start");
    assert_eq!(point(30.0, 10.0), 30.0, "nor one that ends before it starts");
    assert_eq!(point(f64::NAN, 10.0), 0.0);
}

/// Makes stills as the host does (a file in the data folder), or refuses as a host without `transcode` does.
struct Stills {
    dir: std::path::PathBuf,
    asked: Mutex<Vec<witty::host::TranscodeRequest>>,
    refuse: bool,
}

impl Stills {
    fn new(dir: &std::path::Path, refuse: bool) -> Self {
        Self { dir: dir.to_owned(), asked: Mutex::default(), refuse }
    }
}

impl crate::pictures::Ask for Stills {
    async fn still(&self, req: &witty::host::TranscodeRequest) -> Result<(), Problem> {
        self.asked.lock().unwrap().push(req.clone());
        if self.refuse {
            return Err(Problem::new(403, "WM2003", "The module may not do this", "transcode"));
        }
        let to = req.output.as_ref().and_then(|o| o.to.as_deref()).and_then(|t| t.strip_prefix("data:")).expect("into the data folder");
        let f = self.dir.join(to);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, b"jpeg").unwrap();
        Ok(())
    }
}

/// The simple film as a folder item ("dvd-9"), its files' bytes, and what the engine says of it.
fn scene_disc() -> (Item, Vec<(String, Vec<u8>)>, DiscInfo) {
    let dir = testkit::TempDir::new().unwrap();
    testkit::simple_movie().write_folder_at(dir.path()).unwrap();
    let vts = dir.path().join("VIDEO_TS");
    let mut names: Vec<String> = std::fs::read_dir(&vts).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    let files: Vec<(String, Vec<u8>)> = names.iter().map(|n| (format!("Film/VIDEO_TS/{n}"), std::fs::read(vts.join(n)).unwrap())).collect();
    let item = Item {
        id: "dvd-9".into(),
        kind: "dvd-folder".into(),
        title: "Film".into(),
        files: files
            .iter()
            .enumerate()
            .map(|(i, (p, b))| ItemFile {
                index: i as i64,
                name: p.rsplit('/').next().unwrap_or(p).to_owned(),
                size: b.len() as i64,
                mime: None,
                path: p.clone(),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    };
    let o = witty_dvd::Opened::from_fs(open_mem(&item, &files), &item.title).unwrap();
    let (info, _) = engine_glue::analyze(&o);
    o.close().unwrap();
    (item, files, info)
}

fn open_mem(item: &Item, files: &[(String, Vec<u8>)]) -> Box<dyn witty_disc_fs::DiscFs> {
    open_with(item, |i, size| -> Arc<dyn Image> { Arc::new(Reader::new(Mem(files[i as usize].1.clone(), Arc::default()), size)) }).unwrap()
}

/// Where each wanted chapter of the film is, from a session of the disc, as the background job finds them.
fn scene_media(item: &Item, files: &[(String, Vec<u8>)], title: &Title, want: &[i64]) -> crate::pictures::Found {
    use witty_disc_session::Session as _;
    let mut s = witty_dvd::player::open_session(open_mem(item, files), false, engine_glue::session_prefs(&Default::default())).unwrap();
    let found = crate::pictures::chapter_media(&mut s, title, want);
    s.close().unwrap();
    found
}

fn scene_rows(info: &DiscInfo, item: &str, pictures: &BTreeMap<i64, String>) -> Vec<Value> {
    let req = SourceRequest { params: BTreeMap::from([("item".into(), json!(item))]), limit: Some(5000), ..Default::default() };
    let none = Labels::default();
    let r = Rows {
        source: "wittydvd.scenes",
        item,
        info,
        labels: &none,
        choice: None,
        who: VIEWER,
        req: &req,
        play_extra: "",
        parental: 0,
        pictures,
    };
    sections::answer(&r).items.into_iter().map(|m| json!(m)).collect()
}

// A chapter's card carries its picture once it is made, and only then; the source asks the engine for them.
#[tokio::test]
async fn scene_cards_carry_their_pictures_once_made() {
    let info = Fixed::info(Want { page: true });
    let s = scene_rows(&info, "7", &BTreeMap::from([(2, "0123456789abcdef".to_owned())]));
    assert!(s[0]["images"].is_null(), "{s:?}");
    assert_eq!(s[1]["images"]["backdrop"], "/api/v2/modules/wittydvd/discs/7/scene/2/2/0123456789abcdef", "the address has the version");
    assert_eq!(s[1]["route"], "/play/disc/wittydvd/7?mode=title&ttn=2&chapter=2", "the card plays as before");

    /// The engine that knows disc 7, with chapter 2 of its film made.
    struct Pictured;
    impl Engine for Pictured {
        async fn disc(&self, _: &Item, want: Want) -> Result<DiscInfo, Problem> {
            Ok(Fixed::info(want))
        }
        async fn rank_again(&self, _: &Item) -> Result<DiscInfo, Problem> {
            Ok(Fixed::info(Want::default()))
        }
        async fn guide(&self, _: &Item) -> Result<witty_dvd::player::Guide, Problem> {
            Ok(witty_dvd::player::Guide::default())
        }
        async fn scene_pictures(&self, _: &Item, title: &Title) -> BTreeMap<i64, String> {
            assert_eq!(title.ttn, 2, "the film's chapters");
            BTreeMap::from([(2, "v2".to_owned())])
        }
    }
    let ask = SourceRequest { params: BTreeMap::from([("item".into(), json!("7"))]), ..Default::default() };
    let viewer = Fake::as_person(2, false);
    let a = sources::answer(&viewer, &Pictured, "wittydvd.scenes", &ask).await.unwrap();
    let rows: Vec<Value> = a.items.into_iter().map(|m| json!(m)).collect();
    assert!(rows[0]["images"].is_null() && rows[1]["images"]["backdrop"] == "/api/v2/modules/wittydvd/discs/7/scene/2/2/v2", "{rows:?}");
    // Another section asks for none.
    let f = sources::answer(&viewer, &Pictured, "wittydvd.feature", &ask).await.unwrap();
    assert!(f.items.iter().all(|r| !r.contains_key("images")));
    // An engine with nowhere to keep pictures: the cards as they were.
    let plain = sources::answer(&viewer, &Fixed, "wittydvd.scenes", &ask).await.unwrap();
    assert!(plain.items.iter().all(|r| !r.contains_key("images")));
    // The picture route: nothing made for this disc is a 404, as is a chapter that isn't a number.
    let data = tempfile::tempdir().unwrap();
    for (ttn, n) in [("2", "2"), ("2", "x"), ("0", "1")] {
        assert_eq!(routes::do_scene(&viewer, Some(data.path()), "7", ttn, n, "v2").await.unwrap_err().status, 404);
    }
    assert_eq!(routes::do_scene(&viewer, None, "7", "2", "2", "v2").await.unwrap_err().status, 404);
    assert_eq!(routes::do_scene(&Fake::as_person(3, false), Some(data.path()), "7", "2", "2", "v2").await.unwrap_err().status, 404);
    assert_eq!(routes::do_scene(&Fake::default(), Some(data.path()), "7", "2", "2", "v2").await.unwrap_err().status, 401);
    // Made for disc 7 as the host has it: the route serves it at its version, and only there.
    let seven = Fake::as_person(2, false).item("7").await.unwrap();
    let media = witty_disc_session::Media { kind: "clip".into(), start_sec: 600.0, ..Default::default() };
    let key = engine_glue::key(&seven);
    crate::pictures::paint(&Stills::new(data.path(), false), data.path(), "7", &key, 2, vec![(2, Some((media, 605.0)))]).await.unwrap();
    let v = crate::pictures::version(&key, 2, 2, 600.0);
    assert_eq!(routes::do_scene(&viewer, Some(data.path()), "7", "2", "2", &v).await.unwrap(), b"jpeg");
    assert_eq!(routes::do_scene(&viewer, Some(data.path()), "7", "2", "2", &format!("{v}.jpg")).await.unwrap(), b"jpeg");
    assert_eq!(routes::do_scene(&viewer, Some(data.path()), "7", "2", "2", "0000000000000000").await.unwrap_err().status, 404);
    assert!(routes::SCENE_CACHE.contains("immutable") && routes::SCENE_CACHE.contains("max-age=31536000"));
}

// Each chapter of the film is asked of the host once: one frame a few seconds in, as a thumbnail with the disc's
// aspect, into the data folder; then the cards carry them and nothing is asked again.
#[tokio::test]
async fn the_scenes_pictures_are_asked_of_the_host_once() {
    use crate::pictures::{self, Index, Made};
    let (item, files, info) = scene_disc();
    let title = info.page.as_ref().unwrap().main.clone().expect("the film");
    assert!(title.chapters.len() >= 2, "{title:?}");
    let key = engine_glue::key(&item);
    let data = tempfile::tempdir().unwrap();
    let want = pictures::wanted(&title, &Made::default());
    assert_eq!(want.len(), title.chapters.len().min(pictures::MOST));
    let found = scene_media(&item, &files, &title, &want);
    assert_eq!(found.len(), want.len());
    let mut past_start = 0;
    for (i, (n, got)) in found.iter().enumerate() {
        let (m, at) = got.as_ref().expect("every chapter of the film plays");
        let c = &title.chapters[i];
        assert_eq!(c.n, *n);
        let end = title.chapters.get(i + 1).map_or(title.duration_sec, |x| x.start);
        let into = at - m.start_sec;
        assert!(
            (0.0..=pictures::LEAD_SEC + 1e-6).contains(&into) && into <= (end - c.start) * pictures::LEAD_SHARE + 1e-6,
            "chapter {n}: {into} s in"
        );
        past_start += usize::from(into > 0.0);
    }
    assert!(past_start > 0, "no picture is past its chapter's start");

    let ask = Stills::new(data.path(), false);
    let idx = pictures::paint(&ask, data.path(), &item.id, &key, title.ttn, found.clone()).await.unwrap();
    let asked = ask.asked.lock().unwrap().clone();
    assert_eq!(asked.len(), found.len(), "one still a chapter");
    for (req, (n, got)) in asked.iter().zip(&found) {
        let (m, at) = got.as_ref().unwrap();
        assert_eq!(
            (req.item.as_deref(), req.still, req.max_height, req.start),
            (Some("dvd-9"), Some(true), Some(pictures::HEIGHT), Some(*at))
        );
        assert_eq!(pictures::HEIGHT, 180);
        let dm = req.media.as_ref().expect("the chapter's media");
        assert_eq!(dm.files, m.files);
        assert_eq!(dm.extents, m.extents.iter().map(|e| e.to_vec()).collect::<Vec<_>>(), "the extents go as they are");
        assert_eq!(dm.start_sec, (m.start_sec != 0.0).then_some(m.start_sec));
        if m.aspect.is_empty() {
            assert!(req.aspect.is_none());
        } else {
            assert_eq!(req.aspect.as_deref(), Some(m.aspect.as_str()), "the disc's own aspect");
        }
        let out = serde_json::to_value(&req.output).unwrap();
        assert_eq!(out, json!({"format": "jpeg", "to": format!("data:scenes/dvd-9/{}-{n}.jpg", title.ttn)}));
    }
    // Kept for the disc: the cards carry them, and a page view asks for nothing more.
    let made = idx.title(title.ttn);
    assert_eq!(made.made.len(), found.len());
    assert_eq!(Index::read(data.path(), &item.id, &key), idx);
    assert!(pictures::wanted(&title, &made).is_empty(), "nothing is asked again");
    let rows = scene_rows(&info, "dvd-9", &made.made);
    assert_eq!(rows.len(), title.chapters.len());
    for ((r, c), (_, got)) in rows.iter().zip(&title.chapters).zip(&found) {
        let v = pictures::version(&key, title.ttn, c.n, got.as_ref().unwrap().0.start_sec);
        assert_eq!(made.made[&c.n], v);
        assert_eq!(r["images"]["backdrop"], json!(pictures::route("dvd-9", title.ttn, c.n, &v)));
    }
    let (first, v1) = (title.chapters[0].n, made.made[&title.chapters[0].n].clone());
    assert_eq!(pictures::picture(data.path(), &item, title.ttn, first, &v1).as_deref(), Some(&b"jpeg"[..]));
    assert!(pictures::picture(data.path(), &item, title.ttn, 999, &v1).is_none());
    assert!(made.made.values().collect::<BTreeSet<_>>().len() == made.made.len(), "each chapter has a version of its own");
    // The disc is swapped under the same item: the old pictures are gone at once, and the new ones have new
    // addresses, so a picture an app kept is never shown for the other disc.
    let mut other = item.clone();
    other.files[0].size += 1;
    let other_key = engine_glue::key(&other);
    assert!(pictures::picture(data.path(), &other, title.ttn, first, &v1).is_none());
    assert!(Index::read(data.path(), &item.id, &other_key).titles.is_empty());
    let swapped = Stills::new(data.path(), false);
    let idx2 = pictures::paint(&swapped, data.path(), &item.id, &other_key, title.ttn, found.clone()).await.unwrap();
    let made2 = idx2.title(title.ttn);
    let rows2 = scene_rows(&info, "dvd-9", &made2.made);
    for (a, b) in rows.iter().zip(&rows2) {
        assert!(b["images"]["backdrop"].is_string() && a["images"]["backdrop"] != b["images"]["backdrop"], "{a} / {b}");
    }
    let v2 = made2.made[&first].clone();
    assert!(pictures::picture(data.path(), &other, title.ttn, first, &v1).is_none(), "the old address is a 404");
    assert!(pictures::picture(data.path(), &other, title.ttn, first, &v2).is_some());
    assert!(pictures::picture(data.path(), &item, title.ttn, first, &v1).is_none(), "the old disc's index is gone");
    // Back to the first disc's pictures for the rest.
    pictures::paint(&Stills::new(data.path(), false), data.path(), &item.id, &key, title.ttn, found.clone()).await.unwrap();
    // A chapter the disc won't play is not asked for, and not again.
    let again = Stills::new(data.path(), false);
    let idx = pictures::paint(&again, data.path(), &item.id, &key, 99, vec![(1, None)]).await.unwrap();
    assert!(again.asked.lock().unwrap().is_empty());
    assert!(idx.title(99).none.contains(&1) && idx.title(title.ttn) == made);
    pictures::forget(data.path(), &item.id);
    assert!(Index::read(data.path(), &item.id, &key).titles.is_empty(), "the item went, and its pictures with it");
}

// A host that won't make stills leaves the cards as they were: the first refusal stops the job and nothing is
// counted as made. On the SDK's made-up host, a module without `transcode` is refused and one with it gets its
// still into the data folder.
#[tokio::test]
async fn a_host_that_refuses_stills_leaves_the_scenes_as_they_were() {
    use crate::pictures::{self, Index, Made};
    let (item, files, info) = scene_disc();
    let title = info.page.as_ref().unwrap().main.clone().expect("the film");
    let key = engine_glue::key(&item);
    let found = scene_media(&item, &files, &title, &pictures::wanted(&title, &Made::default()));
    let data = tempfile::tempdir().unwrap();
    let no = Stills::new(data.path(), true);
    let p = pictures::paint(&no, data.path(), &item.id, &key, title.ttn, found.clone()).await.unwrap_err();
    assert_eq!(p.status, 403);
    assert_eq!(no.asked.lock().unwrap().len(), 1, "the first refusal stops it");
    let made = Index::read(data.path(), &item.id, &key).title(title.ttn);
    assert!(made.made.is_empty());
    assert!(scene_rows(&info, "dvd-9", &made.made).iter().all(|r| r["images"].is_null()));

    let (_dir, h) = made_up_host(|o| o.item_files("dvd-9", "lib-1", "dvd-folder", "Film", files.clone()));
    let one = vec![found[0].clone()];
    let refused = h.client_with(None, &["media.read".to_owned()]);
    assert!(pictures::paint(&refused, h.data(), &item.id, &key, title.ttn, one.clone()).await.is_err());
    assert!(Index::read(h.data(), &item.id, &key).title(title.ttn).made.is_empty());
    let granted = h.client(None);
    let idx = pictures::paint(&granted, h.data(), &item.id, &key, title.ttn, one).await.unwrap();
    assert!(idx.title(title.ttn).made.contains_key(&found[0].0), "{idx:?}");
    assert!(h.data().join(pictures::file("dvd-9", title.ttn, found[0].0)).is_file());
    h.stop().await;
}

/// How often the module called the made-up host's `operation`, and how many of those calls were refused.
fn host_calls(h: &witty_host::WittyHost, operation: &str) -> (usize, usize) {
    let calls: Vec<_> = h.record().since(0).into_iter().filter(|e| e.data["operation"] == operation).collect();
    (calls.len(), calls.iter().filter(|e| !e.data["refused"].is_null()).count())
}

/// Waits (at most two minutes) until `done` says so.
async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let end = std::time::Instant::now() + std::time::Duration::from_secs(120);
    while !done() {
        assert!(std::time::Instant::now() < end, "waited two minutes for {what}");
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
}

// End to end, with WittyDVD's own process on the SDK's made-up host: the Scenes view goes out plain and starts
// one background job, which asks the host for one still a chapter; the cards then carry their pictures, served
// by the module's route to be kept for good; another view starts nothing. A host that refuses stills leaves the
// cards plain and is asked once.
#[tokio::test(flavor = "multi_thread")]
async fn the_scenes_view_gets_its_pictures_from_the_module_on_the_host() {
    let (_item, files, info) = scene_disc();
    let chapters = info.page.as_ref().unwrap().main.as_ref().unwrap().chapters.len();
    assert!(chapters >= 2);
    let exe = std::env::current_exe().unwrap().to_string_lossy().into_owned();
    let child = vec![exe, "--exact".into(), "tests::child".into(), "--nocapture".into()];
    let admin = witty_host::people().into_iter().find(|p| p.admin).expect("an administrator");
    let req = SourceRequest { params: BTreeMap::from([("item".into(), json!("dvd-9"))]), ..Default::default() };
    let index = |h: &witty_host::WittyHost| -> crate::pictures::Made {
        std::fs::read(h.data().join("scenes/dvd-9/index.json"))
            .ok()
            .and_then(|b| serde_json::from_slice::<crate::pictures::Index>(&b).ok())
            .and_then(|i| i.titles.into_values().next())
            .unwrap_or_default()
    };

    let disc = files.clone();
    let (_dir, h) = made_up_host_with(child.clone(), move |o| o.item_files("dvd-9", "lib-1", "dvd-folder", "Film", disc));
    let view = async |h: &witty_host::WittyHost| -> Vec<Value> {
        h.source(Some(&admin), "scenes", &req).await.unwrap().items.into_iter().map(|m| json!(m)).collect()
    };
    // Two people open the page at once: the cards go out plain, and one job makes the pictures.
    let (a, b) = tokio::join!(view(&h), view(&h));
    for rows in [&a, &b] {
        assert_eq!(rows.len(), chapters);
        assert!(rows.iter().all(|r| r["images"].is_null()), "a picture before any was made: {rows:?}");
    }
    until("the pictures", || index(&h).made.len() == chapters).await;
    assert_eq!(host_calls(&h, "transcode"), (chapters, 0), "one still a chapter: the job ran once");
    let rows = view(&h).await;
    let made = index(&h);
    for r in &rows {
        let n = r["id"].as_str().unwrap().trim_start_matches("scene-").parse::<i64>().unwrap();
        let addr = r["images"]["backdrop"].as_str().unwrap_or_else(|| panic!("no picture: {r}"));
        assert!(addr.ends_with(&format!("/scene/{}/{n}/{}", info.engine_main, made.made[&n])), "{addr}");
    }
    // The module serves it from its route, to be kept for good.
    let path = rows[0]["images"]["backdrop"].as_str().unwrap().trim_start_matches("/api/v2/modules/wittydvd").to_owned();
    let got = h.request(Some(&admin), axum::http::Request::get(&path).body(axum::body::Body::empty()).unwrap()).await.unwrap();
    assert_eq!(got.status(), 200, "{path}");
    assert_eq!(got.headers()["cache-control"], routes::SCENE_CACHE);
    // Another view asks for nothing more.
    let again = view(&h).await;
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    assert_eq!(again, rows);
    assert_eq!(host_calls(&h, "transcode"), (chapters, 0), "a second view started a job");
    h.stop().await;

    // A host that refuses stills: `transcode` made optional and not granted.
    let (_dir, h) = made_up_host_with(child, move |mut o| {
        for p in &mut o.manifest.permissions {
            if p.capability == "transcode" {
                p.optional = true;
            }
        }
        o.refuse = vec!["transcode".into()];
        o.item_files("dvd-9", "lib-1", "dvd-folder", "Film", files)
    });
    assert!(view(&h).await.iter().all(|r| r["images"].is_null()));
    until("the refusal", || host_calls(&h, "transcode").1 > 0).await;
    let rows = view(&h).await;
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    assert_eq!(rows.len(), chapters);
    assert!(rows.iter().all(|r| r["images"].is_null()), "{rows:?}");
    assert_eq!(host_calls(&h, "transcode"), (1, 1), "the first refusal stops the job, and it isn't asked again");
    assert!(index(&h).made.is_empty());
    h.stop().await;
}

// A disc read on from the host takes few requests, and holds half a megabyte at most.
#[test]
fn reading_on_asks_the_host_seldom() {
    let data: Vec<u8> = (0..4_000_000u32).map(|i| (i % 249) as u8).collect();
    let asked: Arc<std::sync::Mutex<Vec<(u64, usize)>>> = Arc::default();
    let ahead = Arc::new(witty_disc_fs::ReadAhead::default());
    let r = Reader::new(Mem(data.clone(), asked.clone()), data.len() as u64).ahead(&ahead);
    let mut b = [0u8; 2048];
    for i in 0..1900usize {
        assert_eq!(r.read_at(&mut b, i as i64 * 2048).unwrap(), 2048);
        assert_eq!(b, data[i * 2048..(i + 1) * 2048], "sector {i}");
    }
    let asked = asked.lock().unwrap();
    assert!(asked.len() < 80, "{} requests", asked.len());
    assert!(asked.iter().all(|&(_, l)| l <= 512 * 1024));
}
