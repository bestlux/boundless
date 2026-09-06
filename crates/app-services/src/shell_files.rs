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
