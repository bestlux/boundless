// Interactive shell clipboard worker; independent of input and image failures.
use app_services::shell_files::{
    ShellDragCommand, ShellDragEvent, ShellFileDelivery, ShellFileEdge, ShellFileExchange,
    ShellFileExchangeReply, ShellFileReceiptReport,
};
use platform_windows::shell_drag::{EdgeDropZone, ShellDragService};

fn shell_file_status() -> &'static std::sync::Mutex<String> {
    static STATUS: std::sync::OnceLock<std::sync::Mutex<String>> = std::sync::OnceLock::new();
    STATUS.get_or_init(|| std::sync::Mutex::new(String::new()))
}

fn set_shell_file_status(status: impl Into<String>) {
    *shell_file_status()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = status.into();
}

type ShellSourceActivity = std::sync::Arc<std::sync::atomic::AtomicBool>;
fn shell_source_gate() -> &'static std::sync::Mutex<Option<ShellSourceActivity>> {
    static GATE: std::sync::Mutex<Option<ShellSourceActivity>> = std::sync::Mutex::new(None);
    &GATE
}

fn shell_drag_handoff_waiting() -> bool {
    shell_source_gate()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .as_ref()
        .is_some_and(|gate| gate.load(std::sync::atomic::Ordering::Acquire))
}

struct ShellSourceGateGuard(ShellSourceActivity);
impl ShellSourceGateGuard {
    fn bind(gate: ShellSourceActivity) -> Self {
        *shell_source_gate()
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(gate.clone());
        Self(gate)
    }
}
impl Drop for ShellSourceGateGuard {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::Release);
        let mut current = shell_source_gate()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if current
            .as_ref()
            .is_some_and(|gate| std::sync::Arc::ptr_eq(gate, &self.0))
        {
            *current = None;
        }
    }
}

fn shell_drag_zones(
    edges: &[ShellFileEdge],
    bounds: Option<(i32, i32, i32, i32)>,
) -> Vec<EdgeDropZone> {
    let Some((left, top, inclusive_right, inclusive_bottom)) = bounds else {
        return Vec::new();
    };
    let right = inclusive_right.saturating_add(1);
    let bottom = inclusive_bottom.saturating_add(1);
    let mut zones = Vec::new();
    for edge in edges.iter().take(4) {
        let (x1, y1, x2, y2) = match edge.edge.as_str() {
            "left" => (
                left,
                top.saturating_add(32),
                left.saturating_add(24),
                bottom.saturating_sub(32),
            ),
            "right" => (
                right.saturating_sub(24),
                top.saturating_add(32),
                right,
                bottom.saturating_sub(32),
            ),
            "top" => (
                left.saturating_add(32),
                top,
                right.saturating_sub(32),
                top.saturating_add(24),
            ),
            "bottom" => (
                left.saturating_add(32),
                bottom.saturating_sub(24),
                right.saturating_sub(32),
                bottom,
            ),
            _ => continue,
        };
        if x2 > x1 && y2 > y1 {
            zones.push(EdgeDropZone {
                id: edge.edge.clone(),
                peer_id: edge.peer_id.clone(),
                left: x1,
                top: y1,
                right: x2,
                bottom: y2,
            });
        }
    }
    zones
}

#[derive(Default)]
struct ShellNativeProgress {
    zones: Vec<EdgeDropZone>,
    requested_handoff: Option<String>,
    committed_handoff: Option<String>,
    prepared_remote: Option<String>,
    fault: Option<String>,
}

fn collect_shell_drag_events(
    service: &ShellDragService,
    progress: &mut ShellNativeProgress,
    pending: &mut Vec<ShellDragEvent>,
) {
    use platform_windows::shell_drag::{RemoteDragOutcome, ShellDragEvent as Native};
    while let Some(event) = service.try_event() {
        if pending.len() >= 32 {
            progress.fault = Some(
                "File dragging stopped because its event queue filled. Restart Boundless to retry."
                    .into(),
            );
            break;
        }
        let event = match event {
            Native::SourceEntered {
                id,
                peer_id,
                edge_id,
                path,
            } => ShellDragEvent::SourceEntered {
                id,
                peer_id,
                edge: edge_id,
                path: path.to_string_lossy().into_owned(),
            },
            Native::SourceHandoffReady { id } => ShellDragEvent::SourceHandoffReady { id },
            Native::SourceReleased { id } => ShellDragEvent::SourceReleased { id },
            Native::SourceLeft { id } => ShellDragEvent::Cancelled { id },
            Native::SourceCancelled { id, reason: _ } => ShellDragEvent::Cancelled { id },
            Native::RemotePrepared { id } => ShellDragEvent::RemotePrepared { id },
            Native::RemoteStarted { id } => ShellDragEvent::RemoteStarted { id },
            Native::RemoteFinished {
                id,
                outcome,
                completion_confirmed,
            } => {
                if progress.prepared_remote.as_deref() == Some(&id) {
                    progress.prepared_remote = None;
                }
                ShellDragEvent::RemoteFinished {
                    id,
                    dropped: outcome == RemoteDragOutcome::Dropped,
                    completion_confirmed,
                }
            }
            Native::Fault(_) => {
                progress.fault = Some("Windows file dragging is unavailable. Restart Boundless to retry; clipboard and explicit file sending remain available.".into());
                break;
            }
        };
        pending.push(event);
    }
}

fn apply_shell_drag_commands(
    service: &ShellDragService,
    progress: &mut ShellNativeProgress,
    reply: &ShellFileExchangeReply,
    pending: &mut Vec<ShellDragEvent>,
) {
    let zones = shell_drag_zones(&reply.edges, virtual_screen_bounds());
    if zones != progress.zones && service.set_zones(zones.clone()).is_ok() {
        progress.zones = zones;
    }
    for command in &reply.drag_commands {
        let (id, result) = match command {
            ShellDragCommand::HandoffSource { id }
                if progress.requested_handoff.as_ref() != Some(id) =>
            {
                let result = service.handoff_source(id);
                if result.is_ok() {
                    progress.requested_handoff = Some(id.clone());
                }
                (id, result)
            }
            ShellDragCommand::SourceHandedOff { id }
                if progress.committed_handoff.as_ref() != Some(id) =>
            {
                let result = service.complete_source_handoff(id);
                if result.is_ok() {
                    progress.committed_handoff = Some(id.clone());
                }
                (id, result)
            }
            ShellDragCommand::PrepareRemote { id, path }
                if progress.prepared_remote.as_ref() != Some(id) =>
            {
                let result = service.prepare_remote(
                    id.clone(),
                    std::path::PathBuf::from(path),
                    Duration::from_secs(120),
                );
                if result.is_ok() {
                    progress.prepared_remote = Some(id.clone());
                }
                (id, result)
            }
            ShellDragCommand::StartRemote { id } => (id, service.authorize_remote(id)),
            ShellDragCommand::DropRemote { id } => (id, service.release_remote(id)),
            ShellDragCommand::Cancel { id } => (id, service.cancel(id)),
            _ => continue,
        };
        if result.is_err() {
            let _ = service.cancel(id);
            if pending.len() < 32 {
                pending.push(ShellDragEvent::Cancelled { id: id.clone() });
            }
            set_shell_file_status(
                "The file drag could not continue. The source file is unchanged; try dragging it again.",
            );
        }
    }
    if let Some(id) = &reply.remote_drag_lease {
        // Before Start the prepared operation has its own initial bounded lease;
        // after Start refresh requires live broker, peer and input-owner policy.
        let _ = service.refresh_remote(id, Duration::from_secs(2));
    } else if let Some(id) = &progress.prepared_remote {
        let _ = service.cancel(id);
    }
}

enum ShellClipboardResult {
    Read {
        generation: u64,
        selection: Result<(u64, platform_windows::shell_clipboard::FileSelection)>,
    },
    Published(Result<u64>),
}

#[derive(Default)]
struct ShellSelectionCache {
    generation: Option<u64>,
    selection: Option<(u64, platform_windows::shell_clipboard::FileSelection)>,
}

impl ShellSelectionCache {
    fn observe_policy(&mut self, generation: Option<u64>, sequence: Option<u64>) {
        if self.generation != generation {
            self.generation = generation;
            self.selection = None;
        }
        if generation.is_some() && self.selection.is_none() {
            self.selection =
                sequence.map(|n| (n, platform_windows::shell_clipboard::FileSelection::None));
        }
    }

    fn read_generation(&self, sequence: u64) -> Option<u64> {
        self.generation
            .filter(|_| self.selection.as_ref().is_some_and(|(n, _)| *n != sequence))
    }

    fn finish_read(
        &mut self,
        generation: u64,
        selection: Result<(u64, platform_windows::shell_clipboard::FileSelection)>,
    ) {
        if self.generation == Some(generation)
            && let Ok(selection) = selection
        {
            self.selection = Some(selection);
        }
    }
}

fn gate_shell_drag_capture(
    batch: &mut BrokerCaptureBatch,
    admitted: bool,
    local_button_gesture: bool,
) {
    if admitted {
        batch.captured_events.clear();
    }
    if admitted || local_button_gesture {
        batch.handoff_probe = None;
    }
}

async fn shell_file_broker_loop(mut client: ControlPlaneServiceClient<Channel>, token: String) {
    let mut report = None;
    let mut last_applied = None;
    let mut clipboard_job: Option<NativeClipboardJob<ShellClipboardResult>> = None;
    let mut publishing_id: Option<String> = None;
    let mut cached_selection = ShellSelectionCache::default();
    let mut service = tokio::task::spawn_blocking(|| ShellDragService::start(Vec::new()))
        .await
        .ok()
        .and_then(Result::ok);
    let _gate = service
        .as_ref()
        .map(|service| ShellSourceGateGuard::bind(service.activity_flag()));
    let mut progress = ShellNativeProgress::default();
    if service.is_none() {
        progress.fault =
            Some("Windows file dragging could not start. Restart Boundless to retry.".into());
    }
    let mut pending_drag_events = Vec::new();
    loop {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if let Some(native) = &service {
            collect_shell_drag_events(native, &mut progress, &mut pending_drag_events);
        }
        if progress.fault.is_some() {
            drop(service.take());
        }
        if let Some(job) = clipboard_job.as_mut() {
            let completed = match job.poll_completed() {
                Ok(None) => None,
                Ok(Some(value)) => Some(value),
                Err(error) => Some(ShellClipboardResult::Published(Err(error))),
            };
            if let Some(completed) = completed {
                clipboard_job = None;
                match completed {
                    ShellClipboardResult::Read {
                        generation,
                        selection,
                    } => {
                        cached_selection.finish_read(generation, selection);
                    }
                    ShellClipboardResult::Published(result) => {
                        if let Some(id) = publishing_id.take()
                            && !result
                                .as_ref()
                                .is_err_and(|error| error.to_string() == "clipboard_busy")
                        {
                            report = Some(ShellFileReceiptReport {
                                transfer_id: id.clone(),
                                applied: result.is_ok(),
                                applied_sequence: result.as_ref().ok().copied(),
                                reason: result
                                    .err()
                                    .map(|error| error.to_string())
                                    .unwrap_or_default(),
                            });
                            last_applied = Some(id);
                        }
                    }
                }
            }
        }
        let observed_sequence = platform_windows::shell_clipboard::sequence_number();
        let sequence = observed_sequence.unwrap_or_default();
        let selection = cached_selection
            .selection
            .as_ref()
            .filter(|(observed, _)| *observed == sequence)
            .map(|(_, selection)| selection.clone())
            .unwrap_or(platform_windows::shell_clipboard::FileSelection::None);
        let (source_path, source_error) = match selection {
            platform_windows::shell_clipboard::FileSelection::None => (None, None),
            platform_windows::shell_clipboard::FileSelection::Single(path) => {
                (Some(path.to_string_lossy().into_owned()), None)
            }
            platform_windows::shell_clipboard::FileSelection::Unsupported(reason) => {
                (None, Some(reason.to_string()))
            }
        };
        let exchange = ShellFileExchange {
            native_available: service.is_some(),
            clipboard_sequence: sequence,
            source_path,
            source_error,
            receipt_report: report.clone(),
            drag_events: pending_drag_events.clone(),
        };
        let request = ipc_api::boundless::v1::ShellFileBrokerRequest {
            broker_token: token.clone(),
            policy_generation: cached_selection.generation,
            exchange_json: serde_json::to_string(&exchange).expect("shell request serializes"),
        };
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            client.exchange_shell_file_broker(request),
        )
        .await;
        let reply: ShellFileExchangeReply = match result {
            Ok(Ok(reply)) => match serde_json::from_str(&reply.into_inner().exchange_json) {
                Ok(reply) => reply,
                Err(_) => {
                    if let Some(job) = &clipboard_job { job.revoke(); }
                    set_shell_file_status("File sharing response unavailable.");
                    continue;
                }
            },
            _ => {
                if let Some(job) = &clipboard_job { job.revoke(); }
                set_shell_file_status("File sharing is reconnecting.");
                continue;
            }
        };
        if !reply.accepted {
            set_shell_file_status(reply.status);
            break;
        }
        let generation = reply.policy_generation.filter(|_| reply.sharing_enabled);
        if cached_selection.generation != generation
            && let Some(job) = &clipboard_job
        {
            job.revoke();
        }
        let baselining = generation.is_some()
            && (cached_selection.generation != generation || cached_selection.selection.is_none());
        let baseline = if baselining {
            platform_windows::shell_clipboard::sequence_number()
        } else {
            None
        };
        cached_selection.observe_policy(generation, baseline);
        report = None;
        pending_drag_events.clear();
        set_shell_file_status(
            progress
                .fault
                .clone()
                .unwrap_or_else(|| reply.status.clone()),
        );
        if let Some(native) = &service {
            apply_shell_drag_commands(native, &mut progress, &reply, &mut pending_drag_events);
        }
        if clipboard_job.is_none() {
            let pending_receipt = reply.receipt.filter(|receipt| {
                generation.is_some()
                    && last_applied.as_deref() != Some(receipt.transfer_id.as_str())
                    && receipt.delivery == ShellFileDelivery::Clipboard
            });
            let started = if let Some(receipt) = pending_receipt {
                publishing_id = Some(receipt.transfer_id);
                NativeClipboardJob::start(move |authority| {
                    ShellClipboardResult::Published(
                        platform_windows::shell_clipboard::publish_received_file(
                            &receipt.path,
                            receipt.expected_clipboard_sequence,
                            || authority.check(),
                        ),
                    )
                })
            } else if !baselining
                && let Some(generation) =
                    observed_sequence.and_then(|n| cached_selection.read_generation(n))
            {
                publishing_id = None;
                NativeClipboardJob::start(move |authority| ShellClipboardResult::Read {
                    generation,
                    selection: authority.check().and_then(|_| {
                        platform_windows::shell_clipboard::read_selection_at_sequence(sequence)
                    }),
                })
            } else {
                Ok(None)
            };
            match started {
                Ok(job) => clipboard_job = job,
                Err(_) => set_shell_file_status(
                    "Windows clipboard is unavailable. File dragging can continue.",
                ),
            }
        }
    }
}

#[cfg(test)]
mod shell_file_broker_tests {
    use super::*;

    #[test]
    fn file_clipboard_policy_discards_late_selections_and_requires_a_new_copy() {
        use platform_windows::shell_clipboard::FileSelection;
        let mut cache = ShellSelectionCache::default();
        assert!(cache.read_generation(9).is_none());
        cache.observe_policy(Some(1), Some(10));
        assert!(cache.read_generation(10).is_none());
        assert_eq!(cache.read_generation(11), Some(1));
        cache.observe_policy(None, Some(11));
        cache.finish_read(1, Ok((11, FileSelection::Single("synthetic.txt".into()))));
        assert!(cache.selection.is_none());
        assert!(cache.read_generation(12).is_none());
        cache.observe_policy(Some(3), None);
        assert!(cache.read_generation(12).is_none());
        cache.observe_policy(Some(3), Some(12));
        assert!(cache.read_generation(12).is_none());
        assert_eq!(cache.read_generation(13), Some(3));
        cache.observe_policy(Some(5), Some(13));
        cache.finish_read(3, Ok((13, FileSelection::Single("stale.txt".into()))));
        assert!(matches!(cache.selection, Some((13, FileSelection::None))));
    }
    #[test]
    fn physical_drag_gates_edge_probe_before_ole_admission_without_dropping_remote_motion() {
        let mut forwarding = BrokerCaptureForwardingGate::default();
        let mut batch = forwarding.prepare_batch(
            vec![core_input::InputEvent::MouseMove { dx: 80, dy: 0 }],
            false,
            true,
        );
        assert!(batch.handoff_probe.is_some());
        gate_shell_drag_capture(&mut batch, false, true); // hook beat DragEnter
        assert!(batch.handoff_probe.is_none());
        assert!(batch.observed_local_activity);
        let mut remote = BrokerCaptureBatch {
            captured_events: vec![core_input::InputEvent::MouseMove { dx: 8, dy: 0 }],
            ..Default::default()
        };
        gate_shell_drag_capture(&mut remote, false, true); // committed remote drag
        assert_eq!(remote.captured_events.len(), 1);
        gate_shell_drag_capture(&mut remote, true, true); // source still preparing
        assert!(remote.captured_events.is_empty());
        let mut ordinary = forwarding.prepare_batch(
            vec![core_input::InputEvent::MouseMove { dx: 80, dy: 0 }],
            false,
            true,
        );
        gate_shell_drag_capture(&mut ordinary, false, false);
        assert_eq!(ordinary.handoff_probe, Some((80, 0)));
    }
    #[test]
    fn native_drag_zones_follow_configured_edges_and_exclude_corners() {
        let zones = shell_drag_zones(
            &[
                ShellFileEdge {
                    edge: "left".into(),
                    peer_id: "left-pc".into(),
                },
                ShellFileEdge {
                    edge: "top".into(),
                    peer_id: "top-pc".into(),
                },
            ],
            Some((-1920, 0, 1919, 1079)),
        );
        assert_eq!(zones.len(), 2);
        assert_eq!(
            (zones[0].left, zones[0].right, zones[0].top, zones[0].bottom),
            (-1920, -1896, 32, 1048)
        );
        assert_eq!(zones[0].peer_id, "left-pc");
        assert_eq!((zones[1].top, zones[1].bottom), (0, 24));
        assert!(shell_drag_zones(&[], Some((0, 0, 100, 100))).is_empty());
    }
}
