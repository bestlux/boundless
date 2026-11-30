//! Session-local display application. Policy remains in the daemon; this
//! worker can only apply its bounded lease and cannot create activity pulses.
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use ipc_api::boundless::v1::{
    SessionDisplayExchangeReply, SessionDisplayExchangeRequest,
    control_plane_service_client::ControlPlaneServiceClient,
};
use platform_windows::runtime::{
    SESSION_DISPLAY_LEASE_MAX, anti_idle_execution_state_flags, spawn_anti_idle_power_worker,
};
use tonic::transport::Channel;

const POLL: Duration = Duration::from_secs(1);
const RPC_TIMEOUT: Duration = Duration::from_secs(1);

pub(crate) struct SessionDisplayTask(tokio::task::JoinHandle<()>);

impl SessionDisplayTask {
    pub(crate) fn start(client: ControlPlaneServiceClient<Channel>, token: String) -> Self {
        Self(tokio::spawn(async move {
            let mut reported_failure = false;
            loop {
                if let Err(error) = run(client.clone(), token.clone()).await {
                    // Never include the attachment token or request contents.
                    if !reported_failure {
                        eprintln!("boundless session display worker stopped; retrying: {error}");
                    }
                    reported_failure = true;
                }
                tokio::time::sleep(POLL).await;
            }
        }))
    }
}

impl Drop for SessionDisplayTask {
    fn drop(&mut self) {
        // Cancelling drops the power owner; its native watchdog additionally
        // covers a stalled executor and expires the last lease independently.
        self.0.abort();
    }
}

fn remaining_lease(
    reply: &SessionDisplayExchangeReply,
    request_started: Instant,
    now: Instant,
) -> Result<Duration> {
    let duration = Duration::from_millis(u64::from(reply.lease_ms));
    if !reply.accepted
        || reply.generation == 0
        || duration.is_zero()
        || duration > SESSION_DISPLAY_LEASE_MAX
    {
        bail!("invalid session display authority");
    }
    // Count round-trip latency against the lease. A delayed reply must not
    // create a new full lease after its server authority has already expired.
    let remaining = (request_started + duration).saturating_duration_since(now);
    if remaining.is_zero() {
        bail!("session display authority expired in transit");
    }
    Ok(remaining)
}

async fn run(mut client: ControlPlaneServiceClient<Channel>, token: String) -> Result<()> {
    if !platform_windows::input::current_process_can_use_interactive_input()? {
        bail!("display requests require an interactive session");
    }
    let mut worker = spawn_anti_idle_power_worker()?;
    let mut generation = 0;
    let mut applied = false;
    let mut failure_reported = false;
    loop {
        let request_started = Instant::now();
        let response = tokio::time::timeout(
            RPC_TIMEOUT,
            client.exchange_session_display(SessionDisplayExchangeRequest {
                broker_token: token.clone(),
                applied_generation: generation,
                applied,
            }),
        )
        .await;
        let reply = match response {
            Ok(Ok(response)) => response.into_inner(),
            _ => {
                // Releasing here is quicker than expiry; the native deadline
                // still protects this branch if its async task is not polled.
                worker
                    .apply(anti_idle_execution_state_flags(false, false))
                    .await?;
                generation = 0;
                applied = false;
                tokio::time::sleep(POLL).await;
                continue;
            }
        };
        let remaining = remaining_lease(&reply, request_started, Instant::now())?;
        generation = reply.generation;
        if failure_reported {
            // The previous failure was reported in this request. Replace a
            // native worker that may have exited after its own release error.
            worker = spawn_anti_idle_power_worker()?;
        }
        applied = worker
            .apply_lease(
                anti_idle_execution_state_flags(reply.display_required, reply.display_required),
                remaining,
            )
            .await
            .is_ok();
        if !applied && !failure_reported {
            eprintln!("boundless Windows rejected a session display lease; retrying");
        }
        failure_reported = !applied;
        tokio::time::sleep(POLL).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_display_rejects_unbounded_rejected_and_delayed_authority() {
        let now = Instant::now();
        let mut reply = SessionDisplayExchangeReply {
            accepted: true,
            generation: 1,
            display_required: true,
            lease_ms: 3000,
        };
        assert_eq!(
            remaining_lease(&reply, now, now + Duration::from_secs(1)).expect("bounded lease"),
            Duration::from_secs(2)
        );
        assert!(remaining_lease(&reply, now, now + Duration::from_secs(3)).is_err());
        reply.lease_ms = 3001;
        assert!(remaining_lease(&reply, now, now).is_err());
        reply.lease_ms = 3000;
        reply.accepted = false;
        assert!(remaining_lease(&reply, now, now).is_err());
        reply.accepted = true;
        reply.generation = 0;
        assert!(remaining_lease(&reply, now, now).is_err());
    }
}
