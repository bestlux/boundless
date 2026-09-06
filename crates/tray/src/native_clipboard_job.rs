// One outstanding shell clipboard call per process, including across broker
// reconnects. Windows delayed rendering can outlive a Tokio task's cancellation;
// the native worker retains its capacity until it actually returns.
use anyhow::{Context, Result, bail};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

const SHELL_CLIPBOARD_CALL_LIMIT: Duration = Duration::from_secs(2);

#[derive(Clone)]
pub(crate) struct ClipboardJobAuthority {
    live: Arc<AtomicBool>,
    deadline: Instant,
}

impl ClipboardJobAuthority {
    pub(crate) fn check(&self) -> Result<()> {
        if !self.live.load(Ordering::Acquire) || Instant::now() >= self.deadline {
            bail!("clipboard_operation_expired");
        }
        Ok(())
    }
}

struct ClipboardCallSlot(Arc<AtomicBool>);
impl Drop for ClipboardCallSlot {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

pub(crate) struct NativeClipboardJob<T> {
    result: tokio::sync::oneshot::Receiver<T>,
    authority: ClipboardJobAuthority,
}

impl<T: Send + 'static> NativeClipboardJob<T> {
    pub(crate) fn start(
        work: impl FnOnce(ClipboardJobAuthority) -> T + Send + 'static,
    ) -> Result<Option<Self>> {
        static SLOT: std::sync::OnceLock<Arc<AtomicBool>> = std::sync::OnceLock::new();
        Self::start_in(
            SLOT.get_or_init(|| Arc::new(AtomicBool::new(false)))
                .clone(),
            work,
        )
    }

    fn start_in(
        slot: Arc<AtomicBool>,
        work: impl FnOnce(ClipboardJobAuthority) -> T + Send + 'static,
    ) -> Result<Option<Self>> {
        if slot
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Ok(None);
        }
        let permit = ClipboardCallSlot(slot);
        let authority = ClipboardJobAuthority {
            live: Arc::new(AtomicBool::new(true)),
            deadline: Instant::now() + SHELL_CLIPBOARD_CALL_LIMIT,
        };
        let worker_authority = authority.clone();
        let (sender, result) = tokio::sync::oneshot::channel();
        std::thread::Builder::new()
            .name("boundless-shell-clipboard".into())
            .spawn(move || {
                let _permit = permit;
                let value = work(worker_authority);
                let _ = sender.send(value);
            })
            .context("clipboard worker could not start")?;
        Ok(Some(Self { result, authority }))
    }

    pub(crate) fn poll(&mut self) -> Result<Option<T>> {
        let completed = self.poll_completed()?;
        if completed.is_none() {
            self.authority.check()?;
        }
        Ok(completed)
    }

    pub(crate) fn revoke(&self) {
        self.authority.live.store(false, Ordering::Release);
    }

    pub(crate) fn poll_completed(&mut self) -> Result<Option<T>> {
        match self.result.try_recv() {
            Ok(value) => Ok(Some(value)),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty) => Ok(None),
            Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
                bail!("clipboard_worker_stopped")
            }
        }
    }
}

impl<T> Drop for NativeClipboardJob<T> {
    fn drop(&mut self) {
        // Late writers re-check this under OpenClipboard before publication.
        self.authority.live.store(false, Ordering::Release);
    }
}

#[cfg(test)]
mod native_clipboard_job_tests {
    use super::*;

    #[tokio::test]
    async fn rpc_failure_revokes_pending_work_without_losing_a_committed_publication() {
        for committed_before_timeout in [true, false] {
            let slot = Arc::new(AtomicBool::new(false));
            let (unblock, blocked) = std::sync::mpsc::channel();
            let (committed, completion) = tokio::sync::oneshot::channel();
            let mut job = NativeClipboardJob::start_in(slot.clone(), move |authority| {
                blocked.recv().unwrap();
                let applied = authority.check().is_ok();
                let _ = committed.send(());
                applied
            })
            .unwrap()
            .unwrap();
            assert_eq!(job.poll_completed().unwrap(), None);
            if committed_before_timeout {
                unblock.send(()).unwrap();
                completion.await.unwrap();
            }
            // Same transition as the shell RPC timeout: revoke authority but
            // retain the result handle and publication identity for reporting.
            job.revoke();
            if !committed_before_timeout {
                assert_eq!(job.poll_completed().unwrap(), None);
                unblock.send(()).unwrap();
            }
            let applied = tokio::time::timeout(Duration::from_secs(1), async {
                loop {
                    if let Some(applied) = job.poll_completed().unwrap() {
                        break applied;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            assert_eq!(applied, committed_before_timeout);
        }
    }

    #[tokio::test]
    async fn completed_publication_survives_a_delayed_result_poll() {
        let slot = Arc::new(AtomicBool::new(false));
        let mut job = NativeClipboardJob::start_in(slot.clone(), |authority| {
            authority.check().unwrap();
            42u64
        })
        .unwrap()
        .unwrap();
        tokio::time::timeout(Duration::from_secs(1), async {
            while slot.load(Ordering::Acquire) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        job.authority.deadline = Instant::now() - Duration::from_millis(1);
        assert_eq!(job.poll().unwrap(), Some(42));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn stalled_native_call_does_not_block_runtime_or_accumulate_on_reconnect() {
        let slot = Arc::new(AtomicBool::new(false));
        let (unblock, blocked) = std::sync::mpsc::channel();
        let (finished, finish) = tokio::sync::oneshot::channel();
        let job = NativeClipboardJob::start_in(slot.clone(), move |authority| {
            blocked.recv().unwrap();
            let _ = finished.send(authority.check().is_err());
        })
        .unwrap()
        .unwrap();
        // This timer uses the same single-thread runtime as input supervision.
        tokio::time::timeout(
            Duration::from_millis(100),
            tokio::time::sleep(Duration::from_millis(5)),
        )
        .await
        .unwrap();
        drop(job); // broker attachment replaced
        for _ in 0..20 {
            assert!(
                NativeClipboardJob::start_in(slot.clone(), |_| ())
                    .unwrap()
                    .is_none()
            );
        }
        unblock.send(()).unwrap();
        assert!(
            tokio::time::timeout(Duration::from_secs(1), finish)
                .await
                .unwrap()
                .unwrap(),
            "late publication must be revoked"
        );
        tokio::time::timeout(Duration::from_secs(1), async {
            while slot.load(Ordering::Acquire) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(
            NativeClipboardJob::start_in(slot, |_| ())
                .unwrap()
                .is_some()
        );
    }
}
