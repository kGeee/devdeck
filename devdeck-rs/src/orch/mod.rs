//! Orchestration: the layer above a single agent run. For now this is the
//! worktree lifecycle that lets several write-capable runs share a project
//! without sharing a working tree, and the bridge that lets a Claude run hand
//! tasks to Gemini workers.

pub mod bridge;
pub mod worktree;
