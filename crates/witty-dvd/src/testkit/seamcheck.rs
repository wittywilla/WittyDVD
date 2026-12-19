// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The seam check (Go: `internal/seamcheck`): what a stream does to the disc underneath it.
//!
//! At each chapter or cell boundary it measures which pictures and how much sound the stream loses,
//! repeats or moves. It needs no person watching: both sides are decoded to small fingerprints (a
//! tiny grey picture per frame, low-rate mono sound) and lined up against each other, so it works
//! across a re-encode.
//!
//! FFmpeg and FFprobe run as child processes, found through `FFMPEG` / `FFPROBE` or on `PATH`.
//! Everything is decoded to pipes: no sound is ever played and no audio device is opened.

use std::fmt::Write as _;
use std::io;
use std::path::PathBuf;
use std::process::{Command, Stdio};

#[cfg(test)]
mod stream_tests;

/// The width of a picture fingerprint.
pub const THUMB_W: usize = 32;
/// The height of a picture fingerprint.
pub const THUMB_H: usize = 18;
/// The bytes of a picture fingerprint.
pub const THUMB_SIZE: usize = THUMB_W * THUMB_H;
/// The rate sound is compared at: an eighth of a millisecond.
pub const AUDIO_RATE: usize = 8000;

/// A picture fingerprint: 32x18 grey.
pub type Thumb = [u8; THUMB_SIZE];

/// Every frame of a stream as tiny grey pictures, in order.
#[derive(Clone, Debug, Default)]
pub struct Pictures {
    /// Frames per second the frames sit at.
    pub fps: f64,
    /// The fingerprints.
    pub frames: Vec<Thumb>,
}

/// Where FFmpeg and FFprobe are.
#[derive(Clone, Debug)]
pub struct Tools {
    /// The `ffmpeg` program.
    pub ffmpeg: PathBuf,
    /// The `ffprobe` program.
    pub ffprobe: PathBuf,
}

impl Tools {
    /// Finds both programs (`FFMPEG` and `FFPROBE` name them, else `PATH` does) and checks that they run.
    pub fn locate() -> Result<Tools, String> {
        let pick =
            |var: &str, name: &str| PathBuf::from(std::env::var(var).ok().filter(|v| !v.is_empty()).unwrap_or_else(|| name.to_string()));
        let t = Tools { ffmpeg: pick("FFMPEG", "ffmpeg"), ffprobe: pick("FFPROBE", "ffprobe") };
        for p in [&t.ffmpeg, &t.ffprobe] {
            let ok = Command::new(p).arg("-version").stdin(Stdio::null()).output().map(|o| o.status.success()).unwrap_or(false);
            if !ok {
                return Err(format!("{} can't be run", p.display()));
            }
        }
        Ok(t)
    }

    /// Whether this FFmpeg has every one of these encoders.
    pub fn has_encoders(&self, names: &[&str]) -> bool {
        let Ok(o) = Command::new(&self.ffmpeg).args(["-hide_banner", "-encoders"]).stdin(Stdio::null()).output() else {
            return false;
        };
        let list = String::from_utf8_lossy(&o.stdout);
        names.iter().all(|n| list.lines().any(|l| l.split_whitespace().nth(1) == Some(n)))
    }

    /// Runs FFmpeg with the usual quiet arguments in front; its standard output is returned.
    pub fn ffmpeg_run(&self, args: &[String]) -> Result<Vec<u8>, String> {
        let o = Command::new(&self.ffmpeg)
            .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-y"])
            .args(args)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("ffmpeg: {e}"))?;
        if !o.status.success() {
            return Err(format!("ffmpeg: {}: {}", o.status, last_lines(&String::from_utf8_lossy(&o.stderr))));
        }
        Ok(o.stdout)
    }
}

/// How an error from a decode reads: the last of what FFmpeg said.
fn last_lines(s: &str) -> String {
    let s = s.trim();
    if s.len() > 600 {
        let mut at = s.len() - 600;
        while !s.is_char_boundary(at) {
            at += 1;
        }
        return s[at..].to_string();
    }
    s.to_string()
}

fn strings(a: &[&str]) -> Vec<String> {
    a.iter().map(|s| s.to_string()).collect()
}

/// Reads the pictures and sound of an input into fingerprints. Each frame keeps its place by its
/// timestamps at `fps` (passthrough would only tell their order), so repeating or leaving out a
/// frame shows. `filter` runs first; the reference side uses the same one as the stream so both look
/// alike. `audio` maps the sound, e.g. `0:a:0` or `0:i:0x80`; `""` leaves it out.
pub fn decode(t: &Tools, input: &[String], fps: f64, filter: &str, audio: &str) -> Result<(Pictures, Option<Vec<i16>>), String> {
    // Averaged, it barely changes with a scale and a re-encode in between.
    let mut vf = format!("scale={THUMB_W}:{THUMB_H}:flags=area,format=gray");
    if !filter.is_empty() {
        vf = format!("{filter},{vf}");
    }
    let mut args = strings(&["-max_error_rate", "1"]);
    args.extend(input.iter().cloned());
    args.extend(strings(&["-map", "0:v:0", "-vf", &vf, "-fps_mode", "passthrough", "-f", "rawvideo", "-pix_fmt", "gray", "pipe:1"]));
    let raw = t.ffmpeg_run(&args)?;
    let p = Pictures { fps, frames: raw.chunks_exact(THUMB_SIZE).map(|c| <Thumb>::try_from(c).expect("a whole frame")).collect() };
    if audio.is_empty() {
        return Ok((p, None));
    }
    // Placed by its timestamps to within 10 ms, as a player places it, or small steps would add up
    // unseen until they passed FFmpeg's usual 100 ms.
    let mut args = strings(&["-max_error_rate", "1"]);
    args.extend(input.iter().cloned());
    args.extend(strings(&[
        "-map",
        &format!("{audio}?"),
        "-af",
        "aresample=async=1:min_hard_comp=0.01:first_pts=0",
        "-ac",
        "1",
        "-ar",
        &AUDIO_RATE.to_string(),
        "-f",
        "s16le",
        "pipe:1",
    ]));
    let b = t.ffmpeg_run(&args)?; // no such stream: an empty one
    let s = b.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
    Ok((p, Some(s)))
}

/// Where an input's first picture sits on the timeline FFmpeg gives it, which starts at its earliest
/// stream; 0 when it can't be told. It goes by the first packets, as a list of disc cells often
/// reports no video start time.
pub fn first_frame_sec(t: &Tools, input: &[String]) -> f64 {
    let mut args = strings(&["-v", "error", "-read_intervals", "%+#2000", "-show_entries", "packet=codec_type,pts_time", "-of", "csv=p=0"]);
    for (i, a) in input.iter().enumerate() {
        // options after the input are for the output
        args.push(a.clone());
        if i > 0 && input[i - 1] == "-i" {
            break;
        }
    }
    let Ok(o) = Command::new(&t.ffprobe).args(&args).stdin(Stdio::null()).output() else {
        return 0.0;
    };
    if !o.status.success() {
        return 0.0;
    }
    let (mut first, mut video) = (f64::INFINITY, f64::INFINITY);
    for line in String::from_utf8_lossy(&o.stdout).split_whitespace() {
        let line = line.trim_end_matches(',');
        let Some((kind, at)) = line.split_once(',') else {
            continue;
        };
        let Ok(v) = at.parse::<f64>() else {
            continue; // a picture between its neighbours states no time
        };
        first = first.min(v);
        if kind == "video" {
            video = video.min(v);
        }
    }
    if video.is_infinite() {
        return 0.0;
    }
    video - first
}

/// Follows the output through the reference: `map[i]` is the reference frame that output frame `i` shows.
#[derive(Clone, Debug, Default)]
pub struct Match {
    /// The reference frame each output frame shows.
    pub map: Vec<i64>,
}

/// How far two fingerprints are apart: the sum of grey level differences.
pub fn diff(a: &Thumb, b: &Thumb) -> i64 {
    a.iter().zip(b.iter()).map(|(&x, &y)| (i64::from(x) - i64::from(y)).abs()).sum()
}

/// How far from where it should be (in frames) a picture is looked for: enough to see any plausible
/// seam, not enough to confuse scenes.
const MATCH_WINDOW: i64 = 120;

/// Finds, for each output frame, the reference frame it shows. An output frame stays on the frame the
/// walk expects unless another one nearby is clearly a better likeness: stills and fades, where many
/// frames look alike, then don't scatter the result, and a frame that matches nothing well moves
/// nothing.
pub fn align(reference: &Pictures, out: &Pictures) -> Match {
    let mut m = Match { map: vec![0; out.frames.len()] };
    let rn = reference.frames.len() as i64;
    let mut pos = 0i64;
    for (i, f) in out.frames.iter().enumerate() {
        if pos >= rn {
            pos = rn - 1;
        }
        let d0 = diff(f, &reference.frames[pos as usize]);
        let mut exp = pos;
        // One grey level per pixel on average is what a re-encode changes.
        if d0 > THUMB_SIZE as i64 {
            let (mut best, mut best_d) = (pos, d0);
            for k in (pos - MATCH_WINDOW).max(0)..rn.min(pos + MATCH_WINDOW) {
                let d = diff(f, &reference.frames[k as usize]);
                if d < best_d || (d == best_d && (k - pos).abs() < (best - pos).abs()) {
                    best = k;
                    best_d = d;
                }
            }
            if best_d * 3 < d0 * 2 {
                exp = best;
            }
        }
        m.map[i] = exp;
        pos = exp + 1;
    }
    m
}

/// What happened at one chapter or cell boundary.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Boundary {
    /// The boundary's name.
    pub label: String,
    /// Where it lies, in seconds.
    pub sec: f64,
    /// How far from the chapter's announced time the chapter's first picture shows (+ = late). It is
    /// what a chapter jump lands next to.
    pub mark_ms: f64,
    /// Frames lost within `WINDOW_SEC` of the boundary.
    pub lost: i64,
    /// Frames repeated within `WINDOW_SEC` of the boundary.
    pub repeated: i64,
    /// How much the picture moved on the timeline across the boundary.
    pub shift_ms: f64,
    /// Where the sound sits against the reference before the boundary (+ = late).
    pub sound_before_ms: f64,
    /// Where the sound sits against the reference after the boundary (+ = late).
    pub sound_after_ms: f64,
    /// The amount lost or added across the boundary (after minus before, negative = sound missing).
    pub sound_jump_ms: f64,
    /// How sure the sound comparison is (0 to 1).
    pub sound_confidence: f64,
    /// The sound against the picture just after the boundary (+ = sound late).
    pub sync_ms: f64,
    /// The longest drop-out in the sound within half a second of the boundary: too short to move what
    /// comes after, and heard as a click or a gap.
    pub hole_ms: f64,
}

/// How far either side of a boundary frames are counted.
pub const WINDOW_SEC: f64 = 2.0;

/// The input to `measure`.
#[derive(Clone, Copy, Debug)]
pub struct Input<'a> {
    /// The disc side.
    pub reference: &'a Pictures,
    /// The stream side.
    pub out: &'a Pictures,
    /// The disc's sound (8 kHz mono), if it is measured.
    pub ref_sound: Option<&'a [i16]>,
    /// The stream's sound.
    pub out_sound: Option<&'a [i16]>,
    /// Times where the reference frame of the same time should show (reference frame `i` and sound
    /// sample `s / AUDIO_RATE` share a timeline).
    pub boundaries: &'a [f64],
    /// Names for the boundaries.
    pub labels: &'a [String],
}

/// Compares the output with the reference at each boundary.
pub fn measure(inp: Input) -> Vec<Boundary> {
    let m = align(inp.reference, inp.out);
    let mut inv = vec![-1i64; inp.reference.frames.len()];
    for (i, &k) in m.map.iter().enumerate() {
        if k >= 0 && (k as usize) < inv.len() && inv[k as usize] < 0 {
            inv[k as usize] = i as i64;
        }
    }
    let fps = inp.out.fps;
    let w = (WINDOW_SEC * fps) as i64;
    let mut out = Vec::with_capacity(inp.boundaries.len());
    for (i, &sec) in inp.boundaries.iter().enumerate() {
        let mut b = Boundary { sec, label: inp.labels.get(i).cloned().unwrap_or_default(), ..Default::default() };
        let rf = (sec * inp.reference.fps).round() as i64;
        for k in (rf - w).max(0)..(inv.len() as i64).min(rf + w) {
            if inv[k as usize] < 0 {
                b.lost += 1;
            }
        }
        let of = (rf - w).max(0);
        for j in (of + 1)..(m.map.len() as i64).min(rf + w + fps as i64) {
            if m.map[j as usize] == m.map[j as usize - 1] && j >= rf - w && j < rf + w {
                b.repeated += 1;
            }
        }
        let before = median_offset(&inv, rf - w, rf - 2);
        let after = median_offset(&inv, rf + 2, rf + w);
        b.shift_ms = (after - before) as f64 / fps * 1000.0;
        if rf >= 0 && (rf as usize) < inv.len() && inv[rf as usize] >= 0 {
            b.mark_ms = (inv[rf as usize] as f64 / fps - sec) * 1000.0;
        }
        if let (Some(rs), Some(os)) = (inp.ref_sound, inp.out_sound) {
            let (before_ms, c1) = sound_lag(rs, os, sec - 1.1, sec - 1.1);
            let (after_ms, c2) = sound_lag(rs, os, sec + 0.1, sec + 0.1);
            b.sound_before_ms = before_ms;
            b.sound_after_ms = after_ms;
            b.sound_jump_ms = after_ms - before_ms;
            b.sound_confidence = c1.min(c2);
            b.sync_ms = after_ms - after as f64 / fps * 1000.0;
            if b.sound_confidence > 0.5 {
                b.hole_ms = sound_hole(rs, os, sec, before_ms, after_ms);
            }
        }
        out.push(b);
    }
    out
}

/// How many frames late the reference frames `from..to` show.
fn median_offset(inv: &[i64], from: i64, to: i64) -> i64 {
    let mut v: Vec<i64> = Vec::new();
    for k in from.max(0)..(inv.len() as i64).min(to) {
        if inv[k as usize] >= 0 {
            v.push(inv[k as usize] - k);
        }
    }
    if v.is_empty() {
        return 0;
    }
    v.sort_unstable();
    v[v.len() / 2]
}

/// Finds where a second of the output's sound at `out_sec` lies in the reference near `ref_sec`, by
/// correlation: first coarsely, then to the sample. It gives the lag in ms (+ = the output is late)
/// and the correlation (0 to 1).
pub fn sound_lag(reference: &[i16], out: &[i16], ref_sec: f64, out_sec: f64) -> (f64, f64) {
    const SPAN: i64 = AUDIO_RATE as i64;
    const SEARCH: i64 = AUDIO_RATE as i64; // one second either way
    let o0 = (out_sec * AUDIO_RATE as f64) as i64;
    let r0 = (ref_sec * AUDIO_RATE as f64) as i64;
    if o0 < 0 || o0 + SPAN > out.len() as i64 || r0 < 0 {
        return (0.0, 0.0);
    }
    let win = &out[o0 as usize..(o0 + SPAN) as usize];
    let corr = |lag: i64, step: usize| -> f64 {
        let a = r0 - lag;
        if a < 0 || a + SPAN > reference.len() as i64 {
            return -2.0;
        }
        let a = a as usize;
        let (mut sxy, mut sxx, mut syy) = (0f64, 0f64, 0f64);
        for i in (0..SPAN as usize).step_by(step) {
            let (x, y) = (f64::from(win[i]), f64::from(reference[a + i]));
            sxy += x * y;
            sxx += x * x;
            syy += y * y;
        }
        if sxx == 0.0 || syy == 0.0 {
            return 0.0;
        }
        sxy / (sxx * syy).sqrt()
    };
    let (mut best, mut best_c) = (0i64, -2.0f64);
    let mut lag = -SEARCH;
    while lag <= SEARCH {
        let c = corr(lag, 4);
        if c > best_c {
            best = lag;
            best_c = c;
        }
        lag += 4;
    }
    // As in the original, the bounds follow `best` as it moves.
    let mut lag = best - 8;
    while lag <= best + 8 {
        let c = corr(lag, 1);
        if c > best_c || lag == best - 8 {
            best = lag;
            best_c = c;
        }
        lag += 1;
    }
    (best as f64 / AUDIO_RATE as f64 * 1000.0, best_c.max(0.0))
}

/// Finds the longest stretch near `sec` where the output is all but silent and the reference isn't.
/// The lags say where each side lines up.
pub fn sound_hole(reference: &[i16], out: &[i16], sec: f64, before_ms: f64, after_ms: f64) -> f64 {
    const BLOCK: i64 = AUDIO_RATE as i64 / 200; // 5 ms
    let rms = |s: &[i16]| -> f64 {
        let v: f64 = s.iter().map(|&x| f64::from(x) * f64::from(x)).sum();
        (v / s.len() as f64).sqrt()
    };
    let (mut longest, mut run) = (0i64, 0i64);
    let mut t = sec - 0.5;
    while t < sec + 0.5 {
        let lag = if t >= sec { after_ms } else { before_ms };
        let o = (t * AUDIO_RATE as f64) as i64;
        let r = ((t - lag / 1000.0) * AUDIO_RATE as f64) as i64;
        t += 0.005;
        if o < 0 || r < 0 || o + BLOCK > out.len() as i64 || r + BLOCK > reference.len() as i64 {
            run = 0;
            continue;
        }
        let (a, b) = (rms(&out[o as usize..(o + BLOCK) as usize]), rms(&reference[r as usize..(r + BLOCK) as usize]));
        if b > 300.0 && a < b / 5.0 {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    longest as f64 * 5.0
}

/// Prints the measurements, one boundary per line.
pub fn table(rows: &[Boundary]) -> String {
    let mut b = String::new();
    let _ = writeln!(
        b,
        "{:<14} {:>10} {:>6} {:>5} {:>9} {:>9} {:>10} {:>10} {:>9} {:>7} {:>8} {:>8}",
        "boundary", "at", "lost", "rep", "shift ms", "mark ms", "snd<- ms", "snd-> ms", "jump ms", "conf", "sync ms", "hole ms"
    );
    let (mut lost, mut rep) = (0i64, 0i64);
    let (mut jump, mut shift, mut hole) = (0f64, 0f64, 0f64);
    for r in rows {
        let _ = writeln!(
            b,
            "{:<14} {:>10.2} {:>6} {:>5} {:>9.0} {:>9.0} {:>10.1} {:>10.1} {:>9.1} {:>7.2} {:>8.0} {:>8.0}",
            r.label,
            r.sec,
            r.lost,
            r.repeated,
            r.shift_ms,
            r.mark_ms,
            r.sound_before_ms,
            r.sound_after_ms,
            r.sound_jump_ms,
            r.sound_confidence,
            r.sync_ms,
            r.hole_ms
        );
        lost += r.lost;
        rep += r.repeated;
        shift += r.shift_ms.abs();
        hole = hole.max(r.hole_ms);
        if r.sound_confidence > 0.5 {
            jump += r.sound_jump_ms.abs();
        }
    }
    let _ = writeln!(
        b,
        "total: {lost} frames lost, {rep} repeated, {shift:.0} ms of picture movement, {jump:.1} ms of sound jumps, longest sound drop-out {hole:.0} ms, across {} boundaries",
        rows.len()
    );
    b
}

/// Decodes runs of a disc that were each read straight through, with nothing cut, and lays them end
/// to end: frame `i` sits at `i / fps` and the sound next to it. A run's sound is moved so it starts
/// with the run's first picture, and is padded or cut to the run's length (a run's sound may start
/// early or end late, around the picture).
pub fn reference(t: &Tools, runs: &[Vec<String>], fps: f64, filter: &str, audio: &str) -> Result<(Pictures, Option<Vec<i16>>), String> {
    let mut out = Pictures { fps, frames: Vec::new() };
    let mut sound: Vec<i16> = Vec::new();
    for input in runs {
        let (p, s) = match decode(t, input, fps, filter, audio) {
            Err(_) if !audio.is_empty() => decode(t, input, fps, filter, "")?, // a short cell may have no sound at all
            r => r?,
        };
        out.frames.extend(p.frames);
        if !audio.is_empty() {
            let s = s.unwrap_or_default();
            let skip = ((first_frame_sec(t, input) * AUDIO_RATE as f64) as usize).min(s.len());
            let mut s = &s[skip..];
            let want = ((out.frames.len() as f64 / fps * AUDIO_RATE as f64) as usize).saturating_sub(sound.len());
            if s.len() > want {
                s = &s[..want];
            }
            sound.extend_from_slice(s);
            sound.resize(sound.len() + want - s.len(), 0);
        }
    }
    Ok((out, (!audio.is_empty()).then_some(sound)))
}

/// A folder under the system temp folder that goes away with the value.
#[derive(Debug)]
pub struct ScratchDir(PathBuf);

impl ScratchDir {
    /// Makes a new empty folder.
    pub fn new(what: &str) -> io::Result<ScratchDir> {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let p = std::env::temp_dir().join(format!(
            "seamcheck-{what}-{}-{}",
            std::process::id(),
            N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&p)?;
        Ok(ScratchDir(p))
    }

    /// The folder.
    pub fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A made-up film: every frame looks different from its neighbours.
    fn film(n: usize) -> Pictures {
        let mut p = Pictures { fps: 25.0, frames: vec![[0; THUMB_SIZE]; n] };
        for (i, f) in p.frames.iter_mut().enumerate() {
            for (k, v) in f.iter_mut().enumerate() {
                *v = ((i * 7 + k * (i % 13 + 1)) % 251) as u8;
            }
        }
        p
    }

    fn noise(sec: f64) -> Vec<i16> {
        let mut v = 1u32;
        (0..(sec * AUDIO_RATE as f64) as usize)
            .map(|_| {
                v = v.wrapping_mul(1664525).wrapping_add(1013904223);
                (v >> 18) as i16
            })
            .collect()
    }

    fn one(reference: &Pictures, out: &Pictures, sounds: Option<(&[i16], &[i16])>) -> Boundary {
        let labels = ["chapter 2".to_string()];
        let inp =
            Input { reference, out, ref_sound: sounds.map(|s| s.0), out_sound: sounds.map(|s| s.1), boundaries: &[10.0], labels: &labels };
        measure(inp).remove(0)
    }

    /// The check has to see what it is for: frames left out, frames repeated, and sound lost at a
    /// boundary. If it can't, a clean report means nothing.
    #[test]
    fn measure_sees_lost_frames_and_sound() {
        let reference = film(500);
        let mut out = Pictures { fps: 25.0, frames: Vec::new() };
        out.frames.extend_from_slice(&reference.frames[..250]);
        out.frames.extend_from_slice(&reference.frames[256..]); // 6 frames gone at 10 s
        let sound = noise(20.0);
        let mut out_sound = sound[..10 * AUDIO_RATE].to_vec();
        out_sound.extend_from_slice(&sound[10 * AUDIO_RATE + 1920..]); // 240 ms gone
        let r = one(&reference, &out, Some((&sound, &out_sound)));
        assert_eq!(r.lost, 6, "lost {} frames", r.lost);
        assert!((r.shift_ms + 240.0).abs() <= 1.0, "picture moved {:.0} ms, want -240", r.shift_ms);
        assert!(
            (r.sound_jump_ms + 240.0).abs() <= 1.0 && r.sound_confidence >= 0.9,
            "sound jumped {:.1} ms (confidence {:.2}), want -240",
            r.sound_jump_ms,
            r.sound_confidence
        );
    }

    #[test]
    fn measure_sees_repeated_frames() {
        let reference = film(500);
        let mut out = Pictures { fps: 25.0, frames: Vec::new() };
        out.frames.extend_from_slice(&reference.frames[..250]);
        for _ in 0..6 {
            out.frames.push(reference.frames[249]);
        }
        out.frames.extend_from_slice(&reference.frames[250..]);
        let r = one(&reference, &out, None);
        assert!(
            r.lost == 0 && r.repeated == 6 && (r.mark_ms - 240.0).abs() <= 1.0,
            "lost {}, repeated {}, mark {:.0} ms; want 0, 6, 240",
            r.lost,
            r.repeated,
            r.mark_ms
        );
    }

    /// A short gap in the sound moves nothing after it, but it can be heard.
    #[test]
    fn measure_sees_a_sound_drop_out() {
        let reference = film(500);
        let sound = noise(20.0);
        let mut out = sound.clone();
        out[10 * AUDIO_RATE..10 * AUDIO_RATE + AUDIO_RATE / 25].fill(0); // 40 ms of nothing
        let r = one(&reference, &reference, Some((&sound, &out)));
        assert!((35.0..=45.0).contains(&r.hole_ms), "drop-out {:.0} ms, want 40", r.hole_ms);
    }

    #[test]
    fn measure_clean_join() {
        let reference = film(500);
        let sound = noise(20.0);
        let r = one(&reference, &reference, Some((&sound, &sound)));
        assert!(
            r.lost == 0 && r.repeated == 0 && r.shift_ms == 0.0 && r.mark_ms == 0.0 && r.sound_jump_ms == 0.0 && r.sync_ms == 0.0,
            "a clean join reads as {r:?}"
        );
    }

    #[test]
    fn table_lists_every_boundary_and_the_totals() {
        let reference = film(500);
        let sound = noise(20.0);
        let t = table(&[one(&reference, &reference, Some((&sound, &sound)))]);
        assert!(t.contains("chapter 2") && t.contains("total: 0 frames lost, 0 repeated"), "{t}");
    }
}
