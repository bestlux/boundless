//! Local selected-user shell-file broker contract. Paths never cross the peer wire.
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ShellFileDelivery {
    #[default]
    Clipboard,
    Drag,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ShellFileExchange {
    #[serde(default)]
    pub native_available: bool,
    pub clipboard_sequence: u64,
    /// Only present for a current single-file CF_HDROP selection made by this user.
    pub source_path: Option<String>,
    pub source_error: Option<String>,
    pub receipt_report: Option<ShellFileReceiptReport>,
    #[serde(default)]
    pub drag_events: Vec<ShellDragEvent>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShellFileReceiptReport {
    pub transfer_id: String,
    pub applied: bool,
    pub applied_sequence: Option<u64>,
    /// A bounded safe reason code, never an OS error containing a user path.
    pub reason: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ShellFileExchangeReply {
    pub accepted: bool,
    #[serde(default)]
    pub sharing_enabled: bool,
    #[serde(default)]
    pub policy_generation: Option<u64>,
    pub status: String,
    pub active_peer_id: Option<String>,
    pub receipt: Option<ShellFileReceipt>,
    pub edges: Vec<ShellFileEdge>,
    pub drag_commands: Vec<ShellDragCommand>,
    pub remote_drag_lease: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShellFileReceipt {
    pub transfer_id: String,
    pub path: String,
    pub expected_clipboard_sequence: u64,
    pub delivery: ShellFileDelivery,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShellFileEdge {
    pub edge: String,
    pub peer_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ShellDragEvent {
    SourceEntered {
        id: String,
        peer_id: String,
        edge: String,
        path: String,
    },
    SourceHandoffReady {
        id: String,
    },
    SourceReleased {
        id: String,
    },
    Cancelled {
        id: String,
    },
    RemotePrepared {
        id: String,
    },
    RemoteStarted {
        id: String,
    },
    RemoteFinished {
        id: String,
        dropped: bool,
        /// Native completion was observed and the receiver helper has released its file.
        /// A forced helper exit does not prove that an external drop target finished.
        #[serde(default)]
        completion_confirmed: bool,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ShellDragCommand {
    HandoffSource { id: String },
    SourceHandedOff { id: String },
    PrepareRemote { id: String, path: String },
    StartRemote { id: String },
    DropRemote { id: String },
    Cancel { id: String },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_remote_finish_does_not_authorize_staging_cleanup() {
        let exchange: ShellFileExchange = serde_json::from_str(
            r#"{"clipboard_sequence":0,"drag_events":[{"RemoteFinished":{"id":"drag","dropped":true}}]}"#,
        )
        .unwrap();
        assert!(matches!(
            exchange.drag_events.as_slice(),
            [ShellDragEvent::RemoteFinished {
                dropped: true,
                completion_confirmed: false,
                ..
            }]
        ));
    }

    #[test]
    fn remote_finish_preserves_completion_separately_from_drop_result() {
        for dropped in [false, true] {
            for completion_confirmed in [false, true] {
                let exchange = ShellFileExchange {
                    drag_events: vec![ShellDragEvent::RemoteFinished {
                        id: "drag".into(),
                        dropped,
                        completion_confirmed,
                    }],
                    ..Default::default()
                };
                let restored: ShellFileExchange =
                    serde_json::from_str(&serde_json::to_string(&exchange).unwrap()).unwrap();
                assert!(matches!(
                    restored.drag_events.as_slice(),
                    [ShellDragEvent::RemoteFinished {
                        dropped: restored_dropped,
                        completion_confirmed: restored_confirmed,
                        ..
                    }] if *restored_dropped == dropped && *restored_confirmed == completion_confirmed
                ));
            }
        }
    }
}
