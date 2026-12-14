use super::*;

async fn dispatch(
    runtime: &mut SessionRuntime,
    state: &AppState,
    session: &AuthenticatedSession,
    frame: WireMessage,
) -> Option<WireMessage> {
    let mut wire = Vec::new();
    runtime
        .dispatch_inbound_message(state, session, frame, &mut wire)
        .await
        .unwrap();
    (!wire.is_empty()).then(|| core_protocol::decode_frame(&wire).unwrap())
}

#[tokio::test]
async fn revoked_images_drain_with_v1_credits_and_cannot_apply_after_reenable() {
    let root =
        std::env::temp_dir().join(format!("boundless-image-toggle-{}", uuid::Uuid::new_v4()));
    let state =
        AppState::load_or_create_with_paths(root.join("config.json"), root.join("security"))
            .unwrap();
    let session =
        AuthenticatedSession::new(&state, 1, "peer".into(), false, EvidenceCategory::Synthetic)
            .await;
    let mut runtime = SessionRuntime::new(0, Vec::new());
    runtime.remote_protocol = Some(PROTOCOL_CURRENT);
    // One black pixel in a BITMAPINFOHEADER with a padded 24-bit row.
    let mut dib = [0u8; 44];
    dib[0] = 40;
    dib[4] = 1;
    dib[8] = 1;
    dib[12] = 1;
    dib[14] = 24;
    let image = core_clipboard::images::png_from_native_dib(&dib).unwrap();

    for enabled_at_start in [false, true] {
        state
            .set_feature("share_clipboard".into(), enabled_at_start)
            .await
            .unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        let start = WireMessage::ClipboardImageStart {
            machine_id: session.peer_id.clone(),
            transfer_id: id.clone(),
            total_bytes: image.len() as u64,
            hash_hex: core_clipboard::image_hash_hex(&image),
        };
        let credit = Some(WireMessage::ClipboardImageChunkCredit {
            transfer_id: id.clone(),
            chunk_credits: 1,
        });
        assert_eq!(
            dispatch(&mut runtime, &state, &session, start).await,
            credit
        );
        let chunk = |bytes: &[u8]| WireMessage::ClipboardImageChunk {
            transfer_id: id.clone(),
            data: bytes.to_vec(),
        };
        assert_eq!(
            dispatch(&mut runtime, &state, &session, chunk(&image[..8])).await,
            credit
        );
        assert_eq!(
            runtime.inbound_clipboard_image_transfers[&id]
                .data
                .is_some(),
            enabled_at_start
        );

        state
            .set_feature("share_clipboard".into(), false)
            .await
            .unwrap();
        state
            .set_feature("share_clipboard".into(), true)
            .await
            .unwrap();
        assert_eq!(
            dispatch(&mut runtime, &state, &session, chunk(&image[8..16])).await,
            credit
        );
        assert!(
            runtime.inbound_clipboard_image_transfers[&id]
                .data
                .is_none()
        );
        assert_eq!(
            dispatch(&mut runtime, &state, &session, chunk(&image[16..])).await,
            None
        );
        dispatch(
            &mut runtime,
            &state,
            &session,
            WireMessage::ClipboardImageEnd { transfer_id: id },
        )
        .await;
        assert!(runtime.inbound_clipboard_image_transfers.is_empty());
        assert!(state.dequeue_remote_clipboard_payload().await.is_none());
    }
    dispatch(
        &mut runtime,
        &state,
        &session,
        WireMessage::ClipboardImage {
            machine_id: session.peer_id.clone(),
            data: image.clone(),
        },
    )
    .await;
    assert_eq!(
        state
            .dequeue_remote_clipboard_payload()
            .await
            .unwrap()
            .payload,
        core_clipboard::ClipboardPayload::Image(image)
    );
    std::fs::remove_dir_all(root).unwrap();
}
