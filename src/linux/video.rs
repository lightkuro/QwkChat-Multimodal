//! The video extension (off until it's turned on in Settings › Extensions; nothing here runs before that, or before a
//! video is attached). Still pictures out of a video, with their times, for models that see but take no video. The
//! ffmpeg program reads it.

use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

use image::{DynamicImage, RgbImage};

use crate::attach;
use crate::audio::{Input, Src, ffmpeg, program};
use crate::media::Frame;

/// This build has it.
pub const HERE: bool = true;

/// Most pictures of one video, and how large each is (a model spends about a hundred words' worth of room on one).
pub const MOST: usize = 60;
const SIDE: u32 = 512;

const NEEDS: &str = "Videos need the ffmpeg program: install the package ffmpeg.";

/// The times to look at: one a second, or fewer in a long one.
pub fn times(from: f64, to: f64) -> Vec<f64> {
    let long = (to - from).max(0.0);
    let n = ((long - 0.25).ceil().max(1.0) as usize).min(MOST);
    (0..n).map(|k| from + long * k as f64 / n as f64).collect()
}

/// Does it have pictures, and how long is it (seconds)? None: sound only, or nothing ffmpeg can read.
pub fn length(src: &Src) -> Option<f64> {
    program("ffprobe")?;
    let input = Input::new(src).ok()?;
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-protocol_whitelist", "file,pipe", "-select_streams", "v:0", "-show_entries", "stream=codec_type:stream_disposition=attached_pic:format=duration", "-of", "json"])
        .arg(&input.path)
        .stdin(Stdio::null())
        .output()
        .ok()?;
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    let stream = v["streams"].get(0)?;
    if stream["disposition"]["attached_pic"] == 1 {
        return None; // a song's cover
    }
    Some(v["format"]["duration"].as_str().and_then(|d| d.parse().ok()).unwrap_or(0.0))
}

/// The pictures at `times` (in order). The last ones may be missing when the video ends sooner.
pub fn frames(src: &Src, times: &[f64], cancel: &AtomicBool) -> Result<Vec<Frame>, String> {
    if program("ffmpeg").is_none() {
        return Err(NEEDS.into());
    }
    let input = Input::new(src)?;
    let mut out: Vec<Frame> = Vec::new();
    for &at in times {
        if cancel.load(Ordering::SeqCst) {
            return Err("stopped".into());
        }
        match one(&input, at)? {
            Some(picture) => out.push(Frame { at, picture }),
            None => break,
        }
    }
    if out.is_empty() { Err("The video's pictures couldn't be read.".into()) } else { Ok(out) }
}

/// The picture at a time, small and the right way up. None: the video ends before it.
fn one(input: &Input, at: f64) -> Result<Option<attach::Picture>, String> {
    let from = format!("{at:.3}");
    // (as a picture format that says its size and is quick to write)
    let small = format!("scale=w='min({SIDE},iw)':h='min({SIDE},ih)':force_original_aspect_ratio=decrease");
    let mut child = ffmpeg(&["-ss", &from], input)
        .args(["-map", "0:v:0", "-frames:v", "1", "-vf", &small, "-c:v", "ppm", "-f", "image2pipe", "-"])
        .spawn()
        .map_err(|e| format!("ffmpeg didn't start ({e})."))?;
    let mut b = Vec::new();
    let read = child.stdout.take().map(|mut o| o.read_to_end(&mut b));
    let _ = child.wait();
    if !matches!(read, Some(Ok(n)) if n > 0) {
        return Ok(None);
    }
    let img = ppm(&b).ok_or("The video's pictures have an unknown shape.")?;
    attach::from_image(DynamicImage::ImageRgb8(img)).map(Some)
}

/// "P6 width height 255", then the pixels.
fn ppm(b: &[u8]) -> Option<RgbImage> {
    let (mut at, mut n) = (2, [0usize; 3]);
    if b.get(..2)? != b"P6" {
        return None;
    }
    for v in &mut n {
        while b.get(at)?.is_ascii_whitespace() {
            at += 1;
        }
        while b.get(at)?.is_ascii_digit() {
            *v = v.checked_mul(10)?.checked_add((b[at] - b'0') as usize)?;
            at += 1;
        }
    }
    let [w, h, top] = n;
    let px = b.get(at + 1..)?.get(..w.checked_mul(h)?.checked_mul(3)?)?;
    (top == 255).then(|| RgbImage::from_raw(w as u32, h as u32, px.to_vec()))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_a_second_apart_until_there_are_too_many() {
        assert_eq!(times(2.0, 5.0), [2.0, 3.0, 4.0]);
        assert_eq!(times(0.0, 0.1).len(), 1);
        assert_eq!(times(0.0, 600.0).len(), MOST);
    }

    #[test]
    fn pictures_out_of_a_video() {
        if program("ffmpeg").is_none() {
            return eprintln!("skipped: no ffmpeg here");
        }
        let p = std::env::temp_dir().join(format!("qwkchat-video-{}.mp4", std::process::id()));
        // two seconds of red, then two of blue, larger than what's kept
        let made = Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "color=red:s=1280x720:d=2:r=10", "-f", "lavfi", "-i", "color=blue:s=1280x720:d=2:r=10", "-filter_complex", "[0][1]concat"])
            .arg(&p)
            .status()
            .unwrap();
        assert!(made.success());
        let mut b = crate::secure::SecureBuf::new();
        b.extend(&std::fs::read(&p).unwrap());
        for src in [Src::File(p.clone()), Src::Bytes(b, "video/mp4".into())] {
            let long = length(&src).unwrap();
            assert!((long - 4.0).abs() < 0.2, "{long}");
            let f = frames(&src, &[0.5, 3.0, 9.0], &AtomicBool::new(false)).unwrap();
            assert_eq!(f.len(), 2, "nothing past its end");
            let colour = |k: usize| {
                let t = &f[k].picture.thumb;
                assert_eq!((t.w * 9 + 8) / 16, t.h, "its shape is kept");
                [t.rgba.as_bytes()[0], t.rgba.as_bytes()[2]]
            };
            assert!(colour(0)[0] > 200 && colour(0)[1] < 60 && colour(1)[0] < 60 && colour(1)[1] > 200);
        }
        let _ = std::fs::remove_file(&p);
    }
}
