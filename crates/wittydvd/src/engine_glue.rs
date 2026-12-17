// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! Where the module meets the disc engine (`witty-dvd`). Everything that needs it is here and answers
//! "not wired in yet" (501) until the engine is merged; the routes call it through the [`Engine`] trait, so
//! they are complete and tested with a stand-in.

use crate::{
    host::Who,
    model::{Choice, DiscInfo, Labels},
};
use std::future::Future;
use witty::{
    Cx, Problem,
    host::Item,
    module::{SourceAnswer, SourceRequest},
};

/// What the page needs asked of the engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Want {
    /// The disc's page: titles with chapters, menus.
    pub page: bool,
}

/// What a source needs to build its rows.
#[derive(Debug, Clone)]
pub struct Rows<'a> {
    /// The source, as `wittydvd.<name>`.
    pub source: &'a str,
    /// What the engine says.
    pub info: &'a DiscInfo,
    /// The names given to titles and chapters.
    pub labels: &'a Labels,
    /// The film chosen by an administrator.
    pub choice: Option<&'a Choice>,
    /// Who is looking.
    pub who: Who,
    /// What the source was asked.
    pub req: &'a SourceRequest,
}

/// The disc engine, as the module uses it.
pub trait Engine: Send + Sync {
    /// What the engine says of a DVD item: kept in the analysis cache by the disc's key.
    fn disc(&self, item: &Item, want: Want) -> impl Future<Output = Result<DiscInfo, Problem>> + Send;
    /// Has the ranking worked out again, for an administrator.
    fn rank_again(&self, item: &Item) -> impl Future<Output = Result<DiscInfo, Problem>> + Send;
    /// The rows of one of the page's sections (`wittydvd.feature`, `scenes`, `episodes`, `versions`, `bonus`,
    /// `menus`, `why`, `copy`, `refusal`).
    fn rows(&self, r: &Rows<'_>) -> Result<SourceAnswer, Problem>;
}

/// The engine of this process.
pub struct Real<'a>(pub &'a Cx);

fn not_wired(what: &str) -> Problem {
    Problem::new(501, "WD0501", "The disc engine isn't wired in yet", format!("{what} needs the engine, which is being ported"))
}

impl Engine for Real<'_> {
    async fn disc(&self, _item: &Item, _want: Want) -> Result<DiscInfo, Problem> {
        // PORT-TODO(engine): open the item's disc through `reader::open_item` (a `witty_disc_fs::DiscFs`), read
        // it with `witty_dvd::open` (Go: `dvd.Open`, open.go), rank it (`Rank`, heuristics.go; episodes.go) and
        // build the page (`api.Page` from the titles: nav.go, menu.go). Keep the answer in a
        // `disckey::Cache<DiscInfo>` under `disckey::of_item`.
        let _ = self.0;
        Err(not_wired("A disc's page and ranking"))
    }

    async fn rank_again(&self, _item: &Item) -> Result<DiscInfo, Problem> {
        // PORT-TODO(engine): drop the cache entry for the disc's key and rank again (Go: the server's
        // `POST /discs/{id}/rank`, internal/server/api_discrank.go, and `dvdsession.Analyze`).
        Err(not_wired("Ranking a disc again"))
    }

    fn rows(&self, r: &Rows<'_>) -> Result<SourceAnswer, Problem> {
        // PORT-TODO(engine): the rows of each section, from api/sources.go (`view.feature`, `scenes`, `bonus`,
        // `menus`, `episodes`, `versions`, `why`, `copy`, `refusal`), as the parity rows DVD-008 to DVD-016 say.
        Err(not_wired(&format!("The section {}", r.source)))
    }
}
