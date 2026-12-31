//! The speakers and the microphone. Speech is played piece by piece without gaps, and recorded sound is cut into
//! what was said, both from locked memory: no sound file is written anywhere.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

#[cfg(unix)]
use crate::linux::sound::Out;
#[cfg(windows)]
use windows_sys::Win32::Media::Audio::*;

use crate::clip::HEAD;
use crate::secure::SecureBuf;

const STEP: Duration = Duration::from_millis(15);

#[cfg(windows)]
/// A block of sound the driver is working on: neither it nor its header may move or go until it's done.
#[repr(align(16))]
struct Block {
    head: WAVEHDR,
    /// (the header points into it)
    _data: SecureBuf,
}

#[cfg(windows)]
impl Block {
    fn new(mut data: SecureBuf, from: usize) -> Box<Block> {
        let len = data.len().saturating_sub(from);
        let mut head: WAVEHDR = unsafe { std::mem::zeroed() };
        head.lpData = unsafe { data.as_mut_bytes().as_mut_ptr().add(from) };
        head.dwBufferLength = len as u32;
        Box::new(Block { head, _data: data })
    }

    fn done(&self) -> bool {
        // (the driver's thread sets it)
        let flags = unsafe { std::ptr::addr_of!(self.head.dwFlags).read_volatile() };
        flags & WHDR_DONE != 0
    }
}

#[cfg(windows)]
const HDR: u32 = std::mem::size_of::<WAVEHDR>() as u32;

#[cfg(windows)]
fn format(channels: u16, rate: u32) -> WAVEFORMATEX {
    WAVEFORMATEX { wFormatTag: 1, nChannels: channels, nSamplesPerSec: rate, nAvgBytesPerSec: rate * channels as u32 * 2, nBlockAlign: channels * 2, wBitsPerSample: 16, cbSize: 0 }
}

#[cfg(windows)]
/// The speakers, open for one format.
struct Out {
    dev: HWAVEOUT,
    channels: u16,
    rate: u32,
    blocks: VecDeque<Box<Block>>,
}

#[cfg(windows)]
impl Out {
    fn open(channels: u16, rate: u32) -> Option<Out> {
        let f = format(channels, rate);
        let mut dev: HWAVEOUT = std::ptr::null_mut();
        let ok = unsafe { waveOutOpen(&mut dev, WAVE_MAPPER, &f, 0, 0, CALLBACK_NULL) } == 0;
        ok.then_some(Out { dev, channels, rate, blocks: VecDeque::new() })
    }

    fn push(&mut self, wav: SecureBuf) {
        if wav.len() <= HEAD {
            return;
        }
        let mut b = Block::new(wav, HEAD);
        unsafe {
            if waveOutPrepareHeader(self.dev, &mut b.head, HDR) != 0 {
                return;
            }
            if waveOutWrite(self.dev, &mut b.head, HDR) != 0 {
                waveOutUnprepareHeader(self.dev, &mut b.head, HDR);
                return;
            }
        }
        self.blocks.push_back(b);
    }

    fn reap(&mut self) {
        while self.blocks.front().is_some_and(|b| b.done()) {
            let mut b = self.blocks.pop_front().unwrap();
            unsafe { waveOutUnprepareHeader(self.dev, &mut b.head, HDR) };
        }
    }
}

#[cfg(windows)]
impl Drop for Out {
    fn drop(&mut self) {
        unsafe {
            waveOutReset(self.dev);
            for b in self.blocks.iter_mut() {
                waveOutUnprepareHeader(self.dev, &mut b.head, HDR);
            }
            waveOutClose(self.dev);
        }
    }
}

/// Plays pieces (WAVs from [`crate::clip::playable`]) one after another as they arrive, on its own thread; `done`
/// runs when the last one ended (the sender was dropped) or `cancel` was set.
pub fn player(cancel: Arc<AtomicBool>, done: impl FnOnce() + Send + 'static) -> mpsc::Sender<SecureBuf> {
    let (tx, rx) = mpsc::channel::<SecureBuf>();
    crate::seats::spawn(move || {
        let mut out: Option<Out> = None;
        let mut open = true;
        while !cancel.load(Ordering::SeqCst) {
            let next = if open { rx.recv_timeout(STEP) } else { Err(RecvTimeoutError::Timeout) };
            match next {
                Ok(wav) if wav.len() > HEAD => {
                    #[cfg(feature = "trace")]
                    let wav = hushed(wav);
                    let b = wav.as_bytes();
                    let (channels, rate) = (u16::from_le_bytes([b[22], b[23]]), u32::from_le_bytes(b[24..28].try_into().unwrap()));
                    if out.as_ref().is_none_or(|o| (o.channels, o.rate) != (channels, rate)) {
                        // another format: what's playing ends first
                        while out.as_ref().is_some_and(|o| !o.blocks.is_empty()) && !cancel.load(Ordering::SeqCst) {
                            std::thread::sleep(STEP);
                            out.as_mut().unwrap().reap();
                        }
                        drop(out.take());
                        out = Out::open(channels, rate);
                    }
                    if let Some(o) = out.as_mut() {
                        o.push(wav);
                    }
                }
                Ok(_) => {}
                Err(RecvTimeoutError::Timeout) => {
                    if !open {
                        std::thread::sleep(STEP);
                    }
                }
                Err(RecvTimeoutError::Disconnected) => open = false,
            }
            if let Some(o) = out.as_mut() {
                o.reap();
            }
            if !open && out.as_ref().is_none_or(|o| o.blocks.is_empty()) {
                break;
            }
        }
        drop(out);
        done();
    });
    tx
}

// ---- the microphone -------------------------------------------------------------------------------------------

/// What recognition models take.
pub const MIC_RATE: u32 = 16_000;
const FRAME_MS: usize = 50;
const FRAME: usize = MIC_RATE as usize * 2 * FRAME_MS / 1000;

pub enum Heard {
    /// how loud it is, 0 to 1 (several times a second)
    Level(f32),
    /// someone started to speak
    Start,
    /// 16-bit mono sound at [`MIC_RATE`], while they speak
    Sound(SecureBuf),
    /// they stopped
    End,
    Failed(String),
}

#[derive(Debug, PartialEq, Clone, Copy)]
enum Turn {
    Quiet,
    Start,
    Speaking,
    End,
}

/// Tells speech from quiet by how loud each frame is, against how loud the room is.
struct Ear {
    floor: f32,
    speaking: bool,
    loud: u32,
    quiet: u32,
    frames: u32,
    /// quiet frames that end it
    hang: u32,
}

impl Ear {
    fn new(hang_ms: usize) -> Ear {
        Ear { floor: 0.004, speaking: false, loud: 0, quiet: 0, frames: 0, hang: (hang_ms / FRAME_MS) as u32 }
    }

    fn frame(&mut self, rms: f32) -> Turn {
        if !self.speaking {
            if rms > (self.floor * 3.0).max(0.012) {
                self.loud += 1;
                // (a room that got louder for good is the new quiet)
                self.floor = (self.floor * 1.01).min(0.05);
            } else {
                self.loud = 0;
                self.floor = (self.floor * 0.95 + rms * 0.05).max(0.0005);
            }
            if self.loud < 3 {
                return Turn::Quiet;
            }
            (self.speaking, self.loud, self.quiet, self.frames) = (true, 0, 0, 0);
            return Turn::Start;
        }
        self.frames += 1;
        self.quiet = if rms > (self.floor * 2.0).max(0.008) { 0 } else { self.quiet + 1 };
        // (a minute at most in one go)
        if self.quiet >= self.hang || self.frames > 60_000 / FRAME_MS as u32 {
            self.speaking = false;
            return Turn::End;
        }
        Turn::Speaking
    }
}

fn rms(pcm: &[u8]) -> f32 {
    let n = (pcm.len() / 2).max(1) as f32;
    let sum: f32 = pcm.chunks_exact(2).map(|s| (i16::from_le_bytes([s[0], s[1]]) as f32 / 32768.0).powi(2)).sum();
    (sum / n).sqrt()
}

/// Listen until `stop`. While `paused` nothing is kept (the app itself is speaking). `hang_ms`: how long a pause
/// ends what's being said.
pub fn listen(stop: Arc<AtomicBool>, paused: Arc<AtomicBool>, hang_ms: usize, mut got: impl FnMut(Heard) + Send + 'static) {
    crate::seats::spawn(move || {
        let mut turns = Turns::new(hang_ms);
        #[cfg(feature = "trace")]
        if std::env::var_os("QWKCHAT_TEST").is_some() {
            return pretend(&stop, &paused, &mut turns, &mut got);
        }
        #[cfg(unix)]
        if let Err(e) = crate::linux::sound::record(MIC_RATE, FRAME, &stop, |frame| turns.frame(frame, paused.load(Ordering::SeqCst), &mut got)) {
            got(Heard::Failed(e));
        }
        #[cfg(windows)]
        listen_on_windows(&stop, &paused, &mut turns, &mut got);
    });
}

#[cfg(windows)]
fn listen_on_windows(stop: &AtomicBool, paused: &AtomicBool, turns: &mut Turns, got: &mut impl FnMut(Heard)) {
    let f = format(1, MIC_RATE);
    let mut dev: HWAVEIN = std::ptr::null_mut();
    let rc = unsafe { waveInOpen(&mut dev, WAVE_MAPPER, &f, 0, 0, CALLBACK_NULL) };
    if rc != 0 {
        got(Heard::Failed(if unsafe { waveInGetNumDevs() } == 0 { "This PC has no microphone.".into() } else { "Windows wouldn't open the microphone (Settings › Privacy & security › Microphone must let desktop apps use it).".into() }));
        return;
    }
    let blank = || {
        let mut b = SecureBuf::with_capacity(FRAME);
        b.extend(&[0u8; FRAME]);
        b
    };
    let mut blocks: VecDeque<Box<Block>> = VecDeque::new();
    for _ in 0..12 {
        let mut b = Block::new(blank(), 0);
        unsafe {
            waveInPrepareHeader(dev, &mut b.head, HDR);
            waveInAddBuffer(dev, &mut b.head, HDR);
        }
        blocks.push_back(b);
    }
    unsafe { waveInStart(dev) };
    while !stop.load(Ordering::SeqCst) {
        if !blocks.front().is_some_and(|b| b.done()) {
            std::thread::sleep(STEP);
            continue;
        }
        let mut b = blocks.pop_front().unwrap();
        let n = (b.head.dwBytesRecorded as usize).min(FRAME);
        let mut frame = SecureBuf::with_capacity(FRAME);
        frame.extend(&b._data.as_bytes()[..n]);
        unsafe {
            std::ptr::addr_of_mut!(b.head.dwBytesRecorded).write(0);
            let flags = b.head.dwFlags & !WHDR_DONE;
            std::ptr::addr_of_mut!(b.head.dwFlags).write_volatile(flags);
            waveInAddBuffer(dev, &mut b.head, HDR);
        }
        blocks.push_back(b);
        turns.frame(frame, paused.load(Ordering::SeqCst), got);
    }
    unsafe {
        waveInReset(dev);
        for b in blocks.iter_mut() {
            waveInUnprepareHeader(dev, &mut b.head, HDR);
        }
        waveInClose(dev);
    }
}

/// Makes sentences of the frames.
struct Turns {
    hang_ms: usize,
    ear: Ear,
    /// a little from before it was sure someone speaks
    before: VecDeque<SecureBuf>,
    shown: u32,
}

impl Turns {
    fn new(hang_ms: usize) -> Turns {
        Turns { hang_ms, ear: Ear::new(hang_ms), before: VecDeque::new(), shown: 0 }
    }

    fn frame(&mut self, frame: SecureBuf, quiet: bool, got: &mut impl FnMut(Heard)) {
        let loud = if quiet { 0.0 } else { rms(frame.as_bytes()) };
        self.shown += 1;
        if self.shown % 2 == 0 {
            got(Heard::Level((loud * 9.0).min(1.0)));
        }
        if quiet {
            self.before.clear();
            if self.ear.speaking {
                got(Heard::End);
            }
            self.ear = Ear { floor: self.ear.floor, ..Ear::new(self.hang_ms) };
            return;
        }
        match self.ear.frame(loud) {
            Turn::Quiet => {
                self.before.push_back(frame);
                if self.before.len() > 8 {
                    self.before.pop_front();
                }
            }
            Turn::Start => {
                got(Heard::Start);
                for f in self.before.drain(..) {
                    got(Heard::Sound(f));
                }
                got(Heard::Sound(frame));
            }
            Turn::Speaking => got(Heard::Sound(frame)),
            Turn::End => got(Heard::End),
        }
    }
}

/// Test runs never open the microphone: they "hear" `%TEMP%\qwkchat-mic.wav` when it's put there.
#[cfg(feature = "trace")]
fn pretend(stop: &AtomicBool, paused: &AtomicBool, turns: &mut Turns, got: &mut impl FnMut(Heard)) {
    let p = std::env::temp_dir().join("qwkchat-mic.wav");
    let mut said: VecDeque<SecureBuf> = VecDeque::new();
    while !stop.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(FRAME as u64 * 1000 / (MIC_RATE as u64 * 2)));
        if let Ok(b) = std::fs::read(&p) {
            let _ = std::fs::remove_file(&p);
            let mut w = SecureBuf::with_capacity(b.len());
            w.extend(&b);
            let w = crate::clip::mono(&crate::clip::playable(w).unwrap(), MIC_RATE);
            for c in w.as_bytes()[HEAD..].chunks_exact(FRAME) {
                let mut f = SecureBuf::with_capacity(FRAME);
                f.extend(c);
                said.push_back(f);
            }
        }
        let frame = said.pop_front().unwrap_or_else(|| {
            let mut f = SecureBuf::with_capacity(FRAME);
            f.extend(&[0u8; FRAME]);
            f
        });
        turns.frame(frame, paused.load(Ordering::SeqCst), got);
    }
}

/// Test runs are silent, and leave what they would have played in `%TEMP%\qwkchat-sounds`.
#[cfg(feature = "trace")]
fn hushed(wav: SecureBuf) -> SecureBuf {
    if std::env::var_os("QWKCHAT_TEST").is_none() {
        return wav;
    }
    use std::sync::atomic::AtomicU32;
    static N: AtomicU32 = AtomicU32::new(0);
    let dir = std::env::temp_dir().join("qwkchat-sounds");
    let _ = std::fs::create_dir_all(&dir);
    let n = N.fetch_add(1, Ordering::SeqCst);
    let _ = std::fs::write(dir.join(format!("{n:03}.wav")), wav.as_bytes());
    crate::trace_line(format!("[sound] piece {n}: {:.1} s", crate::clip::Clip { wav: wav.clone() }.secs()));
    let mut out = SecureBuf::with_capacity(wav.len());
    out.extend(&wav.as_bytes()[..HEAD]);
    out.extend(&vec![0u8; wav.len() - HEAD]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speech_starts_and_ends() {
        let mut e = Ear::new(500);
        for _ in 0..20 {
            assert_eq!(e.frame(0.003), Turn::Quiet);
        }
        // a click isn't speech
        assert_eq!((e.frame(0.2), e.frame(0.003)), (Turn::Quiet, Turn::Quiet));
        assert_eq!((e.frame(0.1), e.frame(0.1), e.frame(0.1)), (Turn::Quiet, Turn::Quiet, Turn::Start));
        // a short pause doesn't end it, a longer one does
        for _ in 0..5 {
            assert_eq!(e.frame(0.003), Turn::Speaking);
        }
        assert_eq!(e.frame(0.1), Turn::Speaking);
        let ends: Vec<Turn> = (0..10).map(|_| e.frame(0.003)).collect();
        assert_eq!((ends[8], ends[9]), (Turn::Speaking, Turn::End));
        assert_eq!(e.frame(0.003), Turn::Quiet);
        // a noisy room raises the bar
        let mut e = Ear::new(500);
        for _ in 0..200 {
            e.frame(0.011);
        }
        assert_eq!((0..5).map(|_| e.frame(0.02)).filter(|t| *t != Turn::Quiet).count(), 0);
        assert!(rms(&[0xff, 0x7f, 0xff, 0x7f]) > 0.99 && rms(&[0, 0]) == 0.0);
    }

    #[test]
    fn a_player_ends_by_itself() {
        // (also on a PC without speakers: the pieces are dropped)
        let (tx, rx) = mpsc::channel();
        let p = player(Arc::new(AtomicBool::new(false)), move || tx.send(()).unwrap());
        drop(p);
        rx.recv_timeout(Duration::from_secs(5)).unwrap();
    }
}
