//! Single-endpoint gateway for Claude Code in front of several
//! Anthropic-API-compatible backends.
//!
//! All behaviour lives here. `src/main.rs` only parses the command line and
//! calls into this crate.

pub mod activity;
pub mod anthropic;
pub mod body_field;
pub mod build_info;
pub mod cli;
pub mod config;
pub mod credential;
pub mod intercept;
pub mod ir;
pub mod observability;
pub mod openai;
pub(crate) mod private_fs;
pub(crate) mod process;
pub mod routing;
pub mod server;
pub mod service;
pub mod sse;
pub mod stats;
pub(crate) mod text;
pub mod translate;
pub mod upstream;
