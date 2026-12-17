// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The module's own routes (`api.json`): a disc's page and analysis, an administrator's choice of film and
//! names for titles and chapters. The disc-session routes (open, presentation, actions, subtitles, overlays,
//! close) are `witty-disc-routes`' and are mounted in [`router`]. Who may call each route is the host's to
//! check (`x-witty-auth`); the handlers check again, so a mistake in the manifest is not a hole.

use crate::{
    engine_glue::{Engine, Real, Want},
    host::{CxServer, Server, Who},
    model::{Analysis, Choice, DiscInfo, Labels, Page},
    sources, store,
};
use axum::body::Bytes;
use serde::Deserialize;
use serde_json::{Value, json};
use witty::{
    Cx, Problem,
    host::Item,
    web::{Body, Json, Path, Router, delete, get, post, put},
};

/// The most a choice or a request to rank again may say.
pub const SMALL_BODY: usize = 4 << 10;
/// The most a list of names may say.
pub const LABELS_BODY: usize = 256 << 10;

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
    item.kind.starts_with("dvd")
}

/// The item of a route's id, as the person asking: one that isn't theirs to see, or isn't a DVD (a disc of
/// another module), is a 404.
pub async fn disc<S: Server>(s: &S, id: &str) -> Result<Item, Problem> {
    if !store::valid_id(id) {
        return Err(Problem::mismatch("the disc's id isn't one"));
    }
    let item = s.item(id).await?;
    if !is_dvd(&item) {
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

/// Makes a chosen title the page's film: the title that was the film joins the others.
pub fn with_choice(page: &mut Page, choice: Option<&Choice>) {
    let Some(c) = choice else { return };
    if page.main.as_ref().is_some_and(|m| m.ttn == c.ttn) {
        return;
    }
    if let Some(i) = page.extras.iter().position(|t| t.ttn == c.ttn) {
        let chosen = page.extras.remove(i);
        if let Some(old) = page.main.replace(chosen) {
            page.extras.insert(0, old);
        }
    }
}

/// GET /discs/{id}: the disc's page: the film first, with its chapters, then bonus features, then shortcuts
/// into the disc's menus, with why the film is the film.
pub async fn do_page<S: Server, E: Engine>(s: &S, e: &E, id: &str) -> Result<Json<Value>, Problem> {
    who(s)?;
    let item = disc(s, id).await?;
    let info = e.disc(&item, Want { page: true }).await?;
    if info.scrambled {
        return Err(
            Problem::new(403, "WD0403", "This disc is encrypted", "encrypted discs aren't supported").fix("Nothing was changed or copied.")
        );
    }
    let mut page = info.page.clone().ok_or_else(|| Problem::new(500, "WD0500", "The disc has no page", "the engine gave none"))?;
    let choice = store::choice(s, id).await?;
    store::labels(s, id).await?.apply(&mut page);
    with_choice(&mut page, choice.as_ref());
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

/// GET /discs/{id}/analysis: anyone who may see the disc may read it; who chose is told to administrators only.
pub async fn do_analysis<S: Server, E: Engine>(s: &S, e: &E, id: &str) -> Result<Json<Analysis>, Problem> {
    let w = who(s)?;
    let item = disc(s, id).await?;
    let info = e.disc(&item, Want::default()).await?;
    Ok(Json(analysis(&info, store::choice(s, id).await?.as_ref(), w)))
}

/// What POST /discs/{id}/analysis may say.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RankBody {
    /// Ask a libbluray to compare: a Blu-ray's, and ignored for a DVD.
    #[serde(default)]
    pub second_opinion: bool,
}

/// POST /discs/{id}/analysis: works the ranking out again. Administrators only.
pub async fn do_rank<S: Server, E: Engine>(s: &S, e: &E, id: &str, _body: RankBody) -> Result<Json<Analysis>, Problem> {
    let w = admin(s)?;
    let item = disc(s, id).await?;
    let info = e.rank_again(&item).await?;
    Ok(Json(analysis(&info, store::choice(s, id).await?.as_ref(), w)))
}

/// What PUT /discs/{id}/choice says.
#[derive(Debug, Deserialize)]
pub struct ChooseBody {
    /// The title that is the film.
    pub ttn: Option<i64>,
}

/// PUT /discs/{id}/choice {"ttn": n}: n is the disc's film, for everyone. Administrators only.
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
    let choice = Choice { ttn, by: w.id };
    store::set_choice(s, id, &choice).await?;
    Ok(Json(analysis(&info?, Some(&choice), w)))
}

/// DELETE /discs/{id}/choice: the engine's pick is the film again. Administrators only.
pub async fn do_clear_choice<S: Server, E: Engine>(s: &S, e: &E, id: &str) -> Result<Json<Analysis>, Problem> {
    let w = admin(s)?;
    let item = disc(s, id).await?;
    store::clear_choice(s, id).await?;
    let info = e.disc(&item, Want::default()).await?;
    Ok(Json(analysis(&info, None, w)))
}

/// PUT /discs/{id}/labels: the names of a disc's titles and chapters, for everyone. Administrators only.
pub async fn do_labels<S: Server>(s: &S, id: &str, body: Labels) -> Result<Json<Labels>, Problem> {
    admin(s)?;
    // The disc has to be one this person may see, and this module's.
    disc(s, id).await?;
    Ok(Json(store::set_labels(s, id, &body).await?))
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
async fn put_labels(cx: Cx, Path(id): Path<String>, body: Body) -> Result<Json<Labels>, Problem> {
    let b = read_json::<Labels>(body, LABELS_BODY, "{titles, chapters}")
        .await?
        .ok_or_else(|| Problem::mismatch("expected {titles, chapters}"))?;
    do_labels(&CxServer(&cx), &id, b).await
}

/// The routes of `api.json`.
pub fn router() -> Router {
    // PORT-TODO(disc-routes): merge `witty_disc_routes::router(opener)` here, with WittyDVD's own `Opener`
    // (reader::open_item for the disc, prefs::Prefs from the module's settings, the host's transcode for the
    // stream). It serves open, get, action, close, menu overlay/highlight/effect, sound, still, subs and sub,
    // with the 16 open / 4 per account limits and the idle sweep.
    Router::new()
        .route("/discs/{id}", get(get_page))
        .route("/discs/{id}/analysis", get(get_analysis).merge(post(post_analysis)))
        .route("/discs/{id}/choice", put(put_choice).merge(delete(delete_choice)))
        .route("/discs/{id}/labels", put(put_labels))
}
