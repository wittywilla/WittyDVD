// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The DVD-Video engine of WittyDVD: it reads a disc's index files (IFO, with their BUP copies),
//! runs the disc's navigation commands in a small virtual machine, reads menus, buttons and
//! sub-pictures, and works out which title is the film. It is pure Rust with no network code and
//! no `unsafe`; it never decrypts anything, and a scrambled disc is refused.
//!
//! The module (`wittydvd`) and WittyMediaPlayer both use it.

pub mod analyze_open;
pub mod consistency;
pub mod diagnose;
pub mod episodes;
pub mod heuristics;
pub mod ifo;
pub mod interleave;
pub mod menu;
pub mod nav;
pub mod navpack;
pub mod open;
pub mod paths;
pub mod player;
#[cfg(test)]
mod rank_tests;
pub mod reach;
pub mod runs;
pub mod scale;
#[cfg(test)]
mod speed_tests;
pub mod spu;
pub mod subtitles;
pub mod tables;
pub mod titles;
#[cfg(any(test, feature = "testkit"))]
pub mod testkit;
pub mod vm;

#[cfg(test)]
mod engine_tests;

pub use analyze_open::*;
pub use consistency::*;
pub use episodes::*;
pub use heuristics::*;
pub use ifo::*;
pub use interleave::*;
pub use menu::*;
pub use nav::*;
pub use navpack::*;
pub use open::*;
pub use reach::*;
pub use runs::*;
pub use spu::*;
pub use subtitles::*;
pub use tables::*;
pub use vm::*;
// Both vm and nav have a `StepKind`: the root name is the navigator's (the VM's is `vm::StepKind`).
pub use nav::StepKind;
