//! Stands in for the private module (`private/theater.rs`, two agents playing a scene) in builds without it.

use crate::App;
use crate::session::Session;
use crate::voices::Who;

#[derive(Default)]
pub struct Stage;

impl Stage {
    pub fn is_on(&self) -> bool {
        false
    }

    pub fn voice(&self) -> Option<(Who, String)> {
        None
    }
}

pub fn sync(_: &mut App) {}
pub fn set_offered(_: &mut App, _: bool) {}
pub fn set_on(_: &mut App, _: bool) {}
pub fn set_actor(_: &mut App, _: usize, _: &str) {}
pub fn reset(_: &mut App) {}
pub fn go(_: &mut App) {}
pub fn hush(_: &mut App) {}
pub fn direct(_: &mut App, _: &str) -> Option<bool> {
    None
}
pub fn swap_home(_: &mut App) {}
pub fn rewrite(_: &App, _: &mut Session) {}
pub fn turn_over(_: &mut App, _: bool) {}
pub fn quiet(_: &mut App) {}
pub fn open_cast(_: &mut App, _: i32) {}
pub fn set_cast(_: &mut App, _: &str, _: &str) {}
pub fn edit_actor(_: &mut App) {}
pub fn as_actor<T>(a: &mut App, _: usize, f: impl FnOnce(&mut App) -> T) -> T {
    f(a)
}
pub fn opened(_: &mut App) {}
