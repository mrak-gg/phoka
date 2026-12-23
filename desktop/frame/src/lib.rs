//! Raw frames and the pixel work shared by the app and the Windows camera DLL.

use std::io::{self, Read, Write};

/// The app serves frames here; the camera DLL reads them.
pub const PIPE: &str = r"\\.\pipe\phoka-camera";
/// CLSID of the camera DLL.
pub const CLSID: u128 = 0x6f1c2a7e_93d4_4b58_a0e6_2d7b1c94f35a;

/// Tightly packed 4:2:0 planar frame, BT.709 limited range. Width and height are even.
#[derive(Clone, PartialEq, Debug)]
pub struct I420 {
    pub w: usize,
    pub h: usize,
    pub data: Vec<u8>,
}

impl I420 {
    pub fn black(w: usize, h: usize) -> Self {
        let mut data = vec![128; w * h * 3 / 2];
        data[..w * h].fill(16);
        Self { w, h, data }
    }

    /// (pixels, width, height) of Y, U, V.
    pub fn planes(&self) -> [(&[u8], usize, usize); 3] {
        let (y, uv) = self.data.split_at(self.w * self.h);
        let (u, v) = uv.split_at(uv.len() / 2);
        [(y, self.w, self.h), (u, self.w / 2, self.h / 2), (v, self.w / 2, self.h / 2)]
    }

    fn planes_mut(&mut self) -> [(&mut [u8], usize, usize); 3] {
        let (y, uv) = self.data.split_at_mut(self.w * self.h);
        let (u, v) = uv.split_at_mut(uv.len() / 2);
        [(y, self.w, self.h), (u, self.w / 2, self.h / 2), (v, self.w / 2, self.h / 2)]
    }

    pub fn write_to(&self, out: &mut impl Write, fill: bool) -> io::Result<()> {
        let mut header = [0; 12];
        header[..4].copy_from_slice(&(self.w as u32).to_le_bytes());
        header[4..8].copy_from_slice(&(self.h as u32).to_le_bytes());
        header[8] = fill as u8;
        out.write_all(&header)?;
        out.write_all(&self.data)
    }

    pub fn read_from(input: &mut impl Read) -> io::Result<(Self, bool)> {
        let mut header = [0; 12];
        input.read_exact(&mut header)?;
        let dim = |i: usize| u32::from_le_bytes(header[i..i + 4].try_into().unwrap()) as usize;
        let (w, h) = (dim(0), dim(4));
        if w == 0 || h == 0 || w > 8192 || h > 8192 || w % 2 != 0 || h % 2 != 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "bad frame size"));
        }
        let mut data = vec![0; w * h * 3 / 2];
        input.read_exact(&mut data)?;
        Ok((Self { w, h, data }, header[8] != 0))
    }

    /// Write as NV12 into a buffer with the given row pitch.
    pub fn to_nv12(&self, out: &mut [u8], pitch: usize) {
        let [(y, w, h), (u, cw, _), (v, _, _)] = self.planes();
        let (luma, chroma) = out.split_at_mut(pitch * h);
        for (dst, src) in luma.chunks_mut(pitch).zip(y.chunks_exact(w)) {
            dst[..w].copy_from_slice(src);
        }
        for ((dst, u), v) in chroma.chunks_mut(pitch).zip(u.chunks_exact(cw)).zip(v.chunks_exact(cw)) {
            for ((d, u), v) in dst.chunks_exact_mut(2).zip(u).zip(v) {
                d[0] = *u;
                d[1] = *v;
            }
        }
    }

    /// Fill the planes from NV12 with a row pitch, as graphics cards return it.
    pub fn from_nv12(w: usize, h: usize, y: &[u8], uv: &[u8], pitch: usize) -> Self {
        let mut out = Self { w, h, data: vec![0; w * h * 3 / 2] };
        let [(oy, ..), (ou, cw, _), (ov, ..)] = out.planes_mut();
        for (dst, src) in oy.chunks_exact_mut(w).zip(y.chunks(pitch)) {
            dst.copy_from_slice(&src[..w]);
        }
        for ((u, v), src) in ou.chunks_exact_mut(cw).zip(ov.chunks_exact_mut(cw)).zip(uv.chunks(pitch)) {
            for ((u, v), s) in u.iter_mut().zip(v).zip(src.chunks_exact(2)) {
                (*u, *v) = (s[0], s[1]);
            }
        }
        out
    }

    /// Convert what the phone sent to what this program and video apps expect.
    pub fn to_bt709_limited(&mut self, full_range: bool, bt601: bool) {
        if !full_range && !bt601 {
            return;
        }
        // 7-bit fixed point in 16 bits, which the compiler turns into SIMD. BT.601 to BT.709 for (Y, Cb, Cr),
        // derived from the two RGB matrices.
        let fix = |v: f32| (v * 128.0).round() as i16;
        let (sy, sc) = if full_range { (219.0 / 255.0, 224.0 / 255.0) } else { (1.0, 1.0) };
        let (yb, yr, bb, br, rb, rr) = if bt601 { (-0.11555, -0.207938, 1.01864, 0.114618, 0.075049, 1.025327) } else { (0.0, 0.0, 1.0, 0.0, 0.0, 1.0) };
        // Luma steps are 219/224 of chroma steps when limited, equal when full.
        let cross = if full_range { sy } else { 219.0 / 224.0 };
        let (sy, yb, yr) = (fix(sy), fix(yb * cross), fix(yr * cross));
        let (bb, br, rb, rr) = (fix(bb * sc), fix(br * sc), fix(rb * sc), fix(rr * sc));
        let base = (16 << 7) + 64 - if full_range { 0 } else { 16 * sy };
        let w = self.w;
        let [(yp, ..), (up, cw, _), (vp, ..)] = self.planes_mut();
        let mut shift = vec![0i16; w];
        for ((lines, u), v) in yp.chunks_exact_mut(w * 2).zip(up.chunks_exact_mut(cw)).zip(vp.chunks_exact_mut(cw)) {
            for ((s, u), v) in shift.chunks_exact_mut(2).zip(u).zip(v) {
                let (b, r) = (*u as i16 - 128, *v as i16 - 128);
                s.fill(yb * b + yr * r + base);
                *u = (((bb * b).saturating_add(br * r + 64) >> 7) + 128).clamp(16, 240) as u8;
                *v = (((rr * r).saturating_add(rb * b + 64) >> 7) + 128).clamp(16, 240) as u8;
            }
            for line in lines.chunks_exact_mut(w) {
                for (p, s) in line.iter_mut().zip(&shift) {
                    *p = ((*p as i16 * sy).saturating_add(*s) >> 7).clamp(16, 235) as u8;
                }
            }
        }
    }

    /// Nearest-neighbour RGB preview, at most `max_w` wide.
    pub fn to_rgb(&self, max_w: usize) -> (usize, usize, Vec<u8>) {
        let step = self.w.div_ceil(max_w).max(1);
        let (w, h) = (self.w / step, self.h / step);
        let [(yp, ..), (up, cw, _), (vp, ..)] = self.planes();
        let mut rgb = Vec::with_capacity(w * h * 3);
        for row in 0..h {
            let sy = row * step;
            for col in 0..w {
                let sx = col * step;
                let y = (yp[sy * self.w + sx] as i32 - 16) * 298;
                let u = up[sy / 2 * cw + sx / 2] as i32 - 128;
                let v = vp[sy / 2 * cw + sx / 2] as i32 - 128;
                rgb.push(((y + 459 * v + 128) >> 8).clamp(0, 255) as u8);
                rgb.push(((y - 55 * u - 136 * v + 128) >> 8).clamp(0, 255) as u8);
                rgb.push(((y + 541 * u + 128) >> 8).clamp(0, 255) as u8);
            }
        }
        (w, h, rgb)
    }
}

/// Clockwise quarter turns, then flips.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Orient {
    pub turns: u8,
    pub flip_h: bool,
    pub flip_v: bool,
}

impl Orient {
    /// Source pixel shown at output pixel (x, y), for a w*h source.
    fn source(self, x: isize, y: isize, w: isize, h: isize) -> (isize, isize) {
        let (ow, oh) = if self.turns % 2 == 1 { (h, w) } else { (w, h) };
        let x = if self.flip_h { ow - 1 - x } else { x };
        let y = if self.flip_v { oh - 1 - y } else { y };
        match self.turns % 4 {
            0 => (x, y),
            1 => (y, h - 1 - x),
            2 => (w - 1 - x, h - 1 - y),
            _ => (w - 1 - y, x),
        }
    }

    /// The same mapping for normalised 0..1 coordinates.
    pub fn source_point(self, x: f64, y: f64) -> (f64, f64) {
        let x = if self.flip_h { 1.0 - x } else { x };
        let y = if self.flip_v { 1.0 - y } else { y };
        match self.turns % 4 {
            0 => (x, y),
            1 => (y, 1.0 - x),
            2 => (1.0 - x, 1.0 - y),
            _ => (1.0 - y, x),
        }
    }

    pub fn apply(self, src: I420) -> I420 {
        if self == Self::default() {
            return src;
        }
        let (w, h) = if self.turns % 2 == 1 { (src.h, src.w) } else { (src.w, src.h) };
        let mut out = I420 { w, h, data: vec![0; src.data.len()] };
        for ((dst, ow, _), (src, sw, sh)) in out.planes_mut().into_iter().zip(src.planes()) {
            // Every orientation is a linear walk over the source, so two strides describe it.
            let at = |x, y| {
                let (sx, sy) = self.source(x, y, sw as isize, sh as isize);
                sy * sw as isize + sx
            };
            let base = at(0, 0);
            let (dx, dy) = (at(1, 0) - base, at(0, 1) - base);
            for (y, row) in dst.chunks_exact_mut(ow).enumerate() {
                let mut i = base + y as isize * dy;
                for p in row {
                    *p = src[i as usize];
                    i += dx;
                }
            }
        }
        out
    }
}

/// Colour tweaks, each -1..1 with 0 neutral.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Tone {
    pub brightness: f32,
    pub contrast: f32,
    pub saturation: f32,
    pub warmth: f32,
    pub tint: f32,
}

impl Tone {
    pub fn apply(self, frame: &mut I420) {
        if self == Self::default() {
            return;
        }
        let lut = |f: &dyn Fn(f32) -> f32| -> [u8; 256] { std::array::from_fn(|i| f(i as f32).round().clamp(16.0, 240.0) as u8) };
        let y = lut(&|v| (v - 126.0) * (1.0 + self.contrast) + 126.0 + self.brightness * 80.0);
        let sat = 1.0 + self.saturation;
        let u = lut(&|v| (v - 128.0) * sat + 128.0 + (self.tint - self.warmth) * 20.0);
        let v = lut(&|v| (v - 128.0) * sat + 128.0 + (self.tint + self.warmth) * 20.0);
        for ((plane, ..), lut) in frame.planes_mut().into_iter().zip([y, u, v]) {
            plane.iter_mut().for_each(|p| *p = lut[*p as usize]);
        }
    }
}

/// Uniform scale and centred offset: dst = src * scale + offset. `fill` crops, otherwise bars are added.
pub fn placement(sw: usize, sh: usize, dw: usize, dh: usize, fill: bool) -> (f64, f64, f64) {
    let (a, b) = (dw as f64 / sw as f64, dh as f64 / sh as f64);
    let scale = if fill { a.max(b) } else { a.min(b) };
    (scale, (dw as f64 - sw as f64 * scale) / 2.0, (dh as f64 - sh as f64 * scale) / 2.0)
}

/// Bilinear resize onto a w*h canvas.
// shortcut: no area averaging, so shrinking by more than 2x aliases a little. Add it if 4K to 720p looks rough.
pub fn fit(src: &I420, w: usize, h: usize, fill: bool) -> I420 {
    if (src.w, src.h) == (w, h) {
        return src.clone();
    }
    let mut out = I420::black(w, h);
    let (scale, ox, oy) = placement(src.w, src.h, w, h, fill);
    for (i, ((dst, dw, dh), (src, sw, sh))) in out.planes_mut().into_iter().zip(src.planes()).enumerate() {
        let sub = if i == 0 { 1.0 } else { 2.0 };
        // For each destination pixel inside the image: source index and 0..256 blend weight.
        let axis = |dst_len: usize, src_len: usize, off: f64| -> (usize, Vec<(usize, u32)>) {
            let start = (off / sub).round().max(0.0) as usize;
            let steps = (start..dst_len - start)
                .map(|d| {
                    let s = (((d as f64 + 0.5) - off / sub) / scale - 0.5).clamp(0.0, (src_len - 1) as f64);
                    let i = (s as usize).min(src_len.saturating_sub(2));
                    (i, ((s - i as f64) * 256.0) as u32)
                })
                .collect();
            (start, steps)
        };
        let (x0, xs) = axis(dw, sw, ox);
        let (y0, ys) = axis(dh, sh, oy);
        for (row, &(sy, fy)) in ys.iter().enumerate() {
            let a = &src[sy * sw..][..sw];
            let b = &src[(sy + 1) * sw..][..sw];
            let line = &mut dst[(y0 + row) * dw + x0..][..xs.len()];
            for (p, &(sx, fx)) in line.iter_mut().zip(&xs) {
                let top = a[sx] as u32 * (256 - fx) + a[sx + 1] as u32 * fx;
                let bottom = b[sx] as u32 * (256 - fx) + b[sx + 1] as u32 * fx;
                *p = ((top * (256 - fy) + bottom * fy + 32768) >> 16) as u8;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(w: usize, h: usize) -> I420 {
        I420 { w, h, data: (0..w * h * 3 / 2).map(|i| (i * 7 % 200 + 20) as u8).collect() }
    }

    #[test]
    fn quarter_turn_moves_top_left_to_top_right() {
        let src = sample(8, 4);
        let out = Orient { turns: 1, ..Default::default() }.apply(src.clone());
        assert_eq!((out.w, out.h), (4, 8));
        assert_eq!(out.data[3], src.data[0]);
    }

    #[test]
    fn orientations_undo_and_match_points() {
        let src = sample(8, 4);
        for turns in 0..4 {
            let o = Orient { turns, ..Default::default() };
            assert_eq!(Orient { turns: (4 - turns) % 4, ..Default::default() }.apply(o.apply(src.clone())), src);
            for (flip_h, flip_v) in [(false, false), (true, false), (false, true), (true, true)] {
                let o = Orient { turns, flip_h, flip_v };
                let out = o.apply(src.clone());
                let (x, y) = (1, 2);
                let (px, py) = o.source_point((x as f64 + 0.5) / out.w as f64, (y as f64 + 0.5) / out.h as f64);
                let (sx, sy) = ((px * 8.0) as usize, (py * 4.0) as usize);
                assert_eq!(out.data[y * out.w + x], src.data[sy * 8 + sx], "{o:?}");
            }
        }
    }

    #[test]
    fn fit_bars_and_fill_crops() {
        let mut white = I420::black(720, 1280);
        white.data[..720 * 1280].fill(235);
        let bars = fit(&white, 1280, 720, false);
        assert_eq!((bars.data[0], bars.data[360 * 1280 + 640]), (16, 235));
        let filled = fit(&white, 1280, 720, true);
        assert!(filled.data[..1280 * 720].iter().all(|&p| p == 235));
        for (w, h) in [(640, 480), (1920, 1080), (3840, 2160), (2, 2)] {
            for fill in [false, true] {
                assert_eq!(fit(&white, w, h, fill).data.len(), w * h * 3 / 2);
            }
        }
    }

    #[test]
    fn pipe_round_trip_and_nv12_pitch() {
        let src = sample(8, 4);
        let mut buf = Vec::new();
        src.write_to(&mut buf, true).unwrap();
        assert_eq!(I420::read_from(&mut buf.as_slice()).unwrap(), (src.clone(), true));
        assert!(I420::read_from(&mut [0xffu8; 64].as_slice()).is_err());
        let mut nv12 = vec![0; 10 * 6];
        src.to_nv12(&mut nv12, 10);
        assert_eq!(nv12[10], src.data[8]);
        assert_eq!(nv12[40..42], [src.data[32], src.data[40]]);
    }

    #[test]
    fn colours_survive_conversion() {
        for (full, bt601) in [(true, true), (true, false), (false, true), (false, false)] {
            let (kr, kb) = if bt601 { (0.299, 0.114) } else { (0.2126, 0.0722) };
            for rgb in [[0, 0, 0], [255, 255, 255], [200, 40, 40], [30, 180, 60], [40, 60, 210], [220, 170, 140], [20, 20, 20]] {
                let [r, g, b] = rgb.map(|c| c as f64);
                let y = kr * r + (1.0 - kr - kb) * g + kb * b;
                let (cb, cr) = ((b - y) / 2.0 / (1.0 - kb), (r - y) / 2.0 / (1.0 - kr));
                let (y, k) = if full { (y, 1.0) } else { (16.0 + y * 219.0 / 255.0, 224.0 / 255.0) };
                let mut f = I420 { w: 2, h: 2, data: vec![y.round() as u8; 6] };
                (f.data[4], f.data[5]) = ((128.0 + cb * k).round() as u8, (128.0 + cr * k).round() as u8);
                f.to_bt709_limited(full, bt601);
                let got = f.to_rgb(2).2;
                assert!((0..3).all(|i| got[i].abs_diff(rgb[i]) <= 4), "{full} {bt601} {rgb:?} became {:?}", &got[..3]);
            }
        }
    }

    #[test]
    fn nv12_from_a_graphics_card() {
        let src = sample(8, 4);
        let mut nv12 = vec![0; 12 * 6];
        src.to_nv12(&mut nv12, 12);
        assert_eq!(I420::from_nv12(8, 4, &nv12[..48], &nv12[48..], 12), src);
    }

    #[test]
    fn rgb_of_white_and_black() {
        let mut f = I420::black(4, 4);
        assert_eq!(f.to_rgb(4).2[..3], [0, 0, 0]);
        f.data[..16].fill(235);
        assert!(f.to_rgb(4).2[..3].iter().all(|&c| c >= 254));
    }
}
