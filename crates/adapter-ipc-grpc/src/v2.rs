use std::{path::PathBuf, time::Duration};

use app_services::{
    SharedControlPlaneApp, commands as app_commands,
    queries::{
        AntiIdleConfigSnapshot, AntiIdleStatusSnapshot,
        ClipboardBrokerLocalPayloadDispositionSnapshot, ClipboardRuntimeSnapshot, ConsoleSnapshot,
        FileTransferConfigSnapshot, FileTransferSnapshot, InputHandoffConfigSnapshot,
        InputRuntimeSnapshot, StatusSnapshot, TransportEventSnapshot, UiDiscoveredPeer,
        UiPairedPeer, UiPendingRequest, UiSnapshot,
    },
};
use core_clipboard::{ClipboardPayload, sanitize_clipboard_event_output_detail};
use tokio::{sync::mpsc, time};
use tokio_stream::wrappers::ReceiverStream;
use tonic::{Request, Response, Status};

use ipc_api::boundless::v1::{
    AntiIdleConfigReply, AntiIdleSetRequest, AntiIdleStatusReply, ClipboardBrokerExchangeReply,
    ClipboardBrokerExchangeRequest, ClipboardBrokerLocalPayloadDisposition, ClipboardBrokerPayload,
    ClipboardBrokerReadyReply, ClipboardBrokerReadyRequest, ClipboardRuntimeStatusReply,
    ConsoleSnapshotReply, DiagnosticsDumpReply, DiagnosticsDumpRequest, DiscoveredPeerInfo, Empty,
    FeatureListReply, FeatureSetRequest, FileTransferActionRequest, FileTransferConfigReply,
    FileTransferInfo, FileTransferSetRequest, HotkeySetRequest, HotkeyTriggerRequest,
    ImportTrustBundleRequest, InputBrokerAttachReply, InputBrokerAttachRequest,
    InputBrokerDetachRequest, InputBrokerExchangeReply, InputBrokerExchangeRequest,
    InputBrokerInjectFrame, InputBrokerReadyReply, InputBrokerReadyRequest,
    InputCaptureTargetReply, InputCaptureTargetRequest, InputHandoffConfigReply,
    InputHandoffSetRequest, InputOwnerReply, InputOwnerRequest, InputRuntimeStatusReply,
    LayoutReply, LayoutSetRequest, NearbyJoinStartRequest, NearbyJoinStatusReply,
    NearbyJoinStatusRequest, NearbyPairingCompletionReply, NearbyPairingDecisionRequest,
    NearbyPairingRequestInfo, NearbyRequestCodeStartReply, NearbyRequestCodeStartRequest,
    NearbySubmitCodeRequest, OperationReply, PairCreateCodeReply, PairCreateCodeRequest,
    PairJoinReply, PairJoinRequest, PeerInfo, PeerListReply, RemovePeerRequest, RotateTrustRequest,
    SafeResetRequest, SendClipboardImageRequest, SendClipboardTextRequest, SendFileRequest,
    SendInputKeyRequest, SendInputMoveRequest, StatusReply, StatusRequest, TransportEvent,
    TransportEventsReply, TrustBundleReply, UiSnapshotReply, clipboard_broker_payload,
    control_plane_service_server::{ControlPlaneService, ControlPlaneServiceServer},
};

#[derive(Clone)]
pub struct ControlPlaneApi {
    app: SharedControlPlaneApp,
    watch_interval: Duration,
}

pub type ControlPlaneServer = ControlPlaneServiceServer<ControlPlaneApi>;

impl ControlPlaneApi {
    pub fn new(app: SharedControlPlaneApp) -> Self {
        Self {
            app,
            watch_interval: Duration::from_secs(2),
        }
    }

    pub fn into_server(self) -> ControlPlaneServer {
        ControlPlaneServiceServer::new(self)
            .max_decoding_message_size(ipc_api::CONTROL_PLANE_MAX_MESSAGE_BYTES)
            .max_encoding_message_size(ipc_api::CONTROL_PLANE_MAX_MESSAGE_BYTES)
    }
}

#[tonic::async_trait]
impl ControlPlaneService for ControlPlaneApi {
    type WatchUiStream = ReceiverStream<Result<UiSnapshotReply, Status>>;

    async fn exchange_shell_file_broker(
        &self,
        request: Request<ipc_api::boundless::v1::ShellFileBrokerRequest>,
    ) -> Result<Response<ipc_api::boundless::v1::ShellFileBrokerReply>, Status> {
        let verified_client = verified_control_client(&request);
        let request = request.into_inner();
        if request.exchange_json.len() > 128 * 1024 {
            return Err(Status::invalid_argument("shell file request too large"));
        }
        let exchange = serde_json::from_str(&request.exchange_json)
            .map_err(|_| Status::invalid_argument("invalid shell file request"))?;
        let reply = self
            .app
            .exchange_shell_file_broker(
                verified_client,
                request.broker_token,
                exchange,
                request.policy_generation,
            )
            .await
            .map_err(|_| Status::failed_precondition("shell file broker unavailable"))?;
        Ok(Response::new(
            ipc_api::boundless::v1::ShellFileBrokerReply {
                exchange_json: serde_json::to_string(&reply)
                    .map_err(|_| Status::internal("shell file response unavailable"))?,
            },
        ))
    }

    async fn paired_test_consent(
        &self,
        request: Request<ipc_api::boundless::v1::PairedTestConsentRequest>,
    ) -> Result<Response<ipc_api::boundless::v1::PairedTestJsonReply>, Status> {
        require_local_test_caller(&request)?;
        let request = request.into_inner();
        let result = self
            .app
            .paired_test_consent(request.peer_id, request.duration_seconds)
            .await
            .map_err(|error| Status::failed_precondition(error.to_string()))?;
        paired_test_json(&result)
    }

    async fn get_paired_test_consent(
        &self,
        request: Request<Empty>,
    ) -> Result<Response<ipc_api::boundless::v1::PairedTestJsonReply>, Status> {
        require_local_test_caller(&request)?;
        let result = self
            .app
            .get_paired_test_consent()
            .await
            .map_err(|error| Status::failed_precondition(error.to_string()))?;
        paired_test_json(&result)
    }

    async fn run_paired_test(
        &self,
        request: Request<ipc_api::boundless::v1::PairedTestRunRequest>,
    ) -> Result<Response<ipc_api::boundless::v1::PairedTestJsonReply>, Status> {
        require_local_test_caller(&request)?;
        let request = request.into_inner();
        let result = self
            .app
            .run_paired_test(app_services::paired_testing::PairedTestOptions {
                peer_id: request.peer_id,
                samples: request.samples,
                payload_bytes: request.payload_bytes,
                timeout_ms: request.timeout_ms,
            })
            .await
            .map_err(|error| Status::failed_precondition(error.to_string()))?;
        paired_test_json(&result)
    }

    async fn get_ui_snapshot(
        &self,
        _request: Request<Empty>,
    ) -> Result<Response<UiSnapshotReply>, Status> {
        let snapshot = self
            .app
            .ui_snapshot()
            .await
            .map_err(|error| Status::internal(format!("build ui snapshot: {error:#}")))?;
        Ok(Response::new(map_ui_snapshot(snapshot)))
    }

    async fn get_console_snapshot(
        &self,
        _request: Request<Empty>,
    ) -> Result<Response<ConsoleSnapshotReply>, Status> {
        let snapshot = self
            .app
            .console_snapshot()
            .await
            .map_err(|error| Status::internal(format!("build console snapshot: {error:#}")))?;
        Ok(Response::new(map_console_snapshot(snapshot)))
    }

    async fn get_status(
        &self,
        _request: Request<StatusRequest>,
    ) -> Result<Response<StatusReply>, Status> {
        let snapshot = self
            .app
            .status_snapshot()
            .await
            .map_err(|error| Status::internal(format!("build status snapshot: {error:#}")))?;
        Ok(Response::new(map_status_snapshot(snapshot)))
    }

    async fn create_pairing_code(
        &self,
        request: Request<PairCreateCodeRequest>,
    ) -> Result<Response<PairCreateCodeReply>, Status> {
        let ttl_seconds = request.into_inner().ttl_seconds.max(1) as u64;
        let reply = self
            .app
            .create_pairing_code(app_commands::PairingCodeRequest { ttl_seconds })
            .await
            .map_err(|error| Status::internal(format!("create pairing code: {error:#}")))?;
        Ok(Response::new(PairCreateCodeReply {
            code: reply.code,
            expires_at: reply.expires_at,
        }))
    }

    async fn join_with_pairing_code(
        &self,
        request: Request<PairJoinRequest>,
    ) -> Result<Response<PairJoinReply>, Status> {
        let request = request.into_inner();
        let code = parse_required_field("code", &request.code)?;
        let host = parse_required_field("host", &request.host)?;
        let alias = parse_optional_alias(request.alias);

        let reply = self
            .app
            .join_with_pairing_code(app_commands::PairJoinCommand { code, host, alias })
            .await
            .map_err(|error| Status::invalid_argument(error.to_string()))?;
        Ok(Response::new(PairJoinReply {
            accepted: reply.accepted,
            peer_id: reply.peer_id,
            message: reply.message,
        }))
    }

    async fn watch_ui(
        &self,
        _request: Request<Empty>,
    ) -> Result<Response<Self::WatchUiStream>, Status> {
        let app = self.app.clone();
        let watch_interval = self.watch_interval;
        let (tx, rx) = mpsc::channel(8);

        tokio::spawn(async move {
            if send_snapshot(&app, &tx).await.is_err() {
                return;
            }

            let mut interval = time::interval(watch_interval);
            interval.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
            loop {
                interval.tick().await;
                if send_snapshot(&app, &tx).await.is_err() {
                    break;
                }
            }
        });

        Ok(Response::new(ReceiverStream::new(rx)))
    }

    async fn layout_set(
        &self,
        request: Request<LayoutSetRequest>,
    ) -> Result<Response<OperationReply>, Status> {
        let matrix_spec = request.into_inner().matrix_spec;
        let reply = self
            .app
            .set_layout(app_commands::LayoutSetCommand { matrix_spec })
            .await
            .map_err(|error| Status::internal(error.to_string()))?;
        Ok(Response::new(OperationReply {
            ok: reply.ok,
            message: reply.message,
        }))
    }

    async fn list_peers(
        &self,
        _request: Request<Empty>,
    ) -> Result<Response<PeerListReply>, Status> {
        let snapshot = self
            .app
            .console_snapshot()
            .await
            .map_err(|error| Status::internal(format!("build console snapshot: {error:#}")))?;
        Ok(Response::new(PeerListReply {
            peers: snapshot.peers.into_iter().map(map_peer_info).collect(),
        }))
    }

    async fn remove_peer(
        &self,
        request: Request<RemovePeerRequest>,
    ) -> Result<Response<OperationReply>, Status> {
        let peer_id = request.into_inner().peer_id;
        let reply = self
            .app
            .remove_peer(app_commands::RemovePeerCommand { peer_id })
            .await
            .map_err(|error| Status::internal(error.to_string()))?;
        Ok(Response::new(OperationReply {
            ok: reply.ok,
            message: reply.message,
        }))
    }

    async fn layout_show(&self, _request: Request<Empty>) -> Result<Response<LayoutReply>, Status> {
        let snapshot = self
            .app
            .console_snapshot()
            .await
            .map_err(|error| Status::internal(format!("build console snapshot: {error:#}")))?;
        Ok(Response::new(LayoutReply {
            matrix_spec: snapshot.layout_matrix,
        }))
    }

    async fn list_features(
        &self,
        _request: Request<Empty>,
    ) -> Result<Response<FeatureListReply>, Status> {
        let snapshot = self
            .app
            .console_snapshot()
            .await
            .map_err(|error| Status::internal(format!("build console snapshot: {error:#}")))?;
        Ok(Response::new(FeatureListReply {
            features: snapshot.features.into_iter().collect(),
        }))
    }

    async fn set_feature(
        &self,
        request: Request<FeatureSetRequest>,
    ) -> Result<Response<OperationReply>, Status> {
        let request = request.into_inner();
        let reply = self
            .app
            .set_feature(app_commands::FeatureSetCommand {
                name: request.name,
                enabled: request.enabled,
            })
            .await
            .map_err(|error| Status::internal(error.to_string()))?;
        Ok(Response::new(OperationReply {
            ok: reply.ok,
            message: reply.message,
        }))
    }

    async fn get_anti_idle_config(
        &self,
        _request: Request<Empty>,
    ) -> Result<Response<AntiIdleConfigReply>, Status> {
        let snapshot = self
            .app
            .anti_idle_config()
            .await
            .map_err(|error| Status::internal(format!("build anti-idle config: {error:#}")))?;
        Ok(Response::new(map_anti_idle_config(snapshot)))
    }

    async fn get_anti_idle_status(
        &self,
        _request: Request<Empty>,
    ) -> Result<Response<AntiIdleStatusReply>, Status> {
        let snapshot = self
            .app
            .anti_idle_status()
            .await
            .map_err(|error| Status::internal(format!("build anti-idle status: {error:#}")))?;
        Ok(Response::new(map_anti_idle_status(snapshot)))
    }

    async fn exchange_session_display(
        &self,
        request: Request<ipc_api::boundless::v1::SessionDisplayExchangeRequest>,
    ) -> Result<Response<ipc_api::boundless::v1::SessionDisplayExchangeReply>, Status> {
        let verified_client = verified_control_client(&request);
        let request = request.into_inner();
        let reply = self
            .app
            .exchange_session_display(app_commands::SessionDisplayExchangeCommand {
                verified_client,
                broker_token: request.broker_token,
                applied_generation: request.applied_generation,
                applied: request.applied,
            })
            .await
            .map_err(|_| Status::internal("session display exchange failed"))?;
        Ok(Response::new(
            ipc_api::boundless::v1::SessionDisplayExchangeReply {
                accepted: reply.accepted,
                generation: reply.generation,
                display_required: reply.display_required,
                lease_ms: reply.lease_ms,
            },
        ))
    }

    async fn set_anti_idle_config(
        &self,
        request: Request<AntiIdleSetRequest>,
    ) -> Result<Response<OperationReply>, Status> {
        let request = request.into_inner();
        let reply = self
            .app
            .set_anti_idle_config(app_commands::SetAntiIdleConfigCommand {
                enabled: request.enabled,
                recent_activity_window_secs: request.recent_activity_window_secs,
                allow_on_battery: request.allow_on_battery,
                keep_display_on: request.keep_display_on,
            })
            .await
            .map_err(|error| Status::invalid_argument(error.to_string()))?;
        Ok(Response::new(OperationReply {
            ok: reply.ok,
            message: reply.message,
        }))
    }

    async fn get_file_transfer_config(
        &self,
        _request: Request<Empty>,
    ) -> Result<Response<FileTransferConfigReply>, Status> {
        let snapshot =
            self.app.file_transfer_config().await.map_err(|error| {
                Status::internal(format!("build file-transfer config: {error:#}"))
            })?;
        Ok(Response::new(map_file_transfer_config(snapshot)))
    }

    async fn set_file_transfer_config(
        &self,
        request: Request<FileTransferSetRequest>,
    ) -> Result<Response<OperationReply>, Status> {
        let request = request.into_inner();
        let reply = self
            .app
            .set_file_transfer_config(app_commands::SetFileTransferConfigCommand {
                receive_dir: request.receive_dir,
                organize_by_peer: request.organize_by_peer,
                auto_accept_trusted_peers: request.auto_accept_trusted_peers,
                max_file_bytes: request.max_file_bytes,
            })
            .await
            .map_err(|error| Status::invalid_argument(error.to_string()))?;
        Ok(Response::new(OperationReply {
            ok: reply.ok,
            message: reply.message,
        }))
    }

    async fn cancel_file_transfer(
        &self,
        request: Request<FileTransferActionRequest>,
    ) -> Result<Response<OperationReply>, Status> {
        let request = request.into_inner();
        let reply = self
            .app
            .cancel_file_transfer(app_commands::FileTransferActionCommand {
                transfer_id: parse_required_field("transfer_id", &request.transfer_id)?,
            })
            .await
            .map_err(|error| Status::invalid_argument(error.to_string()))?;
        Ok(Response::new(OperationReply {
            ok: reply.ok,
            message: reply.message,
        }))
    }

    async fn retry_file_transfer(
        &self,
        request: Request<FileTransferActionRequest>,
    ) -> Result<Response<OperationReply>, Status> {
        let request = request.into_inner();
        let reply = self
            .app
            .retry_file_transfer(app_commands::FileTransferActionCommand {
                transfer_id: parse_required_field("transfer_id", &request.transfer_id)?,
            })
            .await
            .map_err(|error| Status::invalid_argument(error.to_string()))?;
        Ok(Response::new(OperationReply {
            ok: reply.ok,
            message: reply.message,
        }))
    }

    async fn clear_completed_file_transfers(
        &self,
        _request: Request<Empty>,
    ) -> Result<Response<OperationReply>, Status> {
        let reply = self
            .app
            .clear_completed_file_transfers()
            .await
            .map_err(|error| Status::internal(format!("clear completed transfers: {error:#}")))?;
        Ok(Response::new(OperationReply {
            ok: reply.ok,
            message: reply.message,
        }))
    }

    async fn set_input_handoff_config(
        &self,
        request: Request<InputHandoffSetRequest>,
    ) -> Result<Response<OperationReply>, Status> {
        let request = request.into_inner();
        let reply = self
            .app
            .set_input_handoff_config(app_commands::SetInputHandoffConfigCommand {
                block_screen_corners: request.block_screen_corners,
                corner_block_px: request.corner_block_px,
                relative_mouse: request.relative_mouse,
                hide_cursor_at_edge: request.hide_cursor_at_edge,
                draw_cursor_marker: request.draw_cursor_marker,
            })
            .await
            .map_err(|error| Status::invalid_argument(error.to_string()))?;
        Ok(Response::new(OperationReply {
            ok: reply.ok,
            message: reply.message,
        }))
    }

    async fn set_hotkey(
        &self,
        request: Request<HotkeySetRequest>,
    ) -> Result<Response<OperationReply>, Status> {
        let request = request.into_inner();
        let reply = self
            .app
            .set_hotkey(app_commands::HotkeySetCommand {
                action: request.action,
                combo: request.combo,
            })
            .await
            .map_err(|error| Status::internal(error.to_string()))?;
        Ok(Response::new(OperationReply {
            ok: reply.ok,
            message: reply.message,
        }))
    }

    async fn trigger_hotkey_action(
        &self,
        request: Request<HotkeyTriggerRequest>,
    ) -> Result<Response<OperationReply>, Status> {
        let action = request.into_inner().action;
        let reply = self
            .app
            .trigger_hotkey_action(app_commands::HotkeyTriggerCommand { action })
            .await
            .map_err(|error| Status::invalid_argument(error.to_string()))?;
        Ok(Response::new(OperationReply {
            ok: reply.ok,
            message: reply.message,
        }))
    }

    async fn export_trust_bundle(
        &self,
        _request: Request<Empty>,
    ) -> Result<Response<TrustBundleReply>, Status> {
        let bundle = self
            .app
            .export_trust_bundle()
            .await
            .map_err(|error| Status::internal(error.to_string()))?;
        Ok(Response::new(TrustBundleReply {
            machine_id: bundle.machine_id,
            display_name: bundle.display_name,
            network_address: bundle.network_address,
            ca_cert_pem: bundle.ca_cert_pem,
        }))
    }

    async fn import_trust_bundle(
        &self,
        request: Request<ImportTrustBundleRequest>,
    ) -> Result<Response<OperationReply>, Status> {
        let request = request.into_inner();
        let reply = self
            .app
            .import_trust_bundle(app_commands::ImportTrustBundleCommand {
                machine_id: request.machine_id,
                display_name: request.display_name,
                network_address: request.network_address,
                ca_cert_pem: request.ca_cert_pem,
                alias: parse_optional_alias(request.alias),
            })
            .await
            .map_err(|error| Status::invalid_argument(error.to_string()))?;
        Ok(Response::new(OperationReply {
            ok: reply.ok,
            message: reply.message,
        }))
    }

    async fn rotate_trust(
        &self,
        request: Request<RotateTrustRequest>,
    ) -> Result<Response<OperationReply>, Status> {
        let request = request.into_inner();
        let reply = self
            .app
            .rotate_trust(app_commands::RotateTrustCommand {
                confirm: request.confirm,
            })
            .await
            .map_err(|error| Status::invalid_argument(error.to_string()))?;
        Ok(Response::new(OperationReply {
            ok: reply.ok,
            message: reply.message,
        }))
    }

    async fn dump_diagnostics(
        &self,
        request: Request<DiagnosticsDumpRequest>,
    ) -> Result<Response<DiagnosticsDumpReply>, Status> {
        let request = request.into_inner();
        let output_path = parse_optional_alias(request.output_path);
        let reply = self
            .app
            .dump_diagnostics(app_commands::DiagnosticsDumpCommand {
                output_path,
                include_filenames: request.include_filenames,
            })
            .await
            .map_err(|error| Status::internal(error.to_string()))?;
        Ok(Response::new(DiagnosticsDumpReply {
            bundle_path: reply.bundle_path,
            manifest_path: reply.manifest_path,
            filenames_included: reply.filenames_included,
        }))
    }

    async fn safe_reset(
        &self,
        request: Request<SafeResetRequest>,
    ) -> Result<Response<OperationReply>, Status> {
        let request = request.into_inner();
        let reply = self
            .app
            .safe_reset(app_commands::SafeResetCommand {
                network_only: request.network_only,
                all: request.all,
                confirm: request.confirm,
            })
            .await
            .map_err(|error| Status::internal(error.to_string()))?;
        Ok(Response::new(OperationReply {
            ok: reply.ok,
            message: reply.message,
        }))
    }

    async fn send_clipboard_text(
        &self,
        request: Request<SendClipboardTextRequest>,
    ) -> Result<Response<OperationReply>, Status> {
        let request = request.into_inner();
        let reply = self
            .app
            .send_clipboard_text(app_commands::SendClipboardTextCommand {
                peer_id: request.peer_id,
                text: request.text,
            })
            .await
            .map_err(|error| Status::invalid_argument(error.to_string()))?;
        Ok(Response::new(OperationReply {
            ok: reply.ok,
            message: reply.message,
        }))
    }

    async fn send_clipboard_image(
        &self,
        request: Request<SendClipboardImageRequest>,
    ) -> Result<Response<OperationReply>, Status> {
        let request = request.into_inner();
        let reply = self
            .app
            .send_clipboard_image(app_commands::SendClipboardImageCommand {
                peer_id: request.peer_id,
                image_bmp: request.image_bmp,
            })
            .await
            .map_err(|error| Status::invalid_argument(error.to_string()))?;
        Ok(Response::new(OperationReply {
            ok: reply.ok,
            message: reply.message,
        }))
    }

    async fn send_file(
        &self,
        request: Request<SendFileRequest>,
    ) -> Result<Response<OperationReply>, Status> {
        let request = request.into_inner();
        let reply = self
            .app
            .send_file(app_commands::SendFileCommand {
                peer_id: request.peer_id,
                file_path: PathBuf::from(request.file_path),
            })
            .await
            .map_err(|error| Status::invalid_argument(error.to_string()))?;
        Ok(Response::new(OperationReply {
            ok: reply.ok,
            message: reply.message,
        }))
    }

    async fn send_input_move(
        &self,
        request: Request<SendInputMoveRequest>,
    ) -> Result<Response<OperationReply>, Status> {
        let request = request.into_inner();
        let reply = self
            .app
            .send_input_move(app_commands::SendInputMoveCommand {
                peer_id: request.peer_id,
                dx: request.dx,
                dy: request.dy,
            })
            .await
            .map_err(|error| Status::invalid_argument(error.to_string()))?;
        Ok(Response::new(OperationReply {
            ok: reply.ok,
            message: reply.message,
        }))
    }

    async fn send_input_key(
        &self,
        request: Request<SendInputKeyRequest>,
    ) -> Result<Response<OperationReply>, Status> {
        let request = request.into_inner();
        let scan_code = u16::try_from(request.scan_code)
            .map_err(|_| Status::invalid_argument("scan_code must be in 0..=65535"))?;
        let reply = self
            .app
            .send_input_key(app_commands::SendInputKeyCommand {
                peer_id: request.peer_id,
                scan_code,
                key_down: request.key_down,
            })
            .await
            .map_err(|error| Status::invalid_argument(error.to_string()))?;
        Ok(Response::new(OperationReply {
            ok: reply.ok,
            message: reply.message,
        }))
    }

    async fn list_transport_events(
        &self,
        _request: Request<Empty>,
    ) -> Result<Response<TransportEventsReply>, Status> {
        let snapshot = self
            .app
            .console_snapshot()
            .await
            .map_err(|error| Status::internal(format!("build console snapshot: {error:#}")))?;
        Ok(Response::new(TransportEventsReply {
            events: snapshot
                .transport_events
                .into_iter()
                .map(map_transport_event)
                .collect(),
        }))
    }

    async fn get_input_owner(
        &self,
        _request: Request<Empty>,
    ) -> Result<Response<InputOwnerReply>, Status> {
        let snapshot = self
            .app
            .console_snapshot()
            .await
            .map_err(|error| Status::internal(format!("build console snapshot: {error:#}")))?;
        Ok(Response::new(InputOwnerReply {
            ok: true,
            owner_peer_id: snapshot.input_owner_peer_id.unwrap_or_default(),
            message: "input owner fetched".to_string(),
        }))
    }

    async fn claim_input_owner(
        &self,
        request: Request<InputOwnerRequest>,
    ) -> Result<Response<InputOwnerReply>, Status> {
        let request = request.into_inner();
        let reply = self
            .app
            .claim_input_owner(app_commands::InputOwnerCommand {
                peer_id: request.peer_id,
                force: request.force,
            })
            .await
            .map_err(|error| Status::invalid_argument(error.to_string()))?;
        Ok(Response::new(InputOwnerReply {
            ok: reply.ok,
            owner_peer_id: reply.owner_peer_id,
            message: reply.message,
        }))
    }

    async fn release_input_owner(
        &self,
        request: Request<InputOwnerRequest>,
    ) -> Result<Response<InputOwnerReply>, Status> {
        let request = request.into_inner();
        let reply = self
            .app
            .release_input_owner(app_commands::InputOwnerCommand {
                peer_id: request.peer_id,
                force: request.force,
            })
            .await
            .map_err(|error| Status::internal(format!("release input owner: {error:#}")))?;
        Ok(Response::new(InputOwnerReply {
            ok: reply.ok,
            owner_peer_id: reply.owner_peer_id,
            message: reply.message,
        }))
    }

    async fn get_input_capture_target(
        &self,
        _request: Request<Empty>,
    ) -> Result<Response<InputCaptureTargetReply>, Status> {
        let snapshot = self
            .app
            .console_snapshot()
            .await
            .map_err(|error| Status::internal(format!("build console snapshot: {error:#}")))?;
        Ok(Response::new(InputCaptureTargetReply {
            ok: true,
            peer_id: snapshot.input_capture_target_peer_id.unwrap_or_default(),
            message: "input capture target fetched".to_string(),
        }))
    }

    async fn set_input_capture_target(
        &self,
        request: Request<InputCaptureTargetRequest>,
    ) -> Result<Response<InputCaptureTargetReply>, Status> {
        let peer_id = request.into_inner().peer_id;
        let reply = self
            .app
            .set_input_capture_target(app_commands::InputCaptureTargetCommand { peer_id })
            .await
            .map_err(|error| Status::invalid_argument(error.to_string()))?;
        Ok(Response::new(InputCaptureTargetReply {
            ok: reply.ok,
            peer_id: reply.peer_id,
            message: reply.message,
        }))
    }

    async fn clear_input_capture_target(
        &self,
        _request: Request<Empty>,
    ) -> Result<Response<InputCaptureTargetReply>, Status> {
        let reply = self
            .app
            .clear_input_capture_target()
            .await
            .map_err(|error| Status::internal(format!("clear input capture target: {error:#}")))?;
        Ok(Response::new(InputCaptureTargetReply {
            ok: reply.ok,
            peer_id: reply.peer_id,
            message: reply.message,
        }))
    }

    async fn attach_input_broker(
        &self,
        request: Request<InputBrokerAttachRequest>,
    ) -> Result<Response<InputBrokerAttachReply>, Status> {
        let verified_client = verified_control_client(&request);
        let request = request.into_inner();
        let reply = self
            .app
            .attach_input_broker(app_commands::InputBrokerAttachCommand {
                verified_client,
                broker_version: request.broker_version,
                lock_supported: request.lock_supported,
                protocol_revision: request.protocol_revision,
            })
            .await
            .map_err(|error| Status::internal(format!("attach input broker: {error:#}")))?;
        Ok(Response::new(InputBrokerAttachReply {
            accepted: reply.accepted,
            receiver_wake_supported: reply.accepted,
            broker_token: reply.broker_token,
            message: reply.message,
            protocol_revision: reply.protocol_revision,
            delivery_epoch: reply.delivery_epoch,
        }))
    }

    async fn wait_input_broker_ready(
        &self,
        request: Request<InputBrokerReadyRequest>,
    ) -> Result<Response<InputBrokerReadyReply>, Status> {
        let verified_client = verified_control_client(&request);
        let request = request.into_inner();
        let generation = self
            .app
            .wait_input_broker_ready(app_commands::InputBrokerReadyCommand {
                verified_client,
                broker_token: request.broker_token,
                after_generation: request.after_generation,
            })
            .await
            .map_err(|_| Status::internal("input broker wait failed"))?
            .ok_or_else(|| Status::permission_denied("input broker wait unavailable"))?;
        Ok(Response::new(InputBrokerReadyReply { generation }))
    }

    async fn exchange_input_broker(
        &self,
        request: Request<InputBrokerExchangeRequest>,
    ) -> Result<Response<InputBrokerExchangeReply>, Status> {
        let verified_client = verified_control_client(&request);
        let request = request.into_inner();
        let (captured_events, undecodable_events) =
            ipc_api::broker_events::input_events_from_broker_events(&request.captured_events);
        let reply = self
            .app
            .exchange_input_broker(app_commands::InputBrokerExchangeCommand {
                verified_client,
                broker_token: request.broker_token,
                captured_events,
                observed_local_activity: request.observed_local_activity,
                cursor: request
                    .cursor_valid
                    .then_some((request.cursor_x, request.cursor_y)),
                virtual_bounds: request.bounds_valid.then_some((
                    request.bounds_left,
                    request.bounds_top,
                    request.bounds_right,
                    request.bounds_bottom,
                )),
                escape_unlock_count: request.escape_unlock_count,
                lease_expired_unlock_count: request.lease_expired_unlock_count,
                detector_unavailable_unlock_count: request.detector_unavailable_unlock_count,
                handoff_probe: (request.handoff_probe_dx != 0 || request.handoff_probe_dy != 0)
                    .then_some((request.handoff_probe_dx, request.handoff_probe_dy)),
                lock_active: request.lock_active,
                dropped_event_count: request
                    .dropped_event_count
                    .saturating_add(undecodable_events as u64),
                injected_frame_count: request.injected_frame_count,
                inject_failure_count: request.inject_failure_count,
                inject_backpressure: request.inject_backpressure,
                acked_inject_batch_id: request.acked_inject_batch_id,
                failed_inject_batch_id: request.failed_inject_batch_id,
                input_paused: request.input_paused,
                held_input_authorization_generation: request.held_input_authorization_generation,
                raw_device_wheel_event_count: request.raw_device_wheel_event_count,
                raw_system_wheel_event_count: request.raw_system_wheel_event_count,
                hook_wheel_event_count: request.hook_wheel_event_count,
                elevated_injector_state: request.elevated_injector_state,
                elevated_injector_reason: request.elevated_injector_reason,
                elevated_injector_signature_trust: request.elevated_injector_signature_trust,
            })
            .await
            .map_err(|error| Status::internal(format!("exchange input broker: {error:#}")))?;
        Ok(Response::new(InputBrokerExchangeReply {
            accepted: reply.accepted,
            message: reply.message,
            inject_frames: reply
                .inject_frames
                .into_iter()
                .map(|frame| InputBrokerInjectFrame {
                    source_peer_id: frame.source_peer_id,
                    sequence: frame.sequence,
                    events: ipc_api::broker_events::broker_events_from_input_events(&frame.events),
                })
                .collect(),
            lock_should_be_active: reply.lock_should_be_active,
            capture_active: reply.capture_active,
            capture_forwarding_authorized: reply.capture_forwarding_authorized,
            inject_batch_id: reply.inject_batch_id,
            inject_batch_cancelled: reply.inject_batch_cancelled,
            inject_authorization_generation: reply.inject_authorization_generation,
            held_input_authorized: reply.held_input_authorized,
        }))
    }

    async fn wait_clipboard_broker_ready(
        &self,
        request: Request<ClipboardBrokerReadyRequest>,
    ) -> Result<Response<ClipboardBrokerReadyReply>, Status> {
        let verified_client = verified_control_client(&request);
        let request = request.into_inner();
        let ready = self
            .app
            .wait_clipboard_broker_ready(app_commands::ClipboardBrokerReadyCommand {
                verified_client,
                broker_token: request.broker_token,
                after_generation: request.after_generation,
                wait: request.wait,
            })
            .await
            .map_err(|_| Status::internal("clipboard broker wait failed"))?;
        Ok(Response::new(match ready {
            Some(snapshot) => ClipboardBrokerReadyReply {
                accepted: true,
                sharing_enabled: snapshot.sharing_enabled,
                policy_generation: snapshot.policy_generation,
                generation: snapshot.generation,
            },
            None => ClipboardBrokerReadyReply::default(),
        }))
    }

    async fn exchange_clipboard_broker(
        &self,
        request: Request<ClipboardBrokerExchangeRequest>,
    ) -> Result<Response<ClipboardBrokerExchangeReply>, Status> {
        let verified_client = verified_control_client(&request);
        let request = request.into_inner();
        let reply = self
            .app
            .exchange_clipboard_broker(app_commands::ClipboardBrokerExchangeCommand {
                verified_client,
                broker_token: request.broker_token,
                policy_generation: request.policy_generation,
                local_payload: clipboard_payload_from_proto(request.local_payload),
                local_sequence: request
                    .local_sequence_valid
                    .then_some(request.local_sequence),
                local_read_status: match ipc_api::boundless::v1::ClipboardBrokerLocalReadStatus::try_from(request.local_read_status) {
                    Ok(ipc_api::boundless::v1::ClipboardBrokerLocalReadStatus::InvalidImage) => core_clipboard::ClipboardReadRejection::InvalidImage,
                    Ok(ipc_api::boundless::v1::ClipboardBrokerLocalReadStatus::EncodedImageTooLarge) => core_clipboard::ClipboardReadRejection::EncodedImageTooLarge,
                    Ok(ipc_api::boundless::v1::ClipboardBrokerLocalReadStatus::ImageDimensionsTooLarge) => core_clipboard::ClipboardReadRejection::ImageDimensionsTooLarge,
                    Ok(ipc_api::boundless::v1::ClipboardBrokerLocalReadStatus::TextTooLarge) => core_clipboard::ClipboardReadRejection::TextTooLarge,
                    _ => core_clipboard::ClipboardReadRejection::None,
                },
                apply_report: request.apply_report.map(|report| {
                    app_commands::ClipboardBrokerApplyReportCommand {
                        source_peer_id: report.source_peer_id,
                        hash: report.hash,
                        applied: report.applied,
                        message: report.message,
                        replaced_sequence: report.replaced_sequence,
                        applied_sequence: report.applied_sequence,
                    }
                }),
            })
            .await
            .map_err(|error| Status::internal(format!("exchange clipboard broker: {error:#}")))?;
        Ok(Response::new(ClipboardBrokerExchangeReply {
            accepted: reply.accepted,
            message: reply.message,
            remote_payload: reply.remote_payload.map(clipboard_payload_to_proto),
            remote_source_peer_id: reply.remote_source_peer_id,
            remote_hash: reply.remote_hash,
            local_payload_disposition: match reply.local_payload_disposition {
                ClipboardBrokerLocalPayloadDispositionSnapshot::NotSubmitted => {
                    ClipboardBrokerLocalPayloadDisposition::NotSubmitted as i32
                }
                ClipboardBrokerLocalPayloadDispositionSnapshot::Accepted => {
                    ClipboardBrokerLocalPayloadDisposition::Accepted as i32
                }
                ClipboardBrokerLocalPayloadDispositionSnapshot::TransientRejected => {
                    ClipboardBrokerLocalPayloadDisposition::TransientRejected as i32
                }
                ClipboardBrokerLocalPayloadDispositionSnapshot::DeterministicRejected => {
                    ClipboardBrokerLocalPayloadDisposition::DeterministicRejected as i32
                }
            },
        }))
    }

    async fn detach_input_broker(
        &self,
        request: Request<InputBrokerDetachRequest>,
    ) -> Result<Response<OperationReply>, Status> {
        let verified_client = verified_control_client(&request);
        let request = request.into_inner();
        let reply = self
            .app
            .detach_input_broker(app_commands::InputBrokerDetachCommand {
                verified_client,
                broker_token: request.broker_token,
                delivery_epoch: request.delivery_epoch,
                acked_inject_batch_id: request.acked_inject_batch_id,
                reset_input_session: request.reset_input_session,
            })
            .await
            .map_err(|error| Status::internal(format!("detach input broker: {error:#}")))?;
        Ok(Response::new(OperationReply {
            ok: reply.ok,
            message: reply.message,
        }))
    }

    async fn request_nearby_pairing_code(
        &self,
        request: Request<NearbyRequestCodeStartRequest>,
    ) -> Result<Response<NearbyRequestCodeStartReply>, Status> {
        let request = request.into_inner();
        let host = parse_host(&request.host)?;
        let port = parse_port(request.port)?;
        let reply = self
            .app
            .request_nearby_pairing_code(app_commands::NearbyRequestCodeCommand {
                host,
                port,
                alias: parse_optional_alias(request.alias),
                endpoint_candidates: request.endpoint_candidates,
            })
            .await
            .map_err(|error| Status::invalid_argument(error.to_string()))?;
        Ok(Response::new(NearbyRequestCodeStartReply {
            code_required: reply.code_required,
            request_id: reply.request_id,
            verification_nonce: reply.verification_nonce,
            verification_expires_at: reply.verification_expires_at,
            unsupported: reply.unsupported,
            message: reply.message,
        }))
    }

    async fn submit_nearby_pairing_code(
        &self,
        request: Request<NearbySubmitCodeRequest>,
    ) -> Result<Response<NearbyPairingCompletionReply>, Status> {
        let request = request.into_inner();
        let host = parse_host(&request.host)?;
        let port = parse_port(request.port)?;
        let request_id = parse_required_field("request_id", &request.request_id)?;
        let code = parse_required_field("code", &request.code)?;
        let verification_nonce =
            parse_required_field("verification_nonce", &request.verification_nonce)?;

        let reply = self
            .app
            .submit_nearby_pairing_code(app_commands::NearbySubmitCodeCommand {
                host,
                port,
                request_id,
                code,
                verification_nonce,
                alias: parse_optional_alias(request.alias),
                endpoint_candidates: request.endpoint_candidates,
            })
            .await
            .map_err(|error| Status::invalid_argument(error.to_string()))?;
        Ok(Response::new(NearbyPairingCompletionReply {
            ok: reply.ok,
            message: reply.message,
            request_id: reply.request_id,
            peer_machine_id: reply.peer_machine_id,
            trust_committed: reply.trust_committed,
            already_committed: reply.already_committed,
            reconnect_status: reply.reconnect_status,
        }))
    }

    async fn start_nearby_pairing_join(
        &self,
        request: Request<NearbyJoinStartRequest>,
    ) -> Result<Response<NearbyJoinStatusReply>, Status> {
        let request = request.into_inner();
        let host = parse_host(&request.host)?;
        let port = parse_port(request.port)?;
        let code = parse_required_field("code", &request.code)?;
        let reply = self
            .app
            .start_nearby_pairing_join(app_commands::NearbyJoinStartCommand {
                host,
                port,
                code,
                alias: parse_optional_alias(request.alias),
                endpoint_candidates: request.endpoint_candidates,
                role: app_commands::NearbyPairingRole::parse_or_default(&request.role),
                attempt_id: parse_optional_alias(request.attempt_id),
            })
            .await
            .map_err(|error| Status::invalid_argument(error.to_string()))?;
        Ok(Response::new(NearbyJoinStatusReply {
            request_id: reply.request_id,
            status: reply.status,
            message: reply.message,
            peer_machine_id: reply.peer_machine_id.unwrap_or_default(),
            role: reply.role,
            attempt_id: reply.attempt_id,
        }))
    }

    async fn check_nearby_pairing_join(
        &self,
        request: Request<NearbyJoinStatusRequest>,
    ) -> Result<Response<NearbyJoinStatusReply>, Status> {
        let request = request.into_inner();
        let host = parse_host(&request.host)?;
        let port = parse_port(request.port)?;
        let request_id = parse_required_field("request_id", &request.request_id)?;
        let reply = self
            .app
            .check_nearby_pairing_join(app_commands::NearbyJoinStatusCommand {
                host,
                port,
                request_id,
                alias: parse_optional_alias(request.alias),
                endpoint_candidates: request.endpoint_candidates,
                role: app_commands::NearbyPairingRole::parse_or_default(&request.role),
                attempt_id: parse_optional_alias(request.attempt_id),
            })
            .await
            .map_err(|error| Status::invalid_argument(error.to_string()))?;
        Ok(Response::new(NearbyJoinStatusReply {
            request_id: reply.request_id,
            status: reply.status,
            message: reply.message,
            peer_machine_id: reply.peer_machine_id.unwrap_or_default(),
            role: reply.role,
            attempt_id: reply.attempt_id,
        }))
    }

    async fn approve_nearby_pairing_request(
        &self,
        request: Request<NearbyPairingDecisionRequest>,
    ) -> Result<Response<OperationReply>, Status> {
        let request = request.into_inner();
        let reply = self
            .app
            .approve_nearby_pairing_request(app_commands::NearbyPairingDecisionCommand {
                request_id: request.request_id,
                alias: parse_optional_alias(request.alias),
            })
            .await
            .map_err(|error| Status::invalid_argument(error.to_string()))?;
        Ok(Response::new(OperationReply {
            ok: reply.ok,
            message: reply.message,
        }))
    }

    async fn reject_nearby_pairing_request(
        &self,
        request: Request<NearbyPairingDecisionRequest>,
    ) -> Result<Response<OperationReply>, Status> {
        let request = request.into_inner();
        let reply = self
            .app
            .reject_nearby_pairing_request(app_commands::NearbyPairingDecisionCommand {
                request_id: request.request_id,
                alias: parse_optional_alias(request.alias),
            })
            .await
            .map_err(|error| {
                Status::internal(format!("reject nearby pairing request: {error:#}"))
            })?;
        Ok(Response::new(OperationReply {
            ok: reply.ok,
            message: reply.message,
        }))
    }
}

/// Reads the transport-verified client identity attached by the named-pipe
/// server as tonic `ConnectInfo`. Returns `None` when the transport supplied
/// no verified identity (for example TCP), so identity-gated commands fail
/// closed instead of trusting request payload claims.
fn require_local_test_caller<T>(request: &Request<T>) -> Result<(), Status> {
    // Pairing does not grant consent. Only the local control transport can grant a lease.
    // Named-pipe callers passed its Windows ACL; TCP development endpoints must be loopback.
    if verified_control_client(request).is_some_and(|client| client.user_sid.is_some())
        || request
            .remote_addr()
            .is_some_and(|address| address.ip().is_loopback())
    {
        return Ok(());
    }
    Err(Status::permission_denied(
        "paired testing requires a verified local control client",
    ))
}

fn paired_test_json(
    value: &impl serde::Serialize,
) -> Result<Response<ipc_api::boundless::v1::PairedTestJsonReply>, Status> {
    let json = serde_json::to_string(value)
        .map_err(|_| Status::internal("serialize paired test report"))?;
    Ok(Response::new(ipc_api::boundless::v1::PairedTestJsonReply {
        json,
    }))
}

fn verified_control_client<T>(request: &Request<T>) -> Option<app_commands::VerifiedControlClient> {
    request
        .extensions()
        .get::<ipc_api::client_identity::ControlClientIdentity>()
        .map(|identity| app_commands::VerifiedControlClient {
            process_id: identity.process_id,
            process_creation_time: identity.process_creation_time,
            user_sid: identity.user_sid.clone(),
            session_id: identity.session_id,
        })
}

fn parse_host(value: &str) -> Result<String, Status> {
    let host = value.trim();
    if host.is_empty() {
        return Err(Status::invalid_argument("host must not be empty"));
    }
    Ok(host.to_string())
}

fn parse_port(value: u32) -> Result<u16, Status> {
    if value == 0 || value > u16::MAX as u32 {
        return Err(Status::invalid_argument(
            "port must be in the range 1..=65535",
        ));
    }
    Ok(value as u16)
}

fn parse_optional_alias(value: String) -> Option<String> {
    let trimmed = value.trim().to_string();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

fn parse_required_field(name: &str, value: &str) -> Result<String, Status> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(Status::invalid_argument(format!(
            "{name} must not be empty"
        )));
    }
    Ok(trimmed.to_string())
}

async fn send_snapshot(
    app: &SharedControlPlaneApp,
    tx: &mpsc::Sender<Result<UiSnapshotReply, Status>>,
) -> Result<(), ()> {
    let next = app
        .ui_snapshot()
        .await
        .map(map_ui_snapshot)
        .map_err(|error| Status::internal(format!("build ui snapshot: {error:#}")));
    tx.send(next).await.map_err(|_| ())
}

fn map_ui_snapshot(snapshot: UiSnapshot) -> UiSnapshotReply {
    UiSnapshotReply {
        generated_at: snapshot.generated_at,
        daemon_online: snapshot.daemon_online,
        machine_id: snapshot.machine_id,
        layout_matrix: snapshot.layout_matrix,
        discovered_peers: snapshot
            .discovered_peers
            .into_iter()
            .map(map_discovered_peer)
            .collect(),
        paired_peers: snapshot
            .paired_peers
            .into_iter()
            .map(map_peer_info)
            .collect(),
        pending_requests: snapshot
            .pending_requests
            .into_iter()
            .map(map_pending_request)
            .collect(),
        anti_idle_config: Some(map_anti_idle_config(snapshot.anti_idle_config)),
        anti_idle_status: Some(map_anti_idle_status(snapshot.anti_idle_status)),
        file_transfer_config: Some(map_file_transfer_config(snapshot.file_transfer_config)),
        input_handoff_config: Some(map_input_handoff_config(snapshot.input_handoff_config)),
        input_runtime: Some(map_input_runtime(snapshot.input_runtime)),
        clipboard_runtime: Some(map_clipboard_runtime(snapshot.clipboard_runtime)),
        features: snapshot.features.into_iter().collect(),
        hotkeys: snapshot.hotkeys.into_iter().collect(),
        file_transfers: snapshot
            .file_transfers
            .into_iter()
            .map(map_file_transfer)
            .collect(),
    }
}

fn map_console_snapshot(snapshot: ConsoleSnapshot) -> ConsoleSnapshotReply {
    ConsoleSnapshotReply {
        status: Some(map_status_snapshot(snapshot.status)),
        peers: snapshot.peers.into_iter().map(map_peer_info).collect(),
        features: snapshot.features.into_iter().collect(),
        discovered_peers: snapshot
            .discovered_peers
            .into_iter()
            .map(map_discovered_peer)
            .collect(),
        pending_requests: snapshot
            .pending_requests
            .into_iter()
            .map(map_pending_request)
            .collect(),
        input_owner_peer_id: snapshot.input_owner_peer_id.unwrap_or_default(),
        input_capture_target_peer_id: snapshot.input_capture_target_peer_id.unwrap_or_default(),
        mdns_active: snapshot.mdns_active,
        local_display_name: snapshot.local_display_name,
        anti_idle_config: Some(map_anti_idle_config(snapshot.anti_idle_config)),
        anti_idle_status: Some(map_anti_idle_status(snapshot.anti_idle_status)),
        file_transfer_config: Some(map_file_transfer_config(snapshot.file_transfer_config)),
        input_handoff_config: Some(map_input_handoff_config(snapshot.input_handoff_config)),
        input_runtime: Some(map_input_runtime(snapshot.input_runtime)),
        clipboard_runtime: Some(map_clipboard_runtime(snapshot.clipboard_runtime)),
        file_transfers: snapshot
            .file_transfers
            .into_iter()
            .map(map_file_transfer)
            .collect(),
    }
}

fn map_status_snapshot(snapshot: StatusSnapshot) -> StatusReply {
    StatusReply {
        daemon_version: snapshot.daemon_version,
        running: true,
        machine_id: snapshot.machine_id,
        peer_count: snapshot.peer_count,
        protocol_version: snapshot.protocol_version,
        api_bind: snapshot.api_bind,
        api_transport: snapshot.api_transport,
        api_pipe_name: snapshot.api_pipe_name,
        input_locked: snapshot.input_locked,
        input_lock_supported: snapshot.input_lock_supported,
        capture_target_peer_id: snapshot.capture_target_peer_id.unwrap_or_default(),
        anti_idle_supported: snapshot.anti_idle_supported,
        anti_idle_enabled: snapshot.anti_idle_enabled,
        anti_idle_active: snapshot.anti_idle_active,
        anti_idle_display_required: snapshot.anti_idle_display_required,
    }
}

fn map_anti_idle_config(snapshot: AntiIdleConfigSnapshot) -> AntiIdleConfigReply {
    AntiIdleConfigReply {
        enabled: snapshot.enabled,
        recent_activity_window_secs: snapshot.recent_activity_window_secs,
        allow_on_battery: snapshot.allow_on_battery,
        keep_display_on: snapshot.keep_display_on,
    }
}

fn map_anti_idle_status(snapshot: AntiIdleStatusSnapshot) -> AntiIdleStatusReply {
    AntiIdleStatusReply {
        supported: snapshot.supported,
        enabled: snapshot.enabled,
        active: snapshot.active,
        display_required: snapshot.display_required,
        display_active: snapshot.display_active,
        display_state: snapshot.display_state,
        reason: snapshot.reason,
    }
}

fn map_file_transfer_config(snapshot: FileTransferConfigSnapshot) -> FileTransferConfigReply {
    FileTransferConfigReply {
        receive_dir: snapshot.receive_dir,
        organize_by_peer: snapshot.organize_by_peer,
        auto_accept_trusted_peers: snapshot.auto_accept_trusted_peers,
        max_file_bytes: snapshot.max_file_bytes,
    }
}

fn map_file_transfer(snapshot: FileTransferSnapshot) -> FileTransferInfo {
    FileTransferInfo {
        transfer_id: snapshot.transfer_id,
        previous_transfer_id: snapshot.previous_transfer_id.unwrap_or_default(),
        direction: snapshot.direction,
        peer_id: snapshot.peer_id,
        file_name: snapshot.file_name,
        state: snapshot.state,
        transferred_bytes: snapshot.transferred_bytes,
        total_bytes: snapshot.total_bytes,
        failure_reason: snapshot.failure_reason.unwrap_or_default(),
        source_path: snapshot.source_path.unwrap_or_default(),
        final_path: snapshot.final_path.unwrap_or_default(),
        queued_at: snapshot.queued_at,
        updated_at: snapshot.updated_at,
    }
}

fn map_input_handoff_config(snapshot: InputHandoffConfigSnapshot) -> InputHandoffConfigReply {
    InputHandoffConfigReply {
        block_screen_corners: snapshot.block_screen_corners,
        corner_block_px: snapshot.corner_block_px,
        relative_mouse: snapshot.relative_mouse,
        hide_cursor_at_edge: snapshot.hide_cursor_at_edge,
        draw_cursor_marker: snapshot.draw_cursor_marker,
    }
}

fn map_input_runtime(snapshot: InputRuntimeSnapshot) -> InputRuntimeStatusReply {
    InputRuntimeStatusReply {
        owner_peer_id: snapshot.owner_peer_id.unwrap_or_default(),
        configured_capture_target_peer_id: snapshot
            .configured_capture_target_peer_id
            .unwrap_or_default(),
        active_capture_target_peer_id: snapshot.active_capture_target_peer_id.unwrap_or_default(),
        lock_active: snapshot.lock_active,
        lock_supported: snapshot.lock_supported,
        capture_backend_mode: snapshot.capture_backend_mode,
        pending_inject_frames: snapshot.pending_inject_frames as u32,
        pending_inject_high_water: snapshot.pending_inject_high_water as u32,
        elevated_injector_state: snapshot.elevated_injector_state,
        elevated_injector_reason: snapshot.elevated_injector_reason,
        elevated_injector_signature_trust: snapshot.elevated_injector_signature_trust,
    }
}

fn map_clipboard_runtime(snapshot: ClipboardRuntimeSnapshot) -> ClipboardRuntimeStatusReply {
    ClipboardRuntimeStatusReply {
        backend_mode: snapshot.backend_mode,
        last_status: snapshot.last_status,
        last_reason: snapshot.last_reason,
    }
}

fn clipboard_payload_from_proto(
    payload: Option<ClipboardBrokerPayload>,
) -> Option<ClipboardPayload> {
    match payload?.payload? {
        clipboard_broker_payload::Payload::Text(text) => Some(ClipboardPayload::Text(text)),
        clipboard_broker_payload::Payload::ImageBmp(image_bmp)
        | clipboard_broker_payload::Payload::ImagePng(image_bmp) => {
            Some(ClipboardPayload::Image(image_bmp))
        }
    }
}

fn clipboard_payload_to_proto(payload: ClipboardPayload) -> ClipboardBrokerPayload {
    ClipboardBrokerPayload {
        payload: Some(match payload {
            ClipboardPayload::Text(text) => clipboard_broker_payload::Payload::Text(text),
            ClipboardPayload::Image(image_bmp) => {
                if image_bmp.starts_with(core_clipboard::images::PNG_SIGNATURE) {
                    clipboard_broker_payload::Payload::ImagePng(image_bmp)
                } else {
                    clipboard_broker_payload::Payload::ImageBmp(image_bmp)
                }
            }
        }),
    }
}

fn map_peer_info(peer: UiPairedPeer) -> PeerInfo {
    PeerInfo {
        peer_id: peer.peer_id,
        display_name: peer.display_name,
        address: peer.address,
        connected: peer.connected,
        health_state: peer.health_state,
        health_reason: peer.health_reason,
        trust_state: peer.trust_state,
        trusted_since: peer.trusted_since,
        trust_fingerprint: peer.trust_fingerprint,
        device_identity: peer.device_identity,
    }
}

fn map_discovered_peer(peer: UiDiscoveredPeer) -> DiscoveredPeerInfo {
    DiscoveredPeerInfo {
        machine_id: peer.machine_id,
        display_name: peer.display_name,
        endpoint: peer.endpoint,
        endpoint_candidates: peer.endpoint_candidates,
    }
}

fn map_pending_request(request: UiPendingRequest) -> NearbyPairingRequestInfo {
    NearbyPairingRequestInfo {
        request_id: request.request_id,
        requester_machine_id: request.requester_machine_id,
        requester_display_name: request.requester_display_name,
        created_at: request.created_at,
        verification_code: request.verification_code,
        verification_expires_at: request.verification_expires_at,
        requires_verification_code: request.requires_verification_code,
        role: request.role,
        attempt_id: request.attempt_id,
    }
}

fn map_transport_event(event: TransportEventSnapshot) -> TransportEvent {
    let detail = sanitize_clipboard_event_output_detail(&event.kind, &event.detail);
    TransportEvent {
        timestamp: event.timestamp,
        direction: event.direction,
        kind: event.kind,
        peer_id: event.peer_id,
        detail,
        size_bytes: event.size_bytes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ipc_api::client_identity::ControlClientIdentity;

    #[test]
    fn input_runtime_mapping_preserves_elevated_injector_status() {
        let mapped = map_input_runtime(InputRuntimeSnapshot {
            owner_peer_id: None,
            configured_capture_target_peer_id: None,
            active_capture_target_peer_id: None,
            lock_active: false,
            lock_supported: true,
            capture_backend_mode: "user_session_broker".to_string(),
            pending_inject_frames: 0,
            pending_inject_high_water: 2,
            elevated_injector_state: "active".to_string(),
            elevated_injector_reason: "none".to_string(),
            elevated_injector_signature_trust: "unsigned_dogfood".to_string(),
        });

        assert_eq!(mapped.elevated_injector_state, "active");
        assert_eq!(mapped.elevated_injector_reason, "none");
        assert_eq!(mapped.elevated_injector_signature_trust, "unsigned_dogfood");
    }

    #[test]
    fn transport_event_mapping_removes_clipboard_content() {
        const SECRET: &str = "BOUNDLESS_SECRET_SENTINEL_289193a4";
        let mapped = map_transport_event(TransportEventSnapshot {
            timestamp: "2026-07-10T00:00:00Z".to_string(),
            direction: "incoming".to_string(),
            kind: "clipboard_image_rejected".to_string(),
            peer_id: "peer-a".to_string(),
            detail: format!(
                "payload_type=bmp disposition=rejected reason=hash_mismatch sample_count=4 first_seen=2026-07-10T00:00:00Z last_seen=2026-07-10T00:00:01Z expected={SECRET} actual={SECRET}"
            ),
            size_bytes: 32,
        });

        assert_eq!(
            mapped.detail,
            "payload_type=bmp disposition=rejected reason=hash_mismatch sample_count=4 first_seen=2026-07-10T00:00:00Z last_seen=2026-07-10T00:00:01Z"
        );
        assert!(!mapped.detail.contains(SECRET));
        assert!(!mapped.detail.contains("expected="));
        assert!(!mapped.detail.contains("actual="));
    }

    #[test]
    fn verified_control_client_reads_transport_connect_info_only() {
        let mut request = Request::new(InputBrokerAttachRequest {
            broker_version: "test".to_string(),
            lock_supported: true,
            protocol_revision: ipc_api::INPUT_BROKER_PROTOCOL_REVISION,
        });
        assert_eq!(
            verified_control_client(&request),
            None,
            "requests without transport-verified identity must yield None"
        );

        request.extensions_mut().insert(ControlClientIdentity {
            user_sid: Some("S-1-5-21-1-2-3-1001".to_string()),
            session_id: Some(2),
            process_id: Some(123),
            process_creation_time: Some(456),
        });
        let verified = verified_control_client(&request).expect("verified identity");
        assert_eq!(verified.user_sid.as_deref(), Some("S-1-5-21-1-2-3-1001"));
        assert_eq!(verified.session_id, Some(2));
        assert_eq!(verified.process_id, Some(123));
        assert_eq!(verified.process_creation_time, Some(456));
    }

    #[test]
    fn paired_test_permission_requires_transport_identity_not_metadata_claims() {
        let mut request = Request::new(Empty {});
        request
            .metadata_mut()
            .insert("x-user-sid", "S-1-5-21-1-2-3-1001".parse().unwrap());
        request
            .metadata_mut()
            .insert("x-forwarded-for", "127.0.0.1".parse().unwrap());
        assert_eq!(
            require_local_test_caller(&request).unwrap_err().code(),
            tonic::Code::PermissionDenied
        );
        request.extensions_mut().insert(ControlClientIdentity {
            user_sid: Some("S-1-5-21-1-2-3-1001".into()),
            session_id: Some(2),
            ..Default::default()
        });
        require_local_test_caller(&request).expect("verified local transport identity");
    }
}
