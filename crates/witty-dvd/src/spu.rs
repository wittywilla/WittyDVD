// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! Sub-pictures: decoding a sub-picture unit (its run-length bitmap and display control
//! sequences), and rendering it to RGBA with a palette and a look.

use crate::navpack::{Look, be16, be32, nibbles};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

// Sub-picture display control commands.
const SPU_FSTADSP: u8 = 0x00;
const SPU_STADSP: u8 = 0x01;
const SPU_STPDSP: u8 = 0x02;
const SPU_SETCOLOR: u8 = 0x03;
const SPU_SETCONTR: u8 = 0x04;
const SPU_SETDAREA: u8 = 0x05;
const SPU_SETDSPXA: u8 = 0x06;
const SPU_CHGCOLCON: u8 = 0x07;
const SPU_CMDEND: u8 = 0xff;

/// The text every sub-picture error starts with (`ErrSPU` in Go).
pub const ERR_SPU: &str = "dvd: malformed sub-picture";

/// SpuError is a malformed sub-picture (Go wraps `ErrSPU` with a detail text).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("dvd: malformed sub-picture: {0}")]
pub struct SpuError(pub String);

fn spu_err(msg: impl Into<String>) -> SpuError {
    SpuError(msg.into())
}

/// SPU is a decoded sub-picture: a 2-bit indexed bitmap plus its default look.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SPU {
    /// Left edge in the frame.
    pub x: i32,
    /// Top edge in the frame.
    pub y: i32,
    /// Width in pixels.
    pub width: i32,
    /// Height in pixels.
    pub height: i32,
    /// one code (0..3) per pixel; shared between the frames of one bitmap
    pub pixels: Arc<[u8]>,
    /// Palette index for each pixel code.
    pub color: [i32; 4],
    /// Contrast (0..15) for each pixel code.
    pub contrast: [i32; 4],
    /// ColCon are CHG_COLCON regions: other colours and contrasts for parts
    /// of the picture (karaoke wipes, two-colour subtitles, menu artwork).
    pub col_con: Vec<ColConLines>,
    /// Shown even when subtitles are off.
    pub forced: bool,
    /// When it starts, in seconds.
    pub start_sec: f64,
    /// <0 when absent
    pub stop_sec: f64,
    /// The pixel data ended early.
    pub truncated: bool,
}

/// ColConLines is one CHG_COLCON line range: from each column rightwards (to
/// the next one) pixels take that entry's colours and contrasts.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ColConLines {
    /// First frame line of the range.
    pub first_line: i32,
    /// Last frame line of the range.
    pub last_line: i32,
    /// The pixel control entries of the range.
    pub columns: Vec<ColConColumn>,
}

/// ColConColumn is one pixel-control entry of a CHG_COLCON line range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ColConColumn {
    /// The frame column it starts at.
    pub column: i32,
    /// Palette index for each pixel code.
    pub color: [i32; 4],
    /// Contrast (0..15) for each pixel code.
    pub contrast: [i32; 4],
}

/// The display state a sub-picture unit's control sequences build
/// up; each sequence (DCSQ) changes it at its own time.
#[derive(Default)]
struct SpuState {
    on: bool,
    forced: bool,
    color: [i32; 4],
    contrast: [i32; 4],
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    top: i32,
    bot: i32,
    have_area: bool,
    have_pix: bool,
    colcon: Vec<ColConLines>,
}

/// Parses the parameter area of a CHG_COLCON command: line
/// control entries (first line, entry count, last line), each followed by
/// its pixel control entries, ended by 0x0fffffff.
fn parse_col_con(b: &[u8]) -> Vec<ColConLines> {
    let mut out = Vec::new();
    let mut p = 0;
    while p + 4 <= b.len() && out.len() < 64 {
        let ln = be32(b, p);
        p += 4;
        if ln == 0x0fff_ffff {
            break;
        }
        let mut l = ColConLines { first_line: (ln >> 16) as i32 & 0xfff, last_line: ln as i32 & 0xfff, columns: Vec::new() };
        let mut n = (ln >> 12) & 0xf;
        while n > 0 && p + 6 <= b.len() {
            l.columns.push(ColConColumn {
                column: i32::from(be16(b, p)) & 0xfff,
                color: nibbles(&b[p + 2..p + 4]),
                contrast: nibbles(&b[p + 4..p + 6]),
            });
            p += 6;
            n -= 1;
        }
        out.push(l);
    }
    out
}

/// DecodeSPU decodes one sub-picture unit as it first appears: the state at
/// its first start-display command (or, for units that never start, the
/// state they leave), with StopSec the time it next changes or stops.
pub fn decode_spu(unit: &[u8]) -> Result<SPU, SpuError> {
    let (frames, last) = decode_spu_inner(unit)?;
    if let Some(f) = frames.into_iter().next() {
        return Ok(f);
    }
    last.ok_or_else(|| spu_err("no picture"))
}

/// DecodeSPUFrames decodes every picture a sub-picture unit shows over time.
/// A unit carries a chain of display control sequences, each applied at its
/// own delay: subtitles that change colour, move, blink or show another part
/// of the bitmap come out as one SPU per state, each with its own start and
/// stop time (StopSec < 0: shown until the next unit replaces it).
pub fn decode_spu_frames(unit: &[u8]) -> Result<Vec<SPU>, SpuError> {
    decode_spu_inner(unit).map(|(frames, _)| frames)
}

type BitmapKey = [i32; 6];

/// The most pixels one picture may have. A DVD's frame is at most 720 by 576; the format's fields
/// can say 4096 by 4096, which a few bytes of run-length code fill.
const MAX_PIXELS: usize = 1 << 20;
/// The most pixels all the pictures of one unit may have: 64 whole frames, more than any unit shows.
const MAX_UNIT_PIXELS: usize = 32 << 20;

/// Builds the picture for the current state (the Go closure `snapshot`).
fn snapshot(
    st: &SpuState,
    unit: &[u8],
    size: usize,
    table_at: usize,
    bitmaps: &mut HashMap<BitmapKey, SPU>,
    spent: &mut usize,
    at: f64,
) -> Result<SPU, SpuError> {
    if !st.have_area {
        return Err(spu_err("no display area"));
    }
    if !st.have_pix {
        return Err(spu_err("no pixel data address"));
    }
    if st.w <= 0 || st.h <= 0 || st.w > 4096 || st.h > 4096 || (st.w * st.h) as usize > MAX_PIXELS {
        return Err(spu_err(format!("display area {}x{}", st.w, st.h)));
    }
    if st.top as usize >= size || st.bot as usize >= size {
        return Err(spu_err("pixel data outside unit"));
    }
    let k = [st.x, st.y, st.w, st.h, st.top, st.bot];
    let bm = match bitmaps.get(&k) {
        Some(bm) => bm.clone(),
        None => {
            let (w, h) = (st.w as usize, st.h as usize);
            *spent += w * h;
            if *spent > MAX_UNIT_PIXELS {
                return Err(spu_err("more pictures than a unit can show"));
            }
            let mut pixels = vec![0u8; w * h];
            let end_of = |start: usize| {
                let mut end = size;
                for v in [st.top as usize, st.bot as usize, table_at] {
                    if v > start && v < end {
                        end = v;
                    }
                }
                end
            };
            let t1 = decode_field(unit, st.top as usize, end_of(st.top as usize), &mut pixels, w, h, 0);
            let t2 = decode_field(unit, st.bot as usize, end_of(st.bot as usize), &mut pixels, w, h, 1);
            let bm = SPU { x: st.x, y: st.y, width: st.w, height: st.h, pixels: pixels.into(), truncated: t1 || t2, ..SPU::default() };
            if bitmaps.len() < 16 {
                bitmaps.insert(k, bm.clone());
            }
            bm
        }
    };
    let mut f = bm;
    f.color = st.color;
    f.contrast = st.contrast;
    f.col_con = st.colcon.clone();
    f.forced = st.forced;
    f.start_sec = at;
    f.stop_sec = -1.0;
    Ok(f)
}

fn decode_spu_inner(unit: &[u8]) -> Result<(Vec<SPU>, Option<SPU>), SpuError> {
    if unit.len() < 4 {
        return Err(spu_err("unit shorter than header"));
    }
    let size = usize::from(be16(unit, 0));
    let table_at = usize::from(be16(unit, 2));
    if size < 4 || size > unit.len() {
        return Err(spu_err(format!("size {} vs {} bytes", size, unit.len())));
    }
    if table_at < 4 || table_at + 4 > size {
        return Err(spu_err("control table outside unit"));
    }
    let mut st = SpuState::default();
    let mut frames: Vec<SPU> = Vec::new();
    let mut cur: Option<usize> = None; // index into frames of the picture being shown
    let mut first_stp = -1.0f64;
    let mut last_at = 0.0f64;
    let mut bitmaps: HashMap<BitmapKey, SPU> = HashMap::new();
    let mut spent = 0usize;
    let mut seen: HashSet<usize> = HashSet::new();
    let mut at = table_at;
    let mut n = 0;
    while at + 4 <= size && !seen.contains(&at) && n < 64 {
        seen.insert(at);
        // Sequences come in time order; a delay that goes back counts as
        // "together with the previous one".
        let delay = (f64::from(be16(unit, at)) * 1024.0 / 90000.0).max(last_at);
        last_at = delay;
        let next = usize::from(be16(unit, at + 2));
        let (mut changed, mut stop) = (false, false);
        let mut p = at + 4;
        'cmds: while p < size {
            let op = unit[p];
            p += 1;
            match op {
                SPU_CMDEND => break 'cmds,
                SPU_FSTADSP | SPU_STADSP => {
                    if st.on && st.forced != (op == SPU_FSTADSP) {
                        changed = true;
                    }
                    st.on = true;
                    st.forced = op == SPU_FSTADSP;
                }
                SPU_STPDSP => {
                    stop = true;
                    st.on = false;
                    if first_stp < 0.0 {
                        first_stp = delay;
                    }
                }
                SPU_SETCOLOR => {
                    if p + 2 > size {
                        return Err(spu_err("SET_COLOR overrun"));
                    }
                    st.color = nibbles(&unit[p..p + 2]);
                    changed = true;
                    p += 2;
                }
                SPU_SETCONTR => {
                    if p + 2 > size {
                        return Err(spu_err("SET_CONTR overrun"));
                    }
                    st.contrast = nibbles(&unit[p..p + 2]);
                    changed = true;
                    p += 2;
                }
                SPU_SETDAREA => {
                    if p + 6 > size {
                        return Err(spu_err("SET_DAREA overrun"));
                    }
                    let a = i32::from(unit[p]) << 16 | i32::from(unit[p + 1]) << 8 | i32::from(unit[p + 2]);
                    let b = i32::from(unit[p + 3]) << 16 | i32::from(unit[p + 4]) << 8 | i32::from(unit[p + 5]);
                    st.x = a >> 12;
                    st.y = b >> 12;
                    st.w = (a & 0xfff) - st.x + 1;
                    st.h = (b & 0xfff) - st.y + 1;
                    st.have_area = true;
                    changed = true;
                    p += 6;
                }
                SPU_SETDSPXA => {
                    if p + 4 > size {
                        return Err(spu_err("SET_DSPXA overrun"));
                    }
                    st.top = i32::from(be16(unit, p));
                    st.bot = i32::from(be16(unit, p + 2));
                    st.have_pix = true;
                    changed = true;
                    p += 4;
                }
                SPU_CHGCOLCON => {
                    if p + 2 > size {
                        return Err(spu_err("CHG_COLCON overrun"));
                    }
                    let l = usize::from(be16(unit, p));
                    if l < 2 || p + l > size {
                        return Err(spu_err("CHG_COLCON size"));
                    }
                    st.colcon = parse_col_con(&unit[p + 2..p + l]);
                    changed = true;
                    p += l;
                }
                _ => break 'cmds,
            }
        }
        if let Some(i) = cur
            && (stop || changed)
        {
            frames[i].stop_sec = delay;
            cur = None;
        }
        if st.on && cur.is_none() {
            // A start before the area or pixel address is known shows from
            // the sequence that completes them.
            if let Ok(f) = snapshot(&st, unit, size, table_at, &mut bitmaps, &mut spent, delay) {
                frames.push(f);
                cur = Some(frames.len() - 1);
            }
        }
        if next == at {
            break;
        }
        at = next;
        n += 1;
    }
    if !frames.is_empty() {
        return Ok((frames, None));
    }
    // Never shown (menu artwork without a start command, or a unit that only
    // stops): the state it leaves.
    let mut last = snapshot(&st, unit, size, table_at, &mut bitmaps, &mut spent, -1.0)?;
    last.stop_sec = first_stp;
    Ok((Vec::new(), Some(last)))
}

/// Expands the RLE for one interlaced field (rows firstRow, +2, ...); true when the data ran out.
fn decode_field(unit: &[u8], start: usize, end: usize, pixels: &mut [u8], width: usize, height: usize, first_row: usize) -> bool {
    let nib = std::cell::Cell::new(start * 2);
    let end_nib = end * 2;
    let next = || -> Option<i32> {
        let n = nib.get();
        if n >= end_nib {
            return None;
        }
        let b = *unit.get(n >> 1)?;
        let v = if n & 1 == 1 { i32::from(b & 0x0f) } else { i32::from(b >> 4) };
        nib.set(n + 1);
        Some(v)
    };
    let mut row = first_row;
    while row < height {
        let mut x = 0;
        let base = row * width;
        while x < width {
            let Some(mut v) = next() else {
                return true;
            };
            if v < 0x4 {
                let Some(n1) = next() else {
                    return true;
                };
                v = v << 4 | n1;
                if v < 0x10 {
                    let Some(n2) = next() else {
                        return true;
                    };
                    v = v << 4 | n2;
                    if v < 0x40 {
                        let Some(n3) = next() else {
                            return true;
                        };
                        v = v << 4 | n3;
                    }
                }
            }
            let code = (v & 3) as u8;
            let mut run = (v >> 2) as usize;
            if run == 0 {
                run = width - x;
            }
            let stop = (x + run).min(width);
            if code != 0
                && let Some(s) = pixels.get_mut(base + x..base + stop)
            {
                s.fill(code);
            }
            x = stop;
        }
        if nib.get() & 1 == 1 {
            nib.set(nib.get() + 1);
        }
        row += 2;
    }
    false
}

/// YCrCbToRGB converts a DVD palette entry (ITU-R BT.601 limited range).
pub fn ycrcb_to_rgb(y: i32, cr: i32, cb: i32) -> (u8, u8, u8) {
    let yy = (255.0 / 219.0) * f64::from(y - 16);
    let cr = f64::from(cr - 128);
    let cb = f64::from(cb - 128);
    let k = 255.0 / 224.0;
    let clamp = |v: f64| -> u8 {
        if v < 0.0 {
            0
        } else if v > 255.0 {
            255
        } else {
            (v + 0.5) as u8
        }
    };
    (
        clamp(yy + k * 1.402 * cr),
        clamp(yy - k * 1.772 * (0.114 / 0.587) * cb - k * 1.402 * (0.299 / 0.587) * cr),
        clamp(yy + k * 1.772 * cb),
    )
}

/// RGBA is a premultiplied-free 8-bit RGBA bitmap.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RGBA {
    /// Left edge in the frame.
    pub x: i32,
    /// Top edge in the frame.
    pub y: i32,
    /// Width in pixels.
    pub width: i32,
    /// Height in pixels.
    pub height: i32,
    /// 4 bytes per pixel
    pub pix: Vec<u8>,
}

type CodeTable = [[u8; 4]; 4];

/// Builds the RGBA for the four pixel codes from a palette and look.
fn code_table(palette: &[u32; 16], look: &Look) -> CodeTable {
    let mut t = [[0u8; 4]; 4];
    for (code, entry) in t.iter_mut().enumerate() {
        let e = palette[(look.color[code] & 0x0f) as usize];
        let (r, g, b) = ycrcb_to_rgb((e >> 16 & 0xff) as i32, (e >> 8 & 0xff) as i32, (e & 0xff) as i32);
        *entry = [r, g, b, ((look.contrast[code] & 0x0f) * 17) as u8];
    }
    t
}

impl SPU {
    /// Render paints the whole SPU with the given look (None = the SPU's own).
    pub fn render(&self, palette: &[u32; 16], look: Option<&Look>) -> RGBA {
        self.render_rect(palette, look, self.x, self.y, self.x + self.width - 1, self.y + self.height - 1)
    }

    /// RenderRect paints the part of the SPU inside the given frame rectangle
    /// (inclusive, frame coordinates) with the look. Pixels outside the SPU stay
    /// transparent. Result coordinates are the clipped rectangle.
    ///
    /// With the SPU's own look, CHG_COLCON regions recolour their part of the
    /// picture; a button's look (a highlight) replaces them inside the button.
    pub fn render_rect(&self, palette: &[u32; 16], look: Option<&Look>, x0: i32, y0: i32, x1: i32, y1: i32) -> RGBA {
        let colcon = look.is_none() && !self.col_con.is_empty();
        let own = Look { color: self.color, contrast: self.contrast };
        let look = look.unwrap_or(&own);
        let x0 = x0.max(self.x);
        let y0 = y0.max(self.y);
        let x1 = x1.min(self.x.saturating_add(self.width).saturating_sub(1));
        let y1 = y1.min(self.y.saturating_add(self.height).saturating_sub(1));
        if x1 < x0 || y1 < y0 {
            return RGBA { x: x0, y: y0, ..RGBA::default() };
        }
        let (w, h) = ((x1 - x0 + 1) as usize, (y1 - y0 + 1) as usize);
        let mut out = RGBA { x: x0, y: y0, width: w as i32, height: h as i32, pix: vec![0u8; w * h * 4] };
        let t = code_table(palette, look);
        let mut tables: HashMap<ColConColumn, CodeTable> = HashMap::new();
        let sw = self.width as usize;
        for y in 0..h {
            let sy = (y0 - self.y) as usize + y;
            let cols = if colcon { self.col_con_row(y0 + y as i32) } else { None };
            for x in 0..w {
                let sx = (x0 - self.x) as usize + x;
                let tt = match cols {
                    Some(cols) => col_con_table(palette, cols, x0 + x as i32, &mut tables, &t),
                    None => t,
                };
                let Some(&code) = self.pixels.get(sy * sw + sx) else {
                    continue;
                };
                let c = tt[usize::from(code & 3)];
                if c[3] == 0 {
                    continue;
                }
                let i = (y * w + x) * 4;
                out.pix[i..i + 4].copy_from_slice(&c);
            }
        }
        out
    }

    /// The CHG_COLCON pixel controls for frame line y (the
    /// first line range that covers it), None when there are none.
    fn col_con_row(&self, y: i32) -> Option<&[ColConColumn]> {
        self.col_con.iter().find(|l| y >= l.first_line && y <= l.last_line && !l.columns.is_empty()).map(|l| l.columns.as_slice())
    }
}

/// The colour table for frame column x on a CHG_COLCON line:
/// the last pixel control that starts at or left of x, else the unit's own.
fn col_con_table(
    palette: &[u32; 16],
    cols: &[ColConColumn],
    x: i32,
    cache: &mut HashMap<ColConColumn, CodeTable>,
    own: &CodeTable,
) -> CodeTable {
    let Some(c) = cols.iter().rev().find(|c| c.column <= x) else {
        return *own;
    };
    *cache.entry(*c).or_insert_with(|| code_table(palette, &Look { color: c.color, contrast: c.contrast }))
}

impl RGBA {
    /// Crop returns the bitmap trimmed to its visible pixels (zero size when
    /// nothing is visible). Subtitle units usually cover the whole frame.
    pub fn crop(&self) -> RGBA {
        let (width, height) = (self.width.max(0) as usize, self.height.max(0) as usize);
        let (mut min_x, mut min_y, mut max_x, mut max_y) = (width, height, None::<usize>, 0usize);
        for y in 0..height {
            for x in 0..width {
                if self.pix.get((y * width + x) * 4 + 3).is_some_and(|&a| a != 0) {
                    min_x = min_x.min(x);
                    max_x = Some(max_x.map_or(x, |m| m.max(x)));
                    min_y = min_y.min(y);
                    max_y = y;
                }
            }
        }
        let Some(max_x) = max_x else {
            return RGBA { x: self.x, y: self.y, ..RGBA::default() };
        };
        let (w, h) = (max_x - min_x + 1, max_y - min_y + 1);
        let mut out =
            RGBA { x: self.x + min_x as i32, y: self.y + min_y as i32, width: w as i32, height: h as i32, pix: vec![0u8; w * h * 4] };
        for y in 0..h {
            let from = ((min_y + y) * width + min_x) * 4;
            if let Some(src) = self.pix.get(from..from + w * 4) {
                out.pix[y * w * 4..(y + 1) * w * 4].copy_from_slice(src);
            }
        }
        out
    }

    /// Opaque reports whether any pixel is visible.
    pub fn opaque(&self) -> bool {
        self.pix.iter().skip(3).step_by(4).any(|&a| a != 0)
    }
}

/// Test helpers shared with the PCI/DSI fuzz test in `navpack.rs`.
#[cfg(test)]
pub(crate) mod test_support {
    /// Assembles a sub-picture unit from RLE pixel data and display
    /// control sequences, each given as a 90 kHz/1024 delay and its commands.
    pub(crate) fn spu_unit(pix: &[u8], seqs: &[Vec<u8>]) -> Vec<u8> {
        let mut u = vec![0u8, 0, 0, 0];
        u.extend_from_slice(pix);
        let table = u.len();
        let mut at = table;
        for (i, sq) in seqs.iter().enumerate() {
            let mut next = at + 2 + sq.len();
            if i == seqs.len() - 1 {
                next = at;
            }
            u.extend_from_slice(&[sq[0], sq[1], (next >> 8) as u8, next as u8]);
            u.extend_from_slice(&sq[2..]);
            at = next;
        }
        let len = u.len() as u16;
        u[..2].copy_from_slice(&len.to_be_bytes());
        u[2..4].copy_from_slice(&(table as u16).to_be_bytes());
        u
    }

    /// A 4x2 picture of code 1 at frame (10,20): one RLE byte per row (run 4).
    pub(crate) fn spu_pix() -> Vec<u8> {
        vec![0x11, 0x11]
    }

    pub(crate) fn spu_setup(extra: &[u8]) -> Vec<u8> {
        let mut v = vec![
            0x03, 0x00, 0x10, // SET_COLOR: code 1 -> palette 1
            0x04, 0x00, 0xf0, // SET_CONTR: code 1 opaque
            0x05, 0x00, 0xa0, 0x0d, 0x01, 0x40, 0x15, // SET_DAREA x 10..13, y 20..21
            0x06, 0x00, 0x04, 0x00, 0x05, // SET_DSPXA
        ];
        v.extend_from_slice(extra);
        v
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::*;
    use super::*;

    fn with_delay(delay: [u8; 2], rest: &[u8]) -> Vec<u8> {
        [&delay[..], rest].concat()
    }

    #[test]
    fn spu_decode() {
        let unit = [
            0x00, 30, // size
            0x00, 6,    // DCSQT offset
            0x90, // top field: run 2 colour 1
            0x90, // bottom field
            0x00, 0x00, 0x00, 0x06, // delay, next (self)
            0x03, 0x00, 0x00, // SET_COLOR
            0x04, 0xff, 0xff, // SET_CONTR all opaque
            0x05, 0x00, 0x00, 0x01, 0x00, 0x00, 0x01, // area 0..1 x 0..1
            0x06, 0x00, 0x04, 0x00, 0x05, // pixel data offsets
            0x01, // STA_DSP
            0xff,
        ];
        let s = decode_spu(&unit).unwrap();
        assert!(s.width == 2 && s.height == 2, "size {}x{}", s.width, s.height);
        for (i, p) in s.pixels.iter().enumerate() {
            assert_eq!(*p, 1, "pixel {i} = {p}");
        }
        let mut pal = [0u32; 16];
        pal[0] = 0x808080; // grey
        let img = s.render(&pal, None);
        assert!(img.opaque() && img.pix[3] == 255, "expected opaque render, alpha={}", img.pix[3]);
    }

    #[test]
    fn spu_frames() {
        // Shown at 0, recoloured at 100 (1.14 s), stopped at 200: two pictures.
        let u = spu_unit(
            &spu_pix(),
            &[with_delay([0, 0], &spu_setup(&[0x01, 0xff])), vec![0, 100, 0x03, 0x00, 0x20, 0xff], vec![0, 200, 0x02, 0xff]],
        );
        let fs = decode_spu_frames(&u).unwrap();
        let sec = |d: i32| f64::from(d) * 1024.0 / 90000.0;
        assert!(
            fs.len() == 2
                && fs[0].start_sec == 0.0
                && fs[0].stop_sec == sec(100)
                && fs[1].start_sec == sec(100)
                && fs[1].stop_sec == sec(200),
            "frames: {fs:?}"
        );
        assert!(
            fs[0].color[1] == 1 && fs[1].color[1] == 2 && fs[0].x == 10 && fs[0].width == 4 && fs[1].pixels[0] == 1,
            "frame states: {:?} / {:?}",
            fs[0],
            fs[1]
        );
        // DecodeSPU still gives the first picture with its stop time.
        let one = decode_spu(&u).unwrap();
        assert!(one.stop_sec == sec(100) && one.color[1] == 1, "DecodeSPU: {one:?}");

        // Blinking: on, off, on again (until the next unit).
        let u = spu_unit(&spu_pix(), &[with_delay([0, 0], &spu_setup(&[0x00, 0xff])), vec![0, 50, 0x02, 0xff], vec![0, 90, 0x01, 0xff]]);
        let fs = decode_spu_frames(&u).unwrap_or_default();
        assert!(fs.len() == 2 && fs[0].forced && !fs[1].forced && fs[1].start_sec == sec(90) && fs[1].stop_sec < 0.0, "blink: {fs:?}");

        // Menu artwork that never starts still decodes (for highlights).
        let s = decode_spu(&spu_unit(&spu_pix(), &[with_delay([0, 0], &spu_setup(&[0xff]))])).unwrap();
        assert!(s.start_sec < 0.0 && s.width == 4, "no start: {s:?}");
    }

    #[test]
    fn spu_col_con() {
        // Lines 20..21: from column 12 on, code 1 uses palette 3, half contrast.
        let colcon: Vec<u8> = vec![
            0x07,
            0x00,
            2 + 4 + 6 + 4,
            0x00,
            0x14,
            0x10,
            0x15, // lines 20..21, one pixel control
            0x00,
            0x0c,
            0x00,
            0x30,
            0x00,
            0x80, // column 12: colour 3, contrast 8
            0x0f,
            0xff,
            0xff,
            0xff,
        ];
        let extra = [colcon, vec![0x01, 0xff]].concat();
        let u = spu_unit(&spu_pix(), &[with_delay([0, 0], &spu_setup(&extra))]);
        let s = decode_spu(&u).unwrap();
        assert!(
            s.col_con.len() == 1 && s.col_con[0].first_line == 20 && s.col_con[0].last_line == 21 && s.col_con[0].columns[0].column == 12,
            "CHG_COLCON: {:?}",
            s.col_con
        );
        let mut pal = [0u32; 16];
        (pal[1], pal[3]) = (0x10_80_80, 0xeb_80_80); // black, white
        let img = s.render(&pal, None);
        let px = |x: usize| &img.pix[x * 4..x * 4 + 4];
        assert!(px(0)[0] == 0 && px(0)[3] == 255, "left of the column keeps its own look: {:?}", px(0));
        assert!(px(2)[0] == 255 && px(2)[3] == 8 * 17, "right of the column is recoloured: {:?}", px(2));
        // A highlight look replaces CHG_COLCON inside the button.
        let look = Look { color: [0, 1, 0, 0], contrast: [0, 15, 0, 0] };
        let hl = s.render_rect(&pal, Some(&look), 10, 20, 13, 21);
        assert!(hl.pix[2 * 4] == 0 && hl.pix[2 * 4 + 3] == 255, "highlight: {:?}", &hl.pix[8..12]);
    }

    #[test]
    fn spu_bad_sequences() {
        // A start before the display area is known shows from the sequence that
        // sets it; a delay that goes back in time is clamped.
        let u = spu_unit(&spu_pix(), &[vec![0, 40, 0x01, 0xff], with_delay([0, 10], &spu_setup(&[0xff]))]);
        let fs = decode_spu_frames(&u).unwrap();
        assert!(fs.len() == 1 && (fs[0].start_sec - 40.0 * 1024.0 / 90000.0).abs() <= 1e-9, "late area: {fs:?}");
        // A truncated CHG_COLCON is an error, not a crash.
        let e = decode_spu(&spu_unit(&spu_pix(), &[vec![0, 0, 0x07, 0x00, 0x40, 0xff]])).unwrap_err();
        assert!(e.to_string().starts_with(ERR_SPU), "expected CHG_COLCON size error, got {e}");
    }

    #[test]
    fn fuzz_spu() {
        let seeds = [
            vec![0x00, 0x20, 0x00, 0x10, 0x00, 0x00, 0x00, 0x10, 0x01, 0xff],
            spu_unit(
                &spu_pix(),
                &[
                    with_delay(
                        [0, 0],
                        &spu_setup(&[
                            0x07, 0x00, 16, 0x00, 0x14, 0x10, 0x15, 0x00, 0x0c, 0x00, 0x30, 0x00, 0x80, 0x0f, 0xff, 0xff, 0xff, 0x01, 0xff,
                        ]),
                    ),
                    vec![0, 9, 0x02, 0xff],
                ],
            ),
        ];
        let pal = [0u32; 16];
        for b in &seeds {
            if let Ok(s) = decode_spu(b) {
                let _ = s.render(&pal, None).crop();
            }
            for s in decode_spu_frames(b).unwrap_or_default() {
                let _ = s.render(&pal, Some(&Look::default())).opaque();
            }
        }
    }

    /// A 64 KB unit can ask for 64 pictures of 4096 by 4096, a gigabyte: a picture larger than a frame
    /// could ever be isn't made, and a unit's pictures stop at more than any unit shows.
    #[test]
    fn a_unit_cannot_ask_for_a_gigabyte_of_pictures() {
        // A display area command from (0, 0) to (x, y).
        let area = |x: u32, y: u32| [&[SPU_SETDAREA][..], &x.to_be_bytes()[1..], &y.to_be_bytes()[1..]].concat();
        let shows = |x: u32, y: u32| {
            let seqs: Vec<Vec<u8>> = (0..40u32)
                .map(|n| {
                    let mut c = if n == 0 { spu_setup(&[SPU_STADSP]) } else { Vec::new() };
                    c.extend(area(x, y - n));
                    c.push(SPU_CMDEND);
                    with_delay([0, n as u8], &c)
                })
                .collect();
            decode_spu_frames(&spu_unit(&spu_pix(), &seqs)).unwrap_or_default()
        };
        let whole = shows(719, 575);
        assert_eq!(whole.len(), 40, "forty whole frames are shown");
        let pixels = |f: &[SPU]| f.iter().map(|s| s.pixels.len()).sum::<usize>();
        assert!(shows(4095, 4095).iter().all(|s| s.pixels.len() <= MAX_PIXELS));
        let many = shows(1023, 1023);
        assert!(!many.is_empty() && many.len() < 40 && pixels(&many) <= MAX_UNIT_PIXELS, "{} pictures", many.len());
    }
}
