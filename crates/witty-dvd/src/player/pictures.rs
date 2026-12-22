// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! PNG pictures: a menu's overlay and highlights, and the sub-pictures of a window of subtitles, drawn
//! at the size the viewer asks for in square pixels and smoothed (see [`crate::scale`]).

use std::collections::HashMap;
use std::sync::Arc;

use witty_disc_session::{BoxError, SubEvent};

use crate::ifo::*;
use crate::open::{Opened, Space, TitleSummary};
use crate::scale::{MAX_SIDE, output_size, padded_rect, scale_frame, scale_picture};
use crate::spu::{RGBA, decode_spu_frames};
use crate::vm::Domain;

/// The most sub-picture units one session keeps.
const MAX_SUB_UNITS: usize = 3000;
/// The most drawn subtitle pictures one session keeps.
const MAX_SUB_PICS: usize = 512;
/// The longest window of subtitles one call answers, in seconds.
pub(crate) const MAX_SUB_WINDOW: f64 = 600.0;

/// Encodes 8-bit RGBA pixels as a PNG, fast rather than small.
pub(crate) fn png_rgba(w: u32, h: u32, pix: &[u8]) -> Option<Vec<u8>> {
    if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE || pix.len() != w as usize * h as usize * 4 {
        return None;
    }
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Fast);
    let mut wr = enc.write_header().ok()?;
    wr.write_image_data(pix).ok()?;
    wr.finish().ok()?;
    Some(out)
}

/// A whole frame of `out` square pixels with a bitmap on the video's grid of `frame_w` by `frame_h`
/// drawn on it, smoothed, as a PNG: a menu's overlay or a button's highlight.
pub(crate) fn encode_frame(r: Option<&RGBA>, frame_w: i64, frame_h: i64, out: (u32, u32)) -> Option<Vec<u8>> {
    let pix = scale_frame(r, frame_w, frame_h, out)?;
    png_rgba(out.0, out.1, &pix)
}

/// The size a picture key asks for: `<key>@<width>x<height>`, with or without `.png`. The size is that
/// of the whole video on the viewer's screen; none asks for the video's display size.
pub(crate) fn sized_key(key: &str) -> (&str, Option<(u32, u32)>) {
    let key = key.strip_suffix(".png").unwrap_or(key);
    let Some((k, size)) = key.split_once('@') else { return (key, None) };
    let size = size.split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)));
    (k, size)
}

/// One picture a sub-picture unit shows, with its times counted from the start of its cell and the
/// area it covers on the video's grid.
#[derive(Clone)]
struct SubFrame {
    start: f64,
    end: f64,
    x: i64,
    y: i64,
    w: i64,
    h: i64,
    forced: bool,
    /// Which of the unit's pictures.
    n: usize,
}

/// A sub-picture unit: its bytes (a few kilobytes) are kept rather than its pictures, which are drawn
/// at the size each viewer asks for.
struct SubUnit {
    bytes: Vec<u8>,
    palette: [u32; 16],
    frame: (i64, i64),
    wide: bool,
    frames: Vec<SubFrame>,
}

impl SubUnit {
    /// Its `n`th picture drawn for an output of `want` (the video's display size for none), as a PNG.
    fn draw(&self, n: usize, want: Option<(u32, u32)>) -> Option<Vec<u8>> {
        let spu = decode_spu_frames(&self.bytes).ok()?.into_iter().nth(n)?;
        let out = output_size(self.frame.0, self.frame.1, self.wide, want);
        let s = scale_picture(&spu.render(&self.palette, None), self.frame.0, self.frame.1, out)?;
        png_rgba(s.out_w, s.out_h, &s.pix)
    }
}

/// A drawn picture: its key and the size it was asked for.
type PicKey = (String, Option<(u32, u32)>);

/// What a session keeps of the subtitles it has read.
#[derive(Default)]
pub(crate) struct SubCache {
    units: HashMap<String, Arc<SubUnit>>,
    pics: HashMap<PicKey, Arc<Vec<u8>>>,
}

/// Reads every picture a unit shows. Most units show one; units with several control sequences
/// change colour, blink or move. Pictures that draw nothing (units that clear the screen) are left
/// out. `next` is when the unit after it comes, counted from the cell's start (-1 for none).
fn read_unit(bytes: &[u8], at: f64, next: f64, palette: &[u32; 16], frame: (i64, i64), wide: bool) -> SubUnit {
    let mut u = SubUnit { bytes: bytes.to_vec(), palette: *palette, frame, wide, frames: Vec::new() };
    let Ok(frames) = decode_spu_frames(bytes) else { return u };
    for (n, spu) in frames.into_iter().enumerate() {
        let img = spu.render(palette, None).crop();
        let Some((x, y, w, h)) = padded_rect(&img, frame.0, frame.1) else { continue };
        let start = at + spu.start_sec;
        let end = if spu.stop_sec > spu.start_sec {
            at + spu.stop_sec
        } else if next > start {
            next
        } else {
            start + 5.0
        };
        let (x, y, w, h) = (i64::from(x), i64::from(y), i64::from(w), i64::from(h));
        u.frames.push(SubFrame { start, end, x, y, w, h, forced: spu.forced, n });
    }
    u
}

/// The physical stream of a logical sub-picture stream, for the viewer's screen.
pub(crate) fn physical_sub(pgc: Option<&PGC>, n: usize, video_wide: bool, screen_wide: bool) -> i64 {
    match pgc.and_then(|p| p.subp_control.get(n).copied().flatten()) {
        None => n as i64,
        Some(sc) if video_wide && screen_wide => sc.wide,
        Some(sc) if video_wide => sc.letterbox,
        Some(sc) => sc.narrow,
    }
}

impl SubCache {
    /// The sub-picture events of logical stream `n` that overlap `[from, to]` seconds of the title
    /// laid out as `ts`, reading only the cells in that window.
    pub(crate) fn events(
        &mut self,
        o: &Opened,
        ts: &TitleSummary,
        n: i64,
        from: f64,
        to: f64,
        screen_wide: bool,
    ) -> Result<Vec<SubEvent>, BoxError> {
        if !(0..=31).contains(&n) {
            return Err("no such title or stream".into());
        }
        let n = n as usize;
        let to = to.min(from + MAX_SUB_WINDOW);
        let Some(v) = o.disc.vts.get(&ts.vts) else { return Err(format!("title set {} missing", ts.vts).into()) };
        let sp = Space { domain: Domain::Vts, vts: ts.vts };
        let mut out = Vec::new();
        for c in &ts.cells {
            let cell_end = c.start + c.cell.duration;
            if cell_end < from || c.start > to {
                continue;
            }
            let pgc = if c.pgcn >= 1 { v.pgcs.get((c.pgcn - 1) as usize).and_then(|e| e.pgc.clone()) } else { None };
            let phys = physical_sub(pgc.as_deref(), n, ts.video.wide, screen_wide);
            let cs = o.cell_subpictures(sp, &c.cell)?;
            let palette = pgc.as_ref().map_or([0u32; 16], |p| p.palette);
            let frame = ts.video.size();
            let units: Vec<usize> =
                cs.units.iter().enumerate().filter(|(_, u)| i64::from(u.stream) == phys && u.pts >= 0).map(|(i, _)| i).collect();
            for (k, &i) in units.iter().enumerate() {
                let key = format!("{}-{}-{}-{}", ts.vts, c.pgcn, c.cell.first_sector, i);
                let unit = match self.units.get(&key) {
                    Some(u) => u.clone(),
                    None => {
                        let u = &cs.units[i];
                        let rel = |pts: i64| (pts - i64::from(cs.base_ptm)) as f64 / 90000.0;
                        let next = units.get(k + 1).map_or(-1.0, |&j| rel(cs.units[j].pts));
                        let u = Arc::new(read_unit(&u.bytes, rel(u.pts), next, &palette, frame, ts.video.wide));
                        if self.units.len() >= MAX_SUB_UNITS {
                            self.units.clear();
                            self.pics.clear();
                        }
                        self.units.insert(key.clone(), u.clone());
                        u
                    }
                };
                for sf in &unit.frames {
                    let mut ev = SubEvent {
                        start: c.start + sf.start,
                        end: c.start + sf.end,
                        x: sf.x,
                        y: sf.y,
                        w: sf.w,
                        h: sf.h,
                        forced: sf.forced,
                        ..Default::default()
                    };
                    ev.end = ev.end.min(cell_end);
                    ev.start = ev.start.max(c.start);
                    if ev.end < from || ev.start > to {
                        continue;
                    }
                    ev.pic = format!("{key}-{}", sf.n);
                    out.push(ev);
                }
            }
        }
        Ok(out)
    }

    /// A subtitle picture by its key, drawn for an output of `want` (the whole video's size on the
    /// viewer's screen; none for the video's display size). Drawn once a size, then kept.
    pub(crate) fn pic(&mut self, key: &str, want: Option<(u32, u32)>) -> Option<Vec<u8>> {
        let key = key.strip_suffix(".png").unwrap_or(key);
        let ck = (key.to_string(), want);
        if let Some(p) = self.pics.get(&ck) {
            return Some(p.as_ref().clone());
        }
        let (unit, n) = key.rsplit_once('-')?;
        let n: usize = n.parse().ok()?;
        let u = self.units.get(unit)?;
        if !u.frames.iter().any(|f| f.n == n) {
            return None;
        }
        let png = Arc::new(u.draw(n, want)?);
        if self.pics.len() >= MAX_SUB_PICS {
            self.pics.clear();
        }
        self.pics.insert(ck, png.clone());
        Some(png.as_ref().clone())
    }
}
