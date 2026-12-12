//! Loot: boxes, items, charms and curses.
pub mod db;
pub mod def;

pub use db::{BoxRow, EffectRow, EffectStatus, ItemRow, ItemState, NewEffect};
pub use def::*;
