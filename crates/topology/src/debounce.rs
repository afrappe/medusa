use std::time::{Duration, Instant};

use tracing::debug;

use crate::error::TopologyError;
use crate::graph::TopologyGraph;
use crate::model::{NodeState, SpatialPosition};
use crate::rca::RcaReport;

pub const DEFAULT_DEBOUNCE_WINDOW: Duration = Duration::from_secs(2);

/// A recent node state transition held inside the RCA correlation window.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingTransition {
    pub node_id: String,
    pub new_state: NodeState,
    pub position: Option<SpatialPosition>,
    pub observed_at: Instant,
}

/// Correlation window (*debounce*) that buffers recent state transitions before emitting
/// a consolidated RCA verdict, handling out-of-order reports where a child goes `Down`
/// milliseconds before its parent/upstream dependency.
#[derive(Debug)]
pub struct RcaDebouncer {
    window: Duration,
    window_opened_at: Option<Instant>,
    pending: Vec<PendingTransition>,
}

impl Default for RcaDebouncer {
    fn default() -> Self {
        Self {
            window: DEFAULT_DEBOUNCE_WINDOW,
            window_opened_at: None,
            pending: Vec::new(),
        }
    }
}

impl RcaDebouncer {
    pub fn new(window: Duration) -> Result<Self, TopologyError> {
        if window.is_zero() {
            return Err(TopologyError::ZeroDebounceWindow);
        }
        Ok(Self {
            window,
            window_opened_at: None,
            pending: Vec::new(),
        })
    }

    pub fn window(&self) -> Duration {
        self.window
    }

    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    /// Returns the instant at which the current correlation window closes, if open.
    pub fn deadline(&self) -> Option<Instant> {
        self.window_opened_at.map(|opened| opened + self.window)
    }

    /// Returns `true` when an open correlation window has elapsed at `now`.
    pub fn is_ready(&self, now: Instant) -> bool {
        self.window_opened_at
            .is_some_and(|opened| now.saturating_duration_since(opened) >= self.window)
    }

    /// Buffers a state transition inside the correlation window.
    /// If no window is open, anchors a new window starting at `now`.
    pub fn record_transition(
        &mut self,
        node_id: impl Into<String>,
        new_state: NodeState,
        position: Option<SpatialPosition>,
        now: Instant,
    ) {
        if self.window_opened_at.is_none() {
            self.window_opened_at = Some(now);
        }
        self.pending.push(PendingTransition {
            node_id: node_id.into(),
            new_state,
            position,
            observed_at: now,
        });
    }

    /// If the debounce window has closed by `now`, applies all buffered transitions to `graph`
    /// in arrival order and returns the consolidated [`RcaReport`].
    pub fn flush_if_ready(
        &mut self,
        graph: &mut TopologyGraph,
        now: Instant,
    ) -> Result<Option<RcaReport>, TopologyError> {
        if !self.is_ready(now) {
            return Ok(None);
        }

        let transitions = std::mem::take(&mut self.pending);
        self.window_opened_at = None;

        debug!(
            buffered_transitions = transitions.len(),
            window_ms = self.window.as_millis(),
            "closing RCA debounce window and consolidating verdict"
        );

        for transition in transitions {
            graph.set_node_state(
                &transition.node_id,
                transition.new_state,
                transition.position,
                transition.observed_at,
            )?;
        }

        Ok(Some(graph.analyze_rca()))
    }
}
