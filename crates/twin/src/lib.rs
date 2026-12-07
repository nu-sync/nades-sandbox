//! Clean-room digital twin map renderer (`nades-twin`) built alongside `crates/render` for 1:1 CS2
//! visual parity (`docs/realism/architecture.md`).

pub mod quality;
pub mod renderer;
pub mod upload;

pub use quality::{AoMode, Quality, QualityConfig};
pub use renderer::{DebugView, TwinMap, TwinTargets};
