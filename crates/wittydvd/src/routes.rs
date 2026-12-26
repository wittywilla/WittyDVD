// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The module's own routes (`api.json`): a disc's page and analysis, an administrator's choice of film and
//! names for titles and chapters. The disc-session routes (open, presentation, actions, subtitles, overlays,
//! close) are `witty-disc-routes`' and are mounted in [`router`]. Who may call each route is the host's to
//! check (`x-witty-auth`); the handlers check again, so a mistake in the manifest is not a hole.

use crate::{
    engine_glue::{Engine, Real, Want},
    host::{CxServer, Server, Who},
    model::{Analysis, Choice, DiscInfo},
    prefs::Prefs,
    store,
};
use axum::body::Bytes;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use witty::{
    Cx, Problem,
    host::Item,
    web::{Body, IntoResponse, Json, Path, Response, Router, delete, get, header, post, put},
};

/// The most a choice or a request to rank again may say.
pub const SMALL_BODY: usize = 4 << 10;

fn not_admin() -> Problem {
    Problem::new(403, "WM2007", "Only for administrators", "an administrator does this").fix("Use an administrator's account.")
}

fn nobody() -> Problem {
    Problem::new(401, "WM2006", "Nobody is signed in", "a disc's page is for people with an account")
}

fn who<S: Server>(s: &S) -> Result<Who, Problem> {
    s.who().ok_or_else(nobody)
}

fn admin<S: Server>(s: &S) -> Result<Who, Problem> {
    who(s).and_then(|w| if w.admin { Ok(w) } else { Err(not_admin()) })
}

/// A DVD item's kinds, as the host names them.
pub fn is_dvd(item: &Item) -> bool {
    item.kind.starts_with("dvd") || witty_disc_routes::is_ours(item, "wittydvd", &crate::engine_glue::KINDS)
}

/// The item of a route's id, as the person asking: one that isn't theirs to see, or isn't a DVD (a disc of
/// another module), is a 404.
pub async fn disc<S: Server>(s: &S, id: &str) -> Result<Item, Problem> {
    if !store::valid_id(id) {
        return Err(Problem::mismatch("the disc's id isn't one"));
    }
    let item = s.item(id).await?;
    // A disc the scan just listed has no player yet: it opens all the same.
    if !is_dvd(&item) && !witty_disc_routes::not_yet_taken(&item, &crate::engine_glue::KINDS) {
        return Err(Problem::new(404, "WM4001", "Not a DVD", "no such disc"));
    }
    Ok(item)
}

/// Reads a request's body, at most `max` bytes, as JSON; an empty body is `None`.
pub async fn read_json<T: for<'a> Deserialize<'a>>(body: Body, max: usize, what: &str) -> Result<Option<T>, Problem> {
    let bytes: Bytes = axum::body::to_bytes(body, max)
        .await
        .map_err(|_| Problem::new(413, "WM3003", "The body is too large", format!("at most {} KB", max / 1024)))?;
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(None);
    }
    serde_json::from_slice(&bytes).map(Some).map_err(|_| Problem::mismatch(format!("expected {what}")))
}

/// Which title is the film and why, for one person.
pub fn analysis(info: &DiscInfo, choice: Option<&Choice>, who: Who) -> Analysis {
    Analysis {
        kind: info.kind.clone(),
        ranked: info.rank.is_some(),
        pending: info.pending,
        main: choice.map_or(info.engine_main, |c| c.ttn),
        engine_main: info.engine_main,
        chosen: choice.cloned(),
        chosen_by: if choice.is_some() && who.admin { "admin".into() } else { String::new() },
        rank: info.rank.clone(),
        can_choose: who.admin,
        rank_error: info.rank_error.clone(),
        protected: info.scrambled,
    }
}

/// GET /discs/{item}: the disc's page: the film first, with its chapters, then bonus features, then shortcuts
/// into the disc's menus, with why the film is the film.
pub async fn do_page<S: Server, E: Engine>(s: &S, e: &E, id: &str) -> Result<Json<Value>, Problem> {
    who(s)?;
    let item = disc(s, id).await?;
    let choice = store::choice(s, id).await?;
    let mut info = e.disc(&item, Want { page: true }).await?;
    if let Some(c) = &choice {
        info = info.with_main(c.ttn);
    }
    if info.scrambled {
        return Err(
            Problem::new(403, "WD0403", "This disc is encrypted", "encrypted discs aren't supported").fix("Nothing was changed or copied.")
        );
    }
    let mut page = info.page.clone().ok_or_else(|| Problem::new(500, "WD0500", "The disc has no page", "the engine gave none"))?;
    store::labels(s, id).await?.apply(&mut page);
    let mut out = json!({"main": page.main, "extras": page.extras, "menus": page.menus, "rank": null});
    if page.hidden >= 0 {
        out["hidden"] = json!(page.hidden);
    }
    if let Some(rk) = &info.rank {
        let mut why = json!({"why": rk.why, "confidence": rk.confidence, "level": rk.level, "engineMain": rk.main, "decoys": rk.decoys});
        if let Some(c) = &choice {
            why["chosen"] = json!(c.ttn);
        }
        out["rank"] = why;
        if !rk.episodes.is_empty() {
            out["episodes"] = json!(rk.episodes);
        }
        if !rk.versions.is_empty() {
            out["versions"] = json!(rk.versions);
        }
    }
    Ok(Json(out))
}

/// GET /discs/{item}/analysis: anyone who may see the disc may read it; who chose is told to administrators only.
pub async fn do_analysis<S: Server, E: Engine>(s: &S, e: &E, id: &str) -> Result<Json<Analysis>, Problem> {
    let w = who(s)?;
    let item = disc(s, id).await?;
    let info = e.disc(&item, Want::default()).await?;
    Ok(Json(analysis(&info, store::choice(s, id).await?.as_ref(), w)))
}

/// What POST /discs/{item}/analysis may say.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RankBody {}

/// POST /discs/{item}/analysis: works the ranking out again. Administrators only.
pub async fn do_rank<S: Server, E: Engine>(s: &S, e: &E, id: &str, _body: RankBody) -> Result<Json<Analysis>, Problem> {
    let w = admin(s)?;
    let item = disc(s, id).await?;
    let info = e.rank_again(&item).await?;
    Ok(Json(analysis(&info, store::choice(s, id).await?.as_ref(), w)))
}

/// What PUT /discs/{item}/choice says.
#[derive(Debug, Deserialize)]
pub struct ChooseBody {
    /// The title that is the film.
    pub ttn: Option<i64>,
}

/// PUT /discs/{item}/choice {"ttn": n}: n is the disc's film, for everyone. Administrators only.
pub async fn do_choose<S: Server, E: Engine>(s: &S, e: &E, id: &str, body: ChooseBody) -> Result<Json<Analysis>, Problem> {
    let w = admin(s)?;
    let ttn = body.ttn.filter(|t| *t >= 0).ok_or_else(|| Problem::mismatch("Say which title: ttn."))?;
    let item = disc(s, id).await?;
    let info = e.disc(&item, Want::default()).await;
    // A title the engine knows nothing of can't be the film; while it can't say, the choice is kept as given.
    if let Ok(i) = &info
        && let Some(r) = &i.rank
        && !r.candidates.is_empty()
        && !r.candidates.iter().any(|c| c.ttn == ttn)
    {
        return Err(Problem::mismatch("This disc has no such title."));
    }
    let choice = Choice { ttn, by: w.id.clone() };
    store::set_choice(s, id, &choice).await?;
    Ok(Json(analysis(&info?, Some(&choice), w)))
}

/// DELETE /discs/{item}/choice: the engine's pick is the film again. Administrators only.
pub async fn do_clear_choice<S: Server, E: Engine>(s: &S, e: &E, id: &str) -> Result<Json<Analysis>, Problem> {
    let w = admin(s)?;
    let item = disc(s, id).await?;
    store::clear_choice(s, id).await?;
    let info = e.disc(&item, Want::default()).await?;
    Ok(Json(analysis(&info, None, w)))
}

/// What POST /discs/{item}/play says: one of the guide's ids.
#[derive(Debug, Default, serde::Deserialize)]
pub struct PlayBody {
    /// The choice's id (`feature`, `episode:2`, `angle:2`, `cut:3`, `parental:5`, `title:4`, `playall`).
    pub id: String,
}

/// The guide within the parental level an administrator set for discs.
async fn guide<S: Server, E: Engine>(s: &S, e: &E, item: &Item) -> Result<witty_dvd::player::Guide, Problem> {
    let limit = Prefs::from_values(&s.settings().await?).parental;
    Ok(e.guide(item).await?.within(i64::from(limit)))
}

/// GET /discs/{item}/guide: what the engine would play and what else can be asked for, by id.
pub async fn do_guide<S: Server, E: Engine>(s: &S, e: &E, id: &str) -> Result<Json<Value>, Problem> {
    who(s)?;
    let item = disc(s, id).await?;
    let g = guide(s, e, &item).await?;
    Ok(Json(serde_json::to_value(g).unwrap_or(Value::Null)))
}

/// POST /discs/{item}/play {id}: how to open the disc for a choice of the guide: the start, and the angle and
/// parental level to set first. The app opens the session (`POST /discs/{item}/sessions`) with them.
pub async fn do_play<S: Server, E: Engine>(s: &S, e: &E, id: &str, body: PlayBody) -> Result<Json<Value>, Problem> {
    who(s)?;
    let item = disc(s, id).await?;
    let g = guide(s, e, &item).await?;
    let c = witty_dvd::player::choose(&g, &body.id)
        .map_err(|r| Problem::new(404, "WD0404", "The disc has no such choice", r.message).fix("Ask for one of the guide's ids."))?;
    Ok(Json(json!({"start": c.start, "angle": c.angle, "parental": c.parental, "feature": c.feature})))
}

/// GET /discs/{item}/scene/{ttn}/{n}/{v}: a chapter's picture for the Scenes shelf at version `v`, once it is
/// made (`pictures.rs`); anyone who may see the disc. One not made (yet), or of another version (an old disc's),
/// is a 404: the shelf links only made ones, at their version now.
pub async fn do_scene<S: Server>(s: &S, dir: Option<&std::path::Path>, id: &str, ttn: &str, n: &str, v: &str) -> Result<Vec<u8>, Problem> {
    who(s)?;
    let item = disc(s, id).await?;
    let num = |x: &str| x.strip_suffix(".jpg").unwrap_or(x).parse::<i64>().ok().filter(|v| *v > 0);
    let none = || Problem::new(404, "WD0408", "No such picture", "it isn't made (yet)");
    let (Some(dir), Some(ttn), Some(n)) = (dir, num(ttn), num(n)) else { return Err(none()) };
    crate::pictures::picture(dir, &item, ttn, n, v.strip_suffix(".jpg").unwrap_or(v)).ok_or_else(none)
}

/// How long an app may keep a scene's picture: a year, never asking again.
pub const SCENE_CACHE: &str = "private, max-age=31536000, immutable";

async fn get_scene(cx: Cx, Path((id, ttn, n, v)): Path<(String, String, String, String)>) -> Result<Response, Problem> {
    let b = do_scene(&CxServer(&cx), witty::data().as_deref(), &id, &ttn, &n, &v).await?;
    // A version's picture never changes: another disc has other addresses.
    Ok(([(header::CONTENT_TYPE, "image/jpeg"), (header::CACHE_CONTROL, SCENE_CACHE)], b).into_response())
}

async fn get_page(cx: Cx, Path(id): Path<String>) -> Result<Json<Value>, Problem> {
    do_page(&CxServer(&cx), &Real(&cx), &id).await
}
async fn get_analysis(cx: Cx, Path(id): Path<String>) -> Result<Json<Analysis>, Problem> {
    do_analysis(&CxServer(&cx), &Real(&cx), &id).await
}
async fn post_analysis(cx: Cx, Path(id): Path<String>, body: Body) -> Result<Json<Analysis>, Problem> {
    let b = read_json::<RankBody>(body, SMALL_BODY, "a JSON body").await?.unwrap_or_default();
    do_rank(&CxServer(&cx), &Real(&cx), &id, b).await
}
async fn put_choice(cx: Cx, Path(id): Path<String>, body: Body) -> Result<Json<Analysis>, Problem> {
    let b = read_json::<ChooseBody>(body, SMALL_BODY, "{\"ttn\": n}").await?.ok_or_else(|| Problem::mismatch("Say which title: ttn."))?;
    do_choose(&CxServer(&cx), &Real(&cx), &id, b).await
}
async fn delete_choice(cx: Cx, Path(id): Path<String>) -> Result<Json<Analysis>, Problem> {
    do_clear_choice(&CxServer(&cx), &Real(&cx), &id).await
}
/// The Discs setup step (WEB-623): how DVDs start when their own settings don't say, and whether the insert
/// animation shows. It is the module's `dvdStart` and `insertFx`, also in its settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DiscSetup {
    /// `menu` (the disc's own start, with its menus) or `title` (straight into the film).
    pub dvd_start: String,
    /// The insert animation shows.
    pub insert_fx: bool,
}

/// The setup step's form, as the settings are now. Administrators only.
pub async fn do_setup<S: Server>(s: &S) -> Result<Json<DiscSetup>, Problem> {
    admin(s)?;
    let d = crate::prefs::defaults(s).await?;
    Ok(Json(DiscSetup { dvd_start: if d.start_title { "title" } else { "menu" }.into(), insert_fx: d.insert_fx }))
}

/// Saves the setup step into the module's settings; the host's `settings.changed` then sets every DVD's play
/// route again. Administrators only.
pub async fn do_setup_save<S: Server>(s: &S, b: DiscSetup) -> Result<Json<DiscSetup>, Problem> {
    admin(s)?;
    if !["menu", "title"].contains(&b.dvd_start.as_str()) {
        return Err(Problem::mismatch("dvdStart is menu or title"));
    }
    s.save_settings(BTreeMap::from([("dvdStart".into(), json!(b.dvd_start)), ("insertFx".into(), json!(b.insert_fx))])).await?;
    Ok(Json(b))
}

async fn get_setup(cx: Cx) -> Result<Json<DiscSetup>, Problem> {
    do_setup(&CxServer(&cx)).await
}
async fn put_setup(cx: Cx, body: Body) -> Result<Json<DiscSetup>, Problem> {
    let b = read_json::<DiscSetup>(body, SMALL_BODY, "{\"dvdStart\": \"menu\", \"insertFx\": true}")
        .await?
        .ok_or_else(|| Problem::mismatch("Say how discs start: dvdStart and insertFx."))?;
    do_setup_save(&CxServer(&cx), b).await
}
async fn get_guide(cx: Cx, Path(id): Path<String>) -> Result<Json<Value>, Problem> {
    do_guide(&CxServer(&cx), &Real(&cx), &id).await
}
async fn post_play(cx: Cx, Path(id): Path<String>, body: Body) -> Result<Json<Value>, Problem> {
    let b = read_json::<PlayBody>(body, SMALL_BODY, "{\"id\": \"feature\"}")
        .await?
        .ok_or_else(|| Problem::mismatch("Say which choice: id."))?;
    do_play(&CxServer(&cx), &Real(&cx), &id, b).await
}

/// The routes of `api.json`.
pub fn router() -> Router {
    // The disc sessions (open, presentation, action, close, menu pictures and sounds, subtitles) and their
    // limits are `witty-disc-routes`', mounted with WittyDVD's own opener and streamer (engine_glue.rs).
    let routes = crate::engine_glue::disc_routes();
    // The bytes of an image the host can't read itself (image_route.rs).
    let routes =
        if crate::image_route::BY_ROUTE { routes.route("/discs/{item}/image/{key}", get(crate::image_route::get_image)) } else { routes };
    routes
        .route("/discs/{item}", get(get_page))
        .route("/discs/{item}/analysis", get(get_analysis).merge(post(post_analysis)))
        .route("/discs/{item}/choice", put(put_choice).merge(delete(delete_choice)))
        .route("/discs/{item}/guide", get(get_guide))
        .route("/discs/{item}/scene/{ttn}/{n}/{v}", get(get_scene))
        .route("/discs/{item}/play", post(post_play))
        .route("/discs/{item}/check", post(crate::check::post_check))
        .route("/dialogs/disc-setup", get(get_setup).merge(put(put_setup)))
}
