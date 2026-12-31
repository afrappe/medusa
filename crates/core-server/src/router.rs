use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use proto::server_frame::Payload as ServerPayload;
use proto::{DiagnosticCommand, DiagnosticResult, ServerFrame};
use tokio::sync::{mpsc, oneshot, RwLock};
use tracing::{debug, info, warn};

use crate::error::ServerError;

pub const DEFAULT_DIAGNOSTIC_TIMEOUT: Duration = Duration::from_secs(10);

/// Tracks connected mTLS agent command channels (strictly bounded) and in-flight
/// on-demand diagnostic requests with leak-free RAII cleanup.
#[derive(Debug, Default)]
pub struct AgentSessionRegistry {
    sessions: RwLock<HashMap<String, mpsc::Sender<ServerFrame>>>,
    pending_diagnostics: Mutex<HashMap<String, oneshot::Sender<DiagnosticResult>>>,
    next_request_seq: AtomicU64,
}

impl AgentSessionRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a bounded command sender for an authenticated agent `node_id`.
    pub async fn register_session(&self, node_id: String, tx: mpsc::Sender<ServerFrame>) {
        let mut sessions = self.sessions.write().await;
        sessions.insert(node_id.clone(), tx);
        debug!(node_id = %node_id, connected_agents = sessions.len(), "registered agent session");
    }

    /// Unregisters the session only if it still points to the same channel (preventing an old
    /// disconnecting stream from evicting a newly reconnected session).
    pub async fn unregister_session(&self, node_id: &str, tx: &mpsc::Sender<ServerFrame>) {
        let mut sessions = self.sessions.write().await;
        let should_remove = sessions
            .get(node_id)
            .is_some_and(|existing| existing.same_channel(tx));
        if should_remove {
            sessions.remove(node_id);
            debug!(node_id = %node_id, connected_agents = sessions.len(), "unregistered agent session");
        }
    }

    /// Lists currently connected agent `node_id`s (sorted deterministically).
    pub async fn connected_agents(&self) -> Vec<String> {
        let sessions = self.sessions.read().await;
        let mut ids: Vec<String> = sessions.keys().cloned().collect();
        ids.sort();
        ids
    }

    /// Returns the number of currently pending diagnostic requests (for observability and leak tests).
    pub fn pending_diagnostics_count(&self) -> usize {
        self.pending_diagnostics
            .lock()
            .map_or(0, |pending| pending.len())
    }

    /// Resolves a pending diagnostic request upon receiving `DiagnosticResult` from an agent.
    pub fn complete_diagnostic(&self, result: DiagnosticResult) -> bool {
        let tx = self
            .pending_diagnostics
            .lock()
            .ok()
            .and_then(|mut pending| pending.remove(&result.request_id));

        if let Some(sender) = tx {
            let request_id = result.request_id.clone();
            if sender.send(result).is_ok() {
                debug!(request_id = %request_id, "delivered DiagnosticResult to waiting caller");
                return true;
            }
        }

        false
    }

    /// Dispatches a `DiagnosticCommand` to a connected agent over its bounded gRPC stream and
    /// awaits its `DiagnosticResult` with a strict timeout. Always removes the pending entry
    /// on timeout, delivery failure, disconnect, or future cancellation.
    pub async fn dispatch_diagnostic(
        &self,
        node_id: &str,
        plugin_name: &str,
        args_json: Vec<u8>,
        timeout: Duration,
    ) -> Result<DiagnosticResult, ServerError> {
        let cmd_tx = {
            let sessions = self.sessions.read().await;
            sessions.get(node_id).cloned()
        }
        .ok_or_else(|| ServerError::AgentNotConnected(node_id.to_owned()))?;

        let seq = self.next_request_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let request_id = format!("diag-{node_id}-{seq}");

        let (resp_tx, resp_rx) = oneshot::channel::<DiagnosticResult>();
        {
            let mut pending = self.pending_diagnostics.lock().map_err(|_| {
                ServerError::InvalidConfig("pending diagnostics lock poisoned".to_owned())
            })?;
            pending.insert(request_id.clone(), resp_tx);
        }

        // RAII guard ensures `request_id` is ALWAYS purged from `pending_diagnostics` on exit.
        let _cleanup_guard = PendingDiagnosticGuard {
            pending: &self.pending_diagnostics,
            request_id: request_id.clone(),
        };

        let frame = ServerFrame {
            ack_sequence_id: 0,
            payload: Some(ServerPayload::DiagnosticCmd(DiagnosticCommand {
                request_id: request_id.clone(),
                plugin_name: plugin_name.to_owned(),
                args_json,
            })),
        };

        info!(
            node_id = %node_id,
            plugin_name = %plugin_name,
            request_id = %request_id,
            timeout_ms = timeout.as_millis(),
            "dispatching DiagnosticCommand to edge-agent"
        );

        match tokio::time::timeout(timeout, cmd_tx.send(frame)).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => {
                return Err(ServerError::AgentCommandDeliveryFailed(node_id.to_owned()));
            }
            Err(_) => {
                warn!(
                    node_id = %node_id,
                    request_id = %request_id,
                    "timed out queuing DiagnosticCommand into agent command channel"
                );
                return Err(ServerError::DiagnosticTimeout {
                    node_id: node_id.to_owned(),
                    request_id,
                    timeout_ms: u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
                });
            }
        }

        match tokio::time::timeout(timeout, resp_rx).await {
            Ok(Ok(result)) => Ok(result),
            Ok(Err(_)) => Err(ServerError::DiagnosticCancelled {
                node_id: node_id.to_owned(),
                request_id,
            }),
            Err(_) => {
                warn!(
                    node_id = %node_id,
                    request_id = %request_id,
                    "timed out waiting for DiagnosticResult from agent"
                );
                Err(ServerError::DiagnosticTimeout {
                    node_id: node_id.to_owned(),
                    request_id,
                    timeout_ms: u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
                })
            }
        }
    }
}

struct PendingDiagnosticGuard<'a> {
    pending: &'a Mutex<HashMap<String, oneshot::Sender<DiagnosticResult>>>,
    request_id: String,
}

impl Drop for PendingDiagnosticGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut pending) = self.pending.lock() {
            pending.remove(&self.request_id);
        }
    }
}
