//! Orchestration: the layer above a single agent run. For now this is the
//! worktree lifecycle that lets several write-capable runs share a project
//! without sharing a working tree.

pub mod worktree;
