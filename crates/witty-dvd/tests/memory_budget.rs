// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The memory the engine may use on the worst disc there is (Go: the allocation half of
//! `TestStressDiscIsBounded`). Low-end machines are a first concern, so the bytes are counted, not
//! guessed: this test binary's allocator is wrapped by `cap`, which keeps the peak and the total.
//! It is a binary of its own so that no other test's allocations are counted.

#![cfg(feature = "testkit")]

use cap::Cap;
use std::alloc::System;
use witty_dvd::{RankOptions, testkit::*};

#[global_allocator]
static ALLOC: Cap<System> = Cap::new(System, usize::MAX);

/// The most the engine may hold at once while opening and ranking the stress disc, in MiB.
/// Measured 31 (2026-12-17, macOS arm64, debug and release alike).
const PEAK_MIB: usize = 48;
/// The most it may allocate in all while doing it, in MiB. Go allowed 192; Rust measured 104.
const TOTAL_MIB: usize = 160;

#[test]
fn stress_disc_memory_is_bounded() {
    let files = stress_disc(30).files();
    let before_total = ALLOC.total_allocated();
    let before_now = ALLOC.allocated();
    let o = open_fs(files);
    let r = o.disc.analyze(&RankOptions::default());
    assert!(r.main == 42 && r.decoys.len() == 98, "main {}, {} decoys", r.main, r.decoys.len());
    let total = (ALLOC.total_allocated() - before_total) >> 20;
    let peak = (ALLOC.max_allocated().saturating_sub(before_now)) >> 20;
    eprintln!("stress disc: peak {peak} MiB above the disc's own files, {total} MiB allocated in all");
    assert!(peak <= PEAK_MIB, "peak {peak} MiB, limit {PEAK_MIB} MiB");
    assert!(total <= TOTAL_MIB, "{total} MiB allocated in all, limit {TOTAL_MIB} MiB");
}
