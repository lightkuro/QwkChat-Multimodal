//! Sound out of a file (MP3, M4A, FLAC, OGG, WAV, and what's in most videos), as one channel of 16-bit samples. The usual
//! kinds are read right here (Symphonia); anything else, such as Opus and WMA, by the ffmpeg program where it's
//! installed. Nothing is written to disk.

use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{CODEC_TYPE_NULL, DecoderOptions};
use symphonia::core::errors::Error;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

use crate::linux::CommandExt;
use crate::secure::SecureBuf;

/// The rate voice samples are kept at.
pub const RATE: u32 = 24_000;

/// Where a recording or video is: a file, or bytes that came from a phone (and what they say they are).
pub enum Src {
    File(PathBuf),
    Bytes(SecureBuf, String),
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

const NO_SOUND: &str = "There's no sound in that file.";

/// Read its sound, at `rate` samples a second (or fewer, when it has fewer), at most `most` seconds of it.
pub fn read(src: &Src, rate_wanted: u32, most: f64, cancel: &AtomicBool) -> Result<Sound, String> {
    match here(src, rate_wanted, most, cancel) {
        Err(why) if why == "stopped" => Err(why),
        Err(_) if program("ffmpeg").is_some() => with_ffmpeg(src, rate_wanted, most, cancel),
        Err(why) if why == NO_SOUND => Err(why),
        Err(_) => Err("This kind of file needs the ffmpeg program: install the package ffmpeg, or convert the file to a WAV or MP3 first.".into()),
        ok => ok,
    }
}

fn here(src: &Src, rate_wanted: u32, most: f64, cancel: &AtomicBool) -> Result<Sound, String> {
    let bad = |e: Error| format!("That file couldn't be opened as sound ({e}).");
    let mut hint = Hint::new();
    let stream = match src {
        Src::File(p) => {
            if let Some(e) = p.extension().and_then(|e| e.to_str()) {
                hint.with_extension(e);
            }
            MediaSourceStream::new(Box::new(std::fs::File::open(p).map_err(|e| format!("That file couldn't be opened ({e})."))?), Default::default())
        }
        Src::Bytes(b, kind) => {
            hint.mime_type(kind.split(';').next().unwrap_or(""));
            MediaSourceStream::new(Box::new(std::io::Cursor::new(b.as_bytes().to_vec())), Default::default())
        }
    };
    let found = symphonia::default::get_probe().format(&hint, stream, &FormatOptions { enable_gapless: true, ..Default::default() }, &MetadataOptions::default()).map_err(bad)?;
    let mut format = found.format;
    // (a video's pictures are a track too, one without a sample rate)
    let track = format.tracks().iter().find(|t| t.codec_params.codec != CODEC_TYPE_NULL && t.codec_params.sample_rate.is_some()).ok_or(NO_SOUND)?;
    let id = track.id;
    let mut decoder = symphonia::default::get_codecs().make(&track.codec_params, &DecoderOptions::default()).map_err(bad)?;
    let mut pcm = SecureBuf::new();
    let mut down: Option<(Down, u32, u32)> = None; // with its rates, in and out
    let mut cut = false;
    while !cut {
        if cancel.load(Ordering::SeqCst) {
            return Err("stopped".into());
        }
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(_) => break, // the end, or as far as it can be read
        };
        if packet.track_id() != id {
            continue;
        }
        let part = match decoder.decode(&packet) {
            Ok(p) => p,
            Err(Error::DecodeError(_)) => continue, // (one bad piece)
            Err(_) => break,
        };
        let (spec, frames) = (*part.spec(), part.capacity() as u64);
        let (d, from, to) = down.get_or_insert_with(|| {
            let to = spec.rate.min(rate_wanted).max(1);
            (Down { step: spec.rate as f64 / to as f64, at: 0.0, sum: 0.0, n: 0 }, spec.rate, to)
        });
        if *from != spec.rate {
            (*from, d.step) = (spec.rate, spec.rate as f64 / *to as f64);
        }
        let to = *to;
        let mut s = SampleBuffer::<f32>::new(frames, spec);
        s.copy_interleaved_ref(part);
        let channels = spec.channels.count().max(1);
        for f in s.samples().chunks_exact(channels) {
            d.push(f.iter().sum::<f32>() / channels as f32, &mut pcm);
        }
        if pcm.len() as f64 / 2.0 / to as f64 >= most {
            pcm.truncate((most * to as f64) as usize * 2);
            cut = true;
        }
    }
    match down {
        Some((_, _, rate)) if !pcm.is_empty() => Ok(Sound { pcm, rate, cut }),
        _ => Err(NO_SOUND.into()),
    }
}

// ---- ffmpeg ---------------------------------------------------------------------------------------------------------------

pub fn program(name: &str) -> Option<PathBuf> {
    crate::linux::on_path(name)
}

/// What a program can open to read a source. Bytes from a phone are put in memory that has a file's name, not on the disk.
pub struct Input {
    pub path: PathBuf,
    _memory: Option<std::fs::File>,
}

impl Input {
    pub fn new(src: &Src) -> Result<Input, String> {
        use std::io::Write;
        let bytes = match src {
            Src::File(p) => return Ok(Input { path: std::path::absolute(p).map_err(|e| e.to_string())?, _memory: None }),
            Src::Bytes(b, _) => b,
        };
        let fd = unsafe { libc::memfd_create(c"qwkchat".as_ptr(), libc::MFD_CLOEXEC) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let mut f = unsafe { std::fs::File::from_raw_fd(fd) };
        f.write_all(bytes.as_bytes()).map_err(|e| e.to_string())?;
        Ok(Input { path: format!("/proc/{}/fd/{}", std::process::id(), f.as_raw_fd()).into(), _memory: Some(f) })
    }
}

/// ffmpeg, told to read this and nothing else (a playlist could name other files and addresses).
pub fn ffmpeg(before: &[&str], input: &Input) -> Command {
    let mut c = Command::new("ffmpeg");
    c.args(["-nostdin", "-v", "error", "-protocol_whitelist", "file,pipe"]).args(before).arg("-i").arg(&input.path);
    c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).creation_flags(0);
    c
}

fn with_ffmpeg(src: &Src, rate: u32, most: f64, cancel: &AtomicBool) -> Result<Sound, String> {
    let input = Input::new(src)?;
    let (r, long) = (rate.to_string(), format!("{:.3}", most + 1.0));
    let mut child = ffmpeg(&[], &input).args(["-map", "0:a:0", "-ac", "1", "-ar", &r, "-t", &long, "-f", "s16le", "-"]).spawn().map_err(|e| format!("ffmpeg didn't start ({e})."))?;
    let mut out = child.stdout.take().ok_or("ffmpeg gave no output.")?;
    let (mut pcm, mut buf) = (SecureBuf::new(), vec![0u8; 64 * 1024]);
    let end = (most * rate as f64) as usize * 2;
    let ok = loop {
        if cancel.load(Ordering::SeqCst) || pcm.len() > end {
            break false;
        }
        match out.read(&mut buf) {
            Ok(0) | Err(_) => break true,
            Ok(n) => pcm.extend(&buf[..n]),
        }
    };
    if !ok {
        let _ = child.kill();
    }
    let _ = child.wait();
    if cancel.load(Ordering::SeqCst) {
        return Err("stopped".into());
    }
    let cut = pcm.len() > end;
    pcm.truncate(end.min(pcm.len() & !1));
    if pcm.is_empty() { Err(NO_SOUND.into()) } else { Ok(Sound { pcm, rate, cut }) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(p: &std::path::Path) {
        let t: Vec<u8> = (0..96_000).flat_map(|i| { let v = ((i as f32 * 0.05).sin() * 12_000.0) as i16; [v, v] }).flat_map(i16::to_le_bytes).collect();
        std::fs::write(p, crate::clip::from_pcm(&t, 2, 48_000).as_bytes()).unwrap();
    }

    fn check(s: &Sound) {
        assert!((s.secs() - 2.0).abs() < 0.08 && s.rate == RATE && !s.cut, "{}", s.secs());
        let top = s.pcm.as_bytes().chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]).unsigned_abs()).max().unwrap();
        assert!((10_500..13_500).contains(&top), "{top}");
    }

    #[test]
    fn reads_a_wav() {
        let p = std::env::temp_dir().join(format!("qwkchat-test-{}.wav", std::process::id()));
        tone(&p);
        let go = AtomicBool::new(false);
        check(&read(&Src::File(p.clone()), RATE, 60.0, &go).unwrap());
        let some = read(&Src::File(p.clone()), RATE, 0.5, &go).unwrap();
        assert!((some.secs() - 0.5).abs() < 0.01 && some.cut);
        assert_eq!(read(&Src::File(p.clone()), RATE, 60.0, &AtomicBool::new(true)).err().as_deref(), Some("stopped"));
        let mut b = SecureBuf::new();
        b.extend(&std::fs::read(&p).unwrap());
        check(&read(&Src::Bytes(b, "audio/wav".into()), RATE, 60.0, &go).unwrap());
        let _ = std::fs::remove_file(&p);
    }

    /// Every usual kind, as ffmpeg makes them; what a phone records (Opus) goes through ffmpeg itself.
    #[test]
    fn reads_the_usual_kinds() {
        if program("ffmpeg").is_none() {
            return eprintln!("skipped: no ffmpeg here");
        }
        let dir = std::env::temp_dir().join(format!("qwkchat-kinds-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        tone(&dir.join("t.wav"));
        let go = AtomicBool::new(false);
        for (name, own) in [("t.mp3", true), ("t.m4a", true), ("t.flac", true), ("t.ogg", true), ("t.opus", false), ("t.webm", false), ("t.wma", false)] {
            let p = dir.join(name);
            let made = Command::new("ffmpeg").args(["-v", "error", "-y", "-i"]).arg(dir.join("t.wav")).arg(&p).status().unwrap();
            assert!(made.success(), "{name}");
            if own {
                check(&here(&Src::File(p.clone()), RATE, 60.0, &go).unwrap_or_else(|e| panic!("{name}: {e}")));
            }
            let mut b = SecureBuf::new();
            b.extend(&std::fs::read(&p).unwrap());
            check(&read(&Src::Bytes(b, String::new()), RATE, 60.0, &go).unwrap_or_else(|e| panic!("{name}: {e}")));
        }
        std::fs::write(dir.join("x.mp3"), b"not sound at all").unwrap();
        assert!(read(&Src::File(dir.join("x.mp3")), RATE, 60.0, &go).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
