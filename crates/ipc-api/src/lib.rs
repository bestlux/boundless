pub mod boundless {
    pub mod v1 {
        tonic::include_proto!("boundless.v1");
    }
}

pub mod broker_events;
pub mod client_identity;

/// Exact protocol revision for the out-of-process input broker contract.
/// Protobuf's default zero represents an unversioned/older peer and is always
/// rejected; tray and daemon must negotiate this value before local locking.
pub const INPUT_BROKER_PROTOCOL_REVISION: u32 = 9;

/// Exact protocol revision for the dedicated elevated input injector.
pub const INPUT_INJECTOR_PROTOCOL_REVISION: u32 = 1;

/// One helper request can contain at most one peer input frame. The daemon's
/// existing core-input policy already caps a frame at 256 events.
pub const INPUT_INJECTOR_MAX_EVENTS: usize = core_input::MAX_EVENTS_PER_FRAME;

/// The clipboard policy permits 16 MiB encoded image payloads. Reserve another MiB
/// for the broker token, protobuf framing, and future envelope fields so a
/// policy-valid image cannot trip tonic's 4 MiB unary default.
pub const CONTROL_PLANE_MAX_MESSAGE_BYTES: usize = 17 * 1024 * 1024;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::boundless::v1::{
        ClipboardBrokerExchangeReply, ClipboardBrokerExchangeRequest, ClipboardBrokerPayload,
        clipboard_broker_payload,
    };
    use prost::Message;

    #[test]
    fn policy_max_image_fits_broker_request_and_reply_envelopes() {
        const POLICY_MAX_IMAGE_BYTES: usize = 16 * 1024 * 1024;
        let payload = ClipboardBrokerPayload {
            payload: Some(clipboard_broker_payload::Payload::ImagePng(vec![
                0;
                POLICY_MAX_IMAGE_BYTES
            ])),
        };
        let request = ClipboardBrokerExchangeRequest {
            broker_token: "00000000-0000-0000-0000-000000000000".to_string(),
            local_payload: Some(payload.clone()),
            apply_report: None,
            local_sequence_valid: true,
            local_sequence: 1,
            local_read_status: 0,
        };
        let reply = ClipboardBrokerExchangeReply {
            accepted: true,
            remote_payload: Some(payload),
            remote_source_peer_id: "peer-a".to_string(),
            remote_hash: "sha256".to_string(),
            ..Default::default()
        };

        assert!(request.encoded_len() < CONTROL_PLANE_MAX_MESSAGE_BYTES);
        assert!(reply.encoded_len() < CONTROL_PLANE_MAX_MESSAGE_BYTES);
    }
}
