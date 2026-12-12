//! Loot: boxes, items, charms and curses.
pub mod db;
pub mod def;
pub mod drops;
pub(crate) mod record;

pub use db::{BoxRow, EffectRow, EffectStatus, ItemRow, ItemState, NewEffect};
pub use def::*;
