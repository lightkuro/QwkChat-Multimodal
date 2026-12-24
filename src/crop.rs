//! Choosing the part of a recording a voice is made from: the whole sound, the part that's picked, and the stretch of
//! it that's on screen, drawn as a waveform.

use crate::clip;
use crate::secure::SecureBuf;

/// Peaks are kept for every hundredth of a second.
const PEAKS: f64 = 100.0;
/// The shortest part, and the shortest stretch on screen (seconds).
const LEAST: f64 = 0.5;
const CLOSEST: f64 = 2.0;

pub struct Crop {
    pcm: SecureBuf,
    rate: u32,
    peaks: Vec<u16>,
    pub from: f64,
    pub to: f64,
    /// what's on screen: where it starts, and how long it is
    pub view: (f64, f64),
}

fn at(pcm: &[u8], i: usize) -> i16 {
    i16::from_le_bytes([pcm[i * 2], pcm[i * 2 + 1]])
}

impl Crop {
    /// `most`: the longest part that may be picked. `usual`: how much of a longer one is picked at first.
    pub fn new(pcm: SecureBuf, rate: u32, most: f64, usual: f64) -> Crop {
        let b = pcm.as_bytes();
        let n = b.len() / 2;
        let step = (rate as f64 / PEAKS) as usize;
        let peaks: Vec<u16> = (0..n.div_ceil(step.max(1))).map(|k| (k * step..((k + 1) * step).min(n)).map(|i| at(b, i).unsigned_abs()).max().unwrap_or(0)).collect();
        let mut c = Crop { pcm, rate, peaks, from: 0.0, to: 0.0, view: (0.0, 0.0) };
        let all = c.secs();
        if all <= most {
            c.to = all;
        } else {
            // it starts where someone does, and is as long as a sample should be
            let loud = c.peaks.iter().copied().max().unwrap_or(0) / 8;
            let first = c.peaks.iter().position(|p| *p > loud).unwrap_or(0) as f64 / PEAKS;
            c.from = (first - 0.1).clamp(0.0, all - usual);
            c.to = c.from + usual;
        }
        c.view = (0.0, all);
        if all > 90.0 {
            c.show((c.from + c.to) / 2.0, (usual * 5.0).max(60.0));
        }
        c
    }

    pub fn secs(&self) -> f64 {
        self.pcm.len() as f64 / 2.0 / self.rate as f64
    }

    pub fn picked(&self) -> f64 {
        self.to - self.from
    }

    /// Pick from `a` to `b` (either way round).
    pub fn pick(&mut self, a: f64, b: f64) {
        let all = self.secs();
        let (a, b) = (a.min(b).clamp(0.0, all), a.max(b).clamp(0.0, all));
        self.from = a.min((all - LEAST).max(0.0));
        self.to = b.max(self.from + LEAST).min(all);
    }

    /// Move the picked part, its length kept.
    pub fn slide(&mut self, from: f64) {
        let long = self.picked();
        self.from = from.clamp(0.0, (self.secs() - long).max(0.0));
        self.to = self.from + long;
    }

    /// Show `long` seconds around `middle`.
    pub fn show(&mut self, middle: f64, long: f64) {
        let all = self.secs();
        let long = long.clamp(CLOSEST.min(all), all);
        self.view = ((middle - long / 2.0).clamp(0.0, all - long), long);
    }

    /// The picked part as a voice's sample (its ends eased, so a cut doesn't click).
    pub fn part(&self) -> SecureBuf {
        let n = self.pcm.len() / 2;
        let a = ((self.from * self.rate as f64).round() as usize).min(n);
        let b = ((self.to * self.rate as f64).round() as usize).clamp(a, n);
        let mut cut = SecureBuf::with_capacity((b - a) * 2);
        let ease = (self.rate as usize / 200).min((b - a) / 2).max(1);
        for i in a..b {
            let near = (i - a).min(b - 1 - i);
            let mut v = at(self.pcm.as_bytes(), i) as f32;
            // (the file's own ends stay as they are)
            if near < ease && !((i - a < ease && a == 0) || (b - 1 - i < ease && b == n)) {
                v *= near as f32 / ease as f32;
            }
            cut.extend(&(v as i16).to_le_bytes());
        }
        clip::from_pcm(cut.as_bytes(), 1, self.rate)
    }

    /// The stretch on screen as a picture, white on nothing.
    pub fn draw(&self, w: usize, h: usize) -> slint::Image {
        let mut buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(w as u32, h as u32);
        let px = buf.make_mut_slice();
        let top = self.peaks.iter().copied().max().unwrap_or(1).max(600) as f64;
        for x in 0..w {
            let t = |x: usize| self.view.0 + self.view.1 * x as f64 / w as f64;
            let (a, b) = ((t(x) * PEAKS) as usize, (t(x + 1) * PEAKS).ceil() as usize);
            let v = self.peaks.get(a..b.min(self.peaks.len())).and_then(|p| p.iter().max()).copied().unwrap_or(0) as f64 / top;
            let half = ((v * (h as f64 / 2.0 - 3.0)) as usize).max(1);
            for y in h / 2 - half..h / 2 + half {
                px[y * w + x] = slint::Rgba8Pixel { r: 255, g: 255, b: 255, a: 255 };
            }
        }
        slint::Image::from_rgba8(buf)
    }
}

/// "1:04.5"
pub fn clock(t: f64) -> String {
    let d = (t * 10.0).round() as u64;
    format!("{}:{:02}.{}", d / 600, d / 10 % 60, d % 10)
}

/// What someone typed as a time: "64.5", "1:04.5", "1:02:03".
pub fn time(t: &str) -> Option<f64> {
    let t = t.trim().replace(',', ".");
    let mut out = 0.0;
    let parts: Vec<&str> = t.split(':').collect();
    if t.is_empty() || parts.len() > 3 {
        return None;
    }
    for p in parts {
        out = out * 60.0 + p.parse::<f64>().ok().filter(|v| *v >= 0.0 && v.is_finite())?;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(secs: f64, quiet: f64) -> SecureBuf {
        let mut b = SecureBuf::new();
        (0..(secs * 1000.0) as usize).for_each(|i| b.extend(&(if (i as f64) < quiet * 1000.0 { 0i16 } else { 10_000 }).to_le_bytes()));
        b
    }

    #[test]
    fn a_part_is_picked() {
        let c = Crop::new(tone(8.0, 0.0), 1000, 30.0, 12.0);
        assert_eq!((c.from, c.to, c.view), (0.0, 8.0, (0.0, 8.0)));
        let mut c = Crop::new(tone(200.0, 40.0), 1000, 30.0, 12.0);
        assert!((c.from - 39.9).abs() < 0.02 && (c.picked() - 12.0).abs() < 1e-9 && c.view.1 == 60.0, "{} {:?}", c.from, c.view);
        c.pick(50.0, 45.0);
        assert_eq!((c.from, c.to), (45.0, 50.0));
        c.slide(198.0);
        assert_eq!((c.from, c.to), (195.0, 200.0));
        c.pick(10.0, 10.0);
        assert_eq!(c.picked(), LEAST);
        c.pick(20.0, 24.0);
        assert!((clip::Clip { wav: c.part() }.secs() - 4.0).abs() < 0.01);
        c.show(0.0, 1.0);
        assert_eq!(c.view, (0.0, CLOSEST));
        c.show(200.0, 1000.0);
        assert_eq!(c.view, (0.0, 200.0));
    }

    #[test]
    fn times() {
        assert_eq!((clock(64.52), clock(0.04), time("1:04.5"), time("64,5"), time("1:00:01")), ("1:04.5".into(), "0:00.0".into(), Some(64.5), Some(64.5), Some(3601.0)));
        assert_eq!((time(""), time("a"), time("-1"), time("1:2:3:4")), (None, None, None, None));
    }
}
