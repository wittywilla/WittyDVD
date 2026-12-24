// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The disc check as the module runs it (Go: `diagnose/job.go` and `handler.go`). The check itself is the
//! engine's (`witty_dvd::diagnose`). Here it is offered three ways:
//!
//! - `POST /discs/{item}/check` (`checkDisc`, administrators): checks one disc and answers every finding.
//!   The body may carry a job's `run`: progress is then reported to the host through `cx.progress`, and the
//!   menu crawl and the damage scan, which can take minutes, are the last parts of the bar.
//! - the host's diagnostics ask the `disc` check (`extends.checks`, `runCheck`): it checks the DVDs of the
//!   library, a few at a time, and says whether any of them has a problem.
//!
//! - `wittydvd:diagnose` (`extends.diagnose`, administrators): checks a folder or an image picked by its path, in
//!   a library or not, through WittyDisc's shared check. The host lets the module read it for that task only.
//!
//! One check runs at a time, with a short line behind it ([`LINE`]): a check reads a whole disc, and two at once
//! would only make both slower on a small computer.
//!
//! While anyone is playing something on the server, a running check rests after each read (SYS-168): the module
//! reads the host's activity when it starts (`getActivity`) and hears each change (`activity.changed`).

use crate::{
    host::{Server, Who},
    reader,
    routes::{SMALL_BODY, read_json},
};
use serde::{Deserialize, Serialize};
use std::{future::Future, sync::Arc};
use witty::{
    Cx, Problem,
    host::{DiagnoseReport, Item},
    module::{CheckResult, DiagnoseRequest},
};
use witty_disc_check::{
    DiscKind, Engine, Line, LineError, Turn,
    module::{self, Diagnose},
};
use witty_dvd::diagnose::{self, DiscOptions, Finding, Reporting, Severity};

/// The line every check of this process stands in, and rests by when the host is busy.
pub static LINE: Line = Line::new();

/// Tells the line how many play sessions are active: while there is one or more, a check rests after each read.
pub fn playing_now(line: &Line, playing: i64) {
    line.set_busy(playing > 0);
}

/// `activity.changed`: the data says how many play sessions are active now (`{"playing": n}`).
pub fn activity_changed(line: &Line, data: &serde_json::Value) {
    if let Some(n) = data.get("playing").and_then(serde_json::Value::as_i64) {
        playing_now(line, n);
    }
}

/// Reads the host's activity once (`getActivity`), as the module starts.
pub async fn read_activity(host: &witty::host::HostClient, line: &Line) -> Result<(), Problem> {
    playing_now(line, host.get_activity().await?.playing);
    Ok(())
}

/// Waits for a check's turn in the [`LINE`]. 429 when it is full.
async fn turn() -> Result<Turn<'static>, Problem> {
    turn_in(&LINE).await
}

/// Waits for a turn in `line`: 429 when it is full, 503 when it was closed.
pub async fn turn_in(line: &Line) -> Result<Turn<'_>, Problem> {
    line.turn().await.map_err(no_turn)
}

fn no_turn(e: LineError) -> Problem {
    match e {
        LineError::Full => Problem::new(429, "WD0429", "Too many checks are already waiting", "the disc check line is full")
            .fix("Try again when one has finished."),
        LineError::Closed => Problem::new(503, "WD0503", "Checks have stopped", "the module is stopping"),
    }
}

/// How many items one call for the library's DVDs asks for; the check goes on page after page to the end.
const PAGE: i64 = 200;

/// What POST /discs/{item}/check may say.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckBody {
    /// Press every menu button (can take minutes).
    #[serde(default)]
    pub crawl: bool,
    /// Read everything on the disc to look for damage (can take minutes).
    #[serde(default)]
    pub damage: bool,
    /// The job's run, to report progress to.
    #[serde(default)]
    pub run: Option<String>,
}

/// What a check found out about one disc.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CheckAnswer {
    /// No finding is a problem.
    pub ok: bool,
    /// Some of the sampled video is scrambled.
    pub scrambled: bool,
    /// The disc's own name: an image's volume label, or a folder's name.
    pub label: String,
    /// Everything found, in the order it was found.
    pub findings: Vec<Finding>,
}

/// Whether any finding is a problem.
pub fn is_ok(f: &[Finding]) -> bool {
    f.iter().all(|f| f.severity != Severity::Problem)
}

/// What checks a disc, as the module uses it.
pub trait Checks: Send + Sync {
    /// Checks the disc of an item. Progress goes to the job `run` when there is one.
    fn check(&self, item: &Item, o: DiscOptions, run: Option<String>) -> impl Future<Output = Result<CheckAnswer, Problem>> + Send;
    /// The DVDs of the library, as the person asking may see them.
    fn discs(&self) -> impl Future<Output = Result<Vec<Item>, Problem>> + Send;
}

/// The checks of this process.
pub struct Real<'a>(pub &'a Cx);

/// Checks a disc's files (blocking), reporting to the job.
#[cfg(test)]
pub fn check_fs(fs: Arc<dyn witty_disc_fs::DiscFs>, o: &DiscOptions, progress: impl Fn(f64, &str) + Send + Sync + 'static) -> CheckAnswer {
    check_job(&Reporting::new(progress), fs, o)
}

/// Checks a disc's files (blocking) with a job of the caller's, who can stop it.
fn check_job<F: Fn(f64, &str) + Send + Sync + 'static>(
    job: &Reporting<F>,
    fs: Arc<dyn witty_disc_fs::DiscFs>,
    o: &DiscOptions,
) -> CheckAnswer {
    let out = diagnose::check_all(job, &LINE, fs, o);
    let findings = job.collector().findings();
    CheckAnswer { ok: is_ok(&findings), scrambled: out.scrambled, label: out.label, findings }
}

/// Stops a check when the request that asked for it goes away: cancelled by the host or the administrator, or
/// closed by the browser.
pub(crate) struct StopOnDrop<F: Fn()>(pub(crate) F);

impl<F: Fn()> Drop for StopOnDrop<F> {
    fn drop(&mut self) {
        (self.0)();
    }
}

impl Checks for Real<'_> {
    async fn check(&self, item: &Item, o: DiscOptions, run: Option<String>) -> Result<CheckAnswer, Problem> {
        let host = self.0.host().clone();
        let cx = self.0.clone();
        let rt = tokio::runtime::Handle::current();
        let it = item.clone();
        let told = rt.clone();
        let job = Arc::new(Reporting::new(move |done: f64, note: &str| {
            if let Some(run) = &run {
                let r = witty::module::JobRun { run: run.clone(), ..Default::default() };
                // A progress report that can't be made doesn't stop the check.
                let _ = told.block_on(cx.progress(&r, done, note));
            }
        }));
        let _stop = StopOnDrop({
            let job = job.clone();
            move || job.collector().stop()
        });
        tokio::task::spawn_blocking(move || {
            let fs: Arc<dyn witty_disc_fs::DiscFs> = Arc::from(reader::open_item(&host, &rt, &it).map_err(unreadable)?);
            Ok(check_job(&job, fs, &o))
        })
        .await
        .map_err(|e| unreadable(format!("the check stopped: {e}")))?
    }

    async fn discs(&self) -> Result<Vec<Item>, Problem> {
        // Every DVD in the library, page by page.
        let mut all = Vec::new();
        let mut cursor = None;
        loop {
            let page = self
                .0
                .host()
                .list_items(&witty::host::ListItemsParams { kind: Some("dvd".into()), limit: Some(PAGE), cursor, ..Default::default() })
                .await?;
            all.extend(page.items.into_iter().filter(crate::routes::is_dvd));
            match page.next {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        // A disc the server named, or one the module's own scan claimed, is a film or a show to the host: it is
        // found by how it is kept, or by the module's word beside it.
        let mut seen: std::collections::HashSet<String> = all.iter().map(|i| i.id.clone()).collect();
        let kept = witty::host::ListItemsParams {
            r#where: Some(serde_json::json!({ "disc": crate::engine_glue::KINDS }).to_string()),
            ..Default::default()
        };
        let claimed = crate::engine_glue::KINDS.iter().map(|word| witty::host::ListItemsParams {
            module: Some("wittydvd".into()),
            module_kind: Some(word.to_string()),
            ..Default::default()
        });
        for ask in std::iter::once(kept).chain(claimed) {
            let mut cursor = None;
            loop {
                let p = witty::host::ListItemsParams { limit: Some(PAGE), cursor, ..ask.clone() };
                let page = self.0.host().list_items(&p).await?;
                // What the facet gives is a disc of ours by how it is kept, whatever its kind.
                let ours = |i: &Item| p.r#where.is_some() || crate::routes::is_dvd(i);
                all.extend(page.items.into_iter().filter(|i| ours(i) && seen.insert(i.id.clone())));
                match page.next {
                    Some(next) => cursor = Some(next),
                    None => break,
                }
            }
        }
        Ok(all)
    }
}

fn unreadable(e: impl std::fmt::Display) -> Problem {
    Problem::new(422, "WD0422", "This disc can't be read", e.to_string())
}

/// POST /discs/{item}/check: checks one disc. Administrators only.
pub async fn do_check<S: Server, K: Checks>(s: &S, k: &K, id: &str, body: CheckBody) -> Result<witty::web::Json<CheckAnswer>, Problem> {
    match s.who() {
        Some(Who { admin: true, .. }) => {}
        Some(_) => {
            return Err(
                Problem::new(403, "WM2007", "Only for administrators", "an administrator does this").fix("Use an administrator's account.")
            );
        }
        None => return Err(Problem::new(401, "WM2006", "Nobody is signed in", "a disc check is for administrators")),
    }
    let item = crate::routes::disc(s, id).await?;
    let o = DiscOptions { crawl: body.crawl, damage: body.damage, ..Default::default() }.with_bar();
    let _turn = turn().await?;
    Ok(witty::web::Json(k.check(&item, o, body.run).await?))
}

/// The host's `disc` check: the library's DVDs, each checked without pressing buttons. It says ok when
/// none has a problem, and otherwise which discs and what is wrong with them.
pub async fn do_library_check<K: Checks>(k: &K) -> Result<CheckResult, Problem> {
    let discs = k.discs().await?;
    let _turn = turn().await?;
    if discs.is_empty() {
        return Ok(CheckResult { ok: true, detail: Some("The library has no DVDs to check.".into()), fix: None });
    }
    let mut lines = Vec::new();
    let mut fix = None;
    for item in &discs {
        // A disc that can't be read at all is a finding of its own, not the end of the check.
        let a = match k.check(item, DiscOptions::default(), None).await {
            Ok(a) => a,
            Err(p) => {
                lines.push(format!("{}: {}", item.title, p.detail));
                fix.get_or_insert_with(|| "Make a new copy of the disc.".to_string());
                continue;
            }
        };
        for f in a.findings.iter().filter(|f| f.severity == Severity::Problem) {
            lines.push(format!("{}: {}", item.title, f.title));
            if fix.is_none() && !f.fix.is_empty() {
                fix = Some(f.fix.clone());
            }
        }
    }
    if lines.is_empty() {
        return Ok(CheckResult {
            ok: true,
            detail: Some(format!("{} checked, none has a problem.", diagnose_plural(discs.len()))),
            fix: None,
        });
    }
    Ok(CheckResult { ok: false, detail: Some(lines.join("\n")), fix })
}

fn diagnose_plural(n: usize) -> String {
    if n == 1 { "1 DVD".to_string() } else { format!("{n} DVDs") }
}

pub(crate) async fn post_check(
    cx: Cx,
    witty::web::Path(id): witty::web::Path<String>,
    body: witty::web::Body,
) -> Result<witty::web::Json<CheckAnswer>, Problem> {
    let b = read_json::<CheckBody>(body, SMALL_BODY, "a JSON body").await?.unwrap_or_default();
    do_check(&crate::host::CxServer(&cx), &Real(&cx), &id, b).await
}

pub(crate) async fn run_library_check(cx: Cx) -> Result<CheckResult, Problem> {
    do_library_check(&Real(&cx)).await
}

/// The engine's check of a DVD, for WittyDisc's check of a path.
pub fn engine(o: DiscOptions) -> Engine<'static> {
    Box::new(move |job, rest, fs| diagnose::check_all(job, rest, fs, &o).scrambled)
}

/// `extends.diagnose`: an administrator picked a folder or an image.
pub(crate) async fn run_diagnose(cx: Cx, req: DiagnoseRequest) -> Result<DiagnoseReport, Problem> {
    let (crawl, damage) = (module::chosen(&req, "crawl", false), module::chosen(&req, "damage", true));
    let o = DiscOptions { crawl, damage, ..Default::default() }.with_bar();
    let d = Diagnose { want: DiscKind::Dvd, damage, engine: Some(engine(o)), no_turn };
    module::diagnose(&cx, &LINE, &req, d).await
}
