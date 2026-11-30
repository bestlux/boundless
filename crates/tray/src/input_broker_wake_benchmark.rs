// Opt-in Windows receiver benchmark. The input source enters the real receiver
// route; the test records the native-apply callback without calling SendInput.
use boundless_daemon::{
    AppState,
    config::{PeerConfig, RuntimeConfig, save_config_at},
    input::{InputRuntimeMode, apply_startup_mode},
};
use core_input::{InputEvent, InputFrame, RouteDecision};
use serde::Serialize;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use std::{collections::BTreeMap as ReceiptTimes, time::Instant as Clock};
use tonic::{
    codegen::{Service, http},
    server::NamedService,
};

const PEER: &str = "bench-input-source";
const BURSTS: usize = 64;
const MOTIONS_PER_BURST: usize = 16;
const COUNT: usize = BURSTS * MOTIONS_PER_BURST;
const QUIET_US: u64 = 1_000_000;

// Observe the HTTP request path before handing the unmodified request (including
// verified pipe identity) to the real service. Includes quiet lease renewals.
#[derive(Clone)]
struct CountedServer {
    inner: adapter_ipc_grpc::ControlPlaneServer,
    waits: Arc<Mutex<Vec<Clock>>>,
}

impl NamedService for CountedServer {
    const NAME: &'static str = adapter_ipc_grpc::ControlPlaneServer::NAME;
}

impl<B> Service<http::Request<B>> for CountedServer
where
    adapter_ipc_grpc::ControlPlaneServer: Service<http::Request<B>>,
{
    type Response = <adapter_ipc_grpc::ControlPlaneServer as Service<http::Request<B>>>::Response;
    type Error = <adapter_ipc_grpc::ControlPlaneServer as Service<http::Request<B>>>::Error;
    type Future = <adapter_ipc_grpc::ControlPlaneServer as Service<http::Request<B>>>::Future;

    fn poll_ready(
        &mut self,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        <adapter_ipc_grpc::ControlPlaneServer as Service<http::Request<B>>>::poll_ready(
            &mut self.inner,
            cx,
        )
    }

    fn call(&mut self, request: http::Request<B>) -> Self::Future {
        if request.uri().path().ends_with("/WaitInputBrokerReady") {
            self.waits.lock().unwrap().push(Clock::now());
        }
        self.inner.call(request)
    }
}

fn process_cpu_us() -> u64 {
    use windows_sys::Win32::{
        Foundation::FILETIME,
        System::Threading::{GetCurrentProcess, GetProcessTimes},
    };
    let (mut created, mut exited, mut kernel, mut user) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    // GetCurrentProcess returns a pseudo-handle that must not be closed.
    assert_ne!(
        unsafe {
            GetProcessTimes(
                GetCurrentProcess(),
                &mut created,
                &mut exited,
                &mut kernel,
                &mut user,
            )
        },
        0
    );
    let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
    (ticks(kernel) + ticks(user)) / 10
}

fn micros(origin: Clock) -> u64 {
    origin.elapsed().as_micros() as u64
}

fn motion_y(sequence: usize) -> i32 {
    (sequence % 13) as i32 - 6
}

#[derive(Serialize)]
struct Sample {
    sequence: usize,
    planned_us: u64,
    arrived_us: u64,
    routed_us: u64,
    replied_us: u64,
    applied_us: u64,
    acknowledged_us: u64,
    batch: u64,
}

fn produce(state: AppState, origin: Clock) -> Vec<Sample> {
    let runtime = tokio::runtime::Handle::current();
    let wall_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let mut deadline_us = QUIET_US;
    let mut samples = Vec::with_capacity(COUNT);
    for i in 0..COUNT {
        let seq = i + 1;
        // Vary phase relative to the 40 ms fallback and repeat the same
        // offered schedule in every block. Record actual ingress independently.
        deadline_us += if i.is_multiple_of(MOTIONS_PER_BURST) {
            90_000 + ((i / MOTIONS_PER_BURST * 17) % 47) as u64 * 1_000
        } else {
            8_000
        };
        std::thread::sleep(
            (origin + Duration::from_micros(deadline_us)).saturating_duration_since(Clock::now()),
        );
        let mut events = vec![InputEvent::MouseMove {
            dx: 1,
            dy: motion_y(seq),
        }];
        if seq.is_multiple_of(MOTIONS_PER_BURST) {
            events.push(InputEvent::MouseWheel {
                delta_x: 0,
                delta_y: seq as i32,
            });
        }
        let event_count = events.len();
        let arrived_us = micros(origin);
        let decision = runtime
            .block_on(state.route_incoming_input_frame(
                PEER,
                InputFrame {
                    source_peer_id: PEER.to_owned(),
                    sequence: seq as u64,
                    timestamp_unix_ms: wall_ms + (arrived_us / 1_000) as i64,
                    events,
                },
            ))
            .unwrap();
        let routed_us = micros(origin);
        assert_eq!(decision, RouteDecision::Applied { event_count });
        samples.push(Sample {
            sequence: seq,
            planned_us: deadline_us,
            arrived_us,
            routed_us,
            replied_us: 0,
            applied_us: 0,
            acknowledged_us: 0,
            batch: 0,
        });
    }
    samples
}

#[derive(Default, Serialize)]
struct Counts {
    exchanges: usize,
    wait_rpcs: usize,
    changed_generation_replies: usize,
    wait_failures: usize,
    quiet_window_exchanges: usize,
    quiet_window_wait_rpcs: usize,
    active_waits: usize,
    idle_waits: usize,
    applied_frames: usize,
    acknowledged_batches: usize,
    queue_high_water: usize,
}

struct AppliedFrame {
    first: usize,
    last: usize,
    batch: u64,
    replied_us: u64,
    applied_us: u64,
}

struct Observations {
    frames: Vec<AppliedFrame>,
    receipts: ReceiptTimes<u64, u64>,
    counts: Counts,
}

fn verify_frame(events: &[InputEvent], first: usize, last: usize) {
    assert!((first..=COUNT).contains(&last));
    let expected_dx = (last - first + 1) as i32;
    let expected_dy = (first..=last).map(motion_y).sum::<i32>();
    let movement = InputEvent::MouseMove {
        dx: expected_dx,
        dy: expected_dy,
    };
    if last.is_multiple_of(MOTIONS_PER_BURST) {
        // A wheel barrier cannot be merged with a previous motion-only frame.
        assert_eq!(first, last);
        assert_eq!(
            events,
            &[
                movement,
                InputEvent::MouseWheel {
                    delta_x: 0,
                    delta_y: last as i32
                }
            ]
        );
    } else {
        assert_eq!(events, &[movement]);
    }
}

async fn receive(
    mut client: ControlPlaneServiceClient<Channel>,
    attach: &InputBrokerAttachReply,
    wake: bool,
    origin: Clock,
) -> Result<Observations> {
    let mut batches = BrokerInjectBatchState::default();
    batches.begin_delivery_epoch(&attach.delivery_epoch)?;
    let mut target = InjectedInputState::new(WindowsNumLockState::new(false));
    let wake_counts = [AtomicUsize::new(0), AtomicUsize::new(0)];
    let mut scheduler = BrokerReceiverWake::new(wake && attach.receiver_wake_supported);
    let mut counts = Counts::default();
    let mut receipts = ReceiptTimes::new();
    let mut frames = Vec::new();
    let mut next = 1;
    loop {
        let start_us = micros(origin);
        let ack = batches.acked_batch_id();
        let reply = client
            .exchange_input_broker(InputBrokerExchangeRequest {
                broker_token: attach.broker_token.clone(),
                acked_inject_batch_id: ack,
                inject_backpressure: batches.backpressure_active(),
                ..Default::default()
            })
            .await?
            .into_inner();
        let replied_us = micros(origin);
        assert!(reply.accepted, "exchange rejected: {}", reply.message);
        counts.exchanges += 1;
        counts.quiet_window_exchanges += usize::from(start_us < QUIET_US);
        if ack != 0 {
            receipts.entry(ack).or_insert(replied_us);
        }
        let batch = reply.inject_batch_id;
        let mut decoded = Vec::with_capacity(reply.inject_frames.len());
        for frame in &reply.inject_frames {
            assert_eq!(frame.source_peer_id, PEER);
            let (events, errors) = input_events_from_broker_events(&frame.events);
            assert_eq!(errors, 0);
            decoded.push(events);
        }
        assert!(!batches.accept_reply(
            batch,
            reply.inject_batch_cancelled,
            decoded,
            reply.inject_authorization_generation
        )?);
        let mut on_wire = reply.inject_frames.iter();
        let progress = batches.process_with(&mut target, |events, _| {
            let applied_us = micros(origin);
            let last = on_wire
                .next()
                .expect("one apply per authorized frame")
                .sequence as usize;
            verify_frame(events, next, last);
            frames.push(AppliedFrame {
                first: next,
                last,
                batch,
                replied_us,
                applied_us,
            });
            next = last + 1;
            InputSendOutcome {
                committed_event_count: events.len(),
                remaining_events: Vec::new(),
                error: None,
            }
        });
        assert!(on_wire.next().is_none());
        assert_eq!(progress.failed_attempts, 0);
        assert!(!progress.requires_session_teardown);
        assert_eq!(
            progress.completed_frames as usize,
            reply.inject_frames.len()
        );
        assert!(!batches.backpressure_active());
        if next == COUNT + 1 && batch == 0 {
            assert_eq!(Some(ack), frames.last().map(|frame| frame.batch));
            break;
        }
        let poll = if reply.capture_active || batch != 0 {
            counts.active_waits += 1;
            INPUT_BROKER_ACTIVE_POLL
        } else {
            counts.idle_waits += 1;
            INPUT_BROKER_IDLE_POLL
        };
        scheduler
            .wait_until_exchange(poll, batches.backpressure_active(), |generation| {
                let call =
                    wait_for_input_broker_ready(client.clone(), &attach.broker_token, generation);
                let totals = &wake_counts;
                async move {
                    let outcome = call.await;
                    match &outcome {
                        Ok(next) if *next != generation => {
                            totals[0].fetch_add(1, Ordering::Relaxed);
                        }
                        Err(_) => {
                            totals[1].fetch_add(1, Ordering::Relaxed);
                        }
                        _ => {}
                    }
                    outcome
                }
            })
            .await;
    }
    counts.changed_generation_replies = wake_counts[0].load(Ordering::Relaxed);
    counts.wait_failures = wake_counts[1].load(Ordering::Relaxed);
    assert_eq!(counts.wait_failures, 0);
    assert_eq!(counts.changed_generation_replies > 0, wake);
    counts.applied_frames = frames.len();
    counts.acknowledged_batches = receipts.len();
    Ok(Observations {
        frames,
        receipts,
        counts,
    })
}

#[derive(Serialize)]
struct Block {
    receiver_wake: bool,
    duration_us: u64,
    process_cpu_us: u64,
    quiet_process_cpu_us: u64,
    quiet_cpu_window_us: u64,
    counts: Counts,
    samples: Vec<Sample>,
}

async fn run_block(wake: bool) -> Result<Block> {
    let id = uuid::Uuid::new_v4();
    let scratch = std::env::temp_dir().join(format!("boundless-broker-bench-{id}"));
    let config_path = scratch.join("config.json");
    let config = RuntimeConfig {
        peers: vec![PeerConfig {
            peer_id: PEER.into(),
            display_name: "benchmark".into(),
            address: "127.0.0.1:1".into(),
            connected: false,
            last_seen: std::time::SystemTime::now().into(),
        }],
        ..Default::default()
    };
    save_config_at(&config_path, &config)?;
    let state = AppState::load_or_create_with_paths(config_path, scratch.join("security"))?;
    apply_startup_mode(&state, InputRuntimeMode::ServiceSessionUnsupported).await;
    let sid = current_user_sid_string()?;
    state.set_input_broker_allowed_user_sid(&sid);
    let pipe = format!("boundless-broker-bench-{id}");
    let incoming = platform_windows::runtime::named_pipe_incoming_for_allowed_user(&pipe, &sid)?;
    let api = adapter_ipc_grpc::ControlPlaneApi::new(boundless_daemon::shared_control_plane_app(
        state.clone(),
    ))
    .into_server();
    let actual_waits = Arc::new(Mutex::new(Vec::new()));
    let api = CountedServer {
        inner: api,
        waits: actual_waits.clone(),
    };
    let server = tokio::spawn(
        tonic::transport::Server::builder()
            .add_service(api)
            .serve_with_incoming(incoming),
    );
    let channel = control_plane_client::channel_to_named_pipe_server(
        &format!("npipe://./pipe/{pipe}"),
        std::process::id(),
    )
    .await?;
    let mut client = ControlPlaneServiceClient::new(channel);
    let attach = client
        .attach_input_broker(InputBrokerAttachRequest {
            broker_version: env!("CARGO_PKG_VERSION").into(),
            protocol_revision: ipc_api::INPUT_BROKER_PROTOCOL_REVISION,
            lock_supported: false,
        })
        .await?
        .into_inner();
    assert!(
        attach.accepted,
        "verified attach rejected: {}",
        attach.message
    );
    assert!(attach.receiver_wake_supported);
    assert!(state.claim_input_owner(PEER, true).await?);
    let origin = Clock::now();
    let cpu_start = process_cpu_us();
    let quiet_cpu = tokio::spawn(async move {
        tokio::time::sleep_until((origin + Duration::from_micros(QUIET_US)).into()).await;
        (micros(origin), process_cpu_us() - cpu_start)
    });
    let source = state.clone();
    let producer = tokio::task::spawn_blocking(move || produce(source, origin));
    let mut seen = receive(client, &attach, wake, origin).await?;
    let duration_us = micros(origin);
    let total_cpu = process_cpu_us() - cpu_start;
    let (quiet_cpu_window_us, quiet_process_cpu_us) = quiet_cpu.await?;
    let mut samples = producer.await?;
    let (pending, high_water) = state.pending_inject_frame_stats().await;
    assert_eq!(pending, 0);
    seen.counts.queue_high_water = high_water;
    {
        let waits = actual_waits.lock().unwrap();
        seen.counts.wait_rpcs = waits.len();
        seen.counts.quiet_window_wait_rpcs = waits
            .iter()
            .filter(|time| time.duration_since(origin).as_micros() < u128::from(QUIET_US))
            .count();
        assert_eq!(!waits.is_empty(), wake);
    }
    for frame in seen.frames {
        for sample in &mut samples[frame.first - 1..frame.last] {
            sample.replied_us = frame.replied_us;
            sample.applied_us = frame.applied_us;
            sample.acknowledged_us = seen.receipts[&frame.batch];
            sample.batch = frame.batch;
            assert!(
                sample.arrived_us <= sample.replied_us && sample.replied_us <= sample.applied_us
            );
            assert!(sample.applied_us <= sample.acknowledged_us);
        }
    }
    assert!(samples.iter().all(|sample| sample.batch != 0));
    server.abort();
    let _ = server.await;
    drop(state);
    std::fs::remove_dir_all(scratch)?;
    Ok(Block {
        receiver_wake: wake,
        duration_us,
        process_cpu_us: total_cpu,
        quiet_cpu_window_us,
        quiet_process_cpu_us,
        counts: seen.counts,
        samples,
    })
}

fn latency_summary(samples: impl Iterator<Item = u64>) -> serde_json::Value {
    let mut values: Vec<u64> = samples.collect();
    values.sort_unstable();
    let p = |n: usize| values[(n * values.len()).div_ceil(100) - 1];
    serde_json::json!({"n":values.len(),"p50_us":p(50usize),"p95_us":p(95usize),"p99_us":p(99usize),"max_us":values.last()})
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "Windows named-pipe broker A/B benchmark, uses a controlled native-apply callback"]
async fn receiver_wake_named_pipe_benchmark() -> Result<()> {
    let mut blocks = Vec::new();
    for wake in [false, true, true, false] {
        blocks.push(tokio::time::timeout(Duration::from_secs(40), run_block(wake)).await??);
    }
    let summaries = [false, true].map(|wake| {
        let samples = || blocks.iter().filter(|b| b.receiver_wake == wake).flat_map(|b| &b.samples);
        let age = |s: &Sample| s.applied_us - s.arrived_us;
        let idle = |s: &&Sample| (s.sequence - 1).is_multiple_of(MOTIONS_PER_BURST);
        let post_idle = latency_summary(samples().filter(idle).map(age));
        let sustained = latency_summary(samples().filter(|s| !idle(s)).map(age));
        serde_json::json!({"receiver_wake":wake, "first_after_idle":post_idle, "sustained":sustained,
            "block_counts":blocks.iter().filter(|b| b.receiver_wake==wake).map(|b| &b.counts).collect::<Vec<_>>()})
    });
    println!(
        "BROKER_RECEIVER_SUMMARY {}",
        serde_json::to_string(&summaries)?
    );
    if let Some(path) = std::env::var_os("BOUNDLESS_BROKER_BENCH_REPORT") {
        let report = serde_json::json!({"schema_version":1, "clock":"block-local monotonic microseconds",
            "measurement":"daemon route entry to tray native-apply callback", "quiet_us":QUIET_US,
            "native_send_input":false, "bursts":BURSTS, "motions_per_burst":MOTIONS_PER_BURST,
            "debug_assertions":cfg!(debug_assertions), "summary":summaries, "blocks":blocks});
        std::fs::write(path, serde_json::to_vec(&report)?)?;
    }
    Ok(())
}
