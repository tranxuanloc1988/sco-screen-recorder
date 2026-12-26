//! sco-ffi — C ABI between the Rust engine and the Swift app.
//!
//! Ownership rules (see AGENTS.md):
//! - Session handles are opaque `*mut` pointers owned by Rust; the
//!   Swift side must call `sco_session_free` exactly once.
//! - Frame/audio callbacks fire on engine threads, never the main
//!   thread. Swift must hop to its own queue before touching AppKit.
//! - Strings cross as `*const c_char` borrowed for the call duration.

use std::ffi::c_char;

/// Opaque session handle.
#[repr(C)]
pub struct ScoSession {
    _private: [u8; 0],
}

/// Outcome of one FFI call — mirrors SessionReport at the boundary.
#[repr(C)]
pub struct ScoResult {
    pub ok: bool,
    /// Borrowed error message when `ok == false`; valid until the next
    /// FFI call on the same session.
    pub error: *const c_char,
}

// Public C ABI — implementations land in P2+ as backends appear.
// Declared here so Swift bindings (module.map / bridging header) can be
// generated now and stay stable while internals fill in.
//
// #[no_mangle] pub extern "C" fn sco_session_start(...) -> *mut ScoSession
// #[no_mangle] pub extern "C" fn sco_session_pause(*mut ScoSession) -> ScoResult
// #[no_mangle] pub extern "C" fn sco_session_resume(*mut ScoSession) -> ScoResult
// #[no_mangle] pub extern "C" fn sco_session_stop(*mut ScoSession) -> ScoResult
// #[no_mangle] pub extern "C" fn sco_session_free(*mut ScoSession)
// #[no_mangle] pub extern "C" fn sco_list_displays() -> ...
// #[no_mangle] pub extern "C" fn sco_list_audio_inputs() -> ...
// #[no_mangle] pub extern "C" fn sco_list_cameras() -> ...
