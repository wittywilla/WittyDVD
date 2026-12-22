// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! Sub-pictures (subtitles, menu overlays and button highlights) drawn at the size they are seen.
//!
//! A DVD stores its sub-pictures as 2-bit bitmaps on the video's own grid (720 by 480 or 576), whose
//! pixels are not square: a 4:3 picture is shown 640 or 768 wide, a 16:9 one 853 or 1024. Stretched as
//! they are, their edges are blocky and their letters jagged. Here a bitmap is drawn at the size the
//! viewer asks for, in square pixels:
//!
//! 1. An xBR pass ([`xbr`]) doubles it (twice for 4K), rounding the stair-steps of diagonal and curved
//!    edges. It weights colours by alpha, so a transparent pixel's hidden colour never bleeds in.
//! 2. A tent (bilinear, widened when shrinking) resample ([`fast_image_resize`]) brings it to the output
//!    size, on premultiplied alpha: edges come out anti-aliased in their own colour, never a dark halo,
//!    and with no ringing (a filter with negative lobes would leave bright or dark rims at hard edges).
//!
//! Only the parts of the bitmap that draw something go through xBR, in tiles: a subtitle is mostly
//! clear space, and a clear tile costs nothing.

use fast_image_resize::images::{Image, ImageRef};
use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer};

use crate::spu::RGBA;

/// No picture is larger than this on a side.
pub const MAX_SIDE: u32 = 4096;
/// The clear border, in video pixels, kept around what a scaled picture draws, so that its softened
/// edges are not cut off.
pub const PAD: i32 = 2;
/// The side of one xBR tile, in source pixels.
const TILE: usize = 64;
/// How far xBR looks around a pixel.
const APRON: usize = 2;

/// The size a video of `frame_w` by `frame_h` stored pixels shows at in square pixels, keeping its
/// lines: 720 by 480 is 640 by 480 at 4:3 and 853 by 480 at 16:9; 720 by 576 is 768 or 1024 by 576.
pub fn display_size(frame_w: i64, frame_h: i64, wide: bool) -> (u32, u32) {
    let h = frame_h.clamp(1, i64::from(MAX_SIDE)) as u32;
    if frame_w <= 0 {
        return (1, h);
    }
    let w = (f64::from(h) * aspect(wide)).round() as u32;
    (w.clamp(1, MAX_SIDE), h)
}

/// The size to draw a frame's pictures at: the display aspect fitted inside what the viewer asks for
/// (the video's size on their screen), or the video's display size when they ask for nothing. Never
/// larger than [`MAX_SIDE`] on a side.
pub fn output_size(frame_w: i64, frame_h: i64, wide: bool, want: Option<(u32, u32)>) -> (u32, u32) {
    let Some((ww, wh)) = want.filter(|&(w, h)| w > 0 && h > 0) else {
        return display_size(frame_w, frame_h, wide);
    };
    let a = aspect(wide);
    let (ww, wh) = (f64::from(ww.min(MAX_SIDE)), f64::from(wh.min(MAX_SIDE)));
    let (w, h) = if ww / wh > a { (wh * a, wh) } else { (ww, ww / a) };
    ((w.round() as u32).clamp(1, MAX_SIDE), (h.round() as u32).clamp(1, MAX_SIDE))
}

fn aspect(wide: bool) -> f64 {
    if wide { 16.0 / 9.0 } else { 4.0 / 3.0 }
}

/// A picture drawn at an output size, with the place it covers on the video's own grid.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Scaled {
    /// The area it covers, in video pixels: what it draws plus [`PAD`] of clear space, within the frame.
    pub x: i32,
    /// Top edge, in video pixels.
    pub y: i32,
    /// Width, in video pixels.
    pub width: i32,
    /// Height, in video pixels.
    pub height: i32,
    /// Its width in output pixels.
    pub out_w: u32,
    /// Its height in output pixels.
    pub out_h: u32,
    /// Straight (not premultiplied) 8-bit RGBA, 4 bytes a pixel; fully clear pixels are all zero.
    pub pix: Vec<u8>,
}

/// Where video column or line `v` falls on an output of `out` pixels for a frame of `frame` pixels.
fn map(v: i32, frame: i64, out: u32) -> i64 {
    ((f64::from(v) * f64::from(out) / frame as f64).round() as i64).clamp(0, i64::from(out))
}

/// The area a picture drawn by `img` (cropped to what it draws) covers on the video's grid of
/// `frame_w` by `frame_h`: its bounds with [`PAD`] of clear space, within the frame. A subtitle event
/// gives this area, whatever size the picture is then drawn at. None when it is empty.
pub fn padded_rect(img: &RGBA, frame_w: i64, frame_h: i64) -> Option<(i32, i32, i32, i32)> {
    if img.width <= 0 || img.height <= 0 || frame_w <= 0 || frame_h <= 0 {
        return None;
    }
    let fw = frame_w.min(i64::from(i32::MAX)) as i32;
    let fh = frame_h.min(i64::from(i32::MAX)) as i32;
    let x0 = img.x.saturating_sub(PAD).max(0);
    let y0 = img.y.saturating_sub(PAD).max(0);
    let x1 = img.x.saturating_add(img.width).saturating_add(PAD).min(fw);
    let y1 = img.y.saturating_add(img.height).saturating_add(PAD).min(fh);
    (x1 > x0 && y1 > y0).then_some((x0, y0, x1 - x0, y1 - y0))
}

/// Draws a bitmap given on the video's grid of `frame_w` by `frame_h` at an output of `out` (the
/// whole frame's size in square pixels), smoothed, covering its [`padded_rect`]. None when it draws
/// nothing.
pub fn scale_picture(img: &RGBA, frame_w: i64, frame_h: i64, out: (u32, u32)) -> Option<Scaled> {
    let img = img.crop();
    if out.0 == 0 || out.1 == 0 {
        return None;
    }
    let (x0, y0, w, h) = padded_rect(&img, frame_w, frame_h)?;
    let (x1, y1) = (x0 + w, y0 + h);
    let (ox0, ox1) = (map(x0, frame_w, out.0), map(x1, frame_w, out.0));
    let (oy0, oy1) = (map(y0, frame_h, out.1), map(y1, frame_h, out.1));
    let (ow, oh) = ((ox1 - ox0).max(1) as u32, (oy1 - oy0).max(1) as u32);
    // The bitmap on the padded area.
    let (pw, ph) = ((x1 - x0) as usize, (y1 - y0) as usize);
    let mut src = vec![0u8; pw * ph * 4];
    let iw = img.width as usize;
    for y in 0..img.height {
        let fy = img.y + y - y0;
        if fy < 0 || fy as usize >= ph {
            continue;
        }
        for x in 0..img.width {
            let fx = img.x + x - x0;
            if fx < 0 || fx as usize >= pw {
                continue;
            }
            let from = (y as usize * iw + x as usize) * 4;
            let to = (fy as usize * pw + fx as usize) * 4;
            if let Some(p) = img.pix.get(from..from + 4) {
                src[to..to + 4].copy_from_slice(p);
            }
        }
    }
    let pix = smooth(&src, pw, ph, ow, oh)?;
    Some(Scaled { x: x0, y: y0, width: x1 - x0, height: y1 - y0, out_w: ow, out_h: oh, pix })
}

/// Draws a bitmap given on the video's grid onto a clear frame of the output size, smoothed: what a
/// menu's overlay and highlights are. None for a size of nothing or larger than [`MAX_SIDE`].
pub fn scale_frame(img: Option<&RGBA>, frame_w: i64, frame_h: i64, out: (u32, u32)) -> Option<Vec<u8>> {
    if out.0 == 0 || out.1 == 0 || out.0 > MAX_SIDE || out.1 > MAX_SIDE {
        return None;
    }
    let (w, h) = (out.0 as usize, out.1 as usize);
    let mut pix = vec![0u8; w * h * 4];
    if let Some(s) = img.and_then(|r| scale_picture(r, frame_w, frame_h, out)) {
        let (ox, oy) = (map(s.x, frame_w, out.0) as usize, map(s.y, frame_h, out.1) as usize);
        let sw = s.out_w as usize;
        let n = sw.min(w.saturating_sub(ox));
        for y in 0..(s.out_h as usize).min(h.saturating_sub(oy)) {
            let to = ((oy + y) * w + ox) * 4;
            pix[to..to + n * 4].copy_from_slice(&s.pix[y * sw * 4..(y * sw + n) * 4]);
        }
    }
    Some(pix)
}

/// Scales straight RGBA from `w` by `h` to `ow` by `oh`: xBR, then a premultiplied resample.
fn smooth(src: &[u8], w: usize, h: usize, ow: u32, oh: u32) -> Option<Vec<u8>> {
    let scale = (f64::from(ow) / w as f64).max(f64::from(oh) / h as f64);
    let mut img = xbr_tiled(src, w, h);
    let (mut iw, mut ih) = (w * 2, h * 2);
    if scale > 2.5 {
        img = xbr_tiled(&img, iw, ih);
        (iw, ih) = (iw * 2, ih * 2);
    }
    let from = ImageRef::new(iw as u32, ih as u32, &img, PixelType::U8x4).ok()?;
    let mut to = Image::new(ow, oh, PixelType::U8x4);
    let opts = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::Bilinear)).use_alpha(true);
    Resizer::new().resize(&from, &mut to, &opts).ok()?;
    let mut pix = to.into_vec();
    for p in pix.as_chunks_mut::<4>().0 {
        if p[3] == 0 {
            *p = [0; 4];
        }
    }
    Some(pix)
}

/// xBR 2x over straight RGBA, tile by tile: a tile with nothing in it (or one colour throughout) is
/// filled without running the filter. Each tile is filtered with [`APRON`] pixels of its
/// neighbours, which is all xBR reads, so the result is the filter's over the whole picture.
fn xbr_tiled(src: &[u8], w: usize, h: usize) -> Vec<u8> {
    let ow = w * 2;
    let mut out = vec![0u8; ow * h * 2 * 4];
    for ty in (0..h).step_by(TILE) {
        for tx in (0..w).step_by(TILE) {
            let (tw, th) = (TILE.min(w - tx), TILE.min(h - ty));
            let (ax0, ay0) = (tx.saturating_sub(APRON), ty.saturating_sub(APRON));
            let (ax1, ay1) = ((tx + tw + APRON).min(w), (ty + th + APRON).min(h));
            let (aw, ah) = (ax1 - ax0, ay1 - ay0);
            let mut region = Vec::with_capacity(aw * ah * 4);
            for y in ay0..ay1 {
                region.extend_from_slice(&src[(y * w + ax0) * 4..(y * w + ax1) * 4]);
            }
            let first = [region[0], region[1], region[2], region[3]];
            let clear = |p: &[u8; 4]| p[3] == 0;
            let fill = if region.as_chunks::<4>().0.iter().all(clear) {
                Some([0u8; 4])
            } else if region.as_chunks::<4>().0.iter().all(|p| *p == first) {
                Some(first)
            } else {
                None
            };
            match fill {
                Some([0, 0, 0, 0]) => {}
                Some(c) => {
                    for y in ty * 2..(ty + th) * 2 {
                        for p in out[(y * ow + tx * 2) * 4..(y * ow + (tx + tw) * 2) * 4].as_chunks_mut::<4>().0 {
                            *p = c;
                        }
                    }
                }
                None => {
                    let big = xbr::x2(xbr::Block::new(region, aw as u32, ah as u32)).bytes;
                    let bw = aw * 2;
                    let (sx, sy) = ((tx - ax0) * 2, (ty - ay0) * 2);
                    for y in 0..th * 2 {
                        let from = ((sy + y) * bw + sx) * 4;
                        let to = ((ty * 2 + y) * ow + tx * 2) * 4;
                        out[to..to + tw * 2 * 4].copy_from_slice(&big[from..from + tw * 2 * 4]);
                    }
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    const WHITE: [u8; 4] = [235, 235, 235, 255];
    const BLACK: [u8; 4] = [16, 16, 16, 255];

    /// A bitmap of `w` by `h` at (x, y) drawn by `f`.
    fn bitmap(x: i32, y: i32, w: i32, h: i32, f: impl Fn(i32, i32) -> Option<[u8; 4]>) -> RGBA {
        let mut pix = vec![0u8; (w * h * 4) as usize];
        for j in 0..h {
            for i in 0..w {
                if let Some(c) = f(i, j) {
                    let k = ((j * w + i) * 4) as usize;
                    pix[k..k + 4].copy_from_slice(&c);
                }
            }
        }
        RGBA { x, y, width: w, height: h, pix }
    }

    /// A pixel shows colour `c` at its own opacity: compared premultiplied, as it is drawn, so the
    /// rounding of nearly clear pixels doesn't count.
    fn close(p: &[u8], c: [u8; 4]) -> bool {
        let a = u32::from(p[3]);
        (0..3).all(|i| (u32::from(p[i]) * a / 255).abs_diff(u32::from(c[i]) * a / 255) <= 2)
    }

    fn px(s: &Scaled, x: u32, y: u32) -> [u8; 4] {
        let k = ((y * s.out_w + x) * 4) as usize;
        [s.pix[k], s.pix[k + 1], s.pix[k + 2], s.pix[k + 3]]
    }

    #[test]
    fn display_sizes_are_square_pixels() {
        assert_eq!(display_size(720, 480, false), (640, 480));
        assert_eq!(display_size(720, 480, true), (853, 480));
        assert_eq!(display_size(720, 576, false), (768, 576));
        assert_eq!(display_size(720, 576, true), (1024, 576));
        assert_eq!(display_size(704, 480, false), (640, 480), "the coded width doesn't change the shape");
    }

    #[test]
    fn output_sizes_fit_the_display_aspect() {
        assert_eq!(output_size(720, 480, false, None), (640, 480));
        assert_eq!(output_size(720, 576, true, Some((0, 0))), (1024, 576));
        // A 16:9 screen: a 4:3 picture is pillarboxed, a 16:9 one fills it.
        assert_eq!(output_size(720, 480, false, Some((1920, 1080))), (1440, 1080));
        assert_eq!(output_size(720, 576, false, Some((1920, 1080))), (1440, 1080));
        assert_eq!(output_size(720, 480, true, Some((1920, 1080))), (1920, 1080));
        assert_eq!(output_size(720, 576, true, Some((1920, 1080))), (1920, 1080));
        // A 4:3 screen: a 16:9 picture is letterboxed.
        assert_eq!(output_size(720, 480, true, Some((1024, 768))), (1024, 576));
        assert_eq!(output_size(720, 576, false, Some((1024, 768))), (1024, 768));
        // Never past the largest side.
        assert_eq!(output_size(720, 480, true, Some((16000, 9000))), (4096, 2304));
    }

    #[test]
    fn a_picture_lands_where_the_video_shows_it() {
        // A 100 by 40 block at (310, 400) on a 720 by 480 16:9 frame, drawn for 1920 by 1080.
        let img = bitmap(310, 400, 100, 40, |_, _| Some(WHITE));
        let s = scale_picture(&img, 720, 480, (1920, 1080)).unwrap();
        assert_eq!((s.x, s.y, s.width, s.height), (308, 398, 104, 44), "padded on the video's grid");
        // Square pixels: its edges where the frame's 1920 / 720 and 1080 / 480 put them.
        assert_eq!((s.out_w, s.out_h), (1099 - 821, 995 - 896));
        assert_eq!(s.pix.len(), (s.out_w * s.out_h * 4) as usize);
        // The same on a 4:3 PAL frame.
        let s = scale_picture(&img, 720, 576, (1440, 1080)).unwrap();
        assert_eq!((s.out_w, s.out_h), (208, 83));
        // A whole frame keeps it in place.
        let f = scale_frame(Some(&img), 720, 480, (1920, 1080)).unwrap();
        assert_eq!(f.len(), 1920 * 1080 * 4);
        let at = |x: usize, y: usize| f[(y * 1920 + x) * 4 + 3];
        assert_eq!(at(360 * 1920 / 720, 420 * 1080 / 480), 255, "inside the block");
        assert_eq!(at(300 * 1920 / 720, 420 * 1080 / 480), 0, "left of it");
        assert_eq!(at(360 * 1920 / 720, 390 * 1080 / 480), 0, "above it");
        assert!(scale_frame(None, 720, 480, (640, 480)).unwrap().iter().all(|&b| b == 0));
        assert!(scale_frame(None, 720, 480, (MAX_SIDE + 1, 480)).is_none());
        assert!(scale_picture(&RGBA::default(), 720, 480, (640, 480)).is_none(), "nothing drawn, no picture");
    }

    #[test]
    fn edges_are_smoothed_and_solid_areas_keep_their_colour() {
        // A white triangle with a black outline: the diagonal is a staircase on the video's grid.
        let img = bitmap(100, 100, 80, 80, |i, j| {
            if i < j {
                None
            } else if i == j || i == j + 1 {
                Some(BLACK)
            } else {
                Some(WHITE)
            }
        });
        let s = scale_picture(&img, 720, 480, (1920, 1080)).unwrap();
        let mut partial = 0;
        for p in s.pix.as_chunks::<4>().0 {
            if p[3] > 0 && p[3] < 255 {
                partial += 1;
            }
        }
        assert!(partial > 100, "the diagonal is anti-aliased: {partial} partly clear pixels");
        // Well inside the white part: exactly the palette's white, fully opaque.
        let (cx, cy) = (s.out_w * 3 / 4, s.out_h / 4);
        for (dx, dy) in [(0, 0), (3, 1), (1, 4)] {
            assert_eq!(px(&s, cx + dx, cy + dy), WHITE, "interior at {},{}", cx + dx, cy + dy);
        }
        // Well inside the clear part: nothing at all.
        assert_eq!(px(&s, s.out_w / 6, s.out_h * 5 / 6), [0, 0, 0, 0]);
    }

    #[test]
    fn clear_stays_clear_and_edges_have_no_dark_halo() {
        // A white disc on nothing: every visible pixel is white at some opacity, never greyed by
        // the clear pixels around it, and every clear one is all zero.
        let img = bitmap(200, 200, 60, 60, |i, j| ((i - 30) * (i - 30) + (j - 30) * (j - 30) < 28 * 28).then_some(WHITE));
        for out in [(640, 480), (1440, 1080), (2880, 2160)] {
            let s = scale_picture(&img, 720, 480, out).unwrap();
            let mut edge = 0;
            for p in s.pix.as_chunks::<4>().0 {
                if p[3] == 0 {
                    assert_eq!(*p, [0, 0, 0, 0], "a clear pixel at {out:?}");
                } else {
                    assert!(close(p, WHITE), "a dark halo at {out:?}: {p:?}");
                    if p[3] < 255 {
                        edge += 1;
                    }
                }
            }
            assert!(edge > 0, "the edge is soft at {out:?}");
            for (x, y) in [(0, 0), (s.out_w - 1, 0), (0, s.out_h - 1), (s.out_w - 1, s.out_h - 1)] {
                assert_eq!(px(&s, x, y), [0, 0, 0, 0], "the corners of the padding are clear at {out:?}");
            }
        }
    }

    #[test]
    fn semi_transparent_highlights_keep_their_opacity() {
        // A highlight at contrast 8 (alpha 136) stays 136 inside, and keeps its colour on the edge.
        let c = [200, 40, 40, 136];
        let img = bitmap(50, 50, 40, 20, |_, _| Some(c));
        let s = scale_picture(&img, 720, 480, (1920, 1080)).unwrap();
        let mid = px(&s, s.out_w / 2, s.out_h / 2);
        assert!(mid[3] == 136 && close(&mid, c), "{mid:?}");
        for p in s.pix.as_chunks::<4>().0.iter().filter(|p| p[3] > 0) {
            assert!(p[3] <= 136 && close(p, c), "{p:?}");
        }
    }

    #[test]
    fn tiles_match_the_whole_picture() {
        // Tiling is only a shortcut: xBR over the whole picture gives the same pixels.
        let (w, h) = (150usize, 90usize);
        let mut src = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let c = match (x * 7 + y * 3) % 11 {
                    0..=3 => None,
                    4..=8 => Some(WHITE),
                    _ => Some(BLACK),
                };
                if let (Some(c), true) = (c, (x / 20 + y / 20) % 3 != 0) {
                    src[(y * w + x) * 4..(y * w + x) * 4 + 4].copy_from_slice(&c);
                }
            }
        }
        let whole = xbr::x2(xbr::Block::new(src.clone(), w as u32, h as u32)).bytes;
        assert!(xbr_tiled(&src, w, h) == whole);
    }

    #[test]
    fn a_full_screen_subtitle_renders_within_a_frame() {
        // Two lines of letter-like strokes across the whole width of a 16:9 frame, drawn at 1080p.
        let img = bitmap(0, 360, 720, 100, |i, j| {
            let line = j / 50;
            let (u, v) = (i % 18, j % 50);
            if !(8..42).contains(&v) || u > 14 || (i / 18 + line) % 6 == 0 {
                return None;
            }
            let stroke = !(3..=11).contains(&u) || (v + u) % 13 < 3;
            let outline = u == 3 || u == 11;
            if outline {
                Some(BLACK)
            } else if stroke {
                Some(WHITE)
            } else {
                None
            }
        });
        let started = Instant::now();
        let s = scale_picture(&img, 720, 480, (1920, 1080)).unwrap();
        let took = started.elapsed();
        assert!(s.out_w > 1900, "nearly the whole width: {}", s.out_w);
        // A frame at 24 fps is about 42 ms; optimised it takes a small part of that. Debug builds
        // are many times slower, so the bound there only catches a runaway.
        let limit = if cfg!(debug_assertions) { 3000 } else { 40 };
        assert!(took.as_millis() < limit, "a full-width subtitle at 1080p took {took:?}");
        eprintln!("full-width subtitle at 1080p: {took:?}");
    }
}
