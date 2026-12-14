use sha2::{Digest, Sha256};
use std::io::{Read, Seek};

use super::*;

// In addition to the count limit, retain at most two maximum-size images in
// the pending queue. One separate broker inflight image and the current replay
// snapshot are each independently bounded by the encoded image policy.
const MAX_PENDING_CLIPBOARD_BYTES: usize = 2 * core_clipboard::MAX_ENCODED_IMAGE_BYTES;

fn clipboard_payload_bytes(payload: &ClipboardPayload) -> usize {
    match payload {
        ClipboardPayload::Text(text) => text.len(),
        ClipboardPayload::Image(bytes) => bytes.len(),
    }
}

fn validated_clipboard_payload_hash(payload: &ClipboardPayload) -> Result<String> {
    if let ClipboardPayload::Image(image_bmp) = payload {
        validate_image_payload(image_bmp).context("invalid clipboard image payload")?;
    }
    validate_payload(ClipboardPolicy::default(), payload)?;
    Ok(payload_hash_hex(payload))
}

fn pending_clipboard_bytes(queue: &VecDeque<PendingRemoteClipboardPayload>) -> usize {
    queue
        .iter()
        .map(|item| clipboard_payload_bytes(&item.payload))
        .sum()
}

// A started blocking operation cannot be cancelled with its awaiting RPC.
// Keep its slot on that worker until the opened handle can take ownership.
pub(super) async fn open_outbound_source_with_capacity<F>(
    user_io: &platform_windows::user_io::UserIoLease,
    handle_permit: tokio::sync::OwnedSemaphorePermit,
    open: F,
) -> Result<(
    std::fs::File,
    std::fs::Metadata,
    tokio::sync::OwnedSemaphorePermit,
)>
where
    F: FnOnce() -> Result<(std::fs::File, std::fs::Metadata)> + Send + 'static,
{
    user_io
        .run_sync(move || {
            let (file, metadata) = open()?;
            Ok((file, metadata, handle_permit))
        })
        .await
}

pub(crate) struct ReservedIncomingFile {
    pub(crate) sanitized_name: String,
    pub(crate) final_path: PathBuf,
    pub(crate) temp_path: PathBuf,
    pub(crate) temp_file: tokio::fs::File,
    pub(crate) user_io: platform_windows::user_io::UserIoLease,
    pub(crate) drag_staging: Option<platform_windows::user_io::OwnedDragStaging>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LocalClipboardObservationOutcome {
    Accepted { delivered: bool },
    SuppressedEcho,
    Duplicate,
    Disabled,
}

impl LocalClipboardObservationOutcome {
    fn delivered(self) -> bool {
        matches!(self, Self::Accepted { delivered: true })
    }

    pub(super) fn supersedes_remote(self) -> bool {
        // A same-hash observation with a new broker sequence is an explicit
        // user recopy. The caller gates this with sequence idempotence, so a
        // response-loss retry cannot become a false superseding update.
        matches!(self, Self::Accepted { .. } | Self::Duplicate)
    }
}

#[derive(Debug)]
#[allow(dead_code)]
pub(crate) struct OutgoingInputQueueReport {
    enqueued: bool,
    depth: usize,
    dropped: Option<(u64, &'static str)>,
    coalesced: Option<(u64, u64, usize)>,
    high_water: Option<usize>,
}

fn drain_queue_up_to(
    queue: &mut VecDeque<OutboundPayload>,
    max_payloads: usize,
) -> Vec<OutboundPayload> {
    if max_payloads == 0 || queue.is_empty() {
        return Vec::new();
    }
    let drain_count = queue.len().min(max_payloads);
    queue.drain(..drain_count).collect()
}

fn outbound_payload_from_clipboard_payload(payload: &ClipboardPayload) -> OutboundPayload {
    match payload {
        ClipboardPayload::Text(text) => OutboundPayload::ClipboardText { text: text.clone() },
        ClipboardPayload::Image(image_bmp) => OutboundPayload::ClipboardImage {
            image_bmp: Arc::from(image_bmp.as_slice()),
        },
    }
}

fn clipboard_payload_hash_from_outbound_payload(payload: &OutboundPayload) -> Option<String> {
    match payload {
        OutboundPayload::ClipboardText { text } => Some(core_clipboard::text_hash_hex(text)),
        OutboundPayload::ClipboardImage { image_bmp } => {
            Some(core_clipboard::image_hash_hex(image_bmp))
        }
        OutboundPayload::ClipboardImageCursor { image_bmp, .. } => {
            Some(core_clipboard::image_hash_hex(image_bmp))
        }
        _ => None,
    }
}

fn retain_latest_outbound_clipboard_payload(queue: &mut VecDeque<OutboundPayload>) {
    let Some(latest_clipboard_index) = queue.iter().rposition(OutboundPayload::is_clipboard) else {
        return;
    };

    let mut index = 0usize;
    queue.retain(|payload| {
        let keep = !payload.is_clipboard() || index == latest_clipboard_index;
        index = index.saturating_add(1);
        keep
    });
}

fn outbound_input_move_only_delta(payload: &OutboundPayload) -> Option<(u64, i64, i32, i32)> {
    let OutboundPayload::InputFrame {
        sequence,
        timestamp_unix_ms,
        events,
    } = payload
    else {
        return None;
    };

    let mut dx = 0i32;
    let mut dy = 0i32;
    let mut saw_event = false;
    for event in events {
        let InputEvent::MouseMove {
            dx: event_dx,
            dy: event_dy,
        } = event
        else {
            return None;
        };
        dx = dx.saturating_add(*event_dx);
        dy = dy.saturating_add(*event_dy);
        saw_event = true;
    }

    saw_event.then_some((*sequence, *timestamp_unix_ms, dx, dy))
}

fn replace_outbound_input_move_only(
    payload: &mut OutboundPayload,
    sequence: u64,
    timestamp_unix_ms: i64,
    dx: i32,
    dy: i32,
) -> usize {
    let OutboundPayload::InputFrame {
        sequence: payload_sequence,
        timestamp_unix_ms: payload_timestamp,
        events,
    } = payload
    else {
        return 0;
    };

    *payload_sequence = sequence;
    *payload_timestamp = timestamp_unix_ms;
    *events = if dx == 0 && dy == 0 {
        Vec::new()
    } else {
        vec![InputEvent::MouseMove { dx, dy }]
    };
    events.len()
}

fn try_coalesce_outgoing_input_back(
    queue: &mut VecDeque<OutboundPayload>,
    newer: &OutboundPayload,
) -> Option<(u64, u64, usize)> {
    let (older_sequence, _, older_dx, older_dy) = outbound_input_move_only_delta(queue.back()?)?;
    let (newer_sequence, newer_timestamp, newer_dx, newer_dy) =
        outbound_input_move_only_delta(newer)?;
    let merged_dx = older_dx.saturating_add(newer_dx);
    let merged_dy = older_dy.saturating_add(newer_dy);
    let merged_event_count = replace_outbound_input_move_only(
        queue.back_mut()?,
        newer_sequence,
        newer_timestamp,
        merged_dx,
        merged_dy,
    );
    if merged_event_count == 0 {
        queue.pop_back();
    }
    Some((older_sequence, newer_sequence, merged_event_count))
}

fn try_coalesce_outgoing_input_front(
    queue: &mut VecDeque<OutboundPayload>,
    older: &OutboundPayload,
) -> Option<(u64, u64, usize)> {
    let (older_sequence, _, older_dx, older_dy) = outbound_input_move_only_delta(older)?;
    let (newer_sequence, newer_timestamp, newer_dx, newer_dy) =
        outbound_input_move_only_delta(queue.front()?)?;
    let merged_dx = older_dx.saturating_add(newer_dx);
    let merged_dy = older_dy.saturating_add(newer_dy);
    let merged_event_count = replace_outbound_input_move_only(
        queue.front_mut()?,
        newer_sequence,
        newer_timestamp,
        merged_dx,
        merged_dy,
    );
    if merged_event_count == 0 {
        queue.pop_front();
    }
    Some((older_sequence, newer_sequence, merged_event_count))
}

fn remove_oldest_coalescible_outgoing_input(queue: &mut VecDeque<OutboundPayload>) -> Option<u64> {
    let index = queue
        .iter()
        .position(|payload| outbound_input_move_only_delta(payload).is_some())?;
    queue.remove(index).and_then(|payload| {
        let OutboundPayload::InputFrame { sequence, .. } = payload else {
            return None;
        };
        Some(sequence)
    })
}

impl AppState {
    pub(crate) async fn clipboard_sharing_policy(
        &self,
    ) -> tokio::sync::RwLockReadGuard<'_, ClipboardSharingPolicy> {
        self.clipboard.policy.read().await
    }

    pub(super) async fn observe_local_shell_clipboard(&self, sequence: u64) {
        let _observation = self.clipboard.observation.lock().await;
        if !self.shell_source_sequence_is_current(sequence).await {
            return;
        }
        if !self.input_broker.accept_local_clipboard_sequence(sequence) {
            return;
        }
        let peers = self.connected_peer_ids().await;
        let mut sync = self.clipboard.sync.write().await;
        if let Some(previous) = sync.pending_replay.take() {
            // Include the ordinary fanout, whose cursor may already have left
            // the state queue, as well as reconnect replay deliveries.
            for peer in peers.into_iter().chain(previous.inflight_peer_ids) {
                sync.obsolete_inflight_replay_hashes_by_peer
                    .entry(peer)
                    .or_default()
                    .insert(previous.hash.clone());
            }
        }
        sync.last_observed_hash = None;
        sync.suppress_echo_hash = None;
        sync.pending_remote.clear();
        sync.broker_inflight_remote = None;
        sync.retired_broker_apply = None;
        drop(sync);
        self.prune_stale_outgoing_clipboard_payloads().await;
    }

    pub(crate) async fn supersede_remote_clipboard_with_shell(&self, peer_id: &str) {
        let _observation = self.clipboard.observation.lock().await;
        let peers = self.connected_peer_ids().await;
        let mut sync = self.clipboard.sync.write().await;
        self.pin_shell_source_before_remote_intent().await;
        if let Some(previous) = sync.pending_replay.take() {
            for peer in peers.into_iter().chain(previous.inflight_peer_ids) {
                sync.obsolete_inflight_replay_hashes_by_peer
                    .entry(peer)
                    .or_default()
                    .insert(previous.hash.clone());
            }
        }
        sync.last_observed_hash = None;
        sync.suppress_echo_hash = None;
        sync.pending_remote.retain(|item| item.peer_id != peer_id);
        if sync
            .broker_inflight_remote
            .as_ref()
            .is_some_and(|item| item.peer_id == peer_id)
        {
            let item = sync
                .broker_inflight_remote
                .take()
                .expect("matched inflight");
            sync.retired_broker_apply = Some((item.peer_id, item.hash));
        }
        drop(sync);
        self.prune_stale_outgoing_clipboard_payloads().await;
    }

    pub(super) async fn discard_unreported_retired_clipboard_apply(&self) {
        // The ordinary broker submits exchanges serially, after its native
        // writer returns. No report means the retired reply was lost/deferred
        // before any write started; there is no native mutation to reconcile.
        self.clipboard.sync.write().await.retired_broker_apply = None;
    }

    pub(crate) async fn set_clipboard_status(&self, status: &str, reason: &str) {
        let mut sync = self.clipboard.sync.write().await;
        sync.last_status = status.to_string();
        sync.last_reason = reason.to_string();
    }

    fn capture_obsolete_inflight_replay(
        sync: &mut ClipboardSyncState,
        replay: &ClipboardReplayState,
    ) {
        for peer_id in &replay.inflight_peer_ids {
            sync.obsolete_inflight_replay_hashes_by_peer
                .entry(peer_id.clone())
                .or_default()
                .insert(replay.hash.clone());
        }
    }

    pub(super) async fn prune_stale_outgoing_clipboard_payloads(&self) {
        let mut queue_map = self.transport.outgoing_bulk_payloads.write().await;
        queue_map.retain(|_, queue| {
            queue.retain(|payload| !payload.is_clipboard());
            !queue.is_empty()
        });
    }

    async fn store_latest_clipboard_replay(
        &self,
        payload: OutboundPayload,
        hash: String,
        source_peer_ids: HashSet<String>,
    ) {
        let mut sync = self.clipboard.sync.write().await;
        let previous = sync.pending_replay.clone();
        if let Some(previous) = previous.as_ref() {
            Self::capture_obsolete_inflight_replay(&mut sync, previous);
        }
        sync.pending_replay = Some(ClipboardReplayState {
            payload,
            hash: hash.clone(),
            source_peer_ids,
            scheduled_peer_ids: HashSet::new(),
            inflight_peer_ids: HashSet::new(),
        });
        sync.last_observed_hash = Some(hash);
    }

    pub(crate) async fn should_drop_obsolete_inflight_clipboard_payload(
        &self,
        peer_id: &str,
        payload: &OutboundPayload,
    ) -> bool {
        let mut sync = self.clipboard.sync.write().await;
        let Some(obsolete_hashes) = sync
            .obsolete_inflight_replay_hashes_by_peer
            .get_mut(peer_id)
        else {
            return false;
        };
        // Most cursor requeues have no obsolete replay to compare. Avoid
        // hashing the complete 16 MiB image once per 8 KiB chunk in that case.
        let Some(hash) = clipboard_payload_hash_from_outbound_payload(payload) else {
            return false;
        };
        if !obsolete_hashes.remove(hash.as_str()) {
            return false;
        }
        if obsolete_hashes.is_empty() {
            sync.obsolete_inflight_replay_hashes_by_peer.remove(peer_id);
        }
        true
    }

    pub(crate) async fn has_current_clipboard_replay_delivery_pending_for_peer(
        &self,
        peer_id: &str,
    ) -> bool {
        let replay_state = {
            let sync = self.clipboard.sync.read().await;
            sync.pending_replay.clone()
        };
        let Some(replay_state) = replay_state else {
            return false;
        };
        if replay_state.source_peer_ids.contains(peer_id)
            || replay_state.scheduled_peer_ids.contains(peer_id)
            || replay_state.inflight_peer_ids.contains(peer_id)
        {
            return true;
        }

        let queue_map = self.transport.outgoing_bulk_payloads.read().await;
        queue_map.get(peer_id).is_some_and(|queue| {
            queue.iter().any(|payload| {
                clipboard_payload_hash_from_outbound_payload(payload)
                    .is_some_and(|hash| hash == replay_state.hash)
            })
        })
    }

    pub(crate) async fn schedule_pending_clipboard_replay_for_peer(&self, peer_id: &str) -> bool {
        let mut sync = self.clipboard.sync.write().await;
        let Some(replay) = sync.pending_replay.as_mut() else {
            return false;
        };
        if replay.source_peer_ids.contains(peer_id)
            || replay.scheduled_peer_ids.contains(peer_id)
            || replay.inflight_peer_ids.contains(peer_id)
        {
            return false;
        }
        replay.scheduled_peer_ids.insert(peer_id.to_string())
    }

    pub(crate) async fn clear_pending_clipboard_replay_for_peer(&self, peer_id: &str) {
        let mut sync = self.clipboard.sync.write().await;
        let Some(replay) = sync.pending_replay.as_mut() else {
            return;
        };
        replay.scheduled_peer_ids.remove(peer_id);
        replay.inflight_peer_ids.remove(peer_id);
    }

    pub(crate) async fn clear_obsolete_inflight_clipboard_replays_for_peer(&self, peer_id: &str) {
        self.clipboard
            .sync
            .write()
            .await
            .obsolete_inflight_replay_hashes_by_peer
            .remove(peer_id);
    }

    async fn take_scheduled_clipboard_replay_for_peer(
        &self,
        peer_id: &str,
    ) -> Option<OutboundPayload> {
        let mut sync = self.clipboard.sync.write().await;
        let replay = sync.pending_replay.as_mut()?;
        if !replay.scheduled_peer_ids.remove(peer_id) {
            return None;
        }
        replay.inflight_peer_ids.insert(peer_id.to_string());
        Some(replay.payload.clone())
    }

    async fn restore_replayed_clipboard_payload(
        &self,
        peer_id: &str,
        payload: &OutboundPayload,
    ) -> bool {
        if !matches!(
            payload,
            OutboundPayload::ClipboardText { .. } | OutboundPayload::ClipboardImage { .. }
        ) {
            return false;
        }
        let Some(hash) = clipboard_payload_hash_from_outbound_payload(payload) else {
            return false;
        };

        let mut sync = self.clipboard.sync.write().await;
        let Some(replay) = sync.pending_replay.as_mut() else {
            return false;
        };
        if replay.hash != hash || !replay.inflight_peer_ids.remove(peer_id) {
            return false;
        }
        replay.scheduled_peer_ids.insert(peer_id.to_string());
        true
    }

    pub(crate) async fn queue_outgoing_bulk_payload(
        &self,
        peer_id: &str,
        payload: OutboundPayload,
    ) {
        {
            let mut queue_map = self.transport.outgoing_bulk_payloads.write().await;
            queue_map
                .entry(peer_id.to_string())
                .or_default()
                .push_back(payload);
            if let Some(queue) = queue_map.get_mut(peer_id) {
                retain_latest_outbound_clipboard_payload(queue);
            }
        }
        self.notify_outgoing_flush_signal();
    }

    pub(crate) async fn queue_outgoing_input_payload(
        &self,
        peer_id: &str,
        payload: OutboundPayload,
    ) -> OutgoingInputQueueReport {
        let mut queue_map = self.transport.outgoing_input_payloads.write().await;
        let queue = queue_map.entry(peer_id.to_string()).or_default();

        if let Some((older_sequence, newer_sequence, merged_event_count)) =
            try_coalesce_outgoing_input_back(queue, &payload)
        {
            let depth = queue.len();
            drop(queue_map);
            let high_water = self.observe_outgoing_input_high_water(peer_id, depth);
            if let Some(depth) = high_water {
                self.record_input_queue_high_water("outgoing_input", peer_id, depth);
            }
            self.record_input_queue_coalesced(
                "outgoing_input",
                peer_id,
                older_sequence,
                newer_sequence,
                merged_event_count,
            );
            self.notify_outgoing_flush_signal();
            return OutgoingInputQueueReport {
                enqueued: true,
                depth,
                dropped: None,
                coalesced: Some((older_sequence, newer_sequence, merged_event_count)),
                high_water,
            };
        }

        let incoming_is_move_only = outbound_input_move_only_delta(&payload).is_some();
        let mut maybe_payload = Some(payload);
        let mut dropped = None;
        if queue.len() >= MAX_PENDING_OUTGOING_INPUT_FRAMES {
            dropped = remove_oldest_coalescible_outgoing_input(queue)
                .map(|sequence| (sequence, "evict_oldest_move"));

            if dropped.is_none() {
                if incoming_is_move_only {
                    dropped = maybe_payload.as_ref().and_then(|payload| {
                        let OutboundPayload::InputFrame { sequence, .. } = payload else {
                            return None;
                        };
                        Some((*sequence, "drop_new_move"))
                    });
                    maybe_payload = None;
                } else {
                    dropped = queue.pop_front().and_then(|payload| {
                        let OutboundPayload::InputFrame { sequence, .. } = payload else {
                            return None;
                        };
                        Some((sequence, "evict_oldest_fallback"))
                    });
                }
            }
        }

        let enqueued = maybe_payload.is_some();
        if let Some(payload) = maybe_payload.take() {
            queue.push_back(payload);
        }
        let depth = queue.len();
        drop(queue_map);
        let high_water = self.observe_outgoing_input_high_water(peer_id, depth);

        if let Some((sequence, reason)) = dropped {
            self.record_input_queue_overflow_drop("outgoing_input", peer_id, sequence, reason);
        }

        if let Some(depth) = high_water {
            self.record_input_queue_high_water("outgoing_input", peer_id, depth);
        }
        self.notify_outgoing_flush_signal();
        OutgoingInputQueueReport {
            enqueued,
            depth,
            dropped,
            coalesced: None,
            high_water,
        }
    }

    pub async fn queue_clipboard_text(&self, peer_id: &str, text: String) -> Result<()> {
        let policy = self.clipboard_sharing_policy().await;
        anyhow::ensure!(policy.enabled, "clipboard sharing is disabled");
        if self.get_peer(peer_id).await.is_none() {
            anyhow::bail!("unknown peer {peer_id}");
        }

        self.queue_outgoing_bulk_payload(peer_id, OutboundPayload::ClipboardText { text })
            .await;
        Ok(())
    }

    pub async fn queue_clipboard_image(&self, peer_id: &str, image_bmp: Vec<u8>) -> Result<()> {
        let policy = self.clipboard_sharing_policy().await;
        anyhow::ensure!(policy.enabled, "clipboard sharing is disabled");
        if self.get_peer(peer_id).await.is_none() {
            anyhow::bail!("unknown peer {peer_id}");
        }
        validate_image_payload(&image_bmp).context("invalid clipboard image payload")?;
        // The CLI still accepts a BMP file, but all local producers send PNG.
        // Canonicalizing here keeps the native recapture hash stable after an
        // apply, including a BMP supplied through the diagnostic command.
        let image_bmp = if image_bmp.starts_with(core_clipboard::images::PNG_SIGNATURE) {
            image_bmp
        } else {
            tokio::task::spawn_blocking(move || {
                core_clipboard::images::png_from_native_bmp(&image_bmp)
            })
            .await
            .context("clipboard image conversion task failed")??
        };

        self.queue_outgoing_bulk_payload(
            peer_id,
            OutboundPayload::ClipboardImage {
                image_bmp: image_bmp.into(),
            },
        )
        .await;
        Ok(())
    }

    pub async fn queue_local_clipboard_text_for_connected_peers(
        &self,
        text: String,
    ) -> Result<bool> {
        self.queue_local_clipboard_payload_for_connected_peers(ClipboardPayload::Text(text))
            .await
            .map(LocalClipboardObservationOutcome::delivered)
    }

    pub async fn queue_local_clipboard_image_for_connected_peers(
        &self,
        image_bmp: Vec<u8>,
    ) -> Result<bool> {
        self.queue_local_clipboard_payload_for_connected_peers(ClipboardPayload::Image(image_bmp))
            .await
            .map(LocalClipboardObservationOutcome::delivered)
    }

    pub(super) async fn queue_local_clipboard_payload_for_connected_peers(
        &self,
        payload: ClipboardPayload,
    ) -> Result<LocalClipboardObservationOutcome> {
        let policy = self.clipboard_sharing_policy().await;
        self.queue_local_clipboard_payload_with_policy(payload, &policy)
            .await
    }

    pub(crate) async fn queue_local_clipboard_payload_with_policy(
        &self,
        payload: ClipboardPayload,
        policy: &ClipboardSharingPolicy,
    ) -> Result<LocalClipboardObservationOutcome> {
        if !policy.enabled {
            return Ok(LocalClipboardObservationOutcome::Disabled);
        }
        let initially_connected_peer_ids = self.connected_peer_ids().await;
        let hash = validated_clipboard_payload_hash(&payload)?;

        {
            let mut sync = self.clipboard.sync.write().await;
            if let Some(suppress_hash) = sync.suppress_echo_hash.as_deref() {
                if suppress_hash == hash.as_str() {
                    sync.suppress_echo_hash = None;
                    sync.last_observed_hash = Some(hash);
                    return Ok(LocalClipboardObservationOutcome::SuppressedEcho);
                }
                // Clipboard moved on before the echo value was observed; drop stale token.
                sync.suppress_echo_hash = None;
            }

            if sync.last_observed_hash.as_deref() == Some(hash.as_str()) {
                return Ok(LocalClipboardObservationOutcome::Duplicate);
            }
        }

        let outbound = outbound_payload_from_clipboard_payload(&payload);
        let initially_connected_payloads = initially_connected_peer_ids
            .iter()
            .map(|peer_id| (peer_id.clone(), outbound.clone()))
            .collect::<Vec<_>>();

        self.prune_stale_outgoing_clipboard_payloads().await;
        self.store_latest_clipboard_replay(outbound, hash, HashSet::new())
            .await;

        let currently_connected_peer_ids = self.connected_peer_ids().await;
        let late_connected_peer_ids = currently_connected_peer_ids
            .iter()
            .filter(|peer_id| !initially_connected_peer_ids.contains(*peer_id))
            .cloned()
            .collect::<Vec<_>>();

        let mut scheduled_late_replay = false;
        for peer_id in &late_connected_peer_ids {
            if self
                .schedule_pending_clipboard_replay_for_peer(peer_id.as_str())
                .await
            {
                scheduled_late_replay = true;
            }
        }

        if initially_connected_peer_ids.is_empty() && !scheduled_late_replay {
            self.set_clipboard_status("waiting_for_peer", "none").await;
            return Ok(LocalClipboardObservationOutcome::Accepted { delivered: false });
        }

        for peer_id in &initially_connected_peer_ids {
            self.clear_pending_clipboard_replay_for_peer(peer_id).await;
        }

        {
            let mut queue_map = self.transport.outgoing_bulk_payloads.write().await;
            for (peer_id, outbound) in initially_connected_payloads {
                let queue = queue_map.entry(peer_id).or_default();
                queue.push_back(outbound);
                retain_latest_outbound_clipboard_payload(queue);
            }
        }
        self.notify_outgoing_flush_signal();

        self.set_clipboard_status("queued", "none").await;
        Ok(LocalClipboardObservationOutcome::Accepted {
            delivered: !initially_connected_peer_ids.is_empty() || scheduled_late_replay,
        })
    }

    pub async fn enqueue_remote_clipboard_text(&self, peer_id: &str, text: String) -> Result<()> {
        self.enqueue_remote_clipboard_payload(peer_id, ClipboardPayload::Text(text))
            .await
    }

    pub async fn enqueue_remote_clipboard_image(
        &self,
        peer_id: &str,
        image_bmp: Vec<u8>,
    ) -> Result<()> {
        self.enqueue_remote_clipboard_payload(peer_id, ClipboardPayload::Image(image_bmp))
            .await
    }

    async fn enqueue_remote_clipboard_payload(
        &self,
        peer_id: &str,
        payload: ClipboardPayload,
    ) -> Result<()> {
        let policy = self.clipboard_sharing_policy().await;
        self.enqueue_remote_clipboard_payload_with_policy(peer_id, payload, &policy)
            .await
    }

    pub(crate) async fn enqueue_remote_clipboard_payload_with_policy(
        &self,
        peer_id: &str,
        payload: ClipboardPayload,
        policy: &ClipboardSharingPolicy,
    ) -> Result<()> {
        if !policy.enabled {
            return Ok(());
        }
        match &payload {
            ClipboardPayload::Text(text) => {
                self.record_incoming_clipboard_text(peer_id, text).await;
            }
            ClipboardPayload::Image(image_bmp) => {
                self.record_incoming_clipboard_image(peer_id, image_bmp.len())
                    .await;
            }
        }

        let hash = validated_clipboard_payload_hash(&payload)?;

        let mut sync = self.clipboard.sync.write().await;
        if sync.last_observed_hash.as_deref() == Some(hash.as_str()) {
            if let Some(replay) = sync.pending_replay.as_mut()
                && replay.hash == hash
            {
                replay.source_peer_ids.insert(peer_id.to_string());
            }
            return Ok(());
        }
        if sync.pending_remote.back().map(|item| item.hash.as_str()) == Some(hash.as_str()) {
            return Ok(());
        }
        while !sync.pending_remote.is_empty()
            && (sync.pending_remote.len() >= MAX_PENDING_REMOTE_CLIPBOARD_ITEMS
                || pending_clipboard_bytes(&sync.pending_remote)
                    .saturating_add(clipboard_payload_bytes(&payload))
                    > MAX_PENDING_CLIPBOARD_BYTES)
        {
            sync.pending_remote.pop_front();
        }
        sync.last_status = "received".to_string();
        sync.last_reason.clear();
        sync.pending_remote
            .push_back(PendingRemoteClipboardPayload {
                peer_id: peer_id.to_string(),
                payload,
                hash,
                retry_count: 0,
            });
        drop(sync);
        self.notify_clipboard_broker_ready();
        Ok(())
    }

    pub async fn dequeue_remote_clipboard_payload(&self) -> Option<PendingRemoteClipboardPayload> {
        self.clipboard.sync.write().await.pending_remote.pop_front()
    }

    pub(crate) async fn stage_remote_clipboard_payload_for_broker(
        &self,
    ) -> Option<PendingRemoteClipboardPayload> {
        let mut sync = self.clipboard.sync.write().await;
        if sync.retired_broker_apply.is_some() {
            return None;
        }
        if sync.broker_inflight_remote.is_none() {
            sync.broker_inflight_remote = sync.pending_remote.pop_front();
        }
        sync.broker_inflight_remote.clone()
    }

    pub async fn requeue_remote_clipboard_payload_front(
        &self,
        item: PendingRemoteClipboardPayload,
    ) {
        let mut sync = self.clipboard.sync.write().await;
        while !sync.pending_remote.is_empty()
            && (sync.pending_remote.len() >= MAX_PENDING_REMOTE_CLIPBOARD_ITEMS
                || pending_clipboard_bytes(&sync.pending_remote)
                    .saturating_add(clipboard_payload_bytes(&item.payload))
                    > MAX_PENDING_CLIPBOARD_BYTES)
        {
            sync.pending_remote.pop_back();
        }
        sync.pending_remote.push_front(item);
    }

    pub(crate) async fn requeue_broker_clipboard_inflight(&self) {
        let mut sync = self.clipboard.sync.write().await;
        sync.retired_broker_apply = None;
        let Some(item) = sync.broker_inflight_remote.take() else {
            return;
        };
        while !sync.pending_remote.is_empty()
            && (sync.pending_remote.len() >= MAX_PENDING_REMOTE_CLIPBOARD_ITEMS
                || pending_clipboard_bytes(&sync.pending_remote)
                    .saturating_add(clipboard_payload_bytes(&item.payload))
                    > MAX_PENDING_CLIPBOARD_BYTES)
        {
            sync.pending_remote.pop_back();
        }
        sync.pending_remote.push_front(item);
    }

    /// A successfully accepted local user update is newer than remote values
    /// already waiting for this broker. Drop those stale remote candidates so
    /// they cannot overwrite the local clipboard on the next exchange.
    pub(crate) async fn discard_broker_remote_clipboard_for_local_update(&self) -> usize {
        let mut sync = self.clipboard.sync.write().await;
        let mut discarded = sync.pending_remote.len();
        sync.pending_remote.clear();
        discarded += usize::from(sync.broker_inflight_remote.take().is_some());
        sync.retired_broker_apply = None;
        discarded
    }

    pub(crate) async fn report_broker_remote_clipboard_apply(
        &self,
        source_peer_id: &str,
        hash: &str,
        applied: bool,
        _error_message: &str,
        native_sequences: Option<(u64, u64)>,
    ) -> bool {
        let item = {
            let mut sync = self.clipboard.sync.write().await;
            if sync
                .retired_broker_apply
                .as_ref()
                .is_some_and(|(peer, retired_hash)| peer == source_peer_id && retired_hash == hash)
            {
                if applied {
                    if let Some((before, after)) = native_sequences {
                        // Keep the retirement barrier held until pending file
                        // receipts recognize this exact older native mutation.
                        // A later user copy still fails the native comparison.
                        self.advance_shell_receipts_after_prior_clipboard_write(
                            source_peer_id,
                            before,
                            after,
                        )
                        .await;
                    }
                    // Native sequence provenance suppresses this older local
                    // recapture; it must not leave a token that hides a later
                    // deliberate copy of the same image after the file.
                    sync.suppress_echo_hash = None;
                }
                sync.retired_broker_apply = None;
                // Never replay or retry an ordinary value superseded by a file.
                return true;
            }
            let matches = sync
                .broker_inflight_remote
                .as_ref()
                .is_some_and(|item| item.peer_id == source_peer_id && item.hash == hash);
            if matches {
                if applied && let Some((before, after)) = native_sequences {
                    self.advance_shell_receipts_after_prior_clipboard_write(
                        source_peer_id,
                        before,
                        after,
                    )
                    .await;
                }
                sync.broker_inflight_remote.take()
            } else {
                None
            }
        };
        let Some(mut item) = item else {
            return false;
        };

        if applied {
            self.mark_remote_clipboard_applied(&item.peer_id, &item.payload, &item.hash)
                .await;
            return true;
        }

        item.retry_count = item.retry_count.saturating_add(1);
        self.set_clipboard_status("apply_failed", "apply_failed")
            .await;
        if item.retry_count > crate::clipboard::MAX_REMOTE_CLIPBOARD_APPLY_RETRIES {
            tracing::warn!(
                peer_id = %item.peer_id,
                retry_count = item.retry_count,
                "dropping brokered remote clipboard payload after bounded retries"
            );
            return true;
        }

        tracing::warn!(
            peer_id = %item.peer_id,
            retry_count = item.retry_count,
            "broker failed to apply remote clipboard payload; requeueing for retry"
        );
        self.requeue_remote_clipboard_payload_front(item).await;
        true
    }

    pub async fn mark_remote_clipboard_applied(
        &self,
        source_peer_id: &str,
        payload: &ClipboardPayload,
        hash: &str,
    ) {
        self.prune_stale_outgoing_clipboard_payloads().await;
        let mut sync = self.clipboard.sync.write().await;
        sync.last_status = "applied".to_string();
        sync.last_reason.clear();
        let previous = sync.pending_replay.clone();
        if let Some(previous) = previous.as_ref() {
            Self::capture_obsolete_inflight_replay(&mut sync, previous);
        }
        let mut source_peer_ids = HashSet::new();
        source_peer_ids.insert(source_peer_id.to_string());
        sync.suppress_echo_hash = Some(hash.to_string());
        sync.last_observed_hash = Some(hash.to_string());
        sync.pending_replay = Some(ClipboardReplayState {
            payload: outbound_payload_from_clipboard_payload(payload),
            hash: hash.to_string(),
            source_peer_ids,
            scheduled_peer_ids: HashSet::new(),
            inflight_peer_ids: HashSet::new(),
        });
    }

    pub async fn queue_file_from_path(&self, peer_id: &str, file_path: &Path) -> Result<String> {
        self.queue_file_from_path_with_previous(peer_id, file_path, None)
            .await
    }

    pub(crate) async fn queue_file_from_path_with_previous(
        &self,
        peer_id: &str,
        file_path: &Path,
        previous_transfer_id: Option<String>,
    ) -> Result<String> {
        self.queue_file_from_path_with_delivery(peer_id, file_path, previous_transfer_id, None)
            .await
    }

    pub(super) async fn queue_file_from_path_with_delivery(
        &self,
        peer_id: &str,
        file_path: &Path,
        previous_transfer_id: Option<String>,
        shell_intent: Option<super::shell_file_ops::ShellFileSourceIntent>,
    ) -> Result<String> {
        self.ensure_file_transfer_enabled().await?;
        let Some(_peer) = self.get_peer(peer_id).await else {
            anyhow::bail!("unknown peer {peer_id}");
        };
        let handle_permit = self
            .outbound_file_handle_slots
            .clone()
            .try_acquire_owned()
            .context("outbound file capacity reached; finish or cancel a queued transfer")?;

        let file_name = file_path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .ok_or_else(|| anyhow::anyhow!("invalid file path"))?;

        let shell_delivery = shell_intent.as_ref().map(|intent| intent.delivery);
        let clipboard_observation = shell_intent
            .as_ref()
            .and_then(|intent| intent.clipboard_observation);
        let transfer_id = shell_intent
            .and_then(|intent| intent.transfer_id)
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let source_path = file_path.to_path_buf();
        let outgoing_projection = |total_bytes| OutgoingFileTransferProjection {
            transfer_id: transfer_id.clone(),
            previous_transfer_id: previous_transfer_id.clone(),
            peer_id: peer_id.to_string(),
            file_name: file_name.clone(),
            source_path: source_path.clone(),
            total_bytes,
        };
        let user_io = self.user_io_lease().await?;
        let open_path = source_path.clone();
        let (source_file, metadata, handle_permit) =
            match open_outbound_source_with_capacity(&user_io, handle_permit, move || {
                let file = std::fs::File::open(&open_path).map_err(|error| {
                    // Windows File::open rejects directories before metadata is
                    // available. Classify this error under the same user token.
                    if std::fs::metadata(&open_path).is_ok_and(|metadata| !metadata.is_file()) {
                        anyhow::anyhow!("file path must reference a regular file")
                    } else {
                        anyhow::Error::from(error)
                    }
                })?;
                let metadata = file.metadata()?;
                #[cfg(windows)]
                if shell_delivery.is_some() {
                    platform_windows::shell_clipboard::validate_local_file_handle(&file)?;
                }
                Ok((file, metadata))
            })
            .await
            {
                Ok(opened) => opened,
                Err(error) => {
                    self.record_outgoing_file_transfer_failed(
                        outgoing_projection(0),
                        format!("source_unavailable: {error}"),
                    )
                    .await;
                    return Err(error);
                }
            };
        if !metadata.is_file() {
            self.record_outgoing_file_transfer_failed(
                outgoing_projection(metadata.len()),
                "source_not_regular_file".to_string(),
            )
            .await;
            anyhow::bail!("file path must reference a regular file");
        }
        let total_bytes = metadata.len();
        let source_modified = metadata.modified().ok();
        if let Err(error) =
            validate_transfer_size_with_limit(total_bytes, self.file_transfer_max_bytes().await)
        {
            self.record_outgoing_file_transfer_failed(
                outgoing_projection(total_bytes),
                error.to_string(),
            )
            .await;
            return Err(anyhow::Error::from(error));
        }

        self.ensure_file_transfer_enabled().await?;
        user_io.validate().await?;
        // Opening a large/slow source can overlap another clipboard change.
        // Never let the older file intent overtake that newer text/image/file.
        let _clipboard_admission = if let Some((_, generation)) = clipboard_observation {
            let policy = self.clipboard_sharing_policy().await;
            anyhow::ensure!(
                policy.enabled && policy.generation == generation,
                "clipboard sharing changed"
            );
            Some((policy, self.clipboard.observation.lock().await))
        } else {
            None
        };
        let source_sequence = clipboard_observation.map(|(sequence, _)| sequence);
        if source_sequence.is_some_and(|sequence| {
            self.input_broker
                .local_clipboard_sequence_is_obsolete(sequence)
        }) {
            anyhow::bail!("newer_clipboard_preserved");
        }
        if let Some(sequence) = source_sequence
            && !self.shell_source_sequence_is_current(sequence).await
        {
            anyhow::bail!("newer_clipboard_preserved");
        }
        self.record_outgoing_file_transfer_queued(outgoing_projection(total_bytes))
            .await;
        self.outbound_file_transfers.write().await.insert(
            transfer_id.clone(),
            OutboundFileTransfer {
                shell_delivery,
                peer_id: peer_id.to_string(),
                file_name: file_name.clone(),
                source_path,
                total_bytes,
                source_modified,
                offset_bytes: 0,
                source: Arc::new(OutboundFileSource {
                    file: std::sync::Mutex::new(source_file),
                    _handle_permit: handle_permit,
                }),
                user_io,
            },
        );
        if shell_delivery == Some(app_services::shell_files::ShellFileDelivery::Clipboard) {
            // Register before FileStart can leave the queue, so a fast receiver's
            // publication acknowledgement cannot race sender-side registration.
            self.register_outgoing_shell_receipt(peer_id, &transfer_id)
                .await;
        }
        {
            let mut queue_map = self.transport.outgoing_bulk_payloads.write().await;
            let queue = queue_map.entry(peer_id.to_string()).or_default();
            queue.push_back(OutboundPayload::FileStart {
                transfer_id: transfer_id.clone(),
                file_name: file_name.clone(),
                total_bytes,
            });
            queue.push_back(OutboundPayload::FileTransferCursor {
                transfer_id: transfer_id.clone(),
            });
        }
        self.notify_outgoing_flush_signal();
        Ok(transfer_id)
    }

    pub(crate) async fn outbound_file_transfer_remaining_bytes(
        &self,
        peer_id: &str,
        transfer_id: &str,
    ) -> Option<u64> {
        let transfers = self.outbound_file_transfers.read().await;
        let transfer = transfers.get(transfer_id)?;
        if transfer.peer_id != peer_id {
            return None;
        }
        Some(transfer.total_bytes.saturating_sub(transfer.offset_bytes))
    }

    pub(crate) async fn materialize_outbound_file_chunk(
        &self,
        peer_id: &str,
        transfer_id: &str,
    ) -> Result<OutboundFileChunk> {
        self.materialize_outbound_file_chunk_with_reader(
            peer_id,
            transfer_id,
            |file, offset, length| {
                file.seek(std::io::SeekFrom::Start(offset))?;
                let mut data = vec![0u8; length];
                file.read_exact(&mut data)?;
                Ok(data)
            },
        )
        .await
    }

    pub(super) async fn materialize_outbound_file_chunk_with_reader<F>(
        &self,
        peer_id: &str,
        transfer_id: &str,
        read: F,
    ) -> Result<OutboundFileChunk>
    where
        F: FnOnce(&mut std::fs::File, u64, usize) -> Result<Vec<u8>> + Send + 'static,
    {
        self.ensure_file_transfer_enabled().await?;
        let transfers = self.outbound_file_transfers.read().await;
        let Some(transfer) = transfers.get(transfer_id) else {
            anyhow::bail!("unknown outbound file transfer {transfer_id}");
        };
        if transfer.peer_id != peer_id {
            anyhow::bail!("outbound file transfer {transfer_id} does not belong to peer {peer_id}");
        }

        let source = transfer.source.clone();
        let source_path = transfer.source_path.clone();
        let source_modified = transfer.source_modified;
        let total_bytes = transfer.total_bytes;
        let user_io = transfer.user_io.clone();
        let remaining = transfer.total_bytes.saturating_sub(transfer.offset_bytes);
        let length_bytes = (remaining as usize).min(FILE_TRANSFER_CHUNK_BYTES);
        let offset_bytes = transfer.offset_bytes;
        drop(transfers);
        let data = user_io
            .run_sync(move || {
                let mut file = source
                    .file
                    .lock()
                    .map_err(|_| anyhow::anyhow!("outbound source lock poisoned"))?;
                let metadata = file.metadata().with_context(|| {
                    format!("inspect outbound file source {}", source_path.display())
                })?;
                if !metadata.is_file() {
                    anyhow::bail!("outbound file source is no longer a regular file");
                }
                if metadata.len() != total_bytes
                    || (source_modified.is_some() && metadata.modified().ok() != source_modified)
                {
                    anyhow::bail!("outbound file source changed after transfer was queued");
                }
                read(&mut file, offset_bytes, length_bytes).with_context(|| {
                    format!(
                        "read outbound file source {} offset {} length {}",
                        source_path.display(),
                        offset_bytes,
                        length_bytes
                    )
                })
            })
            .await?;

        let next_offset = offset_bytes.saturating_add(length_bytes as u64);
        Ok(OutboundFileChunk {
            transfer_id: transfer_id.to_string(),
            offset_bytes,
            data,
            finished: next_offset >= total_bytes,
        })
    }

    pub(crate) async fn validate_outbound_user_authority(
        &self,
        peer_id: &str,
        transfer_id: &str,
    ) -> Result<()> {
        let lease = {
            let transfers = self.outbound_file_transfers.read().await;
            let transfer = transfers
                .get(transfer_id)
                .context("outbound user transfer missing")?;
            if transfer.peer_id != peer_id {
                anyhow::bail!("outbound user transfer belongs to another peer");
            }
            transfer.user_io.clone()
        };
        lease.validate().await
    }

    pub(crate) async fn commit_outbound_file_chunk(
        &self,
        peer_id: &str,
        transfer_id: &str,
        offset_bytes: u64,
        length_bytes: usize,
    ) -> bool {
        let mut transfers = self.outbound_file_transfers.write().await;
        let Some(transfer) = transfers.get_mut(transfer_id) else {
            return false;
        };
        if transfer.peer_id != peer_id || transfer.offset_bytes != offset_bytes {
            return false;
        }
        transfer.offset_bytes = transfer.offset_bytes.saturating_add(length_bytes as u64);
        true
    }

    pub(crate) async fn complete_outbound_file_transfer(
        &self,
        peer_id: &str,
        transfer_id: &str,
    ) -> Option<(String, u64)> {
        let mut transfers = self.outbound_file_transfers.write().await;
        if transfers
            .get(transfer_id)
            .is_none_or(|transfer| transfer.peer_id != peer_id)
        {
            return None;
        }
        let transfer = transfers.remove(transfer_id)?;
        drop(transfers);
        self.mark_file_transfer_completed(transfer_id, None).await;
        Some((transfer.file_name, transfer.total_bytes))
    }

    pub(crate) async fn fail_outbound_file_transfer(
        &self,
        peer_id: &str,
        transfer_id: &str,
        reason: &str,
    ) -> bool {
        let mut transfers = self.outbound_file_transfers.write().await;
        if transfers
            .get(transfer_id)
            .is_none_or(|transfer| transfer.peer_id != peer_id)
        {
            return false;
        }
        let transfer = transfers.remove(transfer_id);
        drop(transfers);
        let Some(transfer) = transfer else {
            return false;
        };
        self.mark_file_transfer_failed(transfer_id, reason).await;
        self.record_transport_event(TransportEventRecord {
            timestamp: Utc::now(),
            direction: "outgoing".to_string(),
            kind: "file_transfer_failed".to_string(),
            peer_id: peer_id.to_string(),
            detail: format!("transfer_id={transfer_id} reason={reason}"),
            size_bytes: transfer.total_bytes,
        });
        true
    }

    pub async fn drain_outgoing_input(
        &self,
        peer_id: &str,
        max_payloads: usize,
    ) -> Vec<OutboundPayload> {
        let mut queue_map = self.transport.outgoing_input_payloads.write().await;
        let mut drained = {
            let Some(queue) = queue_map.get_mut(peer_id) else {
                return Vec::new();
            };
            drain_queue_up_to(queue, max_payloads)
        };

        if queue_map.get(peer_id).is_some_and(VecDeque::is_empty) {
            queue_map.remove(peer_id);
        }

        drained.shrink_to_fit();
        drained
    }

    pub async fn drain_outgoing_bulk(
        &self,
        peer_id: &str,
        max_payloads: usize,
    ) -> Vec<OutboundPayload> {
        if max_payloads == 0 {
            return Vec::new();
        }

        let replay = self.take_scheduled_clipboard_replay_for_peer(peer_id).await;
        let mut queue_map = self.transport.outgoing_bulk_payloads.write().await;
        let mut drained = Vec::new();
        if let Some(payload) = replay {
            drained.push(payload);
        }

        let remaining_capacity = max_payloads.saturating_sub(drained.len());
        if remaining_capacity > 0 {
            let queued = match queue_map.get_mut(peer_id) {
                Some(queue) => drain_queue_up_to(queue, remaining_capacity),
                None => Vec::new(),
            };
            drained.extend(queued);
        }

        if queue_map.get(peer_id).is_some_and(VecDeque::is_empty) {
            queue_map.remove(peer_id);
        }

        if drained.is_empty() {
            return drained;
        }

        drained.shrink_to_fit();
        drained
    }

    pub async fn remove_queued_file_transfer(&self, peer_id: &str, transfer_id: &str) {
        let mut queue_map = self.transport.outgoing_bulk_payloads.write().await;
        let Some(queue) = queue_map.get_mut(peer_id) else {
            let mut transfers = self.outbound_file_transfers.write().await;
            let removed = if transfers
                .get(transfer_id)
                .is_some_and(|transfer| transfer.peer_id == peer_id)
            {
                transfers.remove(transfer_id).is_some()
            } else {
                false
            };
            drop(transfers);
            if removed {
                self.mark_file_transfer_cancelled(transfer_id, "removed_from_queue")
                    .await;
            }
            return;
        };

        queue.retain(|payload| payload.file_transfer_id() != Some(transfer_id));
        if queue.is_empty() {
            queue_map.remove(peer_id);
        }
        drop(queue_map);

        let mut transfers = self.outbound_file_transfers.write().await;
        let removed = if transfers
            .get(transfer_id)
            .is_some_and(|transfer| transfer.peer_id == peer_id)
        {
            transfers.remove(transfer_id).is_some()
        } else {
            false
        };
        drop(transfers);
        if removed {
            self.mark_file_transfer_cancelled(transfer_id, "removed_from_queue")
                .await;
        }
    }

    pub async fn cancel_outbound_file_transfer(
        &self,
        peer_id: &str,
        transfer_id: &str,
        reason: &str,
    ) -> bool {
        let mut transfers = self.outbound_file_transfers.write().await;
        if transfers
            .get(transfer_id)
            .is_none_or(|transfer| transfer.peer_id != peer_id)
        {
            return false;
        }
        let removed = transfers.remove(transfer_id);
        drop(transfers);
        let Some(transfer) = removed else {
            return false;
        };

        let mut queue_map = self.transport.outgoing_bulk_payloads.write().await;
        if let Some(queue) = queue_map.get_mut(peer_id) {
            queue.retain(|payload| payload.file_transfer_id() != Some(transfer_id));
            if queue.is_empty() {
                queue_map.remove(peer_id);
            }
        }
        drop(queue_map);

        self.mark_file_transfer_cancelled(transfer_id, reason).await;
        self.record_transport_event(TransportEventRecord {
            timestamp: Utc::now(),
            direction: "outgoing".to_string(),
            kind: "file_transfer_cancelled".to_string(),
            peer_id: peer_id.to_string(),
            detail: format!("transfer_id={transfer_id} reason={reason}"),
            size_bytes: transfer.total_bytes,
        });
        true
    }

    pub(crate) async fn has_outgoing_clipboard_image_cursor(
        &self,
        peer_id: &str,
        transfer_id: &str,
    ) -> bool {
        self.transport
            .outgoing_bulk_payloads
            .read()
            .await
            .get(peer_id)
            .is_some_and(|queue| {
                queue.iter().any(|payload| {
                    matches!(
                        payload,
                        OutboundPayload::ClipboardImageCursor {
                            transfer_id: cursor_transfer_id,
                            ..
                        } if cursor_transfer_id == transfer_id
                    )
                })
            })
    }

    pub(crate) async fn has_queued_outgoing_clipboard_payload(&self, peer_id: &str) -> bool {
        self.transport
            .outgoing_bulk_payloads
            .read()
            .await
            .get(peer_id)
            .is_some_and(|queue| queue.iter().any(OutboundPayload::is_clipboard))
    }

    pub(crate) async fn outgoing_clipboard_image_cursor_transfer_ids(
        &self,
        peer_id: &str,
    ) -> HashSet<String> {
        self.transport
            .outgoing_bulk_payloads
            .read()
            .await
            .get(peer_id)
            .into_iter()
            .flat_map(|queue| queue.iter())
            .filter_map(|payload| match payload {
                OutboundPayload::ClipboardImageCursor { transfer_id, .. } => {
                    Some(transfer_id.clone())
                }
                _ => None,
            })
            .collect()
    }

    #[cfg(test)]
    pub async fn outgoing_bulk_queue_len(&self, peer_id: &str) -> usize {
        self.transport
            .outgoing_bulk_payloads
            .read()
            .await
            .get(peer_id)
            .map(VecDeque::len)
            .unwrap_or(0)
    }

    #[cfg(test)]
    pub async fn outbound_file_transfer_count(&self) -> usize {
        self.outbound_file_transfers.read().await.len()
    }

    #[cfg(test)]
    pub async fn drain_outgoing(&self, peer_id: &str) -> Vec<OutboundPayload> {
        let input = self.drain_outgoing_input(peer_id, usize::MAX).await;
        let bulk = self.drain_outgoing_bulk(peer_id, usize::MAX).await;
        let mut payloads = Vec::with_capacity(input.len() + bulk.len());
        payloads.extend(input);
        payloads.extend(bulk);
        payloads
    }

    pub async fn requeue_outgoing_front(&self, peer_id: &str, payloads: Vec<OutboundPayload>) {
        if payloads.is_empty() {
            return;
        }

        let mut split = OutgoingPeerQueues::default();
        for payload in payloads {
            split.push(payload);
        }

        let mut restored_replay = false;
        let mut requeued_bulk = VecDeque::new();
        while let Some(payload) = split.bulk.pop_front() {
            if self
                .restore_replayed_clipboard_payload(peer_id, &payload)
                .await
            {
                restored_replay = true;
                continue;
            }
            if self
                .should_drop_obsolete_inflight_clipboard_payload(peer_id, &payload)
                .await
            {
                continue;
            }
            requeued_bulk.push_back(payload);
        }

        let has_input = !split.input.is_empty();
        if has_input {
            let mut coalesced = Vec::<(u64, u64, usize)>::new();
            let mut dropped = Vec::<(u64, &'static str)>::new();
            let mut queue_map = self.transport.outgoing_input_payloads.write().await;
            let queue = queue_map.entry(peer_id.to_string()).or_default();
            for payload in split.input.into_iter().rev() {
                if let Some(result) = try_coalesce_outgoing_input_front(queue, &payload) {
                    coalesced.push(result);
                    continue;
                }

                let incoming_is_move_only = outbound_input_move_only_delta(&payload).is_some();
                if queue.len() >= MAX_PENDING_OUTGOING_INPUT_FRAMES {
                    if let Some(sequence) = remove_oldest_coalescible_outgoing_input(queue) {
                        dropped.push((sequence, "evict_oldest_move"));
                    } else if incoming_is_move_only {
                        if let Some((sequence, _, _, _)) = outbound_input_move_only_delta(&payload)
                        {
                            dropped.push((sequence, "drop_new_move"));
                        }
                        continue;
                    } else if let Some(sequence) = queue.pop_back().and_then(|payload| {
                        let OutboundPayload::InputFrame { sequence, .. } = payload else {
                            return None;
                        };
                        Some(sequence)
                    }) {
                        dropped.push((sequence, "evict_newest_fallback"));
                    }
                }

                queue.push_front(payload);
            }
            let depth = queue.len();
            drop(queue_map);

            for (older_sequence, newer_sequence, merged_event_count) in coalesced {
                self.record_input_queue_coalesced(
                    "outgoing_input",
                    peer_id,
                    older_sequence,
                    newer_sequence,
                    merged_event_count,
                );
            }
            for (sequence, reason) in dropped {
                self.record_input_queue_overflow_drop("outgoing_input", peer_id, sequence, reason);
            }
            if let Some(depth) = self.observe_outgoing_input_high_water(peer_id, depth) {
                self.record_input_queue_high_water("outgoing_input", peer_id, depth);
            }
        }

        let has_requeued_bulk = !requeued_bulk.is_empty();
        if has_requeued_bulk {
            let mut queue_map = self.transport.outgoing_bulk_payloads.write().await;
            let queue = queue_map.entry(peer_id.to_string()).or_default();
            requeued_bulk.append(queue);
            retain_latest_outbound_clipboard_payload(&mut requeued_bulk);
            *queue = requeued_bulk;
        }

        if restored_replay || has_input || has_requeued_bulk {
            self.notify_outgoing_flush_signal();
        }
    }

    fn observe_outgoing_input_high_water(&self, peer_id: &str, depth: usize) -> Option<usize> {
        self.transport
            .observe_outgoing_input_high_water(peer_id, depth)
    }

    pub fn record_transport_event(&self, event: TransportEventRecord) {
        self.transport.record_transport_event(event);
    }

    pub async fn transport_events(&self) -> Vec<TransportEventRecord> {
        self.transport.transport_events_snapshot().await
    }

    pub async fn record_incoming_clipboard_text(&self, peer_id: &str, text: &str) {
        self.record_transport_event(TransportEventRecord {
            timestamp: Utc::now(),
            direction: "incoming".to_string(),
            kind: "clipboard_text".to_string(),
            peer_id: peer_id.to_string(),
            detail: "payload_type=text disposition=received".to_string(),
            size_bytes: text.len() as u64,
        });
    }

    pub async fn record_outgoing_clipboard_text(&self, peer_id: &str, text: &str) {
        self.record_transport_event(TransportEventRecord {
            timestamp: Utc::now(),
            direction: "outgoing".to_string(),
            kind: "clipboard_text".to_string(),
            peer_id: peer_id.to_string(),
            detail: "payload_type=text disposition=sent".to_string(),
            size_bytes: text.len() as u64,
        });
    }

    pub async fn record_incoming_clipboard_image(&self, peer_id: &str, size_bytes: usize) {
        self.record_transport_event(TransportEventRecord {
            timestamp: Utc::now(),
            direction: "incoming".to_string(),
            kind: "clipboard_image".to_string(),
            peer_id: peer_id.to_string(),
            detail: "payload_type=image disposition=received".to_string(),
            size_bytes: size_bytes as u64,
        });
    }

    pub async fn record_outgoing_clipboard_image(&self, peer_id: &str, size_bytes: usize) {
        self.record_transport_event(TransportEventRecord {
            timestamp: Utc::now(),
            direction: "outgoing".to_string(),
            kind: "clipboard_image".to_string(),
            peer_id: peer_id.to_string(),
            detail: "payload_type=image disposition=sent".to_string(),
            size_bytes: size_bytes as u64,
        });
    }

    #[cfg(test)]
    pub async fn store_incoming_file(
        &self,
        peer_id: &str,
        file_name: &str,
        bytes: Vec<u8>,
    ) -> Result<PathBuf> {
        let mut reserved = self
            .reserve_incoming_file(peer_id, file_name, bytes.len() as u64)
            .await?;
        tokio::io::AsyncWriteExt::write_all(&mut reserved.temp_file, &bytes).await?;
        reserved.temp_file.sync_all().await?;
        drop(reserved.temp_file);
        if let Err(error) = complete_reserved_incoming_file(
            &reserved.user_io,
            &reserved.temp_path,
            &reserved.final_path,
        )
        .await
        {
            let _ = reserved
                .user_io
                .remove_file(reserved.temp_path.clone())
                .await;
            return Err(error);
        }

        self.record_transport_event(TransportEventRecord {
            timestamp: Utc::now(),
            direction: "incoming".to_string(),
            kind: "file".to_string(),
            peer_id: peer_id.to_string(),
            detail: reserved.sanitized_name,
            size_bytes: bytes.len() as u64,
        });

        Ok(reserved.final_path)
    }

    pub(crate) async fn reserve_incoming_file(
        &self,
        peer_id: &str,
        file_name: &str,
        size_bytes: u64,
    ) -> Result<ReservedIncomingFile> {
        self.ensure_file_transfer_enabled().await?;
        validate_transfer_size_with_limit(size_bytes, self.file_transfer_max_bytes().await)?;
        let sanitized_name = sanitize_incoming_file_name(file_name)?;
        let user_io = self.user_io_lease().await?;
        let peer_dir = self.receive_dir_for_peer(peer_id, &user_io).await?;
        let retained_lease = user_io.clone();
        self.ensure_file_transfer_enabled().await?;
        user_io
            .run_sync(move || {
                std::fs::create_dir_all(&peer_dir)?;
                reserve_incoming_file_path(&peer_dir, sanitized_name, retained_lease)
            })
            .await
    }

    pub(crate) async fn reserve_incoming_drag_file(
        &self,
        file_name: &str,
        size_bytes: u64,
    ) -> Result<ReservedIncomingFile> {
        self.ensure_file_transfer_enabled().await?;
        validate_transfer_size_with_limit(size_bytes, self.file_transfer_max_bytes().await)?;
        let sanitized_name = sanitize_incoming_file_name(file_name)?;
        let user_io = self.user_io_lease().await?;
        // Test fixtures stay inside their own user-owned temporary directory.
        #[cfg(test)]
        let root = self
            .config_path
            .parent()
            .expect("fixture directory")
            .join("drag-staging");
        #[cfg(not(test))]
        let root = user_io.default_drag_staging_dir().await?;
        let (staging, file) = platform_windows::user_io::OwnedDragStaging::create(
            user_io.clone(),
            root,
            sanitized_name.clone(),
        )
        .await?;
        self.ensure_file_transfer_enabled().await?;
        Ok(ReservedIncomingFile {
            sanitized_name,
            final_path: staging.final_path().to_path_buf(),
            temp_path: staging.temp_path().to_path_buf(),
            temp_file: tokio::fs::File::from_std(file),
            user_io,
            drag_staging: Some(staging),
        })
    }

    #[cfg(test)]
    pub async fn store_incoming_file_from_temp(
        &self,
        peer_id: &str,
        file_name: &str,
        temp_path: &Path,
        size_bytes: u64,
    ) -> Result<PathBuf> {
        self.ensure_file_transfer_enabled().await?;
        let lease = self.user_io_lease().await?;
        let source_path = temp_path.to_path_buf();
        let source = lease
            .run_sync(move || std::fs::File::open(source_path).context("open user temp source"))
            .await?;
        let mut source = tokio::fs::File::from_std(source);
        let mut reserved = self
            .reserve_incoming_file(peer_id, file_name, size_bytes)
            .await?;
        let sanitized_name = reserved.sanitized_name;
        let final_path = reserved.final_path;
        let part_path = reserved.temp_path;
        let copied = tokio::io::copy(&mut source, &mut reserved.temp_file).await;
        let synced = reserved.temp_file.sync_all().await;
        drop(reserved.temp_file);
        drop(source);
        if let Err(error) = copied.and(synced) {
            let _ = reserved.user_io.remove_file(part_path).await;
            return Err(error.into());
        }
        if let Err(error) =
            complete_reserved_incoming_file(&reserved.user_io, &part_path, &final_path).await
        {
            let _ = reserved.user_io.remove_file(part_path).await;
            return Err(error);
        }
        let _ = lease.remove_file(temp_path.to_path_buf()).await;

        self.record_transport_event(TransportEventRecord {
            timestamp: Utc::now(),
            direction: "incoming".to_string(),
            kind: "file".to_string(),
            peer_id: peer_id.to_string(),
            detail: sanitized_name,
            size_bytes,
        });

        Ok(final_path)
    }

    pub(crate) async fn complete_incoming_file(
        &self,
        peer_id: &str,
        sanitized_name: String,
        temp_path: &Path,
        final_path: &Path,
        size_bytes: u64,
        user_io: &platform_windows::user_io::UserIoLease,
    ) -> Result<PathBuf> {
        self.ensure_file_transfer_enabled().await?;
        complete_reserved_incoming_file(user_io, temp_path, final_path).await?;

        self.record_transport_event(TransportEventRecord {
            timestamp: Utc::now(),
            direction: "incoming".to_string(),
            kind: "file".to_string(),
            peer_id: peer_id.to_string(),
            detail: sanitized_name,
            size_bytes,
        });

        Ok(final_path.to_path_buf())
    }

    async fn receive_dir_for_peer(
        &self,
        peer_id: &str,
        lease: &platform_windows::user_io::UserIoLease,
    ) -> Result<PathBuf> {
        let file_transfer = self.config.read().await.file_transfer.clone();
        let receive_dir = self
            .user_receive_dir(lease, file_transfer.receive_dir)
            .await?;
        Ok(if file_transfer.organize_by_peer {
            receive_dir.join(filesystem_safe_peer_dir_name(peer_id))
        } else {
            receive_dir
        })
    }

    pub async fn record_outgoing_file(&self, peer_id: &str, file_name: &str, size_bytes: u64) {
        self.record_transport_event(TransportEventRecord {
            timestamp: Utc::now(),
            direction: "outgoing".to_string(),
            kind: "file".to_string(),
            peer_id: peer_id.to_string(),
            detail: file_name.to_string(),
            size_bytes,
        });
    }

    pub async fn record_outgoing_input_frame(
        &self,
        peer_id: &str,
        sequence: u64,
        event_count: usize,
        capture_timestamp_unix_ms: i64,
    ) {
        let now_ms = Utc::now().timestamp_millis();
        self.record_transport_event(TransportEventRecord {
            timestamp: Utc::now(),
            direction: "outgoing".to_string(),
            kind: "input_frame".to_string(),
            peer_id: peer_id.to_string(),
            detail: format!(
                "sequence={sequence} capture_to_send_ms={} captured_at_unix_ms={capture_timestamp_unix_ms}",
                elapsed_ms(capture_timestamp_unix_ms, now_ms)
            ),
            size_bytes: event_count as u64,
        });
    }
}

fn filesystem_safe_peer_dir_name(peer_id: &str) -> String {
    let digest = Sha256::digest(peer_id.as_bytes());
    format!("peer-{}", bytes_to_hex(&digest[..16]))
}

fn reserve_incoming_file_path(
    peer_dir: &Path,
    sanitized_name: String,
    user_io: platform_windows::user_io::UserIoLease,
) -> Result<ReservedIncomingFile> {
    for suffix in 0..=9_999u32 {
        let final_path = peer_dir.join(conflict_file_name(&sanitized_name, suffix));
        if !final_path.starts_with(peer_dir) {
            anyhow::bail!("incoming file path escaped inbox root");
        }
        if final_path.try_exists()? {
            continue;
        }

        let temp_path = incoming_part_path(&final_path)?;
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)
        {
            Ok(temp_file) => {
                return Ok(ReservedIncomingFile {
                    sanitized_name,
                    final_path,
                    temp_path,
                    temp_file: tokio::fs::File::from_std(temp_file),
                    user_io,
                    drag_staging: None,
                });
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error).context("reserve inbound file part path"),
        }
    }

    let fallback_name = format!(
        "{} ({})",
        file_stem_or_default(&sanitized_name),
        uuid::Uuid::new_v4()
    );
    let final_path = peer_dir.join(fallback_name);
    let temp_path = incoming_part_path(&final_path)?;
    let temp_file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp_path)
        .context("reserve fallback inbound file part path")?;

    Ok(ReservedIncomingFile {
        sanitized_name,
        final_path,
        temp_path,
        temp_file: tokio::fs::File::from_std(temp_file),
        user_io,
        drag_staging: None,
    })
}

fn conflict_file_name(file_name: &str, suffix: u32) -> String {
    if suffix == 0 {
        return file_name.to_string();
    }

    let stem = file_stem_or_default(file_name);
    let extension = Path::new(file_name)
        .extension()
        .map(|extension| extension.to_string_lossy().to_string());
    let mut candidate = format!("{stem} ({suffix})");
    if let Some(extension) = extension {
        candidate.push('.');
        candidate.push_str(&extension);
    }
    candidate
}

fn file_stem_or_default(file_name: &str) -> String {
    Path::new(file_name)
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_string())
        .filter(|stem| !stem.is_empty())
        .unwrap_or_else(|| "file".to_string())
}

fn incoming_part_path(final_path: &Path) -> Result<PathBuf> {
    let final_name = final_path
        .file_name()
        .and_then(|name| name.to_str())
        .context("incoming final path must have UTF-8 file name")?;
    Ok(final_path.with_file_name(format!(".{final_name}.boundless.part")))
}

async fn complete_reserved_incoming_file(
    lease: &platform_windows::user_io::UserIoLease,
    temp_path: &Path,
    final_path: &Path,
) -> Result<()> {
    let temp_path = temp_path.to_path_buf();
    let final_path = final_path.to_path_buf();
    lease
        .run_sync(move || {
            platform_windows::user_io::publish_without_replace(&temp_path, &final_path)
        })
        .await
}

fn bytes_to_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}
