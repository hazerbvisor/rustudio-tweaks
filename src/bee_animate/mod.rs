//! **BeeAnimate** — Built directly on Rustudio's stock `AnimationClipEditor`
//! (`AnimationEditorPlugin`), enhanced with mobile UI fixes and Eclipse-style
//! animation tools while running side-by-side next to Clip Editor.

pub mod extras;
pub mod host;
pub mod ops;
pub mod ui;

#[cfg(test)]
mod tests;

pub use host::{BeeAnimatePlugin, CAPABILITY, PLUGIN_ID};
pub use ui::CollapseMode;
