use std::{future::Future, pin::Pin, time::Duration};

use ipc_api::boundless::v1::{
    InputBrokerReadyRequest, control_plane_service_client::ControlPlaneServiceClient,
};
use tokio::time::{Instant, sleep_until, timeout};
use tonic::{Status, transport::Channel};

/// The daemon normally responds to a quiet wait after 250 ms. Give IPC its own
/// deadline so a stuck advisory call can fall back to the ordinary broker poll.
const READY_RPC_TIMEOUT: Duration = Duration::from_secs(1);
const QUIET_RENEWAL_MIN_INTERVAL: Duration = Duration::from_millis(40);

pub(crate) async fn wait_for_input_broker_ready(
    mut client: ControlPlaneServiceClient<Channel>,
    token: &str,
    after_generation: u64,
) -> Result<u64, Status> {
    loop {
        let earliest_quiet_renewal = Instant::now() + QUIET_RENEWAL_MIN_INTERVAL;
        let response = timeout(
            READY_RPC_TIMEOUT,
            client.wait_input_broker_ready(InputBrokerReadyRequest {
                broker_token: token.to_owned(),
                after_generation,
            }),
        )
        .await
        .map_err(|_| Status::deadline_exceeded("broker readiness wait timed out"))??;
        let generation = response.into_inner().generation;
        if generation != after_generation {
            return Ok(generation);
        }
        // An unchanged reply is a quiet-period expiry. Renew across heartbeat
        // ticks without a spurious exchange or a hot loop on early empty replies.
        sleep_until(earliest_quiet_renewal).await;
    }
}

/// Owns at most one advisory wait for the lifetime of an active attachment.
/// A readiness hint can only bring forward the existing authorized exchange.
pub(crate) struct BrokerReceiverWake<F> {
    enabled: bool,
    generation: u64,
    pending: Option<Pin<Box<F>>>,
}

impl<F: Future<Output = Result<u64, Status>>> BrokerReceiverWake<F> {
    pub(crate) fn new(supported: bool) -> Self {
        Self {
            enabled: supported,
            generation: 0,
            pending: None,
        }
    }

    pub(crate) async fn wait_until_exchange(
        &mut self,
        poll: Duration,
        backpressured: bool,
        start_wait: impl FnOnce(u64) -> F,
    ) {
        let heartbeat = tokio::time::sleep(poll);
        tokio::pin!(heartbeat);
        if self.enabled && !backpressured {
            let wait = self
                .pending
                .get_or_insert_with(|| Box::pin(start_wait(self.generation)));
            let result = tokio::select! {
                biased;
                result = wait => result,
                _ = &mut heartbeat => return,
            };
            self.pending = None;
            match result {
                Ok(generation) if generation != self.generation => {
                    self.generation = generation;
                    return;
                }
                Ok(_) => {}
                Err(_) => self.enabled = false,
            }
        }
        heartbeat.await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, future::ready};

    #[tokio::test]
    async fn pending_wait_survives_heartbeat_and_backpressure() {
        let mut wake = BrokerReceiverWake::new(true);
        let (tx, rx) = tokio::sync::watch::channel(0_u64);
        let calls = Cell::new(0);
        let start = |cursor| {
            calls.set(calls.get() + 1);
            let mut rx = rx.clone();
            async move {
                let changed = rx.wait_for(|value| *value != cursor).await.unwrap();
                Ok(*changed)
            }
        };
        wake.wait_until_exchange(Duration::ZERO, false, start).await;
        assert_eq!(calls.get(), 1);
        tx.send_replace(7);
        wake.wait_until_exchange(Duration::ZERO, true, start).await;
        assert_eq!(wake.generation, 0);
        timeout(
            Duration::from_secs(2),
            wake.wait_until_exchange(Duration::from_secs(60), false, start),
        )
        .await
        .expect("pending readiness should interrupt the heartbeat");
        assert_eq!(calls.get(), 1);
        assert_eq!(wake.generation, 7);
        assert!(wake.pending.is_none());
        wake.wait_until_exchange(Duration::ZERO, false, start).await;
        assert_eq!(calls.get(), 2);
        assert_eq!(wake.generation, 7);
    }

    #[tokio::test]
    async fn unsupported_and_failed_notifications_preserve_polling() {
        for supported in [false, true] {
            let mut wake = BrokerReceiverWake::new(supported);
            let calls = Cell::new(0);
            let start = |_| {
                calls.set(calls.get() + 1);
                ready(Err(Status::unavailable("lost readiness channel")))
            };
            let poll = Duration::from_millis(10);
            let started = Instant::now();
            wake.wait_until_exchange(poll, false, start).await;
            assert!(started.elapsed() >= poll);
            assert!(!wake.enabled);
            wake.wait_until_exchange(Duration::ZERO, false, start).await;
            assert_eq!(calls.get(), usize::from(supported));
        }
    }

    #[tokio::test]
    async fn attachment_teardown_cancels_its_outstanding_wait() {
        let mut wake = BrokerReceiverWake::new(true);
        let (mut signal, receiver) = tokio::sync::oneshot::channel();
        wake.wait_until_exchange(Duration::ZERO, false, |_| async move {
            receiver.await.map_err(|_| Status::cancelled("closed"))
        })
        .await;
        assert!(!signal.is_closed());
        drop(wake);
        timeout(Duration::from_secs(2), signal.closed())
            .await
            .expect("teardown must release the readiness future");
    }
}
