// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! WittyDVD for a player: it turns the navigator's steps into what a window shows, on WittyDisc's
//! session contract v2 (Go: package `wittydvdplayer`). The player links it in-process; there is no
//! helper program.
//!
//! - [`open`] and [`opener`] make sessions ([`witty_disc_session::Session`]).
//! - [`guide`] and [`choose`] give the engine's reading of a disc and what a choice asks for.

mod guide;
mod media;
mod pictures;
mod session;
#[cfg(test)]
mod tests;

use witty_disc_fs::DiscFs;
use witty_disc_session::{BoxError, Opener, Prefs, Session};

pub use guide::{Choice, Chosen, Guide, choose, guide, level_within};
pub(crate) use session::SharedFs;
pub use session::{DvdSession, KARAOKE_OFF, STILL_MAX_SEC, check_protection, locked_by, open_session, uop_locks};

/// Opens a disc as a session. A scrambled disc is refused with WittyDisc's `RefusalError`
/// (`CODE_PROTECTED`, `MSG_DVD_PROTECTED`). `drive` says the disc is read straight from a drive.
pub fn open(fs: Box<dyn DiscFs>, drive: bool, prefs: Prefs) -> Result<Box<dyn Session>, BoxError> {
    Ok(Box::new(open_session(fs, drive, prefs)?))
}

/// The opener a module's routes mount.
pub fn opener() -> Opener {
    std::sync::Arc::new(open)
}
