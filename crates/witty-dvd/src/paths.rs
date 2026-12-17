// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! Stand-ins for what `paths.go` and `heuristics.go` give `open.go` (the next phase fills them in).

use crate::ifo::Disc;
use crate::open::TitleSummary;

impl Disc {
    /// TitleAngle flattens one title for one angle (Go: `TitleAngle`, paths.go).
    // PORT-TODO(paths.go)
    pub fn title_angle(&self, _number: i64, _angle: i64) -> Option<TitleSummary> {
        todo!("PORT-TODO(paths.go): Disc::title_angle")
    }

    /// The title the ranking puts first (Go: `Analyze(RankOptions{}).Candidates[0].summary`).
    // PORT-TODO(heuristics.go)
    pub(crate) fn ranked_main_title(&self) -> Option<TitleSummary> {
        todo!("PORT-TODO(heuristics.go): Disc::analyze")
    }
}
