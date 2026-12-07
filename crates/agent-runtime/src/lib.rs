#![cfg(unix)]

//! Process execution, publishing, and notification delivery for research runs.
//!
//! This crate has no UI toolkit dependency. It is used by the macOS desktop app
//! for local execution and by `planning-server` for headless execution.

pub mod codex;
pub mod diagram_renderer;
pub mod dispatch_admission;
pub mod ego;
pub mod notification;
pub mod opencode;
pub mod recovery;
pub mod report_git;
pub mod report_html;
pub mod report_publish;
pub mod research_runtime;
pub mod search;

pub use planning_core::dispatch_intent;
