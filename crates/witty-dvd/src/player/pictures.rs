// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! PNG pictures: a menu's overlay and highlights, and the sub-pictures of a window of subtitles.

use std::collections::HashMap;
use std::sync::Arc;

use witty_disc_session::{BoxError, SubEvent};

use crate::ifo::*;
use crate::open::{Opened, Space, TitleSummary};
use crate::spu::{RGBA, decode_spu_frames};
use crate::vm::Domain;

/// The most pictures one session keeps for subtitles.
const MAX_SUB_PICS: usize = 3000;
/// The longest window of subtitles one call answers, in seconds.
pub(crate) const MAX_SUB_WINDOW: f64 = 600.0;
/// No picture is larger than this on a side.
const MAX_SIDE: i64 = 4096;

/// Encodes 8-bit RGBA pixels as a PNG, fast rather than small.
pub(crate) fn png_rgba(w: i64, h: i64, pix: &[u8]) -> Option<Vec<u8>> {
    if w <= 0 || h <= 0 || w > MAX_SIDE || h > MAX_SIDE || pix.len() != (w * h * 4) as usize {
        return None;
    }
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, w as u32, h as u32);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Fast);
    let mut wr = enc.write_header().ok()?;
    wr.write_image_data(pix).ok()?;
    wr.finish().ok()?;
    Some(out)
}

/// Draws a bitmap on a clear frame of `w` by `h` (clipped to it) and encodes it.
pub(crate) fn encode_frame(r: Option<&RGBA>, w: i64, h: i64) -> Option<Vec<u8>> {
    if w <= 0 || h <= 0 || w > MAX_SIDE || h > MAX_SIDE {
        return None;
    }
    let (wu, hu) = (w as usize, h as usize);
    let mut pix = vec![0u8; wu * hu * 4];
    if let Some(r) = r {
        let rw = r.width.max(0) as usize;
        for y in 0..r.height.max(0) as i64 {
            let fy = i64::from(r.y) + y;
            if fy < 0 || fy >= h {
                continue;
            }
            let (mut x0, mut x1, mut sx) = (i64::from(r.x), i64::from(r.x) + i64::from(r.width), 0usize);
            if x0 < 0 {
                sx = (-x0) as usize;
                x0 = 0;
            }
            x1 = x1.min(w);
            if x1 <= x0 {
                continue;
            }
            let n = (x1 - x0) as usize;
            let from = (y as usize * rw + sx) * 4;
            let to = (fy as usize * wu + x0 as usize) * 4;
            if let Some(src) = r.pix.get(from..from + n * 4) {
                pix[to..to + n * 4].copy_from_slice(src);
            }
        }
    }
    png_rgba(w, h, &pix)
}

/// One picture a sub-picture unit shows, with its times counted from the start of its cell.
#[derive(Clone)]
pub(crate) struct SubFrame {
    start: f64,
    end: f64,
    x: i64,
    y: i64,
    w: i64,
    h: i64,
    forced: bool,
    png: Arc<Vec<u8>>,
}

/// What a session keeps of the subtitles it has rendered.
#[derive(Default)]
pub(crate) struct SubCache {
    units: HashMap<String, Arc<Vec<SubFrame>>>,
    pics: HashMap<String, Arc<Vec<u8>>>,
}

/// Renders every picture a unit shows. Most units show one; units with several control sequences
/// change colour, blink or move. Pictures that draw nothing (units that clear the screen) are left
/// out. `next` is when the unit after it comes, counted from the cell's start (-1 for none).
fn render_unit(bytes: &[u8], at: f64, next: f64, palette: &[u32; 16]) -> Vec<SubFrame> {
    let Ok(frames) = decode_spu_frames(bytes) else { return Vec::new() };
    let mut out = Vec::new();
    for spu in frames {
        let img = spu.render(palette, None).crop();
        let (w, h) = (i64::from(img.width), i64::from(img.height));
        let Some(png) = png_rgba(w, h, &img.pix) else { continue };
        let start = at + spu.start_sec;
        let end = if spu.stop_sec > spu.start_sec {
            at + spu.stop_sec
        } else if next > start {
            next
        } else {
            start + 5.0
        };
        out.push(SubFrame { start, end, x: i64::from(img.x), y: i64::from(img.y), w, h, forced: spu.forced, png: Arc::new(png) });
    }
    out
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
            let units: Vec<usize> =
                cs.units.iter().enumerate().filter(|(_, u)| i64::from(u.stream) == phys && u.pts >= 0).map(|(i, _)| i).collect();
            for (k, &i) in units.iter().enumerate() {
                let key = format!("{}-{}-{}-{}", ts.vts, c.pgcn, c.cell.first_sector, i);
                let frames = match self.units.get(&key) {
                    Some(f) => f.clone(),
                    None => {
                        let u = &cs.units[i];
                        let rel = |pts: i64| (pts - i64::from(cs.base_ptm)) as f64 / 90000.0;
                        let next = units.get(k + 1).map_or(-1.0, |&j| rel(cs.units[j].pts));
                        let f = Arc::new(render_unit(&u.bytes, rel(u.pts), next, &palette));
                        if self.units.len() >= MAX_SUB_PICS {
                            self.units.clear();
                            self.pics.clear();
                        }
                        self.units.insert(key.clone(), f.clone());
                        f
                    }
                };
                for (f, sf) in frames.iter().enumerate() {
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
                    let pic = format!("{key}-{f}");
                    self.pics.insert(pic.clone(), sf.png.clone());
                    ev.pic = pic;
                    out.push(ev);
                }
            }
        }
        Ok(out)
    }

    /// A rendered subtitle picture by its key (which may end in `.png`).
    pub(crate) fn pic(&self, key: &str) -> Option<Vec<u8>> {
        self.pics.get(key.strip_suffix(".png").unwrap_or(key)).map(|p| p.as_ref().clone())
    }
}
