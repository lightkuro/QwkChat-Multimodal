//! The video extension (off until it's turned on in Settings › Extensions; nothing here runs before that, or before a
//! video is attached). Still pictures out of a video, with their times, for models that see but take no video. Windows' own decoder reads it
//! (Media Foundation), so it's whatever Windows can play.

use std::sync::atomic::{AtomicBool, Ordering};

use image::{DynamicImage, RgbImage};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::core::GUID;

use crate::attach::{self, Picture};
use crate::audio::{Com, Src, reader};
use crate::media::Frame;

/// This build has it.
pub const HERE: bool = true;

/// Most pictures of one video, and how large each is (a model spends about a hundred words' worth of room on one).
pub const MOST: usize = 60;
const SIDE: u32 = 512;

/// The times to look at: one a second, or fewer in a long one.
pub fn times(from: f64, to: f64) -> Vec<f64> {
    let long = (to - from).max(0.0);
    let n = ((long - 0.25).ceil().max(1.0) as usize).min(MOST);
    (0..n).map(|k| from + long * k as f64 / n as f64).collect()
}

const STREAM: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

fn open(src: &Src) -> windows::core::Result<IMFSourceReader> {
    unsafe {
        let mut attrs = None;
        MFCreateAttributes(&mut attrs, 1)?;
        let attrs = attrs.unwrap();
        // (it turns what an unusual decoder gives into something that's read here)
        attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?;
        let r = reader(src, Some(&attrs))?;
        r.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
        r.SetStreamSelection(STREAM, true)?;
        Ok(r)
    }
}

/// Does it have pictures, and how long is it (seconds)? None: sound only, or nothing Windows can read.
pub fn length(src: &Src) -> Option<f64> {
    let _com = Com::new().ok()?;
    let r = open(src).ok()?;
    unsafe {
        r.GetNativeMediaType(STREAM, 0).ok()?;
        let v = r.GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION).ok();
        Some(v.and_then(|v| u64::try_from(&v).ok()).unwrap_or(0) as f64 / 1e7)
    }
}

/// How the decoder's pictures lie in memory.
struct Shape {
    /// brightness first, colours after it at half the size (NV12, what decoders give); else blue, green, red, nothing
    planes: bool,
    /// how its colours were made: the newer way (BT.709), and with all 256 steps
    hd: bool,
    full: bool,
    w: usize,
    h: usize,
    /// bytes from one row to the next (negative: the last row comes first)
    stride: i32,
    /// the part that's meant to be seen
    seen: (usize, usize, usize, usize),
}

fn shape(r: &IMFSourceReader) -> windows::core::Result<Shape> {
    unsafe {
        let t = r.GetCurrentMediaType(STREAM)?;
        let size = t.GetUINT64(&MF_MT_FRAME_SIZE)?;
        let (w, h) = ((size >> 32) as usize, (size & 0xffff_ffff) as usize);
        let planes = t.GetGUID(&MF_MT_SUBTYPE)? == MFVideoFormat_NV12;
        let stride = t.GetUINT32(&MF_MT_DEFAULT_STRIDE).map(|s| s as i32);
        let stride = if planes { stride.unwrap_or(w as i32) } else { stride.or_else(|_| MFGetStrideForBitmapInfoHeader(MFVideoFormat_RGB32.data1, w as u32))? };
        let matrix = t.GetUINT32(&MF_MT_YUV_MATRIX).unwrap_or(0) as i32;
        let hd = matrix == MFVideoTransferMatrix_BT709.0 || (matrix != MFVideoTransferMatrix_BT601.0 && h >= 720);
        let full = t.GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE).unwrap_or(0) as i32 == MFNominalRange_0_255.0;
        let mut seen = (0, 0, w, h);
        let mut area = MFVideoArea::default();
        let raw = std::slice::from_raw_parts_mut(&mut area as *mut _ as *mut u8, std::mem::size_of::<MFVideoArea>());
        if t.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, raw, None).is_ok() {
            let (x, y) = (area.OffsetX.value.max(0) as usize, area.OffsetY.value.max(0) as usize);
            let (aw, ah) = (area.Area.cx.max(0) as usize, area.Area.cy.max(0) as usize);
            if aw > 0 && ah > 0 && x + aw <= w && y + ah <= h {
                seen = (x, y, aw, ah);
            }
        }
        Ok(Shape { planes, hd, full, w, h, stride, seen })
    }
}

/// One decoded picture, made small and turned the right way up.
fn picture(sample: &IMFSample, s: &Shape, turn: u32) -> Result<Picture, String> {
    let bad = |e: windows::core::Error| e.message().to_string();
    let (x0, y0, w, h) = s.seen;
    let mut px = RgbImage::new(w as u32, h as u32);
    unsafe {
        let buf = sample.ConvertToContiguousBuffer().map_err(bad)?;
        let (mut p, mut len) = (std::ptr::null_mut(), 0u32);
        buf.Lock(&mut p, None, Some(&mut len)).map_err(bad)?;
        let bytes = if p.is_null() { &[][..] } else { std::slice::from_raw_parts(p, len as usize) };
        let step = s.stride.unsigned_abs() as usize;
        let fits = if s.planes { step >= s.w && bytes.len() >= step * s.h + step * (s.h / 2) } else { step >= s.w * 4 && bytes.len() >= step * (s.h - 1) + s.w * 4 };
        if fits && s.planes {
            let (r_v, g_u, g_v, b_u) = if s.hd { (1.5748, 0.1873, 0.4681, 1.8556) } else { (1.402, 0.3441, 0.7141, 1.772) };
            let (low, up, wide) = if s.full { (0.0, 1.0, 1.0) } else { (16.0, 255.0 / 219.0, 255.0 / 224.0) };
            let colours = &bytes[step * s.h..];
            for (y, row) in px.chunks_exact_mut(w * 3).enumerate() {
                let light = &bytes[(y + y0) * step..][..s.w];
                let tint = &colours[((y + y0) / 2).min(s.h / 2 - 1) * step..][..step];
                for (x, o) in row.chunks_exact_mut(3).enumerate() {
                    let c = ((x + x0) & !1).min(step - 2);
                    let l = (light[x + x0] as f32 - low) * up;
                    let (u, v) = ((tint[c] as f32 - 128.0) * wide, (tint[c + 1] as f32 - 128.0) * wide);
                    o.copy_from_slice(&[(l + r_v * v) as u8, (l - g_u * u - g_v * v) as u8, (l + b_u * u) as u8]);
                }
            }
        } else if fits {
            for (y, row) in px.chunks_exact_mut(w * 3).enumerate() {
                let line = if s.stride < 0 { s.h - 1 - (y + y0) } else { y + y0 };
                let from = &bytes[line * step + x0 * 4..][..w * 4];
                for (o, i) in row.chunks_exact_mut(3).zip(from.chunks_exact(4)) {
                    o.copy_from_slice(&[i[2], i[1], i[0]]);
                }
            }
        }
        let _ = buf.Unlock();
        if !fits {
            return Err("its pictures have an unknown shape".into());
        }
    }
    let img = DynamicImage::ImageRgb8(px);
    let img = if w.max(h) as u32 > SIDE { img.thumbnail(SIDE, SIDE) } else { img };
    attach::from_image(match turn {
        90 => img.rotate90(),
        180 => img.rotate180(),
        270 => img.rotate270(),
        _ => img,
    })
}

/// The pictures at `times` (in order). The last ones may be missing when the video ends sooner.
pub fn frames(src: &Src, times: &[f64], cancel: &AtomicBool) -> Result<Vec<Frame>, String> {
    let _com = Com::new()?;
    let no = |e: windows::core::Error| match e.code() {
        MF_E_TOPO_CODEC_NOT_FOUND | MF_E_INVALIDMEDIATYPE | MF_E_UNSUPPORTED_BYTESTREAM_TYPE => "Windows can't read this video's pictures. (HEVC and AV1 need Microsoft's free or paid extension from the Store.)".to_string(),
        _ => format!("The video's pictures couldn't be read ({}).", e.message().trim().trim_end_matches('.')),
    };
    unsafe {
        let r = open(src).map_err(no)?;
        let native = r.GetNativeMediaType(STREAM, 0).map_err(no)?;
        // (how far it's turned the wrong way, counter-clockwise: phones film sideways and say so)
        let turn = native.GetUINT32(&MF_MT_VIDEO_ROTATION).unwrap_or(0);
        let want = |kind: &GUID| -> windows::core::Result<()> {
            let t = MFCreateMediaType()?;
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            t.SetGUID(&MF_MT_SUBTYPE, kind)?;
            r.SetCurrentMediaType(STREAM, None, &t)
        };
        // (as the decoder gives them: only the few that are kept are turned into colours, which takes the most time)
        want(&MFVideoFormat_NV12).or_else(|_| want(&MFVideoFormat_RGB32)).map_err(no)?;
        let mut s = shape(&r).map_err(no)?;
        let mut out: Vec<Frame> = Vec::new();
        let mut now = -1.0f64;
        let mut last: Option<(f64, IMFSample)> = None;
        let mut over = false;
        for &want in times {
            // (a jump lands on a whole picture at or before it, and reading goes on from there)
            if want - now > 4.0 && r.SetCurrentPosition(&GUID::zeroed(), &PROPVARIANT::from((want * 1e7) as i64)).is_ok() {
                (last, over) = (None, false);
            }
            while !over && last.as_ref().is_none_or(|l| l.0 + 0.001 < want) {
                if cancel.load(Ordering::SeqCst) {
                    return Err("stopped".into());
                }
                let (mut flags, mut at, mut sample) = (0u32, 0i64, None);
                r.ReadSample(STREAM, 0, None, Some(&mut flags), Some(&mut at), Some(&mut sample)).map_err(no)?;
                if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
                    s = shape(&r).map_err(no)?;
                }
                if let Some(x) = sample {
                    now = at as f64 / 1e7;
                    last = Some((now, x));
                }
                over = flags & (MF_SOURCE_READERF_ENDOFSTREAM.0 | MF_SOURCE_READERF_ERROR.0) as u32 != 0;
            }
            let Some((_, x)) = &last else { break };
            out.push(Frame { at: want, picture: picture(x, &s, turn).map_err(|e| format!("The video's pictures couldn't be read ({e})."))? });
            if over {
                break;
            }
        }
        if out.is_empty() { Err("There are no pictures in that part of the video.".into()) } else { Ok(out) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_a_second() {
        assert_eq!(times(0.0, 3.0), [0.0, 1.0, 2.0]);
        assert_eq!(times(5.0, 5.4), [5.0]);
        let long = times(10.0, 250.0);
        assert!(long.len() == MOST && long[1] == 14.0 && *long.last().unwrap() < 250.0);
    }

    /// `QWKCHAT_VIDEOS=dir cargo test videos -- --ignored --nocapture`: saves what's seen beside each file.
    #[test]
    #[ignore = "needs a folder of videos"]
    fn videos() {
        let mut files: Vec<_> = std::fs::read_dir(std::env::var_os("QWKCHAT_VIDEOS").unwrap()).unwrap().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e != "jpg")).collect();
        files.sort();
        for p in files {
            for how in ["file", "bytes"] {
                let src = if how == "file" {
                    Src::File(p.clone())
                } else {
                    let mut b = crate::secure::SecureBuf::new();
                    b.extend(&std::fs::read(&p).unwrap());
                    Src::Bytes(b, if p.extension().unwrap() == "webm" { "video/webm" } else { "video/mp4" }.into())
                };
                let t = std::time::Instant::now();
                let long = length(&src);
                let f = frames(&src, &times(0.0, long.unwrap_or(1.0)), &AtomicBool::new(false));
                let snd = crate::audio::read(&src, 16_000, 60.0, &AtomicBool::new(false)).map(|s| s.pcm.len() / 2 / s.rate as usize);
                println!("{:<18} {how}: {long:?} s, {:?}, sound {snd:?}, {} ms", p.file_name().unwrap().to_string_lossy(), f.as_ref().map(|f| (f.len(), f[0].picture.thumb.w, f[0].picture.thumb.h)), t.elapsed().as_millis());
                if let (Ok(f), "file") = (f, how) {
                    for k in [0, f.len() / 2, f.len() - 1] {
                        std::fs::write(p.with_extension(format!("{k}.jpg")), f[k].picture.data.as_bytes()).unwrap();
                    }
                }
            }
        }
    }
}
