use std::path::PathBuf;

use core_clipboard::ClipboardPayload;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum NearbyPairingRole {
    #[default]
    Initiator,
    RoleReversalRequest,
}

impl NearbyPairingRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Initiator => "initiator",
            Self::RoleReversalRequest => "role-reversal-request",
        }
    }

    pub fn parse_or_default(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "role-reversal-request" | "role_reversal_request" | "role-reversal" => {
                Self::RoleReversalRequest
            }
            _ => Self::Initiator,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairingCodeRequest {
    pub ttl_seconds: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairJoinCommand {
    pub code: String,
    pub host: String,
    pub alias: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LayoutSetCommand {
    pub matrix_spec: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemovePeerCommand {
    pub peer_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeatureSetCommand {
    pub name: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetAntiIdleConfigCommand {
    pub enabled: bool,
    pub recent_activity_window_secs: u32,
    pub allow_on_battery: bool,
    pub keep_display_on: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetFileTransferConfigCommand {
    pub receive_dir: String,
    pub organize_by_peer: bool,
    pub auto_accept_trusted_peers: bool,
    pub max_file_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileTransferActionCommand {
    pub transfer_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetInputHandoffConfigCommand {
    pub block_screen_corners: bool,
    pub corner_block_px: u32,
    pub relative_mouse: bool,
    pub hide_cursor_at_edge: bool,
    pub draw_cursor_marker: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HotkeySetCommand {
    pub action: String,
    pub combo: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HotkeyTriggerCommand {
    pub action: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportTrustBundleCommand {
    pub machine_id: String,
    pub display_name: String,
    pub network_address: String,
    pub ca_cert_pem: String,
    pub alias: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RotateTrustCommand {
    pub confirm: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticsDumpCommand {
    pub output_path: Option<String>,
    pub include_filenames: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SafeResetCommand {
    pub network_only: bool,
    pub all: bool,
    pub confirm: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendClipboardTextCommand {
    pub peer_id: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendClipboardImageCommand {
    pub peer_id: String,
    pub image_bmp: Vec<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendFileCommand {
    pub peer_id: String,
    pub file_path: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendInputMoveCommand {
    pub peer_id: String,
    pub dx: i32,
    pub dy: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendInputKeyCommand {
    pub peer_id: String,
    pub scan_code: u16,
    pub key_down: bool,
}

/// Transport-verified identity of the control-plane caller, resolved by the
/// server from the actual connection (named-pipe client process token and
/// session), never from request payload fields. `None` means the transport
/// could not verify the caller; identity-gated commands fail closed on it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedControlClient {
    pub process_id: Option<u32>,
    pub process_creation_time: Option<u64>,
    pub user_sid: Option<String>,
    pub session_id: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InputBrokerAttachCommand {
    pub verified_client: Option<VerifiedControlClient>,
    pub broker_version: String,
    pub lock_supported: bool,
    pub protocol_revision: u32,
}

#[derive(Debug, Clone)]
pub struct InputBrokerReadyCommand {
    pub verified_client: Option<VerifiedControlClient>,
    pub broker_token: String,
    pub after_generation: u64,
}

#[derive(Debug, Clone)]
pub struct ClipboardBrokerReadyCommand {
    pub verified_client: Option<VerifiedControlClient>,
    pub broker_token: String,
    pub after_generation: u64,
    pub wait: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SessionDisplayExchangeCommand {
    pub verified_client: Option<VerifiedControlClient>,
    pub broker_token: String,
    pub applied_generation: u64,
    pub applied: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct InputBrokerExchangeCommand {
    pub verified_client: Option<VerifiedControlClient>,
    pub broker_token: String,
    pub captured_events: Vec<core_input::InputEvent>,
    pub observed_local_activity: bool,
    pub cursor: Option<(i32, i32)>,
    pub virtual_bounds: Option<(i32, i32, i32, i32)>,
    pub escape_unlock_count: u32,
    pub lease_expired_unlock_count: u32,
    pub detector_unavailable_unlock_count: u32,
    pub handoff_probe: Option<(i32, i32)>,
    pub lock_active: bool,
    pub dropped_event_count: u64,
    pub injected_frame_count: u32,
    pub inject_failure_count: u32,
    pub inject_backpressure: bool,
    pub acked_inject_batch_id: u64,
    pub failed_inject_batch_id: u64,
    pub input_paused: bool,
    pub held_input_authorization_generation: u64,
    pub raw_device_wheel_event_count: u32,
    pub raw_system_wheel_event_count: u32,
    pub hook_wheel_event_count: u32,
    pub elevated_injector_state: String,
    pub elevated_injector_reason: String,
    pub elevated_injector_signature_trust: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClipboardBrokerApplyReportCommand {
    pub source_peer_id: String,
    pub hash: String,
    pub applied: bool,
    pub message: String,
    pub replaced_sequence: Option<u64>,
    pub applied_sequence: Option<u64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ClipboardBrokerExchangeCommand {
    pub verified_client: Option<VerifiedControlClient>,
    pub broker_token: String,
    pub policy_generation: Option<u64>,
    pub local_payload: Option<ClipboardPayload>,
    pub local_sequence: Option<u64>,
    #[serde(default)]
    pub local_read_status: core_clipboard::ClipboardReadRejection,
    pub apply_report: Option<ClipboardBrokerApplyReportCommand>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InputBrokerDetachCommand {
    pub verified_client: Option<VerifiedControlClient>,
    pub broker_token: String,
    pub delivery_epoch: String,
    pub acked_inject_batch_id: u64,
    #[serde(default)]
    pub reset_input_session: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InputOwnerCommand {
    pub peer_id: String,
    pub force: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InputCaptureTargetCommand {
    pub peer_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NearbyRequestCodeCommand {
    pub host: String,
    pub port: u16,
    pub alias: Option<String>,
    #[serde(default)]
    pub endpoint_candidates: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NearbySubmitCodeCommand {
    pub host: String,
    pub port: u16,
    pub request_id: String,
    pub code: String,
    pub verification_nonce: String,
    pub alias: Option<String>,
    #[serde(default)]
    pub endpoint_candidates: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NearbyJoinStartCommand {
    pub host: String,
    pub port: u16,
    pub code: String,
    pub alias: Option<String>,
    #[serde(default)]
    pub endpoint_candidates: Vec<String>,
    #[serde(default)]
    pub role: NearbyPairingRole,
    #[serde(default)]
    pub attempt_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NearbyJoinStatusCommand {
    pub host: String,
    pub port: u16,
    pub request_id: String,
    pub alias: Option<String>,
    #[serde(default)]
    pub endpoint_candidates: Vec<String>,
    #[serde(default)]
    pub role: NearbyPairingRole,
    #[serde(default)]
    pub attempt_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NearbyPairingDecisionCommand {
    pub request_id: String,
    pub alias: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairingCodeReply {
    pub code: String,
    pub expires_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairJoinReply {
    pub accepted: bool,
    pub peer_id: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OperationReply {
    pub ok: bool,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LayoutReply {
    pub matrix_spec: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticsDumpReply {
    pub bundle_path: String,
    pub manifest_path: String,
    pub filenames_included: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InputOwnerReply {
    pub ok: bool,
    pub owner_peer_id: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InputCaptureTargetReply {
    pub ok: bool,
    pub peer_id: String,
    pub message: String,
}
