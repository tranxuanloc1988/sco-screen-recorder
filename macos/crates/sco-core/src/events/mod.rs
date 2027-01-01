//! Session events surfaced to the UI (state changes, stats, errors).

use crate::session::{LatencyStats, State};

#[derive(Clone, Debug)]
pub enum SessionEvent {
    StateChanged(State),
    Stats(LatencyStats),
    /// Device readiness line during PREPARING (V3 preparing_status).
    PreparingStatus(String),
    Error(String),
}
