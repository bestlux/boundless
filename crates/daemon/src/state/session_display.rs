use super::*;
use app_services::queries::SessionDisplayExchangeSnapshot;

const DISPLAY_LEASE: Duration = platform_windows::runtime::SESSION_DISPLAY_LEASE_MAX;

#[derive(Debug, Default)]
pub(super) struct SessionDisplayLease {
    token: String,
    generation: u64,
    issued_until: Option<Instant>,
    issued_display: bool,
    acknowledged_until: Option<Instant>,
    apply_failed: bool,
}

impl SessionDisplayLease {
    fn exchange(
        &mut self,
        token: &str,
        applied_generation: u64,
        applied: bool,
        display_required: bool,
        now: Instant,
    ) -> SessionDisplayExchangeSnapshot {
        if self.token != token {
            *self = Self {
                token: token.to_string(),
                ..Default::default()
            };
        }
        // Each issuance has a distinct generation. A replay cannot extend
        // acknowledgment beyond the exact lease the native worker applied.
        if applied_generation != 0 && applied_generation == self.generation {
            self.acknowledged_until = if applied && self.issued_display {
                self.issued_until.filter(|until| *until > now)
            } else {
                None
            };
            self.apply_failed = self.issued_display && !applied;
        }
        if !display_required {
            self.acknowledged_until = None;
            self.apply_failed = false;
        }
        // Exhaustion ends authority instead of making an ancient receipt valid.
        let Some(generation) = self.generation.checked_add(1) else {
            self.acknowledged_until = None;
            return SessionDisplayExchangeSnapshot::default();
        };
        self.generation = generation;
        self.issued_display = display_required;
        self.issued_until = Some(now + DISPLAY_LEASE);
        SessionDisplayExchangeSnapshot {
            accepted: true,
            generation,
            display_required,
            lease_ms: DISPLAY_LEASE.as_millis() as u32,
        }
    }
}

impl AppState {
    pub async fn exchange_session_display(
        &self,
        verified_client: Option<InputBrokerClientIdentity>,
        broker_token: &str,
        applied_generation: u64,
        applied: bool,
    ) -> SessionDisplayExchangeSnapshot {
        // Serializes authorization with attachment replacement/detach. Display
        // traffic never keeps an otherwise dead input attachment alive.
        let _transition = self.input_capture_transition.lock().await;
        if self
            .input_broker_client_rejection(&verified_client)
            .is_some()
            || !self.input_broker.service_session_input()
            || !self
                .input_broker
                .validate_without_touch(broker_token, Instant::now())
            || !verified_client
                .as_ref()
                .and_then(InputBrokerClientIdentity::process_identity)
                .is_some_and(|process| self.input_broker.attached_process_matches(&process))
        {
            return SessionDisplayExchangeSnapshot::default();
        }
        let policy = self.reconcile_anti_idle_runtime().await;
        let reply = self.anti_idle.session_display.write().await.exchange(
            broker_token,
            applied_generation,
            applied,
            policy.display_required,
            Instant::now(),
        );
        self.notify_anti_idle_wake("session_display_ack");
        reply
    }

    pub(super) async fn session_display_status(&self, required: bool) -> (bool, &'static str) {
        if !required {
            return (false, "off");
        }
        if !self.input_broker.service_session_input() {
            // The direct worker's successful application gates publication.
            return (true, "direct");
        }
        let lease = self.anti_idle.session_display.read().await;
        let now = Instant::now();
        if !self.input_broker.is_attached_fresh(now) {
            return (false, "broker_unavailable");
        }
        if !self.input_broker.validate_without_touch(&lease.token, now) {
            return (false, "awaiting_broker");
        }
        if lease.apply_failed {
            return (false, "apply_failed");
        }
        if lease.acknowledged_until.is_some_and(|until| until > now) {
            (true, "active")
        } else {
            (false, "awaiting_ack")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn session_display_requires_exact_fresh_process_and_never_keeps_input_alive() {
        let root =
            std::env::temp_dir().join(format!("boundless-display-test-{}", uuid::Uuid::new_v4()));
        let state =
            AppState::load_or_create_with_paths(root.join("config.json"), root.join("security"))
                .expect("state");
        state.input_broker.mark_service_session_input();
        state.set_input_broker_allowed_user_sid("allowed-user");
        let identity = InputBrokerClientIdentity {
            process_id: Some(42),
            process_creation_time: Some(123),
            user_sid: Some("allowed-user".to_string()),
            session_id: Some(1),
        };
        let attach = state
            .attach_input_broker_versioned(
                Some(identity.clone()),
                "test".to_string(),
                true,
                ipc_api::INPUT_BROKER_PROTOCOL_REVISION,
            )
            .await;
        assert!(attach.accepted);
        state
            .set_anti_idle_config_values(true, 300, true, true)
            .await
            .expect("configure");
        // Simulate the already-authenticated peer pulse at the policy boundary.
        state
            .note_remote_anti_idle_pulse("trusted-test-peer", true)
            .await;
        let touched = state.input_broker.last_exchange_at_for_test();
        for rejected in [
            None,
            Some(InputBrokerClientIdentity {
                process_id: Some(43),
                ..identity.clone()
            }),
            Some(InputBrokerClientIdentity {
                process_creation_time: Some(124),
                ..identity.clone()
            }),
            Some(InputBrokerClientIdentity {
                session_id: Some(0),
                ..identity.clone()
            }),
            Some(InputBrokerClientIdentity {
                user_sid: Some("another-user".to_string()),
                ..identity.clone()
            }),
        ] {
            assert!(
                !state
                    .exchange_session_display(rejected, &attach.broker_token, 0, false)
                    .await
                    .accepted
            );
        }
        assert!(
            !state
                .exchange_session_display(Some(identity.clone()), "wrong-token", 0, false)
                .await
                .accepted
        );
        let first = state
            .exchange_session_display(Some(identity.clone()), &attach.broker_token, 0, false)
            .await;
        assert!(first.accepted);
        assert_eq!(first.display_required, cfg!(windows));
        assert!(!state.session_display_status(first.display_required).await.0);
        let next = state
            .exchange_session_display(
                Some(identity.clone()),
                &attach.broker_token,
                first.generation,
                true,
            )
            .await;
        assert_eq!(
            state.session_display_status(first.display_required).await.0,
            cfg!(windows)
        );
        assert_eq!(
            state.input_broker.last_exchange_at_for_test(),
            touched,
            "display traffic cannot extend input liveness"
        );
        assert!(
            state
                .anti_idle
                .last_real_local_input_at
                .read()
                .await
                .is_none(),
            "display acknowledgments must not synthesize local input activity"
        );
        state
            .set_anti_idle_config_values(false, 300, true, true)
            .await
            .expect("disable");
        let revoked = state
            .exchange_session_display(
                Some(identity.clone()),
                &attach.broker_token,
                next.generation,
                true,
            )
            .await;
        assert!(!revoked.display_required);
        assert!(!state.session_display_status(false).await.0);
        state.input_broker.expire_attachment_for_test();
        assert!(
            !state
                .exchange_session_display(Some(identity), &attach.broker_token, 0, false)
                .await
                .accepted
        );
        assert!(!state.session_display_status(true).await.0);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn session_display_receipts_expire_and_replays_cannot_renew_them() {
        let mut lease = SessionDisplayLease::default();
        let now = Instant::now();
        let first = lease.exchange("a", 0, false, true, now);
        assert!(lease.acknowledged_until.is_none());
        let second = lease.exchange(
            "a",
            first.generation,
            true,
            true,
            now + Duration::from_secs(1),
        );
        assert_eq!(lease.acknowledged_until, Some(now + DISPLAY_LEASE));
        lease.exchange(
            "a",
            first.generation,
            true,
            true,
            now + Duration::from_secs(2),
        );
        assert_eq!(lease.acknowledged_until, Some(now + DISPLAY_LEASE));
        lease.exchange(
            "a",
            second.generation,
            true,
            true,
            now + Duration::from_secs(4),
        );
        assert!(
            lease
                .acknowledged_until
                .is_none_or(|until| until <= now + Duration::from_secs(4))
        );
    }

    #[test]
    fn session_display_replacement_failure_and_policy_revocation_clear_acknowledgment() {
        let mut lease = SessionDisplayLease::default();
        let now = Instant::now();
        let first = lease.exchange("a", 0, false, true, now);
        let second = lease.exchange("a", first.generation, false, true, now);
        assert!(lease.apply_failed);
        lease.exchange("a", second.generation, true, true, now);
        assert!(!lease.apply_failed);
        assert!(lease.acknowledged_until.is_some());
        lease.exchange("a", 0, false, false, now);
        assert!(lease.acknowledged_until.is_none());
        let previous_generation = lease.generation;
        lease.exchange("b", previous_generation, true, true, now);
        assert!(lease.acknowledged_until.is_none());
    }
}
