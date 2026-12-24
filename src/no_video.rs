//! Stands in for `video.rs` in builds without the video extension.

use std::sync::atomic::AtomicBool;

use crate::audio::Src;
use crate::media::Frame;

pub const HERE: bool = false;

pub fn times(_: f64, _: f64) -> Vec<f64> {
    Vec::new()
}

pub fn length(_: &Src) -> Option<f64> {
    None
}

pub fn frames(_: &Src, _: &[f64], _: &AtomicBool) -> Result<Vec<Frame>, String> {
    Err("This build has no video.".into())
}
