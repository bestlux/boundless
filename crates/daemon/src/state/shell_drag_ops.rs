// Included in shell_file_ops: all path-bearing state remains local to its broker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OutgoingDragStage {
    Preparing,
    HandoffRequested,
    Starting,
    Controlling,
    Released,
}

struct OutgoingShellDrag {
    id: String,
    peer_id: String,
    edge: String,
    stage: OutgoingDragStage,
    created_at: Instant,
    last_alive_sent: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IncomingDragStage {
    Receiving,
    Preparing,
    Prepared,
    StartRequested,
    Active,
    DropRequested,
}

fn shell_edge_direction(edge: &str) -> Option<SwitchDirection> {
    match edge {
        "left" => Some(SwitchDirection::Left),
        "right" => Some(SwitchDirection::Right),
        "top" => Some(SwitchDirection::Up),
        "bottom" => Some(SwitchDirection::Down),
        _ => None,
    }
}

fn remember_shell_cancellation(files: &mut ShellFileState, peer_id: &str, id: &str) {
    files
        .cancelled_receipts
        .retain(|_, created| created.elapsed() < SHELL_RECEIPT_LIFETIME);
    if files.cancelled_receipts.len() >= 64
        && let Some(oldest) = files
            .cancelled_receipts
            .iter()
            .min_by_key(|(_, created)| **created)
            .map(|(key, _)| key.clone())
    {
        files.cancelled_receipts.remove(&oldest);
    }
    files
        .cancelled_receipts
        .insert((peer_id.to_string(), id.to_string()), Instant::now());
}

impl AppState {
    async fn send_shell_drag_control(&self, peer_id: &str, id: &str, phase: ShellDragPhase) {
        self.queue_outgoing_input_payload(
            peer_id,
            OutboundPayload::ShellDragControl {
                transfer_id: id.to_string(),
                phase,
            },
        )
        .await;
    }

    async fn shell_drag_allowed(&self) -> bool {
        if !self.shell_files.lock().await.native_available {
            return false;
        }
        let config = self.config.read().await;
        config
            .features
            .get("transfer_file")
            .copied()
            .unwrap_or(false)
            && config.features.get("share_input").copied().unwrap_or(false)
            && !self.input_broker.input_paused()
    }

    async fn cancel_shell_drag(&self, id: &str) {
        let mut files = self.shell_files.lock().await;
        let source = files
            .source_drag
            .as_ref()
            .filter(|source| source.id == id)
            .map(|source| (source.peer_id.clone(), source.stage));
        if source.is_some() {
            files.source_drag = None;
        }
        let incoming = files
            .receipts
            .get(id)
            .filter(|receipt| receipt.delivery == ShellFileDelivery::Drag)
            .map(|receipt| receipt.peer_id.clone());
        if incoming.is_some() {
            files.retire_receipt(id);
        }
        if source.is_none() && incoming.is_none() {
            return;
        }
        if let Some((peer, _)) = &source {
            remember_shell_cancellation(&mut files, peer, id);
        }
        if let Some(peer) = &incoming {
            remember_shell_cancellation(&mut files, peer, id);
        }
        if files.cancelled_drags.len() == SHELL_RECEIPT_LIMIT {
            files.cancelled_drags.pop_front();
        }
        files.cancelled_drags.push_back(id.to_string());
        files.status =
            "File drag cancelled. The source file is unchanged; drag it again to retry.".into();
        drop(files);
        if let Some((peer, stage)) = source {
            self.cancel_outbound_file_transfer(&peer, id, "shell_drag_cancelled")
                .await;
            if matches!(
                stage,
                OutgoingDragStage::Starting | OutgoingDragStage::Controlling
            ) {
                let _ = self
                    .queue_input_events(
                        &peer,
                        vec![InputEvent::MouseButton {
                            button: core_input::MouseButton::Left,
                            state: KeyState::Up,
                        }],
                    )
                    .await;
            }
            self.send_shell_drag_control(&peer, id, ShellDragPhase::Cancel)
                .await;
        }
        if let Some(peer) = incoming {
            self.send_shell_drag_control(&peer, id, ShellDragPhase::Cancel)
                .await;
        }
    }

    pub(crate) async fn receive_shell_drag_control(
        &self,
        peer_id: &str,
        id: &str,
        phase: ShellDragPhase,
    ) {
        if uuid::Uuid::parse_str(id).is_err() {
            return;
        }
        let authorization = self.input.control.authorization.read().await;
        let mut files = self.shell_files.lock().await;
        // Control frames have priority over the file stream. Cancel may arrive
        // before FileStart; retain its peer-bound tombstone to prevent restart.
        if phase == ShellDragPhase::Cancel {
            remember_shell_cancellation(&mut files, peer_id, id);
            if files.receipts.get(id).is_some_and(|receipt| {
                receipt.peer_id == peer_id && receipt.delivery == ShellFileDelivery::Clipboard
            }) {
                files.retire_receipt(id);
                return;
            }
        }
        if let Some(source) = files
            .source_drag
            .as_mut()
            .filter(|source| source.peer_id == peer_id && source.id == id)
        {
            match phase {
                ShellDragPhase::Ready if source.stage == OutgoingDragStage::Preparing => {
                    source.stage = OutgoingDragStage::HandoffRequested
                }
                ShellDragPhase::Running if source.stage == OutgoingDragStage::Starting => {
                    source.stage = OutgoingDragStage::Controlling
                }
                ShellDragPhase::Completed if source.stage == OutgoingDragStage::Released => {
                    files.source_drag = None;
                    remember_shell_cancellation(&mut files, peer_id, id);
                    files.status =
                        "File copied to the drop target. The source file is unchanged.".into();
                }
                ShellDragPhase::Cancel => {
                    drop(files);
                    drop(authorization);
                    self.cancel_shell_drag(id).await;
                }
                _ => {}
            }
            return;
        }
        if let Some(receipt) = files.receipts.get_mut(id).filter(|receipt| {
            receipt.peer_id == peer_id && receipt.delivery == ShellFileDelivery::Drag
        }) {
            match phase {
                ShellDragPhase::Alive => receipt.last_source_alive = Instant::now(),
                ShellDragPhase::Start if receipt.drag_stage == IncomingDragStage::Prepared => {
                    if authorization.allows_peer(peer_id)
                        && !authorization.auto_claim_quarantined(peer_id)
                    {
                        receipt.input_generation = Some(authorization.generation());
                        receipt.drag_stage = IncomingDragStage::StartRequested;
                    } else {
                        drop(files);
                        drop(authorization);
                        self.cancel_shell_drag(id).await;
                    }
                }
                ShellDragPhase::Drop if receipt.drag_stage == IncomingDragStage::Active => {
                    if !authorization.auto_claim_quarantined(peer_id)
                        && receipt.input_generation.is_some_and(|generation| {
                            authorization.authorizes_peer_generation(peer_id, generation)
                        })
                    {
                        receipt.drag_stage = IncomingDragStage::DropRequested;
                    } else {
                        drop(files);
                        drop(authorization);
                        self.cancel_shell_drag(id).await;
                    }
                }
                ShellDragPhase::Cancel => {
                    drop(files);
                    drop(authorization);
                    self.cancel_shell_drag(id).await;
                }
                _ => {}
            }
        }
    }

    async fn process_shell_drag_events(&self, events: Vec<ShellDragEvent>) {
        if events.len() > 32 {
            return;
        }
        for event in events {
            match event {
                ShellDragEvent::SourceEntered {
                    id,
                    peer_id,
                    edge,
                    path,
                } => {
                    let Some(direction) = shell_edge_direction(&edge) else {
                        continue;
                    };
                    if uuid::Uuid::parse_str(&id).is_err()
                        || path.len() > 65536
                        || !self.shell_drag_allowed().await
                    {
                        continue;
                    }
                    if self
                        .capture_handoff_target_for_direction(None, direction)
                        .await
                        != Some(CaptureHandoffTarget::Peer(peer_id.clone()))
                    {
                        continue;
                    }
                    let mut files = self.shell_files.lock().await;
                    if files.source_drag.is_some()
                        || files
                            .cancelled_receipts
                            .contains_key(&(peer_id.clone(), id.clone()))
                    {
                        continue;
                    }
                    // A prior Explorer clipboard selection must not also be sent
                    // when this separate drag hands control to its destination.
                    files.attempted_targets.insert(peer_id.clone());
                    files.source_drag = Some(OutgoingShellDrag {
                        id: id.clone(),
                        peer_id: peer_id.clone(),
                        edge,
                        stage: OutgoingDragStage::Preparing,
                        created_at: Instant::now(),
                        last_alive_sent: Instant::now(),
                    });
                    files.status = "Preparing file drag. Keep holding the mouse at the edge until the cursor moves to the other PC.".into();
                    drop(files);
                    if self
                        .queue_file_from_path_with_delivery(
                            &peer_id,
                            Path::new(&path),
                            None,
                            Some(ShellFileSourceIntent {
                                delivery: ShellFileDelivery::Drag,
                                transfer_id: Some(id.clone()),
                                clipboard_observation: None,
                            }),
                        )
                        .await
                        .is_err()
                    {
                        self.cancel_shell_drag(&id).await;
                    }
                }
                ShellDragEvent::SourceHandoffReady { id } => {
                    if !self.shell_drag_allowed().await {
                        self.cancel_shell_drag(&id).await;
                        continue;
                    }
                    let mut files = self.shell_files.lock().await;
                    let Some(source) = files.source_drag.as_mut().filter(|source| {
                        source.id == id && source.stage == OutgoingDragStage::HandoffRequested
                    }) else {
                        continue;
                    };
                    let peer_id = source.peer_id.clone();
                    let edge = source.edge.clone();
                    source.stage = OutgoingDragStage::Starting;
                    drop(files);
                    if self
                        .get_peer(&peer_id)
                        .await
                        .is_none_or(|peer| !peer.connected)
                        || self.set_input_capture_target(Some(&peer_id)).await.is_err()
                    {
                        self.cancel_shell_drag(&id).await;
                        continue;
                    }
                    let (x_norm, y_norm) = match edge.as_str() {
                        "left" => (u16::MAX, u16::MAX / 2),
                        "right" => (0, u16::MAX / 2),
                        "top" => (u16::MAX / 2, u16::MAX),
                        _ => (u16::MAX / 2, 0),
                    };
                    // Replay only the real held left button observed by native OLE.
                    // Put anchor/down before Start on the same ordered input queue.
                    if self
                        .queue_input_events(
                            &peer_id,
                            vec![
                                InputEvent::MouseMoveAbsolute { x_norm, y_norm },
                                InputEvent::MouseButton {
                                    button: core_input::MouseButton::Left,
                                    state: KeyState::Down,
                                },
                            ],
                        )
                        .await
                        .is_err()
                    {
                        self.cancel_shell_drag(&id).await;
                        continue;
                    }
                    self.send_shell_drag_control(&peer_id, &id, ShellDragPhase::Start)
                        .await;
                }
                ShellDragEvent::SourceReleased { id } => {
                    let mut files = self.shell_files.lock().await;
                    let Some(source) = files.source_drag.as_mut().filter(|source| source.id == id)
                    else {
                        continue;
                    };
                    if source.stage == OutgoingDragStage::Controlling {
                        source.stage = OutgoingDragStage::Released;
                        let peer = source.peer_id.clone();
                        drop(files);
                        self.send_shell_drag_control(&peer, &id, ShellDragPhase::Drop)
                            .await;
                    } else if source.stage != OutgoingDragStage::Released {
                        drop(files);
                        self.cancel_shell_drag(&id).await;
                    }
                }
                ShellDragEvent::Cancelled { id } => self.cancel_shell_drag(&id).await,
                ShellDragEvent::RemotePrepared { id } => {
                    let mut files = self.shell_files.lock().await;
                    let Some(receipt) = files.receipts.get_mut(&id).filter(|receipt| {
                        receipt.delivery == ShellFileDelivery::Drag && receipt.path.is_some()
                    }) else {
                        continue;
                    };
                    if receipt.drag_stage == IncomingDragStage::Preparing {
                        receipt.drag_stage = IncomingDragStage::Prepared;
                        let peer = receipt.peer_id.clone();
                        drop(files);
                        self.send_shell_drag_control(&peer, &id, ShellDragPhase::Ready)
                            .await;
                    }
                }
                ShellDragEvent::RemoteStarted { id } => {
                    let mut files = self.shell_files.lock().await;
                    if let Some(receipt) = files.receipts.get_mut(&id)
                        && receipt.drag_stage == IncomingDragStage::StartRequested
                    {
                        receipt.drag_stage = IncomingDragStage::Active;
                        let peer = receipt.peer_id.clone();
                        drop(files);
                        self.send_shell_drag_control(&peer, &id, ShellDragPhase::Running)
                            .await;
                    }
                }
                ShellDragEvent::RemoteFinished {
                    id,
                    dropped,
                    completion_confirmed,
                } => {
                    let mut files = self.shell_files.lock().await;
                    let receipt = files.receipts.remove(&id);
                    if let Some(receipt) = &receipt {
                        remember_shell_cancellation(&mut files, &receipt.peer_id, &id);
                        if completion_confirmed && let Some(staging) = &receipt.drag_staging {
                            staging.confirm_finished();
                        }
                    }
                    if let Some(index) = files
                        .retired_drag_staging
                        .iter()
                        .position(|(retired, _)| retired == &id)
                        && let Some((_, staging)) = files.retired_drag_staging.remove(index)
                        && completion_confirmed
                    {
                        staging.confirm_finished();
                    }
                    drop(files);
                    if let Some(receipt) = receipt {
                        self.send_shell_drag_control(
                            &receipt.peer_id,
                            &id,
                            if dropped {
                                ShellDragPhase::Completed
                            } else {
                                ShellDragPhase::Cancel
                            },
                        )
                        .await;
                    }
                }
            }
        }
    }

    async fn shell_drag_projection(
        &self,
        enabled: bool,
    ) -> (Vec<ShellFileEdge>, Vec<ShellDragCommand>, Option<String>) {
        let allowed = enabled && self.shell_drag_allowed().await;
        let mut edges = Vec::new();
        if allowed {
            for (edge, direction) in [
                ("left", SwitchDirection::Left),
                ("right", SwitchDirection::Right),
                ("top", SwitchDirection::Up),
                ("bottom", SwitchDirection::Down),
            ] {
                if let Some(CaptureHandoffTarget::Peer(peer_id)) = self
                    .capture_handoff_target_for_direction(None, direction)
                    .await
                {
                    edges.push(ShellFileEdge {
                        edge: edge.into(),
                        peer_id,
                    });
                }
            }
        }
        let active_capture = self.active_input_capture_target().await;
        let connected: HashSet<String> = self
            .config
            .read()
            .await
            .peers
            .iter()
            .filter(|peer| peer.connected)
            .map(|peer| peer.peer_id.clone())
            .collect();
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
        let authorization = self.input.control.authorization.read().await;
        let mut files = self.shell_files.lock().await;
        let mut cancellations = Vec::new();
        let mut alive = None;
        if let Some(source) = files.source_drag.as_mut() {
            let invalid_capture = matches!(
                source.stage,
                OutgoingDragStage::Starting | OutgoingDragStage::Controlling
            ) && active_capture.as_deref() != Some(&source.peer_id);
            if !allowed
                || invalid_capture
                || !edges
                    .iter()
                    .any(|edge| edge.peer_id == source.peer_id && edge.edge == source.edge)
                || source.created_at.elapsed() >= SHELL_RECEIPT_LIFETIME
                || !connected.contains(&source.peer_id)
                || failed.contains(&source.id)
            {
                cancellations.push(source.id.clone());
            } else if source.last_alive_sent.elapsed() >= Duration::from_millis(400) {
                source.last_alive_sent = Instant::now();
                alive = Some((source.peer_id.clone(), source.id.clone()));
            }
        }
        for (id, receipt) in &files.receipts {
            if receipt.delivery != ShellFileDelivery::Drag {
                continue;
            }
            if !allowed
                || receipt.created_at.elapsed() >= SHELL_RECEIPT_LIFETIME
                || receipt.last_source_alive.elapsed() >= Duration::from_secs(2)
                || !connected.contains(&receipt.peer_id)
                || failed.contains(id)
                || active_capture.is_some()
                || authorization.auto_claim_quarantined(&receipt.peer_id)
                || match receipt.input_generation {
                    Some(generation) => {
                        !authorization.authorizes_peer_generation(&receipt.peer_id, generation)
                    }
                    None => authorization
                        .owner()
                        .is_some_and(|owner| owner != receipt.peer_id),
                }
            {
                cancellations.push(id.clone());
            }
        }
        drop(files);
        drop(authorization);
        for id in cancellations {
            self.cancel_shell_drag(&id).await;
        }
        if let Some((peer, id)) = alive {
            self.send_shell_drag_control(&peer, &id, ShellDragPhase::Alive)
                .await;
        }
        let authorization = self.input.control.authorization.read().await;
        let mut files = self.shell_files.lock().await;
        let mut commands = files
            .cancelled_drags
            .drain(..)
            .map(|id| ShellDragCommand::Cancel { id })
            .collect::<Vec<_>>();
        if let Some(source) = &files.source_drag {
            match source.stage {
                OutgoingDragStage::HandoffRequested => {
                    commands.push(ShellDragCommand::HandoffSource {
                        id: source.id.clone(),
                    })
                }
                OutgoingDragStage::Controlling => {
                    commands.push(ShellDragCommand::SourceHandedOff {
                        id: source.id.clone(),
                    })
                }
                _ => {}
            }
        }
        let mut lease = None;
        for (id, receipt) in &mut files.receipts {
            if receipt.delivery != ShellFileDelivery::Drag {
                continue;
            }
            if authorization.auto_claim_quarantined(&receipt.peer_id)
                || receipt.input_generation.is_some_and(|generation| {
                    !authorization.authorizes_peer_generation(&receipt.peer_id, generation)
                })
            {
                commands.push(ShellDragCommand::Cancel { id: id.clone() });
                continue;
            }
            if let Some(path) = &receipt.path {
                lease = Some(id.clone());
                match receipt.drag_stage {
                    IncomingDragStage::Receiving | IncomingDragStage::Preparing => {
                        receipt.drag_stage = IncomingDragStage::Preparing;
                        receipt.native_exposed = true;
                        if let Some(staging) = &receipt.drag_staging {
                            staging.mark_exposed();
                        }
                        commands.push(ShellDragCommand::PrepareRemote {
                            id: id.clone(),
                            path: path.to_string_lossy().into_owned(),
                        });
                    }
                    IncomingDragStage::StartRequested => {
                        commands.push(ShellDragCommand::StartRemote { id: id.clone() })
                    }
                    IncomingDragStage::DropRequested => {
                        commands.push(ShellDragCommand::DropRemote { id: id.clone() })
                    }
                    _ => {}
                }
                break; // exactly one native receiver drag at a time
            }
        }
        if active_capture.is_some() {
            edges.clear();
        }
        (edges, commands, lease)
    }
}
