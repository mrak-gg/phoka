//! H.264 to pictures: on the graphics card if that works without adding delay, otherwise on the CPU.

#[cfg_attr(windows, path = "gpu_windows.rs")]
#[cfg_attr(unix, path = "gpu_linux.rs")]
mod gpu;

use crate::model::Decoding;
use openh264::formats::YUVSource;
use phoka_frame::I420;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Frames in a row to judge the graphics card by.
const TRIAL: u32 = 90;

enum Backend {
    Gpu(gpu::Decoder),
    Cpu(openh264::decoder::Decoder),
}

pub struct Decoder {
    backend: Option<Backend>,
    choice: Decoding,
    /// Why the CPU is used although the graphics card was allowed.
    problem: Option<String>,
    failures: u32,
    late: u32,
    frames: u32,
    time: Duration,
    colors: Colors,
}

/// Why the graphics card was given up on, and for which choice. Kept between connections, so that not every one
/// starts with a failed try. Choosing again tries again.
static GIVEN_UP: Mutex<Option<(Decoding, String)>> = Mutex::new(None);

/// How the phone encoded its colours. Some ignore what we ask for.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
struct Colors {
    full_range: bool,
    bt601: bool,
}

impl Decoder {
    pub fn new(choice: Decoding) -> Self {
        let mut given_up = GIVEN_UP.lock().unwrap();
        if given_up.as_ref().is_some_and(|(for_choice, _)| *for_choice != choice) {
            *given_up = None;
        }
        let problem = given_up.as_ref().map(|(_, why)| why.clone());
        Self { backend: None, choice, problem, failures: 0, late: 0, frames: 0, time: Duration::ZERO, colors: Colors::default() }
    }

    pub fn choice(&self) -> Decoding {
        self.choice
    }

    fn give_up(&mut self, why: String) {
        *GIVEN_UP.lock().unwrap() = Some((self.choice, why.clone()));
        self.problem = Some(why);
    }

    /// What decodes now, and why if it is not what was asked for.
    pub fn in_use(&self) -> (&'static str, Option<String>) {
        (if matches!(self.backend, Some(Backend::Gpu(_))) { "Graphics card" } else { "CPU" }, self.problem.clone())
    }

    /// The newest finished picture and the `id` it was sent with. After an error the next call needs a keyframe.
    pub fn decode(&mut self, data: &[u8], id: u64) -> Result<Option<(I420, u64)>, String> {
        if let Some(colors) = nal_units(data).find(|n| n[0] & 31 == 7).and_then(colors) {
            self.colors = colors;
        }
        let backend = match &mut self.backend {
            Some(b) => b,
            None => {
                let mut gpu = None;
                if self.choice != Decoding::Cpu && self.problem.is_none() {
                    match gpu::Decoder::new() {
                        Ok(g) => gpu = Some(g),
                        Err(e) => self.problem = Some(format!("The graphics card can't decode this video: {e}")),
                    }
                }
                let new = match gpu {
                    Some(g) => Backend::Gpu(g),
                    None => Backend::Cpu(openh264::decoder::Decoder::new().map_err(|e| e.to_string())?),
                };
                (self.late, self.frames, self.time) = (0, 0, Duration::ZERO);
                self.backend.insert(new)
            }
        };
        let mut picture = match backend {
            Backend::Cpu(d) => match d.decode(data) {
                Ok(yuv) => yuv.as_ref().map(|y| (copy(y), id)),
                Err(e) => return Err(e.to_string()),
            },
            Backend::Gpu(d) => {
                let start = Instant::now();
                let result = d.decode(data, id).and_then(|p| match p {
                    // Not even black is all zeros. Some drivers return that instead of an error.
                    Some((frame, _)) if frame.data.iter().all(|b| *b == 0) => Err("it returns empty pictures".into()),
                    p => Ok(p),
                });
                self.time += start.elapsed();
                self.frames += 1;
                match result {
                    Ok(p) => {
                        self.late += p.as_ref().is_none_or(|(_, got)| *got != id) as u32;
                        if let Some(why) = self.too_slow(p.as_ref().map(|(f, _)| f.w * f.h)) {
                            self.give_up(why.clone());
                            self.backend = None;
                            return Err(why);
                        }
                        p
                    }
                    Err(e) => {
                        // Once can be a damaged frame or a driver restart.
                        self.failures += 1;
                        if self.failures > 1 {
                            self.give_up(format!("The graphics card can't decode this video: {e}"));
                        }
                        self.backend = None;
                        return Err(e);
                    }
                }
            }
        };
        if let Some((frame, _)) = &mut picture {
            frame.to_bt709_limited(self.colors.full_range, self.colors.bt601);
        }
        Ok(picture)
    }

    /// Checked over every `TRIAL` frames, because the point of it all is low delay.
    fn too_slow(&mut self, pixels: Option<usize>) -> Option<String> {
        if self.frames < TRIAL {
            return None;
        }
        let (late, each) = (self.late, self.time / self.frames);
        (self.failures, self.late, self.frames, self.time) = (0, 0, 0, Duration::ZERO);
        // The CPU needs 5 to 10 ms for 1080p.
        let limit = Duration::from_millis(if pixels.is_some_and(|p| p > 1920 * 1088) { 25 } else { 12 });
        let slow = late > TRIAL / 10 || each > limit;
        (self.choice == Decoding::Auto && slow)
            .then(|| format!("The graphics card adds delay here: {late} of {TRIAL} pictures late, {:.0} ms each", each.as_secs_f32() * 1000.0))
    }
}

fn copy(yuv: &impl YUVSource) -> I420 {
    let (w, h) = yuv.dimensions();
    let (w, h) = (w & !1, h & !1);
    let (sy, su, sv) = yuv.strides();
    let mut data = Vec::with_capacity(w * h * 3 / 2);
    for (plane, stride, w, h) in [(yuv.y(), sy, w, h), (yuv.u(), su, w / 2, h / 2), (yuv.v(), sv, w / 2, h / 2)] {
        for row in plane.chunks(stride).take(h) {
            data.extend_from_slice(&row[..w]);
        }
    }
    I420 { w, h, data }
}

/// Splits Annex B data at its start codes. Never yields an empty unit.
fn nal_units(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    // Parameter sets come first, so there is no need to search a whole frame.
    let head = &data[..data.len().min(512)];
    let starts: Vec<usize> = head.windows(3).enumerate().filter(|(_, w)| *w == [0, 0, 1]).map(|(i, _)| i + 3).collect();
    (0..starts.len()).filter_map(move |i| {
        let end = starts.get(i + 1).map_or(head.len(), |n| n - 3);
        head.get(starts[i]..end).filter(|n| !n.is_empty())
    })
}

/// Reads the colour description out of a sequence parameter set (H.264 7.3.2.1.1 and E.1.1).
fn colors(sps: &[u8]) -> Option<Colors> {
    let mut bytes = Vec::with_capacity(sps.len());
    let mut zeros = 0;
    for &b in &sps[1..] {
        // 00 00 03 stands for 00 00.
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        bytes.push(b);
    }
    let mut r = Bits { bytes: &bytes, at: 0 };
    let profile = r.bits(8)?;
    r.bits(16)?;
    r.ue()?;
    if [100, 110, 122, 244, 44, 83, 86, 118, 128].contains(&profile) {
        if r.ue()? == 3 {
            r.bits(1)?;
        }
        r.ue()?;
        r.ue()?;
        r.bits(1)?;
        if r.bits(1)? == 1 {
            return None; // scaling lists; phones do not send them
        }
    }
    r.ue()?;
    match r.ue()? {
        0 => drop(r.ue()?),
        1 => {
            r.bits(1)?;
            r.ue()?;
            r.ue()?;
            for _ in 0..r.ue()?.min(255) {
                r.ue()?;
            }
        }
        _ => {}
    }
    r.ue()?;
    r.bits(1)?;
    r.ue()?;
    r.ue()?;
    if r.bits(1)? == 0 {
        r.bits(1)?;
    }
    r.bits(1)?;
    if r.bits(1)? == 1 {
        for _ in 0..4 {
            r.ue()?;
        }
    }
    let mut colors = Colors::default();
    if r.bits(1)? == 0 {
        return Some(colors);
    }
    if r.bits(1)? == 1 && r.bits(8)? == 255 {
        r.bits(32)?;
    }
    if r.bits(1)? == 1 {
        r.bits(1)?;
    }
    if r.bits(1)? == 1 {
        r.bits(3)?;
        colors.full_range = r.bits(1)? == 1;
        if r.bits(1)? == 1 {
            r.bits(16)?;
            colors.bt601 = matches!(r.bits(8)?, 5 | 6);
        }
    }
    Some(colors)
}

struct Bits<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    fn bits(&mut self, n: usize) -> Option<u32> {
        let mut v = 0;
        for _ in 0..n {
            v = v << 1 | (*self.bytes.get(self.at / 8)? >> (7 - self.at % 8) & 1) as u32;
            self.at += 1;
        }
        Some(v)
    }

    /// Exp-Golomb. Signed values have the same length, and none of those matter here.
    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.bits(1)? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        Some((1 << zeros) - 1 + self.bits(zeros)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Parameter sets as x264 and phones write them.
    #[test]
    fn reads_colours() {
        let video = include_bytes!("../tests/colours.h264");
        let sps = nal_units(video).find(|n| n[0] & 31 == 7).unwrap();
        assert_eq!(colors(sps), Some(Colors { full_range: true, bt601: true }));
        // Damaged ones must not panic.
        for end in 1..sps.len() {
            colors(&sps[..end]);
        }
    }

    /// Opens and closes the graphics card's decoder as every connection does. Watch the memory from outside.
    #[test]
    #[ignore = "needs a graphics card and a recording"]
    fn gpu_reopened() {
        let video = std::fs::read(std::env::var("PHOKA_VIDEO").unwrap()).unwrap();
        for i in 0..60 {
            match gpu::Decoder::new() {
                Ok(mut d) => println!("{i} {:?}", d.decode(&video[..200_000], 0).map(|p| p.is_some())),
                Err(e) => println!("{i} {e}"),
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    /// Both decoders on a recording: PHOKA_VIDEO=file.h264 (one slice per picture).
    #[test]
    #[ignore = "needs a graphics card and a recording"]
    fn gpu_matches_cpu() {
        let video = std::fs::read(std::env::var("PHOKA_VIDEO").unwrap()).unwrap();
        // A frame starts at its parameter sets or at a slice not preceded by them.
        let starts: Vec<usize> = video.windows(4).enumerate().filter(|(_, w)| *w == [0, 0, 0, 1]).map(|(i, _)| i).collect();
        let (mut frames, mut start, mut fresh) = (vec![], 0, true);
        for (n, &at) in starts.iter().enumerate() {
            if fresh {
                start = at;
            }
            fresh = matches!(video[at + 4] & 31, 1 | 5);
            if fresh {
                frames.push(&video[start..starts.get(n + 1).copied().unwrap_or(video.len())]);
            }
        }
        let run = |choice| {
            let mut decoder = Decoder::new(choice);
            let start = Instant::now();
            let mut out = vec![];
            for (i, f) in frames.iter().enumerate() {
                let picture = decoder.decode(f, i as u64).unwrap();
                let (frame, id) = picture.expect("a picture for every frame");
                assert_eq!(id, i as u64, "held back");
                if i % 20 == 0 {
                    out.push(frame);
                }
            }
            println!("{choice:?}: {:?}, {:.2} ms per frame", decoder.in_use(), start.elapsed().as_secs_f32() * 1000.0 / frames.len() as f32);
            (out, decoder.in_use().0)
        };
        let ((cpu, _), (gpu, used)) = (run(Decoding::Cpu), run(Decoding::Auto));
        assert_eq!(used, "Graphics card");
        assert!(cpu == gpu, "pictures differ");
    }
}
