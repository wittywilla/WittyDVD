// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The disc check as the module runs it (Go: `diagnose/job.go` and `handler.go`). The check itself is the
//! engine's (`witty_dvd::diagnose`). Here it is offered two ways:
//!
//! - `POST /discs/{item}/check` (`checkDisc`, administrators): checks one disc and answers every finding.
//!   The body may carry a job's `run`: progress is then reported to the host through `cx.progress`, and the
//!   menu crawl and the damage scan, which can take minutes, are the last parts of the bar.
//! - the host's diagnostics ask the `disc` check (`extends.checks`, `runCheck`): it checks the DVDs of the
//!   library, a few at a time, and says whether any of them has a problem.
//!
//! One check runs at a time, with a short line behind it ([`Line`]): a check reads a whole disc, and two at once
//! would only make both slower on a small computer. Only the host's library items can be checked, so a check
//! never reads outside the libraries.

use crate::{
    host::{Server, Who},
    reader,
    routes::{SMALL_BODY, read_json},
};
use serde::{Deserialize, Serialize};
use std::{
    future::Future,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};
use tokio::sync::{Semaphore, SemaphorePermit};
use witty::{Cx, Problem, host::Item, module::CheckResult};
use witty_dvd::diagnose::{self, Collector, DiscOptions, Finding, Severity};

/// How many checks may wait for the one running (Go: `maxWaiting`).
pub const MAX_WAITING: usize = 8;

/// One check at a time, and at most [`MAX_WAITING`] more waiting their turn.
pub struct Line {
    gate: Semaphore,
    waiting: AtomicUsize,
}

impl Line {
    /// An empty line.
    pub const fn new() -> Self {
        Self { gate: Semaphore::const_new(1), waiting: AtomicUsize::new(0) }
    }

    /// Waits for this check's turn. 429 when the line is full.
    pub async fn turn(&self) -> Result<SemaphorePermit<'_>, Problem> {
        if let Ok(p) = self.gate.try_acquire() {
            return Ok(p);
        }
        if self.waiting.fetch_add(1, Ordering::SeqCst) >= MAX_WAITING {
            self.waiting.fetch_sub(1, Ordering::SeqCst);
            return Err(Problem::new(429, "WD0429", "Too many checks are already waiting", "the disc check line is full")
                .fix("Try again when one has finished."));
        }
        // Leaves the line however the wait ends, also when the caller gives up.
        struct Waiting<'a>(&'a AtomicUsize);
        impl Drop for Waiting<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }
        let _w = Waiting(&self.waiting);
        self.gate.acquire().await.map_err(|_| Problem::new(503, "WD0503", "Checks have stopped", "the module is stopping"))
    }
}

impl Default for Line {
    fn default() -> Self {
        Self::new()
    }
}

/// The line every check of this process stands in.
pub static LINE: Line = Line::new();

/// How many of the library's discs the host's `disc` check looks at.
pub const MOST_DISCS: usize = 20;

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
    /// The disc's name, when the check had to find it.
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
pub fn check_fs(fs: Arc<dyn witty_disc_fs::DiscFs>, o: &DiscOptions, progress: impl Fn(f64, &str) + Send + Sync + 'static) -> CheckAnswer {
    let job = Collector::with_progress(progress);
    let out = diagnose::check_all(&job, fs, o);
    let findings = job.findings();
    CheckAnswer { ok: is_ok(&findings), scrambled: out.scrambled, label: job.label(), findings }
}

impl Checks for Real<'_> {
    async fn check(&self, item: &Item, o: DiscOptions, run: Option<String>) -> Result<CheckAnswer, Problem> {
        let host = self.0.host().clone();
        let cx = self.0.clone();
        let rt = tokio::runtime::Handle::current();
        let it = item.clone();
        tokio::task::spawn_blocking(move || {
            let fs: Arc<dyn witty_disc_fs::DiscFs> = Arc::from(reader::open_item(&host, &rt, &it).map_err(unreadable)?);
            let progress = move |done: f64, note: &str| {
                if let Some(run) = &run {
                    let r = witty::module::JobRun { run: run.clone(), ..Default::default() };
                    // A progress report that can't be made doesn't stop the check.
                    let _ = rt.block_on(cx.progress(&r, done, note));
                }
            };
            Ok(check_fs(fs, &o, progress))
        })
        .await
        .map_err(|e| unreadable(format!("the check stopped: {e}")))?
    }

    async fn discs(&self) -> Result<Vec<Item>, Problem> {
        let page = self
            .0
            .host()
            .list_items(&witty::host::ListItemsParams { kind: Some("dvd".into()), limit: Some(MOST_DISCS as i64), ..Default::default() })
            .await?;
        Ok(page.items.into_iter().filter(crate::routes::is_dvd).take(MOST_DISCS).collect())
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
    let _turn = LINE.turn().await?;
    Ok(witty::web::Json(k.check(&item, o, body.run).await?))
}

/// The host's `disc` check: the library's DVDs, each checked without pressing buttons. It says ok when
/// none has a problem, and otherwise which discs and what is wrong with them.
pub async fn do_library_check<K: Checks>(k: &K) -> Result<CheckResult, Problem> {
    let discs = k.discs().await?;
    let _turn = LINE.turn().await?;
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
