//! Sound out of any file Windows can play (MP3, M4A, FLAC, WMA, and what's in a video), as one channel of 16-bit
//! samples. Windows' own decoder does it (Media Foundation); nothing is written to disk.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows::core::{HSTRING, Interface};

use crate::secure::SecureBuf;

/// The rate voice samples are kept at.
pub const RATE: u32 = 24_000;

/// Where a recording or video is: a file, or bytes that came from a phone (and what they say they are).
pub enum Src {
    File(PathBuf),
    Bytes(SecureBuf, String),
}

/// Open it with Windows' decoder.
pub fn reader(src: &Src, attrs: Option<&IMFAttributes>) -> windows::core::Result<IMFSourceReader> {
    unsafe {
        match src {
            Src::File(p) => MFCreateSourceReaderFromURL(&HSTRING::from(p.as_os_str()), attrs),
            Src::Bytes(b, kind) => {
                let mem = SHCreateMemStream(Some(b.as_bytes())).ok_or(windows::Win32::Foundation::E_OUTOFMEMORY)?;
                let stream = MFCreateMFByteStreamOnStream(&mem)?;
                if !kind.is_empty() {
                    let _ = stream.cast::<IMFAttributes>().and_then(|a| a.SetString(&MF_BYTESTREAM_CONTENT_TYPE, &HSTRING::from(kind.as_str())));
                }
                MFCreateSourceReaderFromByteStream(&stream, attrs)
            }
        }
    }
}

pub struct Sound {
    /// 16-bit samples, one channel
    pub pcm: SecureBuf,
    pub rate: u32,
    /// it went on longer than was asked for
    pub cut: bool,
}

#[cfg(test)]
impl Sound {
    pub fn secs(&self) -> f64 {
        self.pcm.len() as f64 / 2.0 / self.rate as f64
    }
}

/// Fewer samples a second: each new one is the average of those it stands for.
struct Down {
    step: f64,
    at: f64,
    sum: f32,
    n: u32,
}

impl Down {
    fn push(&mut self, v: f32, out: &mut SecureBuf) {
        self.sum += v;
        self.n += 1;
        self.at += 1.0;
        if self.at >= self.step {
            self.at -= self.step;
            let v = (self.sum / self.n as f32 * 32767.0).clamp(-32768.0, 32767.0);
            out.extend(&(v as i16).to_le_bytes());
            (self.sum, self.n) = (0.0, 0);
        }
    }
}

/// One sample of a decoder's output, from its bytes.
fn value(b: &[u8], float: bool) -> f32 {
    match (b.len(), float) {
        (4, true) => f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        (4, false) => i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f32 / 2_147_483_648.0,
        (3, _) => i32::from_le_bytes([0, b[0], b[1], b[2]]) as f32 / 2_147_483_648.0,
        (2, _) => i16::from_le_bytes([b[0], b[1]]) as f32 / 32_768.0,
        (1, _) => (b[0] as f32 - 128.0) / 128.0,
        _ => 0.0,
    }
}

/// COM and Media Foundation, for as long as it's kept.
pub struct Com;

impl Com {
    pub fn new() -> Result<Com, String> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().map_err(|e| e.to_string())?;
            if let Err(e) = MFStartup(MF_VERSION, MFSTARTUP_LITE) {
                CoUninitialize();
                return Err(format!("Windows' media support isn't there ({})", e.message()));
            }
        }
        Ok(Com)
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
            CoUninitialize();
        }
    }
}

/// Read its sound, at `rate` samples a second (or fewer, when it has fewer), at most `most` seconds of it. (On a thread of its own: it sets up COM there.)
pub fn read(src: &Src, rate_wanted: u32, most: f64, cancel: &AtomicBool) -> Result<Sound, String> {
    let _com = Com::new()?;
    let no = |e: windows::core::Error| match e.code() {
        MF_E_UNSUPPORTED_BYTESTREAM_TYPE | MF_E_INVALIDMEDIATYPE | MF_E_TOPO_CODEC_NOT_FOUND => "Windows can't play this kind of file. Convert it to a WAV or MP3 first.".to_string(),
        MF_E_INVALIDSTREAMNUMBER => "There's no sound in that file.".to_string(),
        _ => format!("That file couldn't be opened as sound ({}).", e.message().trim().trim_end_matches('.')),
    };
    let sound = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
    unsafe {
        let r: IMFSourceReader = reader(src, None).map_err(no)?;
        r.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false).map_err(no)?;
        r.SetStreamSelection(sound, true).map_err(no)?;
        let want = |kind: &windows::core::GUID| -> windows::core::Result<()> {
            let t = MFCreateMediaType()?;
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            t.SetGUID(&MF_MT_SUBTYPE, kind)?;
            r.SetCurrentMediaType(sound, None, &t)
        };
        want(&MFAudioFormat_PCM).or_else(|_| want(&MFAudioFormat_Float)).map_err(no)?;
        // (channels, bytes a sample, rate, float)
        let shape = || -> windows::core::Result<(usize, usize, u32, bool)> {
            let t = r.GetCurrentMediaType(sound)?;
            let n = |k: &windows::core::GUID| t.GetUINT32(k);
            Ok((n(&MF_MT_AUDIO_NUM_CHANNELS)?.max(1) as usize, (n(&MF_MT_AUDIO_BITS_PER_SAMPLE)? / 8) as usize, n(&MF_MT_AUDIO_SAMPLES_PER_SECOND)?.max(1), t.GetGUID(&MF_MT_SUBTYPE)? == MFAudioFormat_Float))
        };
        let mut s = shape().map_err(no)?;
        let mut rate = s.2.min(rate_wanted);
        let mut pcm = SecureBuf::new();
        let mut down = Down { step: s.2 as f64 / rate as f64, at: 0.0, sum: 0.0, n: 0 };
        let mut cut = false;
        loop {
            if cancel.load(Ordering::SeqCst) {
                return Err("stopped".into());
            }
            let (mut flags, mut sample) = (0u32, None);
            r.ReadSample(sound, 0, None, Some(&mut flags), None, Some(&mut sample)).map_err(no)?;
            if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
                s = shape().map_err(no)?;
                if pcm.is_empty() {
                    rate = s.2.min(rate_wanted);
                }
                down.step = s.2 as f64 / rate as f64;
            }
            if let Some(x) = sample {
                let buf = x.ConvertToContiguousBuffer().map_err(no)?;
                let (mut p, mut len) = (std::ptr::null_mut(), 0u32);
                buf.Lock(&mut p, None, Some(&mut len)).map_err(no)?;
                let bytes = if p.is_null() { &[][..] } else { std::slice::from_raw_parts(p, len as usize) };
                let (channels, size, _, float) = s;
                if size > 0 {
                    pcm.reserve((bytes.len() / size / channels * 2 / down.step.max(1.0) as usize) + 16);
                    for frame in bytes.chunks_exact(size * channels) {
                        let v = frame.chunks_exact(size).map(|b| value(b, float)).sum::<f32>() / channels as f32;
                        down.push(v, &mut pcm);
                    }
                }
                let _ = buf.Unlock();
            }
            if pcm.len() as f64 / 2.0 / rate as f64 >= most {
                pcm.truncate((most * rate as f64) as usize * 2);
                cut = true;
                break;
            }
            if flags & (MF_SOURCE_READERF_ENDOFSTREAM.0 | MF_SOURCE_READERF_ERROR.0) as u32 != 0 {
                break;
            }
        }
        if pcm.is_empty() { Err("There's no sound in that file.".into()) } else { Ok(Sound { pcm, rate, cut }) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples() {
        assert_eq!((value(&[0, 0x40], false), value(&0.5f32.to_le_bytes(), true), value(&[0, 0, 0x40], false), value(&[192], false)), (0.5, 0.5, 0.5, 0.5));
        let mut d = Down { step: 2.0, at: 0.0, sum: 0.0, n: 0 };
        let mut out = SecureBuf::new();
        [0.5, 0.25, -1.0, -1.0, 0.0].into_iter().for_each(|v| d.push(v, &mut out));
        assert_eq!(out.as_bytes().len(), 4);
        assert_eq!(i16::from_le_bytes([out.as_bytes()[2], out.as_bytes()[3]]), -32767);
    }

    /// `QWKCHAT_SOUNDS=dir cargo test formats -- --ignored --nocapture`: what each file there comes out as.
    #[test]
    #[ignore = "needs a folder of sound files"]
    fn formats() {
        let mut files: Vec<_> = std::fs::read_dir(std::env::var_os("QWKCHAT_SOUNDS").unwrap()).unwrap().flatten().map(|e| e.path()).collect();
        files.sort();
        for p in files {
            let t = std::time::Instant::now();
            let s = read(&Src::File(p.clone()), RATE, 2700.0, &AtomicBool::new(false)).map(|s| {
                let v: Vec<i16> = s.pcm.as_bytes().chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
                let on = |v: &i16| v.unsigned_abs() > 1500;
                let at = |i: Option<usize>| i.map(|i| i as f64 / s.rate as f64).unwrap_or(-1.0);
                format!("{:.2} s at {}, heard from {:.2} to {:.2}, peak {}", s.secs(), s.rate, at(v.iter().position(on)), at(v.iter().rposition(on)), v.iter().map(|x| x.unsigned_abs()).max().unwrap_or(0))
            });
            println!("{:<16} {:?} ({} ms)", p.file_name().unwrap().to_string_lossy(), s, t.elapsed().as_millis());
        }
    }

    /// A WAV goes through Windows' decoder and comes out the same length and loudness.
    #[test]
    fn windows_reads_a_wav() {
        let tone: Vec<u8> = (0..96_000).flat_map(|i| { let v = ((i as f32 * 0.05).sin() * 12_000.0) as i16; [v, v] }).flat_map(i16::to_le_bytes).collect();
        let p = std::env::temp_dir().join(format!("qwkchat-test-{}.wav", std::process::id()));
        std::fs::write(&p, crate::clip::from_pcm(&tone, 2, 48_000).as_bytes()).unwrap();
        let (all, some) = std::thread::spawn({
            let p = p.clone();
            move || (read(&Src::File(p.clone()), RATE, 60.0, &AtomicBool::new(false)), read(&Src::File(p), RATE, 0.5, &AtomicBool::new(false)))
        })
        .join()
        .unwrap();
        let _ = std::fs::remove_file(&p);
        let (all, some) = (all.unwrap(), some.unwrap());
        assert!((all.secs() - 2.0).abs() < 0.05 && all.rate == RATE && !all.cut, "{}", all.secs());
        assert!((some.secs() - 0.5).abs() < 0.01 && some.cut);
        let top = all.pcm.as_bytes().chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]).unsigned_abs()).max().unwrap();
        assert!((11_000..12_500).contains(&top), "{top}");
    }
}
