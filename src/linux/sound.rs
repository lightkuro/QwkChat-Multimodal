//! The speakers and the microphone through ALSA, which PipeWire and PulseAudio both answer for.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use alsa::pcm::{Access, Format, Frames, HwParams, PCM, State};
use alsa::{Direction, ValueOr};

use crate::clip::HEAD;
use crate::secure::SecureBuf;

fn open(way: Direction, channels: u16, rate: u32, buffer: Duration) -> alsa::Result<PCM> {
    let pcm = PCM::new("default", way, true)?;
    {
        let hw = HwParams::any(&pcm)?;
        hw.set_rate_resample(true)?;
        hw.set_access(Access::RWInterleaved)?;
        hw.set_format(Format::S16LE)?;
        hw.set_channels(channels as u32)?;
        hw.set_rate(rate, ValueOr::Nearest)?;
        hw.set_buffer_time_near(buffer.as_micros() as u32, ValueOr::Nearest)?;
        pcm.hw_params(&hw)?;
        let sw = pcm.sw_params_current()?;
        // it starts with the first sound that's there: a short piece needn't fill the whole buffer
        sw.set_start_threshold(1)?;
        pcm.sw_params(&sw)?;
    }
    Ok(pcm)
}

/// The speakers, open for one format.
pub struct Out {
    pcm: PCM,
    pub channels: u16,
    pub rate: u32,
    /// what hasn't been heard to its end yet, and how far each is handed over
    pub blocks: VecDeque<(SecureBuf, usize)>,
}

impl Out {
    pub fn open(channels: u16, rate: u32) -> Option<Out> {
        let pcm = open(Direction::Playback, channels, rate, Duration::from_millis(250)).ok()?;
        Some(Out { pcm, channels, rate, blocks: VecDeque::new() })
    }

    pub fn push(&mut self, wav: SecureBuf) {
        if wav.len() > HEAD {
            self.blocks.push_back((wav, HEAD));
            self.reap();
        }
    }

    /// Hand over what there's room for, and let go of what was heard.
    pub fn reap(&mut self) {
        let frame = self.channels as usize * 2;
        while let Some((wav, at)) = self.blocks.front_mut() {
            let rest = &wav.as_bytes()[*at..];
            let whole = rest.len() / frame * frame;
            if whole == 0 {
                // all of it is with the device: the last one stays until it was heard
                if self.blocks.len() > 1 || self.silent() {
                    self.blocks.pop_front();
                    continue;
                }
                return;
            }
            // SAFETY: ALSA reads plain bytes, as the format says.
            match unsafe { self.pcm.io_unchecked::<u8>() }.writei(&rest[..whole]) {
                Ok(n) if n > 0 => *at += n * frame,
                Ok(_) => return,
                Err(e) if e.errno() == libc::EAGAIN => return,
                // (it ran out of sound before this piece came, or was asleep)
                Err(e) if self.pcm.try_recover(e, true).is_ok() => {}
                Err(_) => return self.blocks.clear(),
            }
        }
    }

    /// Everything that was handed over has been heard.
    fn silent(&self) -> bool {
        self.pcm.state() != State::Running || self.pcm.delay().is_ok_and(|d: Frames| d <= 0)
    }
}

impl Drop for Out {
    fn drop(&mut self) {
        let _ = self.pcm.drop();
    }
}

/// Record at `rate` (one channel) until `stop`: `got` has each `frame` bytes of it.
pub fn record(rate: u32, frame: usize, stop: &AtomicBool, mut got: impl FnMut(SecureBuf)) -> Result<(), String> {
    let no = |_| "The microphone couldn't be opened. Check that one is plugged in and chosen in your desktop's sound settings.".to_string();
    let pcm = open(Direction::Capture, 1, rate, Duration::from_millis(500)).map_err(no)?;
    pcm.start().map_err(no)?;
    let mut now = SecureBuf::with_capacity(frame);
    let mut part = SecureBuf::with_capacity(frame);
    part.extend(&vec![0u8; frame]);
    while !stop.load(Ordering::SeqCst) {
        let want = frame - now.len();
        // SAFETY: ALSA writes plain bytes, as the format says.
        match unsafe { pcm.io_unchecked::<u8>() }.readi(&mut part.as_mut_bytes()[..want]) {
            Ok(n) => {
                now.extend(&part.as_bytes()[..n * 2]);
                if now.len() >= frame {
                    got(std::mem::replace(&mut now, SecureBuf::with_capacity(frame)));
                }
                continue;
            }
            Err(e) if e.errno() == libc::EAGAIN => {}
            Err(e) => {
                pcm.try_recover(e, true).map_err(|_| "The microphone stopped working.".to_string())?;
                let _ = pcm.start();
            }
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    let _ = pcm.drop();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// With real speakers and a microphone that hears them (a null sink's monitor does):
    /// `cargo test the_speakers_reach_the_microphone -- --ignored --nocapture`
    #[test]
    #[ignore = "needs sound devices"]
    fn the_speakers_reach_the_microphone() {
        use std::sync::Arc;
        let rate = 24_000;
        let tone = |hz: f32, secs: f32| -> SecureBuf {
            let pcm: Vec<u8> = (0..(rate as f32 * secs) as usize).flat_map(|i| (((i as f32 * hz * std::f32::consts::TAU / rate as f32).sin() * 16_000.0) as i16).to_le_bytes()).collect();
            crate::clip::from_pcm(&pcm, 1, rate)
        };
        let stop = Arc::new(AtomicBool::new(false));
        let s = stop.clone();
        let ear = std::thread::spawn(move || {
            let mut all: Vec<i16> = vec![];
            record(16_000, 1600, &s, |f| {
                assert_eq!(f.len(), 1600);
                all.extend(f.as_bytes().chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])));
            })
            .unwrap();
            all
        });
        std::thread::sleep(Duration::from_millis(400));
        // three pieces, the second later than the first lasts, as speech arrives
        let mut out = Out::open(1, rate).unwrap();
        let t = std::time::Instant::now();
        out.push(tone(440.0, 0.3));
        while t.elapsed() < Duration::from_millis(900) {
            out.reap();
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(out.blocks.is_empty(), "the first was heard to its end");
        out.push(tone(440.0, 0.4));
        out.push(tone(440.0, 0.4));
        let t = std::time::Instant::now();
        while !out.blocks.is_empty() && t.elapsed() < Duration::from_secs(4) {
            out.reap();
            std::thread::sleep(Duration::from_millis(15));
        }
        let took = t.elapsed().as_secs_f32();
        assert!((0.6..1.6).contains(&took), "it took {took} s");
        std::thread::sleep(Duration::from_millis(300));
        stop.store(true, Ordering::SeqCst);
        let heard = ear.join().unwrap();
        let loud = heard.chunks(160).filter(|c| c.iter().any(|v| v.unsigned_abs() > 4000)).count() as f32 / 100.0;
        println!("{:.2} s recorded, {loud:.2} s of it the tone", heard.len() as f32 / 16_000.0);
        assert!((0.9..1.4).contains(&loud));
    }
}
