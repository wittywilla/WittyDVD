// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The module's settings (`settings.json`), as the disc sessions use them. The values are the ones 0.9 kept as
//! the server's `dvdRegion`, `dvdParental`, `discCountry`, `menuLanguage`, `audioLanguage`,
//! `subtitleLanguage`, `lowPower`, `dvdStart` and `insertFx`. Quality, maximum height, audio codec and the picture's shape are the
//! host's transcoder's. `dvdStart` and `insertFx` are how every DVD starts unless its own settings say otherwise; a viewer's own
//! choice is the app's.

use crate::host::Server;
use serde_json::Value;
use std::collections::BTreeMap;

/// The settings that go into every DVD's play route, and whose change sets every route again.
pub const ROUTE_KEYS: [&str; 2] = ["dvdStart", "insertFx"];

/// How a DVD starts when its own settings don't say (`dvdStart`, `insertFx`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Defaults {
    /// Straight into the main film rather than the disc's own start.
    pub start_title: bool,
    /// The insert animation (a tray slides in, with drive sounds) shows.
    pub insert_fx: bool,
}

impl Default for Defaults {
    fn default() -> Self {
        Self { start_title: false, insert_fx: true }
    }
}

/// What a session starts with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prefs {
    /// The player's region, 1 to 8; 0 for none.
    pub region: u8,
    /// The parental level, 1 to 8; 0 for none.
    pub parental: u8,
    /// A two-letter country, upper case; empty for none.
    pub country: String,
    /// The language of menus.
    pub menu_language: String,
    /// The language of sound.
    pub audio_language: String,
    /// The language of subtitles.
    pub subtitle_language: String,
    /// Cheaper picture handling.
    pub low_power: bool,
    /// How discs start when their own settings don't say.
    pub start: Defaults,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            region: 0,
            parental: 0,
            country: String::new(),
            menu_language: "en".into(),
            audio_language: String::new(),
            subtitle_language: String::new(),
            low_power: false,
            start: Defaults::default(),
        }
    }
}

impl Prefs {
    /// Reads the settings the host gives, keeping what is in range and the default for the rest.
    pub fn from_values(v: &BTreeMap<String, Value>) -> Self {
        let d = Self::default();
        let level = |k: &str| v.get(k).and_then(Value::as_i64).filter(|n| (0..=8).contains(n)).map_or(0, |n| n as u8);
        let text =
            |k: &str, def: &str| v.get(k).and_then(Value::as_str).map_or_else(|| def.to_owned(), |s| s.trim().chars().take(12).collect());
        let country = v.get("discCountry").and_then(Value::as_str).map(str::trim).filter(|c| c.len() == 2 && c.is_ascii());
        Self {
            region: level("dvdRegion"),
            parental: level("dvdParental"),
            country: country.map_or_else(String::new, str::to_uppercase),
            menu_language: text("menuLanguage", &d.menu_language),
            audio_language: text("audioLanguage", &d.audio_language),
            subtitle_language: text("subtitleLanguage", &d.subtitle_language),
            low_power: v.get("lowPower").and_then(Value::as_bool).unwrap_or(false),
            start: Defaults {
                start_title: v.get("dvdStart").and_then(Value::as_str) == Some("title"),
                insert_fx: v.get("insertFx").and_then(Value::as_bool).unwrap_or(d.start.insert_fx),
            },
        }
    }
}

/// How DVDs start when their own settings don't say, from the module's settings.
pub async fn defaults<S: Server>(s: &S) -> Result<Defaults, witty::Problem> {
    Ok(Prefs::from_values(&s.settings().await?).start)
}
