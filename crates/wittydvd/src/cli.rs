// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The program's own commands, for a person at a terminal: `wittydvd info <disc>` and so on. Without one the
//! program is the module, started by a host.

use std::process::ExitCode;

/// The commands the program answers besides being a module.
pub const COMMANDS: &[&str] = &["info", "rank", "walk", "crawl", "render", "pgc", "disc", "dump", "version", "--version", "-v"];

/// Whether an argument is one of the commands.
pub fn is_command(arg: &str) -> bool {
    COMMANDS.contains(&arg)
}

/// Runs a command with its arguments.
pub fn run(cmd: &str, _args: &[String]) -> ExitCode {
    match cmd {
        "version" | "--version" | "-v" => {
            println!("wittydvd {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        // PORT-TODO(cli): `info <disc>`: the disc's titles, chapters, audio and subtitles (Go: cli/ and wittydvdplayer).
        "info" => not_yet(cmd),
        // PORT-TODO(cli): `rank <disc>`: which title is the film and why.
        "rank" => not_yet(cmd),
        // PORT-TODO(cli): `walk <disc>`: follow the disc's navigation from its first play.
        "walk" => not_yet(cmd),
        // PORT-TODO(cli): `crawl <disc>`: every place the navigation can reach.
        "crawl" => not_yet(cmd),
        // PORT-TODO(cli): `render <disc>`: a menu's picture with its buttons.
        "render" => not_yet(cmd),
        // PORT-TODO(cli): `pgc <disc> <vts> <n>`: one program chain, command by command.
        "pgc" => not_yet(cmd),
        // PORT-TODO(cli): `disc <path>`: what the disc's files are.
        "disc" => not_yet(cmd),
        // PORT-TODO(cli): `dump <disc> <file>`: a disc's file's bytes, for a bug report.
        "dump" => not_yet(cmd),
        _ => not_yet(cmd),
    }
}

fn not_yet(cmd: &str) -> ExitCode {
    eprintln!("wittydvd {cmd}: not ported yet");
    ExitCode::from(2)
}
