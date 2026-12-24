//! Speech kept with a chat: a WAV in locked memory, played from there (see `sound`). No sound file is written unless the user
//! saves one (in saved chats the clip is inside the encryption, like pictures).

use crate::secure::SecureBuf;

/// Speech in the chat: 16-bit PCM WAV.
#[derive(Clone)]
pub struct Clip {
    pub wav: SecureBuf,
}

pub const HEAD: usize = 44;

impl Clip {
    /// From a saved chat's bytes (anything that isn't a plain WAV is refused).
    pub fn from_wav(wav: SecureBuf) -> Result<Clip, String> {
        playable(wav).map(|wav| Clip { wav })
    }

    pub fn secs(&self) -> f64 {
        let b = self.wav.as_bytes();
        if b.len() < HEAD {
            return 0.0;
        }
        let rate = u32::from_le_bytes(b[28..32].try_into().unwrap()).max(1);
        (b.len() - HEAD) as f64 / rate as f64
    }

    /// "0:12"
    pub fn label(&self) -> String {
        let s = self.secs().round().max(1.0) as u64;
        format!("{}:{:02}", s / 60, s % 60)
    }

    /// Put another piece (from [`playable`]) after this one. Pieces from one model share a format; an odd one is
    /// left out.
    pub fn append(&mut self, piece: &SecureBuf) {
        let p = piece.as_bytes();
        if p.len() <= HEAD || self.wav.as_bytes()[22..36] != p[22..36] {
            return;
        }
        self.wav.extend(&p[HEAD..]);
        let n = (self.wav.len() - HEAD) as u32;
        let b = self.wav.as_mut_bytes();
        b[4..8].copy_from_slice(&(36 + n).to_le_bytes());
        b[40..44].copy_from_slice(&n.to_le_bytes());
    }
}

/// A WAV Windows can play from memory: 16-bit PCM with its real lengths (voice servers stream theirs with
/// "unknown" lengths, or send 32-bit float). Always a 44-byte header, then the samples.
pub fn playable(wav: SecureBuf) -> Result<SecureBuf, String> {
    let b = wav.as_bytes();
    if b.len() < 12 || &b[0..4] != b"RIFF" || &b[8..12] != b"WAVE" {
        return Err("the voice model didn't send a WAV".into());
    }
    let (mut fmt, mut data) = (None, None);
    let mut i = 12;
    while i + 8 <= b.len() {
        let id = &b[i..i + 4];
        let n = u32::from_le_bytes(b[i + 4..i + 8].try_into().unwrap()) as usize;
        let start = i + 8;
        if id == b"data" {
            // a streamed WAV says 0xFFFFFFFF: the data runs to the end
            data = Some(start..start.saturating_add(n).min(b.len()));
            break;
        }
        if id == b"fmt " && start + 16 <= b.len() {
            fmt = Some(start);
        }
        i = start.saturating_add(n + (n & 1));
    }
    let (Some(f), Some(d)) = (fmt, data) else { return Err("the voice model's WAV had no sound in it".into()) };
    let tag = u16::from_le_bytes([b[f], b[f + 1]]);
    let channels = u16::from_le_bytes([b[f + 2], b[f + 3]]).max(1);
    let rate = u32::from_le_bytes(b[f + 4..f + 8].try_into().unwrap());
    let bits = u16::from_le_bytes([b[f + 14], b[f + 15]]);
    // 0xFFFE (extensible): the real format is in its sub-format GUID's first two bytes
    let tag = if tag == 0xFFFE && f + 26 <= b.len() { u16::from_le_bytes([b[f + 24], b[f + 25]]) } else { tag };
    let samples = &b[d];
    let pcm: SecureBuf = match (tag, bits) {
        (1, 16) => {
            let mut p = SecureBuf::with_capacity(samples.len());
            p.extend(&samples[..samples.len() & !1]);
            p
        }
        (1, 24 | 32) => {
            let n = bits as usize / 8;
            let mut p = SecureBuf::with_capacity(samples.len() / n * 2);
            for s in samples.chunks_exact(n) {
                p.extend(&s[n - 2..]);
            }
            p
        }
        (3, 32) => {
            let mut p = SecureBuf::with_capacity(samples.len() / 2);
            for s in samples.chunks_exact(4) {
                let x = f32::from_le_bytes(s.try_into().unwrap()).clamp(-1.0, 1.0);
                p.extend(&((x * 32767.0) as i16).to_le_bytes());
            }
            p
        }
        _ => return Err(format!("the voice model's sound is in a format QwkChat can't play ({tag}, {bits}-bit)")),
    };
    Ok(from_pcm(pcm.as_bytes(), channels, rate))
}

/// One channel at `rate` or less, for a voice sample or for recognition.
pub fn mono(wav: &SecureBuf, rate: u32) -> SecureBuf {
    let b = wav.as_bytes();
    let channels = u16::from_le_bytes([b[22], b[23]]).max(1) as usize;
    let from = u32::from_le_bytes(b[24..28].try_into().unwrap()).max(1);
    let rate = rate.min(from);
    let frames = (b.len() - HEAD) / 2 / channels;
    let at = |i: usize| (0..channels).map(|c| { let o = HEAD + (i * channels + c) * 2; i16::from_le_bytes([b[o], b[o + 1]]) as f32 }).sum::<f32>() / channels as f32;
    let step = from as f64 / rate as f64;
    let n = (frames as f64 / step) as usize;
    let mut pcm = SecureBuf::with_capacity(n * 2);
    for k in 0..n {
        // the average of what each new sample stands for (a single one of them would let high tones fold down)
        let (lo, hi) = ((k as f64 * step) as usize, (((k + 1) as f64 * step).ceil() as usize).min(frames));
        let hi = if from == rate { lo + 1 } else { hi.max(lo + 1) };
        let v = (lo..hi).map(at).sum::<f32>() / (hi - lo) as f32;
        pcm.extend(&(v as i16).to_le_bytes());
    }
    from_pcm(pcm.as_bytes(), 1, rate)
}

/// A WAV around 16-bit samples.
pub fn from_pcm(pcm: &[u8], channels: u16, rate: u32) -> SecureBuf {
    let mut out = SecureBuf::with_capacity(pcm.len() + HEAD);
    let n = pcm.len() as u32;
    out.extend(b"RIFF");
    out.extend(&(36 + n).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(&16u32.to_le_bytes());
    out.extend(&1u16.to_le_bytes());
    out.extend(&channels.to_le_bytes());
    out.extend(&rate.to_le_bytes());
    out.extend(&(rate * channels as u32 * 2).to_le_bytes());
    out.extend(&(channels * 2).to_le_bytes());
    out.extend(&16u16.to_le_bytes());
    out.extend(b"data");
    out.extend(&n.to_le_bytes());
    out.extend(pcm);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_made_playable() {
        // a streamed 16-bit WAV with "unknown" lengths
        let mut w = SecureBuf::new();
        w.extend(b"RIFF\xff\xff\xff\xffWAVEfmt ");
        w.extend(&16u32.to_le_bytes());
        w.extend(&[1, 0, 1, 0]);
        w.extend(&24000u32.to_le_bytes());
        w.extend(&48000u32.to_le_bytes());
        w.extend(&[2, 0, 16, 0]);
        w.extend(b"data\xff\xff\xff\xff");
        w.extend(&[1, 0, 2, 0, 3, 0]);
        let p = playable(w).unwrap();
        let b = p.as_bytes();
        assert_eq!(u32::from_le_bytes(b[40..44].try_into().unwrap()), 6);
        assert_eq!(u32::from_le_bytes(b[4..8].try_into().unwrap()), 42);
        // 32-bit float becomes 16-bit
        let mut f = SecureBuf::new();
        f.extend(b"RIFF\0\0\0\0WAVEfmt ");
        f.extend(&16u32.to_le_bytes());
        f.extend(&[3, 0, 1, 0]);
        f.extend(&16000u32.to_le_bytes());
        f.extend(&64000u32.to_le_bytes());
        f.extend(&[4, 0, 32, 0]);
        f.extend(b"data");
        f.extend(&8u32.to_le_bytes());
        f.extend(&1.0f32.to_le_bytes());
        f.extend(&(-1.0f32).to_le_bytes());
        let p = playable(f).unwrap();
        assert_eq!(&p.as_bytes()[44..], &[0xff, 0x7f, 0x01, 0x80]);
        assert!(playable(SecureBuf::new()).is_err());
    }

    #[test]
    fn made_mono() {
        // stereo at 48 kHz: left 100, right 300, for 6 frames, becomes 3 samples of 200
        let pcm: Vec<u8> = (0..6).flat_map(|_| [100i16, 300]).flat_map(|s| s.to_le_bytes()).collect();
        let m = mono(&from_pcm(&pcm, 2, 48_000), 24_000);
        assert_eq!((m.len() - HEAD, &m.as_bytes()[HEAD..HEAD + 2], u32::from_le_bytes(m.as_bytes()[24..28].try_into().unwrap())), (6, &200i16.to_le_bytes()[..], 24_000));
        // never up
        assert_eq!(mono(&from_pcm(&pcm, 2, 16_000), 24_000).len() - HEAD, 12);
        // 24-bit samples keep their upper two bytes
        let mut w = from_pcm(&[9, 1, 2, 9, 3, 4], 1, 24_000);
        w.as_mut_bytes()[34] = 24;
        assert_eq!(&playable(w).unwrap().as_bytes()[HEAD..], &[1, 2, 3, 4]);
    }

    #[test]
    fn clips_join_and_know_their_length() {
        let piece = |n: usize| {
            let mut w = SecureBuf::new();
            w.extend(b"RIFF\0\0\0\0WAVEfmt ");
            w.extend(&16u32.to_le_bytes());
            w.extend(&[1, 0, 1, 0]);
            w.extend(&24000u32.to_le_bytes());
            w.extend(&48000u32.to_le_bytes());
            w.extend(&[2, 0, 16, 0]);
            w.extend(b"data");
            w.extend(&(n as u32).to_le_bytes());
            w.extend(&vec![7u8; n]);
            playable(w).unwrap()
        };
        let mut c = Clip::from_wav(piece(48000)).unwrap();
        c.append(&piece(96000));
        assert_eq!((c.secs(), c.label().as_str()), (3.0, "0:03"));
        // the joined clip is itself a valid WAV
        let again = Clip::from_wav(c.wav.clone()).unwrap();
        assert_eq!(again.wav.as_bytes(), c.wav.as_bytes());
        assert!(Clip::from_wav(SecureBuf::new()).is_err());
    }
}
