// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The program's own commands, for a person at a terminal: `wittydvd info <disc>` and so on (Go: `cli/` and
//! `cmd/wittydvd`). Without one the program is the module, started by a host. A command reads nothing but the
//! disc and writes nothing but what it is asked to, so what it prints is safe to attach to a bug report.
//!
//! Every command is a function of its arguments and two writers (`run_with`), so it is tested without a
//! subprocess. Scrambled discs are refused by the player; these commands only read index files and NAV
//! packs, never decrypt anything.

use std::fmt::Write as _;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use witty_disc_fs::DiscFs;
use witty_dvd::menu::{MenuScanOptions, scan_menu};
use witty_dvd::open::space_for;
use witty_dvd::*;

/// The commands the program answers besides being a module.
pub const COMMANDS: &[&str] = &["info", "rank", "walk", "crawl", "render", "pgc", "disc", "dump", "play", "version", "--version", "-v"];

/// What the program says when it is run with no command it knows of.
pub const USAGE: &str = "wittydvd: inspect DVD-Video images and VIDEO_TS folders

  wittydvd info    <image>              titles, menus, languages, first-play program
  wittydvd rank    <image> [json]       which title is the film, the episodes and decoys, and why
  wittydvd walk    <image> [button...]  simulate inserting the disc and pressing buttons
  wittydvd crawl   <image> [screens]    press every button of every menu; report dead ends
  wittydvd pgc     <image> fp|vmgm|vtsm|vts <vts> <pgcn>   the commands of one program chain
  wittydvd dump    <image> fp|vmgm|vtsm|vts <vts> <pgcn>   the same
  wittydvd render  <image> <out-dir>    save the first menu's highlight images
  wittydvd play    <image> [MiB]        play the film as the player would: read its stream (64 MiB at most)
  wittydvd disc ls <image>              list the files inside a disc image
  wittydvd disc cat <image> <path>      a file of the image, on standard output
  wittydvd version

<image> is an .iso/.img file or a VIDEO_TS folder. Scrambled (CSS) discs are refused.
";

/// Whether an argument is one of the commands.
pub fn is_command(arg: &str) -> bool {
    COMMANDS.contains(&arg)
}

/// Runs a command with its arguments on the real standard output and error.
pub fn run(cmd: &str, args: &[String]) -> ExitCode {
    let code = run_with(cmd, args, &mut std::io::stdout().lock(), &mut std::io::stderr().lock());
    ExitCode::from(code)
}

/// Runs a command, writing to `out` and `err`; the exit code is the program's.
pub fn run_with(cmd: &str, args: &[String], out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    let mut c = Cli { out, err };
    match cmd {
        "version" | "--version" | "-v" => {
            let _ = writeln!(c.out, "wittydvd {}", env!("CARGO_PKG_VERSION"));
            0
        }
        "disc" => c.disc(args),
        "play" => c.play(args),
        "info" | "rank" | "walk" | "crawl" | "render" | "pgc" | "dump" => c.dvd(cmd, args),
        _ => {
            let _ = write!(c.err, "{USAGE}");
            2
        }
    }
}

/// Reads bytes at an offset of one of a stream's files.
type ReadFn = Box<dyn Fn(&mut [u8], i64) -> std::io::Result<usize>>;

struct Cli<'a> {
    out: &'a mut dyn Write,
    err: &'a mut dyn Write,
}

/// Prints a line to a command's output.
macro_rules! say {
    ($c:expr, $($a:tt)*) => {{ let _ = writeln!($c.out, $($a)*); }};
}

macro_rules! complain {
    ($c:expr, $($a:tt)*) => {{ let _ = writeln!($c.err, $($a)*); }};
}

/// A string as Go's `%q` writes it.
fn quoted(s: &str) -> String {
    let mut o = String::from("\"");
    for ch in s.chars() {
        match ch {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\t' => o.push_str("\\t"),
            '\r' => o.push_str("\\r"),
            c if c.is_control() => {
                let _ = write!(o, "\\x{:02x}", c as u32);
            }
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

/// Words a time as h:mm:ss, cutting off what is left over.
fn hms(sec: f64) -> String {
    let s = if sec.is_finite() && sec > 0.0 { sec as i64 } else { 0 };
    format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

fn kind_text(k: StepKind) -> &'static str {
    match k {
        StepKind::Menu => "menu",
        StepKind::Title => "title",
        StepKind::Stop => "stop",
    }
}

/// A number as Go's `fmt.Sprint` writes it (`inf` for a still that waits for ever).
fn still_text(s: f64) -> String {
    if s.is_infinite() && s > 0.0 { "inf".into() } else { format!("{s}") }
}

fn number(args: &[String], i: usize) -> i64 {
    args.get(i).and_then(|a| a.trim().parse().ok()).unwrap_or(0)
}

/// A navigator for the diagnostics. Discs draw random numbers (games, shuffled trailers); a fixed seed makes
/// two runs print the same thing, so the output of two builds can be compared line by line.
fn new_nav(o: &Opened) -> Nav {
    let ro = RegisterOptions { rand: Some(witty_dvd::paths::deterministic_rand()), ..Default::default() };
    Nav::new(o.disc.clone(), NavOptions { register_options: ro })
}

fn describe_step(s: &Step) -> String {
    let mut out = format!(
        "{} {} vts={} pgc={} cell={} sectors={}..{} still={} loop={} btn={} dur={:.1}s",
        kind_text(s.kind),
        s.domain_name,
        s.vts,
        s.pgcn,
        s.cell_n,
        s.first_sector,
        s.last_sector,
        still_text(s.still_sec),
        s.r#loop,
        s.default_button,
        s.cell_duration
    );
    if !s.reason.is_empty() {
        out += &format!(" reason={}", s.reason);
    }
    if let Some(t) = &s.title {
        out += &format!(" title={} chapter={}", t.ttn, t.pttn);
    }
    out
}

fn menu_for(o: &Opened, nav: &Nav, s: &Step) -> Result<MenuPicture, DvdError> {
    let rd = o.reader(space_for(s.domain, s.vts))?;
    let vts = o.disc.vts.get(&s.vts);
    let video = match s.domain {
        Domain::Vtsm => vts.map(|v| v.menu_video.clone()),
        Domain::Vts => vts.map(|v| v.video.clone()),
        _ => o.disc.vmg.as_ref().map(|v| v.menu_video.clone()),
    }
    .ok_or_else(|| DvdError::Msg("a title set this cell belongs to is missing".into()))?;
    let subp_control = nav.step_pgc(s).and_then(|p| p.subp_control[0]);
    scan_menu(
        rd.as_ref(),
        s.first_sector,
        s.last_sector,
        &MenuScanOptions { palette: s.palette, video, subp_control, wide: true, nav_button: s.default_button, ..Default::default() },
    )
}

fn writeln_pgc_cmds(c: &mut Cli, label: &str, cmds: &[Command]) {
    for (i, cmd) in cmds.iter().enumerate() {
        say!(c, "  {label} {:2}: {}", i + 1, decode(*cmd));
    }
}

impl Cli<'_> {
    fn dvd(&mut self, cmd: &str, args: &[String]) -> u8 {
        let Some(path) = args.first() else {
            complain!(self, "usage: dvd info|rank|walk|crawl|pgc|render <image> [args]");
            return 2;
        };
        // Arguments that are checked before the disc is read.
        let more = &args[1..];
        match cmd {
            "render" if more.is_empty() => {
                complain!(self, "usage: dvd render <image> <out-dir>");
                return 2;
            }
            "pgc" | "dump" if more.len() < 3 => {
                complain!(self, "usage: dvd pgc <image> fp|vmgm|vtsm|vts <vts> <pgcn>");
                return 2;
            }
            _ => {}
        }
        let o = match Opened::open(path) {
            Ok(o) => o,
            Err(e) => {
                complain!(self, "{e}");
                return 1;
            }
        };
        let code = match cmd {
            "info" => self.info(&o),
            "rank" => self.rank(&o, more),
            "walk" => self.walk(&o, more),
            "crawl" => self.crawl(&o, more.first().and_then(|a| a.trim().parse().ok()).unwrap_or(300)),
            "render" => self.render(&o, Path::new(&more[0])),
            _ => self.pgc(&o, &more[0], number(more, 1), number(more, 2)),
        };
        let _ = o.close();
        code
    }

    fn info(&mut self, o: &Opened) -> u8 {
        let d = &*o.disc;
        let Some(vmg) = &d.vmg else {
            complain!(self, "the disc has no video manager");
            return 1;
        };
        say!(
            self,
            "label={} format={} provider={} region-mask={:08b} titlesets={}",
            quoted(&o.label),
            o.format,
            quoted(&vmg.provider),
            vmg.region_mask,
            vmg.num_title_sets
        );
        if let Some(fp) = &vmg.first_play {
            say!(self, "first-play: {} pre / {} cells / {} post commands", fp.pre.len(), fp.cells.len(), fp.post.len());
            for (i, c) in fp.pre.iter().enumerate() {
                say!(self, "   pre {:2}: {}", i + 1, decode(*c));
            }
        }
        say!(self, "VMGM menus: {} language units", vmg.menus.len());
        for lu in &vmg.menus {
            for (i, e) in lu.pgcs.iter().enumerate() {
                let p = e.pgc.as_deref().cloned().unwrap_or_default();
                say!(
                    self,
                    "   [{}] pgc {} entry={} type={} cells={} dur={} pre={} post={}",
                    lu.language,
                    i + 1,
                    e.entry,
                    e.menu_type,
                    p.cells.len(),
                    hms(p.duration),
                    p.pre.len(),
                    p.post.len()
                );
            }
        }
        for t in d.titles() {
            let shape = if t.video.wide { " 16:9" } else { " 4:3" };
            say!(
                self,
                "title {:2}: vts {}/{}  {}  chapters={} angles={} video={}{} audio={} subs={} cells={}",
                t.number,
                t.vts,
                t.vts_title,
                hms(t.duration),
                t.chapters.len(),
                t.angles,
                t.video.standard,
                shape,
                t.audio.len(),
                t.subp.len(),
                t.cells.len()
            );
        }
        for n in 1..=99 {
            let Some(v) = d.vts.get(&n) else { continue };
            let mut line = format!("VTS {n:02}: {} title pgcs, {} menu LUs, audio:", v.pgcs.len(), v.menus.len());
            for a in &v.audio {
                let _ = write!(line, " {}/{}/{}ch", a.language, a.codec, a.channels);
            }
            line += " subs:";
            for s in &v.subp {
                let _ = write!(line, " {}", s.language);
            }
            say!(self, "{line}");
            for lu in &v.menus {
                for (i, e) in lu.pgcs.iter().enumerate() {
                    let p = e.pgc.as_deref().cloned().unwrap_or_default();
                    say!(
                        self,
                        "   menu [{}] pgc {} entry={} type={} cells={} dur={}",
                        lu.language,
                        i + 1,
                        e.entry,
                        e.menu_type,
                        p.cells.len(),
                        hms(p.duration)
                    );
                }
            }
        }
        if let Some(m) = d.main_title() {
            say!(self, "main title: {} ({})", m.number, hms(m.duration));
        }
        0
    }

    fn rank(&mut self, o: &Opened, more: &[String]) -> u8 {
        let r = o.analyze();
        if more.first().is_some_and(|a| a == "json") {
            match serde_json::to_string_pretty(r) {
                Ok(j) => {
                    say!(self, "{j}");
                    return 0;
                }
                Err(e) => {
                    complain!(self, "{e}");
                    return 1;
                }
            }
        }
        let _ = write!(self.out, "{}", r.explain());
        for rep in &o.disc.repairs {
            say!(self, "Table check: {} ({})", rep.note, rep.table);
        }
        0
    }

    /// Runs first play, auto-advancing through cells until a menu with buttons (or a title) appears, then
    /// optionally presses the buttons given on the command line, e.g. `walk MY_DISC.ISO 1 2`.
    fn walk(&mut self, o: &Opened, presses: &[String]) -> u8 {
        let mut presses = presses.iter();
        let mut nav = new_nav(o);
        let mut s = nav.start();
        for _ in 0..50 {
            say!(self, "step: {}", describe_step(&s));
            if s.kind == StepKind::Stop {
                return 0;
            }
            match menu_for(o, &nav, &s) {
                Err(e) => say!(self, "   menu scan: {e}"),
                Ok(pic) if pic.scrambled => {
                    say!(self, "   CSS-scrambled: cannot play");
                    return 1;
                }
                Ok(pic) if !pic.buttons.is_empty() => {
                    say!(
                        self,
                        "   {}x{} aspect={:.2} buttons={} default={} highlights={} buttonsFrom={:.1}s overlay={}",
                        pic.frame_w,
                        pic.frame_h,
                        pic.aspect,
                        pic.buttons.len(),
                        pic.default_button,
                        pic.has_highlights,
                        pic.buttons_from_sec,
                        pic.normal.is_some()
                    );
                    for b in &pic.buttons {
                        let lit = b.select.as_ref().is_some_and(|r| r.opaque());
                        say!(
                            self,
                            "     btn {:2} ({:3},{:3})-({:3},{:3}) u{} d{} l{} r{} auto={} lit={}  {}",
                            b.n,
                            b.x0,
                            b.y0,
                            b.x1,
                            b.y1,
                            b.up,
                            b.down,
                            b.left,
                            b.right,
                            b.auto,
                            lit,
                            b.cmd_text
                        );
                    }
                    let Some(p) = presses.next() else { return 0 };
                    let n = p.trim().parse().unwrap_or(0);
                    let cmd = pic.buttons.iter().find(|b| b.n == n).map(|b| b.cmd);
                    say!(self, "press button {n}");
                    s = nav.press_button(n, cmd.as_ref());
                    continue;
                }
                Ok(_) => {}
            }
            if s.kind == StepKind::Title {
                if s.title.as_ref().is_some_and(|t| t.duration > 120.0) {
                    say!(self, "   playing the feature; stopping walk");
                    return 0;
                }
                say!(self, "   short title: watching it through");
                // Let every remaining cell of this title finish.
                for _ in 0..64 {
                    if s.kind != StepKind::Title {
                        break;
                    }
                    s = nav.cell_ended();
                }
                continue;
            }
            if s.still_sec.is_infinite() && s.still_sec > 0.0 {
                say!(self, "   infinite still without buttons; stopping walk");
                return 0;
            }
            s = nav.cell_ended();
        }
        0
    }

    /// Advances through cells with nothing to press until the viewer has something to press, the disc stops,
    /// or a long title starts.
    fn settle(&mut self, o: &Opened, nav: &mut Nav, mut s: Arc<Step>) -> (Arc<Step>, Option<MenuPicture>, String) {
        for _ in 0..400 {
            if s.kind == StepKind::Stop {
                let why = format!("stop: {}", s.reason);
                return (s, None, why);
            }
            let pic = menu_for(o, nav, &s);
            if let Ok(p) = &pic {
                if p.scrambled {
                    return (s, None, "CSS-scrambled".into());
                }
                if !p.buttons.is_empty() {
                    return (s, pic.ok(), String::new());
                }
            }
            if let Some(t) = s.title.as_ref().filter(|t| s.kind == StepKind::Title && t.duration > 600.0) {
                let why = format!("plays title {} ({})", t.ttn, hms(t.duration));
                return (s, None, why);
            }
            if s.still_sec.is_infinite() && s.still_sec > 0.0 {
                return (s, None, "dead end: infinite still without buttons".into());
            }
            s = nav.cell_ended();
        }
        (s, None, "gave up after 400 cells".into())
    }

    /// Presses every button of every reachable menu (breadth first) and reports where each one leads: the
    /// quickest way to find buttons that stop playback or menus that never show buttons.
    fn crawl(&mut self, o: &Opened, max_screens: usize) -> u8 {
        struct Node {
            nav: Nav,
            step: Arc<Step>,
            pic: MenuPicture,
            path: Vec<i64>,
        }
        let key = |s: &Step| format!("{}/{}/{}/{}", s.domain_name, s.vts, s.pgcn, s.cell_n);
        let mut nav = new_nav(o);
        let start = nav.start();
        let (s, pic, why) = self.settle(o, &mut nav, start);
        let Some(pic) = pic else {
            say!(self, "first play: {} → {}", describe_step(&s), why);
            return 1;
        };
        let mut seen = std::collections::HashSet::from([key(&s)]);
        let mut queue = std::collections::VecDeque::from([Node { nav, step: s, pic, path: vec![] }]);
        let mut problems = 0;
        while seen.len() <= max_screens {
            let Some(cur) = queue.pop_front() else { break };
            let path_text = if cur.path.is_empty() {
                "start".to_string()
            } else {
                cur.path.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(">")
            };
            say!(self, "[{}] {} buttons={}", path_text, describe_step(&cur.step), cur.pic.buttons.len());
            for b in cur.pic.buttons.iter().filter(|b| !b.inert) {
                let mut nx = cur.nav.clone();
                let first = nx.press_button(b.n, Some(&b.cmd));
                let (st, npic, why) = self.settle(o, &mut nx, first);
                let mut path = cur.path.clone();
                path.push(b.n);
                if let Some(npic) = npic {
                    let mut mark = "";
                    if seen.insert(key(&st)) {
                        mark = " (new)";
                    }
                    say!(
                        self,
                        "   btn {:2} {:<40} → {} {} vts={} pgc={} cell={}{}",
                        b.n,
                        b.cmd_text,
                        kind_text(st.kind),
                        st.domain_name,
                        st.vts,
                        st.pgcn,
                        st.cell_n,
                        mark
                    );
                    if !mark.is_empty() {
                        queue.push_back(Node { nav: nx, step: st, pic: npic, path });
                    }
                } else {
                    let flag = if why.starts_with("stop") || why.starts_with("dead") || why.starts_with("gave") {
                        problems += 1;
                        "  <-- PROBLEM"
                    } else {
                        ""
                    };
                    say!(self, "   btn {:2} {:<40} → {}{}", b.n, b.cmd_text, why, flag);
                }
            }
        }
        say!(self, "{} screens visited, {} problems", seen.len(), problems);
        0
    }

    /// Saves the first menu with buttons as PNG files: the menu's picture and each button's highlight.
    fn render(&mut self, o: &Opened, out_dir: &Path) -> u8 {
        if let Err(e) = std::fs::create_dir_all(out_dir) {
            complain!(self, "{e}");
            return 1;
        }
        let mut nav = new_nav(o);
        let mut s = nav.start();
        let mut hop = 0;
        while hop < 50 && s.kind != StepKind::Stop {
            hop += 1;
            if let Ok(pic) = menu_for(o, &nav, &s)
                && !pic.buttons.is_empty()
            {
                let name = format!("{}-vts{}-pgc{}-cell{}", s.domain_name, s.vts, s.pgcn, s.cell_n);
                if let Some(n) = &pic.normal {
                    let _ = write_png(&out_dir.join(format!("{name}-normal.png")), Some(n), pic.frame_w, pic.frame_h);
                }
                for b in &pic.buttons {
                    if let Some(sel) = b.select.as_ref().filter(|r| r.opaque()) {
                        let _ = write_png(&out_dir.join(format!("{name}-btn{:02}.png", b.n)), Some(sel), pic.frame_w, pic.frame_h);
                    }
                }
                say!(self, "wrote {} with {} buttons to {}", name, pic.buttons.len(), out_dir.display());
                // Also the first 2 MB of the cell as raw MPEG-PS, so a frame can be grabbed with ffmpeg.
                if let Ok(rd) = o.reader(space_for(s.domain, s.vts)) {
                    let n = (i64::from(s.last_sector) - i64::from(s.first_sector) + 1).clamp(0, 1024);
                    if let Ok(buf) = rd.read_sectors(s.first_sector, n) {
                        let _ = std::fs::write(out_dir.join(format!("{name}.vob")), buf);
                    }
                }
                return 0;
            }
            if s.kind == StepKind::Title {
                for _ in 0..64 {
                    if s.kind != StepKind::Title {
                        break;
                    }
                    s = nav.cell_ended();
                }
                continue;
            }
            if s.still_sec.is_infinite() && s.still_sec > 0.0 {
                break;
            }
            s = nav.cell_ended();
        }
        say!(self, "no menu with buttons reached: {}", describe_step(&s).trim());
        1
    }

    /// Prints the commands of one program chain: `pgc <image> <domain> <vts> <pgcn>`.
    fn pgc(&mut self, o: &Opened, domain: &str, vts: i64, pgcn: i64) -> u8 {
        let d = &*o.disc;
        let (list, pgcn): (Vec<Option<Arc<PGC>>>, i64) = match domain {
            "vmgm" => (d.vmg.iter().flat_map(|v| v.menus.first()).flat_map(|u| u.pgcs.iter().map(|e| e.pgc.clone())).collect(), pgcn),
            "vtsm" => {
                (d.vts.get(&vts).iter().flat_map(|v| v.menus.first()).flat_map(|u| u.pgcs.iter().map(|e| e.pgc.clone())).collect(), pgcn)
            }
            "vts" => (d.vts.get(&vts).iter().flat_map(|v| v.pgcs.iter().map(|e| e.pgc.clone())).collect(), pgcn),
            "fp" => (vec![d.vmg.as_ref().and_then(|v| v.first_play.clone()).map(Arc::new)], 1),
            _ => (vec![], pgcn),
        };
        let Some(p) = usize::try_from(pgcn - 1).ok().and_then(|i| list.get(i)).and_then(|p| p.clone()) else {
            say!(self, "no such pgc");
            return 1;
        };
        say!(
            self,
            "{domain} vts={vts} pgc={pgcn} cells={} programs={:?} next={} prev={} up={} still={} dur={:.1}s",
            p.cells.len(),
            p.programs,
            p.next_pgcn,
            p.prev_pgcn,
            p.go_up_pgcn,
            p.still_time,
            p.duration
        );
        writeln_pgc_cmds(self, "pre ", &p.pre);
        for (i, c) in p.cells.iter().enumerate() {
            say!(
                self,
                "  cell {:2}: sectors {}..{} dur={:.2}s still={} cmd={} block={}/{}",
                i + 1,
                c.first_sector,
                c.last_sector,
                c.duration,
                c.still_time,
                c.command,
                c.block_mode,
                c.block_type
            );
        }
        writeln_pgc_cmds(self, "cellcmd", &p.cell_cmds);
        writeln_pgc_cmds(self, "post", &p.post);
        0
    }

    /// `disc ls <image>` lists the files of a disc; `disc cat <image> <path>` writes one to the output.
    /// Plays the disc's film as the player does: a session starts the engine's pick, and the stream it
    /// gives (the extents of the title's cells) is read from the disc, up to `MiB` (64 by default). It checks
    /// that a disc plays where the module is installed, with nothing else there.
    fn play(&mut self, args: &[String]) -> u8 {
        use witty_disc_session::{Prefs, Session, Start};
        let Some(path) = args.first() else {
            complain!(self, "usage: play <image> [MiB]");
            return 2;
        };
        let most = args.get(1).and_then(|a| a.trim().parse::<i64>().ok()).unwrap_or(64).max(1) << 20;
        let (fs, files) = match (witty_disc_fs::open_path(path), witty_disc_fs::open_path(path)) {
            (Ok(a), Ok(b)) => (a, b),
            (Err(e), _) | (_, Err(e)) => {
                complain!(self, "{e}");
                return 1;
            }
        };
        let mut s = match witty_dvd::player::open_session(fs, false, Prefs::default()) {
            Ok(s) => s,
            Err(e) => {
                complain!(self, "{e}");
                return 1;
            }
        };
        let main = s.info().main;
        let p = s.start(&Start::Title { ttn: main, chapter: 0 });
        let Some(m) = p.media.filter(|m| !m.extents.is_empty()) else {
            complain!(self, "title {main} gives nothing to play: {} {}", p.kind, p.reason);
            let _ = s.close();
            return 1;
        };
        let (mut read, mut packs) = (0i64, 0i64);
        let mut buf = vec![0u8; SECTOR];
        'all: for &[file, off, len] in &m.extents {
            let Some(name) = usize::try_from(file).ok().and_then(|f| m.files.get(f)) else {
                complain!(self, "the stream names file {file}, which isn't there");
                return 1;
            };
            // A folder's files are named inside the disc; an image's stream is the image file itself.
            let r: ReadFn = match files.open(name) {
                Ok(r) => Box::new(move |b: &mut [u8], at: i64| r.read_at(b, at)),
                Err(_) if Path::new(name).is_file() => match std::fs::File::open(name) {
                    Ok(f) => Box::new(move |b: &mut [u8], at: i64| {
                        use std::io::{Read, Seek, SeekFrom};
                        let mut f = &f;
                        f.seek(SeekFrom::Start(at as u64))?;
                        f.read(b)
                    }),
                    Err(e) => {
                        complain!(self, "{name}: {e}");
                        return 1;
                    }
                },
                Err(e) => {
                    complain!(self, "{name}: {e}");
                    return 1;
                }
            };
            let mut at = off;
            while at < off + len {
                if read >= most {
                    break 'all;
                }
                let want = buf.len().min(usize::try_from(off + len - at).unwrap_or(usize::MAX));
                let mut got = 0;
                while got < want {
                    match r(&mut buf[got..want], at + got as i64) {
                        Ok(0) => {
                            complain!(self, "{name} ends at {} of {}", at + got as i64, off + len);
                            return 1;
                        }
                        Ok(n) => got += n,
                        Err(e) => {
                            complain!(self, "{name}: {e}");
                            return 1;
                        }
                    }
                }
                // An MPEG program stream: every sector starts a pack.
                if buf[..4] == [0, 0, 1, 0xba] {
                    packs += 1;
                }
                read += want as i64;
                at += want as i64;
            }
        }
        let _ = s.close();
        say!(
            self,
            "played title {main} ({}, {}): {read} bytes in {} extents, {packs} packs",
            m.container,
            hms(p.title.as_ref().map_or(0.0, |t| t.duration)),
            m.extents.len()
        );
        if packs == 0 {
            complain!(self, "the stream has no MPEG packs");
            return 1;
        }
        0
    }

    fn disc(&mut self, args: &[String]) -> u8 {
        if args.len() < 2 {
            complain!(self, "usage: disc ls <image.iso>\n       disc cat <image.iso> <path-in-image>   (the file's bytes on stdout)");
            return 2;
        }
        let open = |c: &mut Cli| -> Result<Box<dyn DiscFs>, u8> {
            witty_disc_fs::open_path(&args[1]).map_err(|e| {
                complain!(c, "{e}");
                1
            })
        };
        match args[0].as_str() {
            "cat" => {
                if args.len() < 3 {
                    complain!(self, "usage: disc cat <image.iso> <path-in-image>");
                    return 2;
                }
                let fs = match open(self) {
                    Ok(f) => f,
                    Err(c) => return c,
                };
                let Some(e) = fs.find(&args[2]) else {
                    complain!(self, "not a file in this image: {}", args[2]);
                    return 1;
                };
                let r = match fs.open(&e.path) {
                    Ok(r) => r,
                    Err(err) => {
                        complain!(self, "{err}");
                        return 1;
                    }
                };
                let mut buf = vec![0u8; 1 << 16];
                let mut at = 0i64;
                while at < e.size {
                    let want = buf.len().min(usize::try_from(e.size - at).unwrap_or(usize::MAX));
                    match r.read_at(&mut buf[..want], at) {
                        Ok(0) => break,
                        Ok(n) => {
                            if self.out.write_all(&buf[..n]).is_err() {
                                return 1;
                            }
                            at += n as i64;
                        }
                        Err(err) => {
                            complain!(self, "{err}");
                            return 1;
                        }
                    }
                }
                0
            }
            "ls" => {
                let fs = match open(self) {
                    Ok(f) => f,
                    Err(c) => return c,
                };
                let size = std::fs::metadata(&args[1])
                    .ok()
                    .filter(|m| m.is_file())
                    .map_or_else(|| fs.files().iter().map(|f| f.size).sum(), |m| m.len() as i64);
                say!(self, "format={} label={} size={}", fs.format(), quoted(fs.label()), size);
                for f in fs.files() {
                    let mut line = format!("{:12}  {}", f.size, f.path);
                    match fs.place(&f.path) {
                        Ok(p) if p.extents.len() == 1 => {
                            let at = p.extents[0].offset;
                            if fs.is_image() { line += &format!("  @sector {}", at / 2048) } else { line += "  @sector 0" }
                        }
                        Ok(p) => line += &format!("  ({} extents)", p.extents.len()),
                        Err(_) => {}
                    }
                    say!(self, "{line}");
                }
                0
            }
            other => {
                complain!(self, "unknown disc subcommand {other}");
                2
            }
        }
    }
}

/// Draws a bitmap on a clear frame of `w` by `h` (clipped to it) and writes it as a PNG file.
fn write_png(path: &PathBuf, r: Option<&RGBA>, w: i64, h: i64) -> Result<(), String> {
    if w <= 0 || h <= 0 || w > 4096 || h > 4096 {
        return Err("a frame of an impossible size".into());
    }
    let (wu, hu) = (w as usize, h as usize);
    let mut pix = vec![0u8; wu * hu * 4];
    if let Some(r) = r {
        for y in 0..r.height.max(0) {
            for x in 0..r.width.max(0) {
                let (fx, fy) = (i64::from(r.x + x), i64::from(r.y + y));
                if fx < 0 || fy < 0 || fx >= w || fy >= h {
                    continue;
                }
                let from = (y as usize * r.width as usize + x as usize) * 4;
                let to = (fy as usize * wu + fx as usize) * 4;
                if let Some(src) = r.pix.get(from..from + 4) {
                    pix[to..to + 4].copy_from_slice(src);
                }
            }
        }
    }
    let f = std::fs::File::create(path).map_err(|e| e.to_string())?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(f), wu as u32, hu as u32);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut wr = enc.write_header().map_err(|e| e.to_string())?;
    wr.write_image_data(&pix).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests;
