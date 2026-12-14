use super::*;
use app_services::shell_files::{ShellDragCommand, ShellDragEvent, ShellFileEdge};
use app_services::shell_files::{
    ShellFileDelivery, ShellFileExchange, ShellFileExchangeReply, ShellFileReceipt,
};
use core_protocol::{ShellDragPhase, ShellFileReceiptResult};

const SHELL_RECEIPT_LIMIT: usize = 32;
const SHELL_RECEIPT_LIFETIME: Duration = Duration::from_secs(120);

pub(super) struct ShellFileSourceIntent {
    pub(super) delivery: ShellFileDelivery,
    pub(super) transfer_id: Option<String>,
    // Windows sequence and daemon sharing generation at the time of the copy.
    pub(super) clipboard_observation: Option<(u64, u64)>,
}

#[derive(Default)]
pub(super) struct ShellFileState {
    broker_token: String,
    clipboard_sequence: Option<u64>,
    remote_clipboard_baseline: Option<u64>,
    attempted_targets: HashSet<String>,
    receipts: HashMap<String, PendingShellReceipt>,
    retired_drag_staging: VecDeque<(String, platform_windows::user_io::OwnedDragStaging)>,
    status: String,
    native_available: bool,
    source_drag: Option<OutgoingShellDrag>,
    cancelled_drags: VecDeque<String>,
    outgoing_receipts: HashMap<String, (String, Instant)>,
    latest_outgoing_receipt: Option<String>,
    cancelled_receipts: HashMap<(String, String), Instant>,
}

struct PendingShellReceipt {
    peer_id: String,
    expected_sequence: u64,
    path: Option<PathBuf>,
    drag_staging: Option<platform_windows::user_io::OwnedDragStaging>,
    native_exposed: bool,
    delivery: ShellFileDelivery,
    created_at: Instant,
    drag_stage: IncomingDragStage,
    last_source_alive: Instant,
    input_generation: Option<u64>,
}

include!("shell_drag_ops.rs");

impl ShellFileState {
    fn retire_receipt(&mut self, id: &str) -> Option<PendingShellReceipt> {
        let mut receipt = self.receipts.remove(id)?;
        // Cancellation can race the native Drop callback. Retain ownership
        // until its completion acknowledgment, even after routing is revoked.
        if receipt.native_exposed
            && let Some(staging) = receipt.drag_staging.take()
        {
            if self.retired_drag_staging.len() == SHELL_RECEIPT_LIMIT {
                // An unconfirmed native operation never becomes safe merely
                // because it ages out. Its hidden staging remains on disk.
                self.retired_drag_staging.pop_front();
            }
            self.retired_drag_staging
                .push_back((id.to_string(), staging));
        }
        Some(receipt)
    }

    fn retain_receipts(&mut self, keep: impl Fn(&str, &PendingShellReceipt) -> bool) {
        let retired = self
            .receipts
            .iter()
            .filter(|(id, receipt)| !keep(id, receipt))
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>();
        for id in retired {
            self.retire_receipt(&id);
        }
    }
}

impl AppState {
    // Called under the clipboard policy write lock. Native drag receipts and
    // transfers explicitly started from Files have their own lifetime.
    pub(super) async fn clear_shell_clipboard_sharing(&self) {
        let copies: Vec<_> = self
            .outbound_file_transfers
            .read()
            .await
            .iter()
            .filter(|(_, transfer)| transfer.shell_delivery == Some(ShellFileDelivery::Clipboard))
            .map(|(id, transfer)| (id.clone(), transfer.peer_id.clone()))
            .collect();
        for (id, peer_id) in copies {
            if self
                .cancel_outbound_file_transfer(&peer_id, &id, "clipboard_sharing_disabled")
                .await
            {
                // The shell cancellation also releases a peer's partial file.
                // It is peer-bound and may safely arrive before ShellFileStart.
                self.send_shell_drag_control(&peer_id, &id, ShellDragPhase::Cancel)
                    .await;
            }
        }
        let mut files = self.shell_files.lock().await;
        files.retain_receipts(|_, receipt| receipt.delivery == ShellFileDelivery::Drag);
        files.outgoing_receipts.clear();
        files.latest_outgoing_receipt = None;
        files.attempted_targets.clear();
        if files.source_drag.is_none() {
            files.status.clear();
        }
    }

    pub(super) async fn shell_source_sequence_is_current(&self, sequence: u64) -> bool {
        self.shell_files
            .lock()
            .await
            .accepts_source_sequence(sequence)
    }

    pub(super) async fn pin_shell_source_before_remote_intent(&self) {
        let mut files = self.shell_files.lock().await;
        files.remote_clipboard_baseline = files.clipboard_sequence;
    }

    pub(super) async fn advance_shell_receipts_after_prior_clipboard_write(
        &self,
        peer_id: &str,
        before: u64,
        after: u64,
    ) {
        let mut files = self.shell_files.lock().await;
        files.remote_clipboard_baseline = Some(after);
        if files.clipboard_sequence == Some(before) {
            files.clipboard_sequence = Some(after);
            files.attempted_targets.clear();
            files.latest_outgoing_receipt = None;
        }
        for receipt in files.receipts.values_mut() {
            if receipt.peer_id == peer_id
                && receipt.delivery == ShellFileDelivery::Clipboard
                && receipt.expected_sequence == before
            {
                receipt.expected_sequence = after;
            }
        }
    }

    pub(crate) async fn supersede_shell_clipboard_receipts(&self, peer_id: &str) {
        self.shell_files.lock().await.retain_receipts(|_, receipt| {
            receipt.peer_id != peer_id || receipt.delivery != ShellFileDelivery::Clipboard
        });
    }

    pub(super) async fn abandon_shell_file_receipt(&self, peer_id: &str, id: &str) {
        let mut files = self.shell_files.lock().await;
        if files
            .receipts
            .get(id)
            .is_some_and(|receipt| receipt.peer_id == peer_id)
        {
            let receipt = files.retire_receipt(id).expect("matched receipt");
            if receipt.delivery == ShellFileDelivery::Drag {
                remember_shell_cancellation(&mut files, peer_id, id);
                if files.cancelled_drags.len() == SHELL_RECEIPT_LIMIT {
                    files.cancelled_drags.pop_front();
                }
                files.cancelled_drags.push_back(id.to_string());
            }
        }
    }

    pub(super) async fn register_outgoing_shell_receipt(&self, peer_id: &str, transfer_id: &str) {
        let mut files = self.shell_files.lock().await;
        files
            .outgoing_receipts
            .retain(|_, (_, created)| created.elapsed() < SHELL_RECEIPT_LIFETIME);
        if files.outgoing_receipts.len() >= 64
            && let Some(oldest) = files
                .outgoing_receipts
                .iter()
                .min_by_key(|(_, (_, created))| *created)
                .map(|(id, _)| id.clone())
        {
            files.outgoing_receipts.remove(&oldest);
        }
        files.outgoing_receipts.insert(
            transfer_id.to_string(),
            (peer_id.to_string(), Instant::now()),
        );
        files.latest_outgoing_receipt = Some(transfer_id.to_string());
        files.status =
            "Sending copied file. Wait until Files says it is ready to paste on the other PC."
                .into();
    }

    pub(crate) async fn receive_shell_file_receipt_result(
        &self,
        peer_id: &str,
        transfer_id: &str,
        result: ShellFileReceiptResult,
    ) {
        let mut files = self.shell_files.lock().await;
        if !files
            .outgoing_receipts
            .get(transfer_id)
            .is_some_and(|(peer, created)| {
                peer == peer_id && created.elapsed() < SHELL_RECEIPT_LIFETIME
            })
        {
            return;
        }
        files.outgoing_receipts.remove(transfer_id);
        if files.latest_outgoing_receipt.as_deref() != Some(transfer_id) {
            return;
        }
        files.latest_outgoing_receipt = None;
        files.status = match result {
            ShellFileReceiptResult::Ready => "File ready to paste on the other PC. A copy remains in its receive folder.",
            ShellFileReceiptResult::NewerClipboardPreserved => "File received on the other PC. Its newer clipboard was preserved; open the file from Files there.",
            ShellFileReceiptResult::Unavailable => "File received on the other PC, but Windows could not prepare its clipboard. Open the file from Files there.",
        }.into();
    }

    pub(crate) async fn outbound_shell_file_delivery(
        &self,
        peer_id: &str,
        transfer_id: &str,
    ) -> Option<ShellFileDelivery> {
        self.outbound_file_transfers
            .read()
            .await
            .get(transfer_id)
            .filter(|transfer| transfer.peer_id == peer_id)
            .and_then(|transfer| transfer.shell_delivery)
    }

    #[cfg(test)]
    pub(crate) async fn admit_shell_file_receipt(
        &self,
        peer_id: &str,
        transfer_id: &str,
        drag: bool,
    ) -> Result<()> {
        let policy = self.clipboard_sharing_policy().await;
        self.admit_shell_file_receipt_with_policy(peer_id, transfer_id, drag, Some(&policy))
            .await
    }

    pub(crate) async fn admit_shell_file_receipt_with_policy(
        &self,
        peer_id: &str,
        transfer_id: &str,
        drag: bool,
        policy: Option<&ClipboardSharingPolicy>,
    ) -> Result<()> {
        anyhow::ensure!(
            drag || policy.is_some_and(|policy| policy.enabled),
            "clipboard_sharing_disabled"
        );
        self.ensure_file_transfer_enabled().await?;
        if !self.file_transfer_auto_accept_trusted_peers().await {
            anyhow::bail!("receive_policy_denied");
        }
        if !self.input_broker_route_active() {
            anyhow::bail!("shell_broker_unavailable");
        }
        if uuid::Uuid::parse_str(transfer_id).is_err() {
            anyhow::bail!("invalid_transfer_id");
        }
        let mut files = self.shell_files.lock().await;
        files
            .cancelled_receipts
            .retain(|_, created| created.elapsed() < SHELL_RECEIPT_LIFETIME);
        if files
            .cancelled_receipts
            .contains_key(&(peer_id.to_string(), transfer_id.to_string()))
        {
            anyhow::bail!("shell_receipt_cancelled");
        }
        files.retain_receipts(|_, receipt| receipt.created_at.elapsed() < SHELL_RECEIPT_LIFETIME);
        if files.receipts.len() >= SHELL_RECEIPT_LIMIT || files.receipts.contains_key(transfer_id) {
            anyhow::bail!("shell_receipt_capacity");
        }
        if drag
            && files
                .receipts
                .values()
                .any(|receipt| receipt.delivery == ShellFileDelivery::Drag)
        {
            anyhow::bail!("shell_drag_already_active");
        }
        let sequence = files
            .clipboard_sequence
            .ok_or_else(|| anyhow::anyhow!("shell_broker_unavailable"))?;
        if drag && !files.native_available {
            anyhow::bail!("native_shell_drag_unavailable");
        }
        // Snapshot the last sequence already observed by the receiver broker. If
        // the user copied between that observation and admission, the native
        // compare under OpenClipboard conservatively preserves the newer copy.
        files.receipts.insert(
            transfer_id.to_string(),
            PendingShellReceipt {
                peer_id: peer_id.to_string(),
                expected_sequence: sequence,
                path: None,
                drag_staging: None,
                native_exposed: false,
                delivery: if drag {
                    ShellFileDelivery::Drag
                } else {
                    ShellFileDelivery::Clipboard
                },
                created_at: Instant::now(),
                drag_stage: IncomingDragStage::Receiving,
                last_source_alive: Instant::now(),
                input_generation: None,
            },
        );
        Ok(())
    }

    pub(crate) async fn complete_shell_file_receipt(
        &self,
        peer_id: &str,
        transfer_id: &str,
        path: &Path,
        drag_staging: Option<platform_windows::user_io::OwnedDragStaging>,
    ) {
        if let Some(receipt) = self.shell_files.lock().await.receipts.get_mut(transfer_id)
            && receipt.peer_id == peer_id
        {
            receipt.path = Some(path.to_path_buf());
            receipt.drag_staging = drag_staging;
        }
    }

    #[cfg(test)]
    pub(crate) async fn exchange_shell_file_broker(
        &self,
        verified_client: Option<InputBrokerClientIdentity>,
        broker_token: &str,
        exchange: ShellFileExchange,
    ) -> Result<ShellFileExchangeReply> {
        let generation = self.clipboard_sharing_policy().await.generation;
        self.exchange_shell_file_broker_at_generation(
            verified_client,
            broker_token,
            exchange,
            Some(generation),
        )
        .await
    }

    pub(crate) async fn exchange_shell_file_broker_at_generation(
        &self,
        verified_client: Option<InputBrokerClientIdentity>,
        broker_token: &str,
        mut exchange: ShellFileExchange,
        policy_generation: Option<u64>,
    ) -> Result<ShellFileExchangeReply> {
        if self
            .input_broker_client_rejection(&verified_client)
            .is_some()
            || !self
                .input_broker
                .validate_without_touch(broker_token, Instant::now())
            || !verified_client
                .as_ref()
                .and_then(InputBrokerClientIdentity::process_identity)
                .is_some_and(|identity| self.input_broker.attached_process_matches(&identity))
        {
            return Ok(ShellFileExchangeReply {
                status: "File sharing is waiting for the desktop session.".into(),
                ..Default::default()
            });
        }
        let active_peer_id = self.active_input_capture_target().await;
        let enabled = self.ensure_file_transfer_enabled().await.is_ok();
        let failed: HashSet<String> = self
            .file_transfer_records
            .read()
            .await
            .iter()
            .filter(|record| {
                matches!(
                    record.state,
                    FileTransferState::Failed | FileTransferState::Cancelled
                )
            })
            .map(|record| record.transfer_id.clone())
            .collect();
        let policy = self.clipboard_sharing_policy().await;
        if !policy.enabled || policy_generation != Some(policy.generation) {
            exchange.source_path = None;
            exchange.source_error = None;
        } else if exchange.source_path.is_some() || exchange.source_error.is_some() {
            self.observe_local_shell_clipboard(exchange.clipboard_sequence)
                .await;
        }
        let mut files = self.shell_files.lock().await;
        let mut abandoned = Vec::new();
        let mut receipt_result = None;
        if files.broker_token != broker_token {
            // Receipts and their clipboard comparison belong to one desktop
            // attachment. Restarting a tray never replays a completed receipt.
            if let Some(source) = &files.source_drag {
                abandoned.push((source.peer_id.clone(), source.id.clone()));
            }
            abandoned.extend(
                files
                    .receipts
                    .iter()
                    .filter(|(_, receipt)| receipt.delivery == ShellFileDelivery::Drag)
                    .map(|(id, receipt)| (receipt.peer_id.clone(), id.clone())),
            );
            *files = ShellFileState {
                broker_token: broker_token.to_string(),
                ..Default::default()
            };
        }
        files.native_available = exchange.native_available;
        if !files.accepts_source_sequence(exchange.clipboard_sequence) {
            exchange.source_path = None;
            exchange.source_error = None;
        }
        if files.clipboard_sequence.is_none_or(|previous| {
            let delta = (exchange.clipboard_sequence as u32).wrapping_sub(previous as u32);
            delta != 0 && delta < (1 << 31)
        }) {
            files.attempted_targets.clear();
            // Readiness belongs to the latest copy attempt, including a new
            // selection that is rejected before it can register a transfer.
            files.latest_outgoing_receipt = None;
            files.clipboard_sequence = Some(exchange.clipboard_sequence);
        }
        files.retain_receipts(|id, receipt| {
            receipt.created_at.elapsed() < SHELL_RECEIPT_LIFETIME && !failed.contains(id)
        });
        if let Some(id) = files.latest_outgoing_receipt.clone()
            && files
                .outgoing_receipts
                .get(&id)
                .is_some_and(|(_, created)| {
                    created.elapsed() >= SHELL_RECEIPT_LIFETIME || failed.contains(&id)
                })
        {
            files.outgoing_receipts.remove(&id);
            files.latest_outgoing_receipt = None;
            files.status = "The copied file could not be confirmed ready to paste. Check Files on the other PC for a receipt or retry the copy.".into();
        }
        if let Some(report) = exchange.receipt_report
            && files
                .receipts
                .get(&report.transfer_id)
                .is_some_and(|receipt| {
                    receipt.path.is_some() && receipt.delivery == ShellFileDelivery::Clipboard
                })
            && let Some(completed) = files.receipts.remove(&report.transfer_id)
        {
            if report.applied && report.applied_sequence == Some(exchange.clipboard_sequence) {
                for receipt in files.receipts.values_mut() {
                    if receipt.peer_id == completed.peer_id
                        && receipt.created_at >= completed.created_at
                        && receipt.expected_sequence == completed.expected_sequence
                    {
                        receipt.expected_sequence = exchange.clipboard_sequence;
                    }
                }
            }
            files.status = if report.applied {
                "File ready to paste. A copy remains in your receive folder.".into()
            } else {
                match report.reason.as_str() {
                    "newer_clipboard_preserved" => "File received. Your newer clipboard was preserved; open the file from Files.",
                    _ => "File received, but Windows could not put it on the clipboard. Open it from Files.",
                }.into()
            };
            let result = if report.applied {
                ShellFileReceiptResult::Ready
            } else if report.reason == "newer_clipboard_preserved" {
                ShellFileReceiptResult::NewerClipboardPreserved
            } else {
                ShellFileReceiptResult::Unavailable
            };
            receipt_result = Some((completed.peer_id, report.transfer_id, result));
        }
        if !enabled {
            files
                .receipts
                .retain(|_, receipt| receipt.delivery == ShellFileDelivery::Drag);
            files.status = "File sharing is off.".into();
        } else if let Some(error) = exchange.source_error.as_deref() {
            files.status = match error {
                "copy_only" => {
                    "Use Copy, not Cut, for files between PCs. The source file will be kept."
                }
                "single_file_only" => {
                    "Copy one local file at a time. Multiple files are not supported yet."
                }
                "network_files_unsupported" => {
                    "Network files are not supported. Choose one file on this PC."
                }
                _ => "This file selection is not supported. Choose one local regular file.",
            }
            .into();
        }
        let send = if enabled && exchange.source_error.is_none() && files.source_drag.is_none() {
            match (active_peer_id.as_deref(), exchange.source_path) {
                (Some(peer), Some(path))
                    if path.len() <= 65536 && !files.attempted_targets.contains(peer) =>
                {
                    files.attempted_targets.insert(peer.to_string());
                    Some((peer.to_string(), path, policy.generation))
                }
                (None, Some(_)) if files.attempted_targets.is_empty() => {
                    files.status =
                        "File copied. Move to a connected PC to send it, then paste when ready."
                            .into();
                    None
                }
                _ => None,
            }
        } else {
            None
        };
        drop(files);
        drop(policy);
        if let Some((peer_id, transfer_id, result)) = receipt_result {
            self.queue_outgoing_input_payload(
                &peer_id,
                OutboundPayload::ShellFileReceiptResult {
                    transfer_id,
                    result,
                },
            )
            .await;
        }
        for (peer_id, id) in abandoned {
            self.send_shell_drag_control(&peer_id, &id, ShellDragPhase::Cancel)
                .await;
        }
        self.process_shell_drag_events(exchange.drag_events).await;
        if let Some((peer_id, path, generation)) = send {
            let result = self
                .queue_file_from_path_with_delivery(
                    &peer_id,
                    Path::new(&path),
                    None,
                    Some(ShellFileSourceIntent {
                        delivery: ShellFileDelivery::Clipboard,
                        transfer_id: None,
                        clipboard_observation: Some((exchange.clipboard_sequence, generation)),
                    }),
                )
                .await;
            if let Err(error) = result
                && self.clipboard_sharing_policy().await.generation == generation
            {
                self.shell_files.lock().await.status = {
                    // User-facing status deliberately excludes OS error paths.
                    if error.to_string().contains("regular file") {
                        "Folders are not supported. Copy one local regular file.".into()
                    } else if error.to_string().contains("network_files_unsupported") {
                        "Network files are not supported. Copy one local file.".into()
                    } else {
                        "The copied file could not be sent. Check file sharing, the connection and Files for details.".into()
                    }
                };
            }
        }
        let (edges, drag_commands, remote_drag_lease) = self.shell_drag_projection(enabled).await;
        let accepts_files = self.file_transfer_auto_accept_trusted_peers().await;
        let policy = self.clipboard_sharing_policy().await;
        // Hold the read guard through receipt projection. FileStart retires the
        // old ordinary apply before admitting its receipt, and apply reporting
        // advances the expected sequence before removing this barrier.
        let clipboard = self.clipboard.sync.read().await;
        let files = self.shell_files.lock().await;
        let receipt = if policy.enabled
            && enabled
            && accepts_files
            && clipboard.retired_broker_apply.is_none()
        {
            files
                .receipts
                .iter()
                .filter_map(|(id, pending)| {
                    pending
                        .path
                        .as_ref()
                        .filter(|_| pending.delivery == ShellFileDelivery::Clipboard)
                        .map(|path| ShellFileReceipt {
                            transfer_id: id.clone(),
                            path: path.to_string_lossy().into_owned(),
                            expected_clipboard_sequence: pending.expected_sequence,
                            delivery: pending.delivery,
                        })
                })
                .next()
        } else {
            None
        };
        Ok(ShellFileExchangeReply {
            accepted: true,
            sharing_enabled: policy.enabled,
            policy_generation: Some(policy.generation),
            status: files.status.clone(),
            active_peer_id,
            receipt,
            edges,
            drag_commands,
            remote_drag_lease,
        })
    }
}

impl ShellFileState {
    fn accepts_source_sequence(&self, sequence: u64) -> bool {
        let current = self
            .clipboard_sequence
            .is_none_or(|previous| (sequence as u32).wrapping_sub(previous as u32) < (1 << 31));
        let after_remote = self.remote_clipboard_baseline.is_none_or(|baseline| {
            let delta = (sequence as u32).wrapping_sub(baseline as u32);
            delta != 0 && delta < (1 << 31)
        });
        current && after_remote
    }
}

#[cfg(test)]
mod tests;
