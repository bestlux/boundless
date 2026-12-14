use super::*;
const SID: &str = "S-1-5-21-1000-2000-3000-1001";

#[cfg(windows)]
#[tokio::test]
async fn drag_staging_cleanup_waits_for_confirmed_native_completion_even_after_cancel() {
    use platform_windows::user_io::{OwnedDragStaging, UserIoLease};
    use std::io::Write;
    for (cancelled, confirmed) in [(false, true), (true, true), (true, false)] {
        let (state, root, peer, _) = fixture().await;
        state
            .config
            .write()
            .await
            .file_transfer
            .auto_accept_trusted_peers = true;
        let id = uuid::Uuid::new_v4().to_string();
        state
            .admit_shell_file_receipt(&peer, &id, true)
            .await
            .unwrap();
        // Fixture broker identity is deliberately fake; stage file I/O under
        // the actual test user without changing the broker's authority tests.
        let lease = UserIoLease::capture(None).await.unwrap();
        let (staging, mut file) =
            OwnedDragStaging::create(lease, root.join("staging"), "original.txt".into())
                .await
                .unwrap();
        file.write_all(b"original content").unwrap();
        file.sync_all().unwrap();
        drop(file);
        staging.publish().await.unwrap();
        let path = staging.final_path().to_path_buf();
        let stage_dir = path.parent().unwrap().to_path_buf();
        state
            .complete_shell_file_receipt(&peer, &id, &path, Some(staging))
            .await;
        let (_, commands, _) = state.shell_drag_projection(true).await;
        assert!(commands.iter().any(|command| matches!(command, ShellDragCommand::PrepareRemote { id: current, .. } if current == &id)));
        if cancelled {
            state.cancel_shell_drag(&id).await;
            assert!(state.shell_files.lock().await.receipts.is_empty());
            assert_eq!(state.shell_files.lock().await.retired_drag_staging.len(), 1);
        }
        assert_eq!(std::fs::read(&path).unwrap(), b"original content");
        state
            .process_shell_drag_events(vec![ShellDragEvent::RemoteFinished {
                id,
                dropped: !cancelled,
                completion_confirmed: confirmed,
            }])
            .await;
        assert!(
            state
                .shell_files
                .lock()
                .await
                .retired_drag_staging
                .is_empty()
        );
        if confirmed {
            tokio::time::timeout(Duration::from_secs(5), async {
                while stage_dir.exists() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("confirmed completed staging removed");
        } else {
            // A forced stop can race Explorer's Drop callback. It must keep the
            // backing file even though the bounded in-memory owner is retired.
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert_eq!(std::fs::read(&path).unwrap(), b"original content");
        }
        let _ = std::fs::remove_dir_all(root);
    }
}

#[cfg(windows)]
#[tokio::test]
async fn drag_staging_cancelled_before_native_preparation_is_cleaned() {
    use platform_windows::user_io::{OwnedDragStaging, UserIoLease};
    let (state, root, peer, _) = fixture().await;
    state
        .config
        .write()
        .await
        .file_transfer
        .auto_accept_trusted_peers = true;
    let id = uuid::Uuid::new_v4().to_string();
    state
        .admit_shell_file_receipt(&peer, &id, true)
        .await
        .unwrap();
    let (staging, file) = OwnedDragStaging::create(
        UserIoLease::capture(None).await.unwrap(),
        root.join("staging"),
        "original.txt".into(),
    )
    .await
    .unwrap();
    drop(file);
    staging.publish().await.unwrap();
    let path = staging.final_path().to_path_buf();
    let stage_dir = path.parent().unwrap().to_path_buf();
    state
        .complete_shell_file_receipt(&peer, &id, &path, Some(staging))
        .await;
    state.cancel_shell_drag(&id).await;
    assert!(
        state
            .shell_files
            .lock()
            .await
            .retired_drag_staging
            .is_empty()
    );
    tokio::time::timeout(Duration::from_secs(5), async {
        while stage_dir.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("unexposed staging removed");
    let _ = std::fs::remove_dir_all(root);
}

fn client() -> Option<InputBrokerClientIdentity> {
    Some(InputBrokerClientIdentity {
        process_id: Some(100),
        process_creation_time: Some(1),
        user_sid: Some(SID.into()),
        session_id: Some(2),
    })
}

async fn fixture() -> (AppState, PathBuf, String, String) {
    let root = std::env::temp_dir().join(format!("boundless-shell-file-{}", uuid::Uuid::new_v4()));
    let state =
        AppState::load_or_create_with_paths(root.join("config.json"), root.join("security"))
            .expect("fixture");
    let (code, _) = state.create_pairing_code(120).await;
    let peer = state
        .join_peer(code, "127.0.0.1:15100".into(), Some("fixture".into()))
        .await
        .expect("peer");
    state
        .set_peer_connected(&peer, true)
        .await
        .expect("connected");
    crate::input::apply_startup_mode(
        &state,
        crate::input::InputRuntimeMode::ServiceSessionUnsupported,
    )
    .await;
    state.set_input_broker_allowed_user_sid(SID);
    let attach = state
        .attach_input_broker(client(), "fixture".into(), true)
        .await;
    assert!(attach.accepted);
    let token = attach.broker_token;
    let reply = state
        .exchange_shell_file_broker(
            client(),
            &token,
            ShellFileExchange {
                native_available: true,
                clipboard_sequence: 7,
                ..Default::default()
            },
        )
        .await
        .expect("exchange");
    assert!(reply.accepted);
    (state, root, peer, token)
}

#[tokio::test]
async fn prior_native_image_write_is_reconciled_before_new_file_publication() {
    for mode in [
        "retired",
        "already_reported",
        "new_user_copy",
        "lost_reply",
        "late_selection",
    ] {
        let (state, root, peer, token) = fixture().await;
        state
            .config
            .write()
            .await
            .file_transfer
            .auto_accept_trusted_peers = true;
        let mut bmp = vec![0u8; 58];
        bmp[..2].copy_from_slice(b"BM");
        bmp[2..6].copy_from_slice(&58u32.to_le_bytes());
        bmp[10..14].copy_from_slice(&54u32.to_le_bytes());
        bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
        bmp[18..22].copy_from_slice(&1i32.to_le_bytes());
        bmp[22..26].copy_from_slice(&1i32.to_le_bytes());
        bmp[26..28].copy_from_slice(&1u16.to_le_bytes());
        bmp[28..30].copy_from_slice(&24u16.to_le_bytes());
        let png = core_clipboard::images::png_from_native_bmp(&bmp).unwrap();
        state
            .enqueue_remote_clipboard_image(&peer, png)
            .await
            .unwrap();
        let remote = state
            .stage_remote_clipboard_payload_for_broker()
            .await
            .unwrap();
        let report = ClipboardBrokerApplyReport {
            source_peer_id: peer.clone(),
            hash: remote.hash.clone(),
            applied: true,
            replaced_sequence: Some(7),
            applied_sequence: Some(8),
            ..Default::default()
        };
        if mode == "already_reported" {
            assert!(
                state
                    .exchange_clipboard_broker(
                        client(),
                        &token,
                        None,
                        None,
                        Some(report.clone()),
                        core_clipboard::ClipboardReadRejection::None,
                    )
                    .await
                    .accepted
            );
        }
        state.supersede_remote_clipboard_with_shell(&peer).await;
        let id = uuid::Uuid::new_v4().to_string();
        state
            .admit_shell_file_receipt(&peer, &id, false)
            .await
            .unwrap();
        state
            .complete_shell_file_receipt(&peer, &id, &root.join("new-file.txt"), None)
            .await;
        let current = match mode {
            "new_user_copy" => 9,
            _ => 7,
        };
        let waiting = state
            .exchange_shell_file_broker(
                client(),
                &token,
                ShellFileExchange {
                    clipboard_sequence: current,
                    source_error: matches!(mode, "late_selection" | "already_reported")
                        .then(|| "single_file_only".to_string()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        if mode == "already_reported" {
            assert_eq!(
                state.shell_files.lock().await.clipboard_sequence,
                Some(8),
                "a shell observation sampled before native completion cannot roll it back"
            );
        }
        if mode != "already_reported" {
            assert!(
                waiting.receipt.is_none(),
                "wait for the dispatched native operation"
            );
            assert!(
                !waiting.status.contains("Multiple files"),
                "old selection cannot replace the newer remote intent"
            );
            let submitted = (mode != "lost_reply").then_some(report);
            assert!(
                state
                    .exchange_clipboard_broker(
                        client(),
                        &token,
                        (mode == "late_selection").then(|| remote.payload.clone()),
                        (mode == "late_selection").then_some(8),
                        submitted,
                        core_clipboard::ClipboardReadRejection::None,
                    )
                    .await
                    .accepted
            );
        }
        let after = match mode {
            "new_user_copy" => 9,
            "lost_reply" => 7,
            _ => 8,
        };
        let ready = state
            .exchange_shell_file_broker(
                client(),
                &token,
                ShellFileExchange {
                    clipboard_sequence: after,
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .receipt
            .unwrap();
        assert_eq!(
            ready.expected_clipboard_sequence,
            if mode == "lost_reply" { 7 } else { 8 }
        );
        assert_eq!(
            ready.expected_clipboard_sequence == after,
            mode != "new_user_copy",
            "only a later user change must stop the newer file publication"
        );
        assert!(
            state
                .stage_remote_clipboard_payload_for_broker()
                .await
                .is_none()
        );
        assert!(
            state.clipboard.sync.read().await.pending_replay.is_none(),
            "neither an already-applied nor a retired image is replayed after file intent"
        );
        let _ = std::fs::remove_dir_all(root);
    }
}

#[tokio::test]
async fn received_file_retires_reconnect_replay_but_allows_a_later_identical_copy() {
    let (state, root, peer, token) = fixture().await;
    state
        .config
        .write()
        .await
        .file_transfer
        .auto_accept_trusted_peers = true;
    let (code, _) = state.create_pairing_code(120).await;
    let third = state
        .join_peer(code, "127.0.0.1:15101".into(), Some("third".into()))
        .await
        .unwrap();
    let old = ClipboardPayload::Text("older remote content".into());
    let hash = core_clipboard::text_hash_hex("older remote content");
    state
        .mark_remote_clipboard_applied(&peer, &old, &hash)
        .await;
    assert!(
        state
            .schedule_pending_clipboard_replay_for_peer(&third)
            .await
    );
    state.supersede_remote_clipboard_with_shell(&peer).await;
    let id = uuid::Uuid::new_v4().to_string();
    state
        .admit_shell_file_receipt(&peer, &id, false)
        .await
        .unwrap();
    state
        .complete_shell_file_receipt(&peer, &id, &root.join("received.txt"), None)
        .await;
    state
        .exchange_shell_file_broker(
            client(),
            &token,
            ShellFileExchange {
                clipboard_sequence: 8,
                receipt_report: Some(app_services::shell_files::ShellFileReceiptReport {
                    transfer_id: id,
                    applied: true,
                    applied_sequence: Some(8),
                    reason: String::new(),
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    state.set_peer_connected(&third, true).await.unwrap();
    assert!(
        !state
            .schedule_pending_clipboard_replay_for_peer(&third)
            .await
    );
    assert!(state.drain_outgoing(&third).await.is_empty());
    let copied = state
        .exchange_clipboard_broker(
            client(),
            &token,
            Some(old),
            Some(9),
            None,
            core_clipboard::ClipboardReadRejection::None,
        )
        .await;
    assert_eq!(
        copied.local_payload_disposition,
        ClipboardBrokerLocalPayloadDisposition::Accepted
    );
    assert!(
        state
            .drain_outgoing(&peer)
            .await
            .iter()
            .any(|payload| matches!(payload,
        OutboundPayload::ClipboardText { text } if text == "older remote content"))
    );
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn rejected_copy_attempt_cannot_inherit_older_file_readiness() {
    let (state, root, peer, token) = fixture().await;
    let id = uuid::Uuid::new_v4().to_string();
    state.register_outgoing_shell_receipt(&peer, &id).await;
    let rejected = state
        .exchange_shell_file_broker(
            client(),
            &token,
            ShellFileExchange {
                clipboard_sequence: 8,
                source_error: Some("single_file_only".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(rejected.status.contains("Multiple files"));
    state
        .receive_shell_file_receipt_result(&peer, &id, ShellFileReceiptResult::Ready)
        .await;
    let unchanged = state
        .exchange_shell_file_broker(
            client(),
            &token,
            ShellFileExchange {
                clipboard_sequence: 8,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(unchanged.status, rejected.status);
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn revoked_shell_observations_cannot_send_or_publish_a_copied_file() {
    let (state, root, peer, token) = fixture().await;
    state
        .config
        .write()
        .await
        .file_transfer
        .auto_accept_trusted_peers = true;
    let old_generation = state.clipboard_sharing_policy().await.generation;
    let incoming = uuid::Uuid::new_v4().to_string();
    let drag = uuid::Uuid::new_v4().to_string();
    state
        .admit_shell_file_receipt(&peer, &incoming, false)
        .await
        .unwrap();
    state
        .complete_shell_file_receipt(&peer, &incoming, &root.join("received.txt"), None)
        .await;
    state
        .set_feature("share_clipboard".into(), false)
        .await
        .unwrap();
    assert!(
        state
            .admit_shell_file_receipt(&peer, &incoming, false)
            .await
            .is_err()
    );
    state
        .admit_shell_file_receipt(&peer, &drag, true)
        .await
        .expect("independent native drag");
    for enabled in [false, true] {
        if enabled {
            state
                .set_feature("share_clipboard".into(), true)
                .await
                .unwrap();
        }
        for (source_path, source_error) in [
            (
                Some(root.join("fixture.txt").to_string_lossy().into_owned()),
                None,
            ),
            (None, Some("single_file_only".into())),
        ] {
            let reply = state
                .exchange_shell_file_broker_at_generation(
                    client(),
                    &token,
                    ShellFileExchange {
                        clipboard_sequence: 8,
                        native_available: true,
                        source_path,
                        source_error,
                        ..Default::default()
                    },
                    Some(old_generation),
                )
                .await
                .unwrap();
            assert!(reply.accepted);
            assert_eq!(reply.sharing_enabled, enabled);
            assert_eq!(
                reply.policy_generation,
                Some(state.clipboard_sharing_policy().await.generation)
            );
            assert_ne!(reply.policy_generation, Some(old_generation));
            assert!(reply.receipt.is_none());
            assert!(reply.status.is_empty());
            let files = state.shell_files.lock().await;
            assert!(files.attempted_targets.is_empty());
            assert!(files.receipts.contains_key(&drag));
            assert!(!files.receipts.contains_key(&incoming));
        }
    }
    assert!(!state.input_broker.local_clipboard_sequence_is_obsolete(7));
    assert_eq!(state.outbound_file_transfer_count().await, 0);
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn receipt_requires_consent_and_preserves_admission_sequence_and_peer() {
    let (state, root, peer, token) = fixture().await;
    let id = uuid::Uuid::new_v4().to_string();
    assert!(
        state
            .admit_shell_file_receipt(&peer, &id, false)
            .await
            .is_err()
    );
    state
        .config
        .write()
        .await
        .file_transfer
        .auto_accept_trusted_peers = true;
    state
        .admit_shell_file_receipt(&peer, &id, false)
        .await
        .expect("consent admits receipt");
    state
        .complete_shell_file_receipt("another-peer", &id, &root.join("other"), None)
        .await;
    assert!(state.shell_files.lock().await.receipts[&id].path.is_none());
    state
        .complete_shell_file_receipt(&peer, &id, &root.join("received.txt"), None)
        .await;
    let reply = state
        .exchange_shell_file_broker(
            client(),
            &token,
            ShellFileExchange {
                clipboard_sequence: 8,
                ..Default::default()
            },
        )
        .await
        .expect("reply");
    let receipt = reply.receipt.expect("completed receipt");
    assert_eq!(
        receipt.expected_clipboard_sequence, 7,
        "newer user's copy must not become transfer's expected generation"
    );
    assert_eq!(receipt.path, root.join("received.txt").to_string_lossy());
    let mut wrong = client().expect("identity");
    wrong.process_creation_time = Some(2);
    let denied = state
        .exchange_shell_file_broker(Some(wrong), &token, ShellFileExchange::default())
        .await
        .expect("denied reply");
    assert!(!denied.accepted);
    assert!(denied.receipt.is_none());
    state
        .set_feature("transfer_file".into(), false)
        .await
        .expect("disable");
    let disabled = state
        .exchange_shell_file_broker(client(), &token, ShellFileExchange::default())
        .await
        .expect("reply");
    assert!(disabled.receipt.is_none());
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn shell_drag_phase_is_peer_bound_and_requires_prepare_start_before_drop() {
    let (state, root, peer, _) = fixture().await;
    state
        .config
        .write()
        .await
        .file_transfer
        .auto_accept_trusted_peers = true;
    let id = uuid::Uuid::new_v4().to_string();
    state
        .admit_shell_file_receipt(&peer, &id, true)
        .await
        .expect("admit drag");
    assert!(
        state
            .admit_shell_file_receipt(&peer, &uuid::Uuid::new_v4().to_string(), true)
            .await
            .is_err()
    );
    state
        .receive_shell_drag_control(&peer, &id, ShellDragPhase::Drop)
        .await;
    assert_eq!(
        state.shell_files.lock().await.receipts[&id].drag_stage,
        IncomingDragStage::Receiving
    );
    state
        .shell_files
        .lock()
        .await
        .receipts
        .get_mut(&id)
        .expect("receipt")
        .drag_stage = IncomingDragStage::Prepared;
    state
        .receive_shell_drag_control("wrong-peer", &id, ShellDragPhase::Start)
        .await;
    assert_eq!(
        state.shell_files.lock().await.receipts[&id].drag_stage,
        IncomingDragStage::Prepared
    );
    assert!(state.claim_input_owner(&peer, false).await.unwrap());
    state
        .receive_shell_drag_control(&peer, &id, ShellDragPhase::Start)
        .await;
    state
        .process_shell_drag_events(vec![ShellDragEvent::RemoteStarted { id: id.clone() }])
        .await;
    state
        .receive_shell_drag_control(&peer, &id, ShellDragPhase::Drop)
        .await;
    assert_eq!(
        state.shell_files.lock().await.receipts[&id].drag_stage,
        IncomingDragStage::DropRequested
    );
    state
        .receive_shell_drag_control(&peer, &id, ShellDragPhase::Cancel)
        .await;
    assert!(!state.shell_files.lock().await.receipts.contains_key(&id));
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn releasing_source_during_transfer_cancels_without_input_handoff() {
    let (state, root, peer, _) = fixture().await;
    let id = uuid::Uuid::new_v4().to_string();
    state.shell_files.lock().await.source_drag = Some(OutgoingShellDrag {
        id: id.clone(),
        peer_id: peer,
        edge: "right".into(),
        stage: OutgoingDragStage::Preparing,
        created_at: Instant::now(),
        last_alive_sent: Instant::now(),
    });
    state
        .process_shell_drag_events(vec![ShellDragEvent::SourceReleased { id }])
        .await;
    assert!(state.shell_files.lock().await.source_drag.is_none());
    assert!(state.input_capture_target().await.is_none());
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn capture_hides_drag_edges_but_layout_change_cancels_retained_source() {
    let (state, root, peer, _) = fixture().await;
    state.set_layout(format!("self,{peer}")).await.unwrap();
    let id = uuid::Uuid::new_v4().to_string();
    state.set_input_capture_target(Some(&peer)).await.unwrap();
    state.shell_files.lock().await.source_drag = Some(OutgoingShellDrag {
        id: id.clone(),
        peer_id: peer.clone(),
        edge: "right".into(),
        stage: OutgoingDragStage::Controlling,
        created_at: Instant::now(),
        last_alive_sent: Instant::now(),
    });
    let (edges, commands, _) = state.shell_drag_projection(true).await;
    assert!(edges.is_empty());
    assert!(commands.iter().any(|command| matches!(command, ShellDragCommand::SourceHandedOff { id: current } if current == &id)));
    state.set_layout(format!("{peer},self")).await.unwrap();
    let (_, commands, _) = state.shell_drag_projection(true).await;
    assert!(commands.iter().any(
        |command| matches!(command, ShellDragCommand::Cancel { id: current } if current == &id)
    ));
    assert!(state.shell_files.lock().await.source_drag.is_none());
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn receiver_drag_expires_without_source_liveness_and_cannot_restart_after_broker_reattach() {
    let (state, root, peer, token) = fixture().await;
    state
        .config
        .write()
        .await
        .file_transfer
        .auto_accept_trusted_peers = true;
    let id = uuid::Uuid::new_v4().to_string();
    state
        .admit_shell_file_receipt(&peer, &id, true)
        .await
        .expect("receipt");
    state
        .complete_shell_file_receipt(&peer, &id, &root.join("received.txt"), None)
        .await;
    state
        .shell_files
        .lock()
        .await
        .receipts
        .get_mut(&id)
        .expect("receipt")
        .last_source_alive = Instant::now() - Duration::from_secs(3);
    let (_, commands, lease) = state.shell_drag_projection(true).await;
    assert!(lease.is_none());
    assert!(commands.iter().any(
        |command| matches!(command, ShellDragCommand::Cancel { id: cancelled } if cancelled == &id)
    ));
    state.shell_files.lock().await.broker_token = "old-attachment".into();
    let reply = state
        .exchange_shell_file_broker(client(), &token, ShellFileExchange::default())
        .await
        .expect("new attachment");
    assert!(reply.receipt.is_none());
    assert!(reply.remote_drag_lease.is_none());
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn shell_source_uses_retained_user_handle_and_existing_transfer_policy() {
    let root =
        std::env::temp_dir().join(format!("boundless-shell-source-{}", uuid::Uuid::new_v4()));
    let state =
        AppState::load_or_create_with_paths(root.join("config.json"), root.join("security"))
            .expect("state");
    let (code, _) = state.create_pairing_code(120).await;
    let peer = state
        .join_peer(code, "127.0.0.1:15100".into(), None)
        .await
        .expect("peer");
    let path = root.join("source.txt");
    std::fs::write(&path, b"fixture file").expect("fixture file");
    let generation = state.clipboard_sharing_policy().await.generation;
    state.input_broker.accept_local_clipboard_sequence(10);
    let superseded = state
        .queue_file_from_path_with_delivery(
            &peer,
            &path,
            None,
            Some(ShellFileSourceIntent {
                delivery: ShellFileDelivery::Clipboard,
                transfer_id: None,
                clipboard_observation: Some((9, generation)),
            }),
        )
        .await
        .expect_err("newer clipboard must supersede a slow source open");
    assert!(superseded.to_string().contains("newer_clipboard_preserved"));
    assert_eq!(state.outbound_file_transfer_count().await, 0);
    assert!(state.drain_outgoing(&peer).await.is_empty());
    let id = state
        .queue_file_from_path_with_delivery(
            &peer,
            &path,
            None,
            Some(ShellFileSourceIntent {
                delivery: ShellFileDelivery::Clipboard,
                transfer_id: None,
                clipboard_observation: Some((11, generation)),
            }),
        )
        .await
        .expect("source queued");
    assert_eq!(
        state.outbound_shell_file_delivery(&peer, &id).await,
        Some(ShellFileDelivery::Clipboard)
    );
    assert!(
        state
            .outbound_shell_file_delivery("wrong-peer", &id)
            .await
            .is_none()
    );
    let explicit = state.queue_file_from_path(&peer, &path).await.unwrap();
    state
        .set_feature("share_clipboard".into(), false)
        .await
        .unwrap();
    assert_eq!(state.outbound_file_transfer_count().await, 1);
    let queue = state.drain_outgoing(&peer).await;
    assert!(queue.iter().any(|p| matches!(p, OutboundPayload::ShellDragControl { transfer_id, phase: ShellDragPhase::Cancel } if transfer_id == &id)));
    assert!(queue.iter().any(
        |p| matches!(p, OutboundPayload::FileStart { transfer_id, .. } if transfer_id == &explicit)
    ));
    assert!(!queue.iter().any(|p| matches!(p, OutboundPayload::FileStart { transfer_id, .. } | OutboundPayload::FileTransferCursor { transfer_id } if transfer_id == &id)));
    state
        .set_feature("share_clipboard".into(), true)
        .await
        .unwrap();
    let stale = state
        .queue_file_from_path_with_delivery(
            &peer,
            &path,
            None,
            Some(ShellFileSourceIntent {
                delivery: ShellFileDelivery::Clipboard,
                transfer_id: None,
                clipboard_observation: Some((11, generation)),
            }),
        )
        .await;
    assert!(
        stale.is_err(),
        "a file opened in an old generation cannot enter a new queue"
    );
    assert_eq!(state.outbound_file_transfer_count().await, 1);
    let current_generation = state.clipboard_sharing_policy().await.generation;
    let new_copy = state
        .queue_file_from_path_with_delivery(
            &peer,
            &path,
            None,
            Some(ShellFileSourceIntent {
                delivery: ShellFileDelivery::Clipboard,
                transfer_id: None,
                clipboard_observation: Some((12, current_generation)),
            }),
        )
        .await
        .expect("new copy after enabling sharing");
    state
        .set_feature("transfer_file".into(), false)
        .await
        .expect("disable");
    assert!(
        state
            .outbound_shell_file_delivery(&peer, &new_copy)
            .await
            .is_none()
    );
    assert!(
        state
            .queue_file_from_path_with_delivery(
                &peer,
                &path,
                None,
                Some(ShellFileSourceIntent {
                    delivery: ShellFileDelivery::Clipboard,
                    transfer_id: None,
                    clipboard_observation: Some((13, current_generation)),
                })
            )
            .await
            .is_err()
    );
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn newer_remote_receipt_can_follow_own_publication_but_not_a_users_new_copy() {
    let (state, root, peer, token) = fixture().await;
    state
        .config
        .write()
        .await
        .file_transfer
        .auto_accept_trusted_peers = true;
    let first = uuid::Uuid::new_v4().to_string();
    let second = uuid::Uuid::new_v4().to_string();
    state
        .admit_shell_file_receipt(&peer, &first, false)
        .await
        .expect("first");
    state
        .admit_shell_file_receipt(&peer, &second, false)
        .await
        .expect("second");
    state
        .complete_shell_file_receipt(&peer, &first, &root.join("first.txt"), None)
        .await;
    state
        .exchange_shell_file_broker(
            client(),
            &token,
            ShellFileExchange {
                clipboard_sequence: 8,
                receipt_report: Some(app_services::shell_files::ShellFileReceiptReport {
                    transfer_id: first,
                    applied: true,
                    applied_sequence: Some(8),
                    reason: String::new(),
                }),
                ..Default::default()
            },
        )
        .await
        .expect("own publication acknowledged");
    assert_eq!(
        state.shell_files.lock().await.receipts[&second].expected_sequence,
        8
    );
    let third = uuid::Uuid::new_v4().to_string();
    state
        .admit_shell_file_receipt(&peer, &third, false)
        .await
        .expect("third");
    state
        .complete_shell_file_receipt(&peer, &second, &root.join("second.txt"), None)
        .await;
    state
        .exchange_shell_file_broker(
            client(),
            &token,
            ShellFileExchange {
                clipboard_sequence: 10, // local user copied after our write at 9
                receipt_report: Some(app_services::shell_files::ShellFileReceiptReport {
                    transfer_id: second,
                    applied: true,
                    applied_sequence: Some(9),
                    reason: String::new(),
                }),
                ..Default::default()
            },
        )
        .await
        .expect("new user copy observed");
    assert_eq!(
        state.shell_files.lock().await.receipts[&third].expected_sequence,
        8
    );
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn clipboard_ready_ack_is_bound_to_peer_transfer_and_latest_attempt() {
    let (state, root, peer, token) = fixture().await;
    state
        .config
        .write()
        .await
        .file_transfer
        .auto_accept_trusted_peers = true;
    let first = uuid::Uuid::new_v4().to_string();
    let latest = uuid::Uuid::new_v4().to_string();
    state.register_outgoing_shell_receipt(&peer, &first).await;
    state.register_outgoing_shell_receipt(&peer, &latest).await;
    state
        .receive_shell_file_receipt_result("wrong-peer", &latest, ShellFileReceiptResult::Ready)
        .await;
    assert!(
        state
            .shell_files
            .lock()
            .await
            .outgoing_receipts
            .contains_key(&latest)
    );
    state
        .receive_shell_file_receipt_result(&peer, &first, ShellFileReceiptResult::Ready)
        .await;
    assert!(state.shell_files.lock().await.status.starts_with("Sending"));
    state
        .receive_shell_file_receipt_result(
            &peer,
            &latest,
            ShellFileReceiptResult::NewerClipboardPreserved,
        )
        .await;
    assert!(
        state
            .shell_files
            .lock()
            .await
            .status
            .contains("newer clipboard was preserved")
    );

    let incoming = uuid::Uuid::new_v4().to_string();
    state
        .admit_shell_file_receipt(&peer, &incoming, false)
        .await
        .expect("receipt");
    state
        .complete_shell_file_receipt(&peer, &incoming, &root.join("received.txt"), None)
        .await;
    state
        .exchange_shell_file_broker(
            client(),
            &token,
            ShellFileExchange {
                clipboard_sequence: 8,
                receipt_report: Some(app_services::shell_files::ShellFileReceiptReport {
                    transfer_id: incoming.clone(),
                    applied: true,
                    applied_sequence: Some(8),
                    reason: String::new(),
                }),
                ..Default::default()
            },
        )
        .await
        .expect("publication");
    assert!(state.drain_outgoing_input(&peer, usize::MAX).await.iter().any(|payload| matches!(payload,
        OutboundPayload::ShellFileReceiptResult { transfer_id, result: ShellFileReceiptResult::Ready } if transfer_id == &incoming)));
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn cancel_before_file_start_is_peer_bound_and_prevents_delayed_restart() {
    let (state, root, peer, _) = fixture().await;
    state
        .config
        .write()
        .await
        .file_transfer
        .auto_accept_trusted_peers = true;
    let id = uuid::Uuid::new_v4().to_string();
    state
        .receive_shell_drag_control(&peer, &id, ShellDragPhase::Cancel)
        .await;
    assert!(
        state
            .admit_shell_file_receipt(&peer, &id, true)
            .await
            .is_err()
    );
    state
        .admit_shell_file_receipt("another-peer", &id, true)
        .await
        .expect("another peer does not share cancellation scope");
    let copy = uuid::Uuid::new_v4().to_string();
    state
        .admit_shell_file_receipt(&peer, &copy, false)
        .await
        .unwrap();
    state
        .receive_shell_drag_control("another-peer", &copy, ShellDragPhase::Cancel)
        .await;
    assert!(state.shell_files.lock().await.receipts.contains_key(&copy));
    state
        .receive_shell_drag_control(&peer, &copy, ShellDragPhase::Cancel)
        .await;
    assert!(!state.shell_files.lock().await.receipts.contains_key(&copy));
    assert!(
        state
            .admit_shell_file_receipt(&peer, &copy, false)
            .await
            .is_err()
    );
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn native_drag_requires_current_input_owner_and_keeps_its_generation() {
    let (state, root, peer, _) = fixture().await;
    state
        .config
        .write()
        .await
        .file_transfer
        .auto_accept_trusted_peers = true;
    for mode in ["no_owner", "quarantine", "new_generation"] {
        let id = uuid::Uuid::new_v4().to_string();
        state
            .admit_shell_file_receipt(&peer, &id, true)
            .await
            .unwrap();
        state
            .shell_files
            .lock()
            .await
            .receipts
            .get_mut(&id)
            .unwrap()
            .drag_stage = IncomingDragStage::Prepared;
        if mode == "quarantine" {
            state
                .input
                .control
                .authorization
                .write()
                .await
                .require_explicit_handoff();
        } else if mode == "new_generation" {
            assert!(state.claim_input_owner(&peer, true).await.unwrap());
        }
        state
            .receive_shell_drag_control(&peer, &id, ShellDragPhase::Start)
            .await;
        if mode == "new_generation" {
            state
                .process_shell_drag_events(vec![ShellDragEvent::RemoteStarted { id: id.clone() }])
                .await;
            state
                .input
                .control
                .authorization
                .write()
                .await
                .require_explicit_handoff();
            assert!(state.claim_input_owner(&peer, true).await.unwrap());
            state
                .receive_shell_drag_control(&peer, &id, ShellDragPhase::Drop)
                .await;
        }
        assert!(
            !state.shell_files.lock().await.receipts.contains_key(&id),
            "{mode} must cancel the drag"
        );
        let (_, commands, lease) = state.shell_drag_projection(true).await;
        assert!(lease.is_none());
        assert!(!commands.iter().any(|command| matches!(
            command,
            ShellDragCommand::StartRemote { .. } | ShellDragCommand::DropRemote { .. }
        )));
    }
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn rejected_file_admissions_return_clipboard_receipt_capacity_immediately() {
    let (state, root, peer, _) = fixture().await;
    state
        .config
        .write()
        .await
        .file_transfer
        .auto_accept_trusted_peers = true;
    for _ in 0..SHELL_RECEIPT_LIMIT * 2 {
        let id = uuid::Uuid::new_v4().to_string();
        state
            .admit_shell_file_receipt(&peer, &id, false)
            .await
            .unwrap();
        state
            .record_incoming_file_transfer_failed(
                id,
                peer.clone(),
                "oversized.txt".into(),
                u64::MAX,
                "invalid_total_size".into(),
            )
            .await;
        assert!(state.shell_files.lock().await.receipts.is_empty());
    }
    state
        .admit_shell_file_receipt("healthy-peer", &uuid::Uuid::new_v4().to_string(), false)
        .await
        .expect("failed starts must not consume another peer's capacity");
    let _ = std::fs::remove_dir_all(root);
}
