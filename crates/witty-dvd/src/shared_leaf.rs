// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! Stand-ins for types that live in other Go files (`ifo.go`). The merge points these at the
//! real ones; see `docs/port-notes/leaf.md`.

/// The size of one DVD sector in bytes (`Sector` in `ifo.go`).
pub const SECTOR: usize = 2048;

/// One 8-byte navigation command (`Command` in `ifo.go`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Command(pub [u8; 8]);
