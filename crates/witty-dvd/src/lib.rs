// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The DVD-Video engine of WittyDVD: it reads a disc's index files (IFO, with their BUP copies),
//! runs the disc's navigation commands in a small virtual machine, reads menus, buttons and
//! sub-pictures, and works out which title is the film. It is pure Rust with no network code and
//! no `unsafe`; it never decrypts anything, and a scrambled disc is refused.
//!
//! The module (`wittydvd`) and WittyMediaPlayer both use it.

pub mod consistency;
pub mod ifo;
pub mod nav;
pub mod navpack;
pub mod spu;
pub mod tables;
pub mod vm;

pub use consistency::*;
pub use ifo::*;
pub use nav::*;
pub use navpack::*;
pub use spu::*;
pub use tables::*;
pub use vm::*;
// Both vm and nav have a `StepKind`: the root name is the navigator's (the VM's is `vm::StepKind`).
pub use nav::StepKind;
