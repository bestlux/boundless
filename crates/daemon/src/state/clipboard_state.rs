use std::collections::{HashMap, HashSet, VecDeque};

use tokio::sync::RwLock;

use core_clipboard::ClipboardPayload;

#[derive(Debug, Clone)]
pub struct PendingRemoteClipboardPayload {
    pub peer_id: String,
    pub payload: ClipboardPayload,
    pub hash: String,
    pub retry_count: u8,
}

#[derive(Debug, Clone)]
pub(super) struct ClipboardReplayState {
    pub(super) payload: peer_transport::OutboundPayload,
    pub(super) hash: String,
    pub(super) source_peer_ids: HashSet<String>,
    pub(super) scheduled_peer_ids: HashSet<String>,
    pub(super) inflight_peer_ids: HashSet<String>,
}

#[derive(Debug, Default)]
pub(super) struct ClipboardSyncState {
    pub(super) last_status: String,
    pub(super) last_reason: String,
    pub(super) last_observed_hash: Option<String>,
    pub(super) suppress_echo_hash: Option<String>,
    pub(super) pending_remote: VecDeque<PendingRemoteClipboardPayload>,
    pub(super) broker_inflight_remote: Option<PendingRemoteClipboardPayload>,
    // At most one ordinary native write can already have left this broker.
    // Keep only its identity after file supersession, until its receipt arrives.
    pub(super) retired_broker_apply: Option<(String, String)>,
    pub(super) pending_replay: Option<ClipboardReplayState>,
    pub(super) obsolete_inflight_replay_hashes_by_peer: HashMap<String, HashSet<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ClipboardSharingPolicy {
    pub(crate) enabled: bool,
    pub(crate) generation: u64,
}

impl ClipboardSharingPolicy {
    pub(crate) fn new(enabled: bool) -> Self {
        Self {
            enabled,
            generation: 1,
        }
    }
}

#[derive(Debug)]
pub(super) struct ClipboardState {
    pub(super) policy: RwLock<ClipboardSharingPolicy>,
    pub(super) sync: RwLock<ClipboardSyncState>,
    // Serialize image/text and shell-file observations from the same desktop.
    pub(super) observation: tokio::sync::Mutex<()>,
}

impl ClipboardState {
    pub(super) fn new(enabled: bool) -> Self {
        Self {
            policy: RwLock::new(ClipboardSharingPolicy::new(enabled)),
            sync: RwLock::default(),
            observation: tokio::sync::Mutex::default(),
        }
    }

    pub(super) async fn clear(&self) {
        *self.sync.write().await = ClipboardSyncState::default();
    }
}
