//! sco-core — platform-free recording session engine.
//!
//! Holds the session state machine, configuration, pipeline
//! orchestration and event model. Mirrors the V3 `recorder-core`
//! semantics with platform types replaced by macOS-neutral ids.
//! No Windows API, no Apple framework imports here — the media
//! backends live behind traits in the sibling crates and are
//! injected by the platform layer.

pub mod config;
pub mod events;
pub mod pipeline;
pub mod session;
