//! Music Version Control: checkpoints, versions, musical merges and review for
//! songs, on the open format in `SPEC.md`.
//!
//! ```no_run
//! # fn main() -> anyhow::Result<()> {
//! let song = mvc::Workspace::find(Some("Song.vibe"))?;
//! let tip = song.tip()?.expect("a checkpoint");
//! for change in mvc::diff::diff(&song.store, None, &song.store.root(&tip)?)? {
//!     println!("{} {}", change.label, change.detail());
//! }
//! # Ok(())
//! # }
//! ```
pub mod bisect;
pub mod check;
pub mod cli;
pub mod diff;
mod disk;
pub mod edit;
pub mod error;
pub mod git;
pub mod history;
pub mod json;
pub mod keys;
pub mod log;
pub mod merge;
pub mod midi;
pub mod ops;
pub mod remote;
pub mod request;
pub mod schema;
pub mod song;
pub mod store;
pub mod workspace;

pub use store::{Refs, Store};
pub use workspace::Workspace;
