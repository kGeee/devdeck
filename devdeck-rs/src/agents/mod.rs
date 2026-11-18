//! Agent runs: Claude Code, Codex and Gemini CLIs driven headlessly, with
//! their streams normalised into one session model.

pub mod adapters;
pub mod graph;
pub mod inbox;
pub mod manager;
pub mod noon;
pub mod providers;
pub mod setup;
pub mod tools;
pub mod transcripts;
pub mod types;

pub use manager::agents;
