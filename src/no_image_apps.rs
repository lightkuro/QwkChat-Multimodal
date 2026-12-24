//! Stands in for the private module (`private/image_apps.rs`) in builds without it.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use serde_json::{Value, json};

use crate::App;

#[derive(Default)]
pub struct State;

pub fn is_tool(_: &str) -> bool {
    false
}
pub fn poll(_: Option<u16>) {}
pub fn seen(_: &mut App, _: ()) {}
pub fn links(_: &App) -> Value {
    json!([])
}
pub fn sync(_: &mut App) {}
pub fn set_for(_: &mut App, _: &str) {}
pub fn open(_: &mut App, _: &str) {}
pub fn make_helper(_: &mut App) {}
pub fn helper_chat(_: &mut App) -> bool {
    false
}
pub fn offered(_: &App) -> bool {
    false
}
pub fn new_turn(_: &mut App) {}
pub fn tools(_: &App) -> Vec<Value> {
    Vec::new()
}
pub fn note() -> &'static str {
    ""
}
pub fn subject(_: &str, _: &Value) -> String {
    String::new()
}
pub fn call(_: &mut App, _: usize, _: &str, _: &Value, _: &Arc<AtomicBool>) {}
pub fn phone_ask(_: &App, _: usize) -> Option<u64> {
    None
}
pub fn phone_answer(_: &mut App, _: u64, _: bool) {}
pub fn answered(_: &mut App, _: usize, _: Arc<AtomicBool>, _: bool) {}
