// Opt-in paired Windows benchmark. All clipboard content lives in this fixture.
use boundless_daemon::{
    ApiTransport, AppState,
    config::{RuntimeConfig, save_config_at},
    host::{DaemonRuntime, shutdown_runtime},
    input::{InputRuntimeMode, apply_startup_mode},
    network,
};
use core_clipboard::ClipboardPayload;
use serde::Serialize;
use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};
use tokio::{
    net::TcpListener,
    sync::{Notify, mpsc},
    task::JoinSet,
    time::{sleep, sleep_until, timeout},
};
use tonic::{
    codegen::{Service, http},
    server::NamedService,
};

const SAMPLES: usize = 32;

#[derive(Default)]
struct Traffic {
    exchanges: AtomicU64,
    ready_calls: AtomicU64,
}

#[derive(Clone)]
struct CountedApi {
    api: adapter_ipc_grpc::ControlPlaneServer,
    traffic: Arc<Traffic>,
}

impl NamedService for CountedApi {
    const NAME: &'static str = adapter_ipc_grpc::ControlPlaneServer::NAME;
}

impl<B> Service<http::Request<B>> for CountedApi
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
            &mut self.api,
            cx,
        )
    }

    fn call(&mut self, request: http::Request<B>) -> Self::Future {
        let path = request.uri().path();
        if path.ends_with("/ExchangeClipboardBroker") {
            self.traffic.exchanges.fetch_add(1, Ordering::Relaxed);
        } else if path.ends_with("/WaitClipboardBrokerReady") {
            self.traffic.ready_calls.fetch_add(1, Ordering::Relaxed);
        }
        self.api.call(request)
    }
}

#[derive(Default)]
struct Contents {
    sequence: u64,
    payload: Option<ClipboardPayload>,
    local_sample: Option<usize>,
}

enum Observation {
    Read {
        id: usize,
        side: usize,
        at: Instant,
    },
    Write {
        payload: ClipboardPayload,
        side: usize,
        at: Instant,
    },
}

#[derive(Clone)]
struct Clipboard {
    side: usize,
    contents: Arc<Mutex<Contents>>,
    wake: Arc<Notify>,
    initialized: Arc<Notify>,
    observations: mpsc::UnboundedSender<Observation>,
}

impl Clipboard {
    fn new(side: usize, observations: mpsc::UnboundedSender<Observation>) -> Self {
        Self {
            side,
            contents: Arc::new(Mutex::new(Contents {
                sequence: 1,
                ..Default::default()
            })),
            wake: Arc::new(Notify::new()),
            initialized: Arc::new(Notify::new()),
            observations,
        }
    }

    fn copy(&self, id: usize, payload: ClipboardPayload) -> Instant {
        let mut contents = self.contents.lock().unwrap();
        contents.sequence += 1;
        contents.local_sample = Some(id);
        contents.payload = Some(payload);
        let copied = Instant::now();
        drop(contents);
        self.wake.notify_one();
        copied
    }
}

impl TrayClipboardBackend for Clipboard {
    async fn sequence_number(&self) -> Result<u64> {
        let sequence = self.contents.lock().unwrap().sequence;
        self.initialized.notify_one();
        Ok(sequence)
    }

    async fn read_payload(&self, expected_sequence: u64) -> Result<Option<ClipboardPayload>> {
        let contents = self.contents.lock().unwrap();
        if contents.sequence != expected_sequence {
            return Err(platform_windows::clipboard_backend::ClipboardSequenceChanged.into());
        }
        if let Some(id) = contents.local_sample {
            self.observations.send(Observation::Read {
                id,
                side: self.side,
                at: Instant::now(),
            })?;
        }
        Ok(contents.payload.clone())
    }

    async fn write_payload(
        &self,
        payload: ClipboardBrokerPayload,
        expected_sequence: Option<u64>,
    ) -> Result<(u64, u64)> {
        let payload =
            clipboard_payload_from_proto(payload).context("empty remote clipboard payload")?;
        let mut contents = self.contents.lock().unwrap();
        let before = contents.sequence;
        anyhow::ensure!(
            expected_sequence == Some(before),
            "clipboard changed before apply"
        );
        contents.payload = Some(payload.clone());
        contents.local_sample = None;
        contents.sequence += 1;
        let after = contents.sequence;
        let at = Instant::now();
        drop(contents);
        self.observations.send(Observation::Write {
            payload,
            side: self.side,
            at,
        })?;
        self.wake.notify_one(); // Windows also signals after a broker-originated write.
        Ok((before, after))
    }
}

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Result<Self> {
        let path = std::env::temp_dir().canonicalize()?.join(format!(
            "boundless-clipboard-bench-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Node {
    runtime: DaemonRuntime,
    address: SocketAddr,
    listener: Option<TcpListener>,
}

impl Node {
    async fn new(dir: &Path) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let mut config = RuntimeConfig {
            machine_id: uuid::Uuid::new_v4().to_string(),
            device_name: "clipboard-bench".into(),
            network_port: address.port(),
            ..Default::default()
        };
        config.features.insert("share_clipboard".into(), true);
        config.file_transfer.receive_dir = dir.join("inbox").to_string_lossy().into_owned();
        let path = dir.join("config.json");
        save_config_at(&path, &config)?;
        let state = AppState::load_or_create_with_paths(path, dir.join("security"))?;
        apply_startup_mode(&state, InputRuntimeMode::ServiceSessionUnsupported).await;
        let runtime = DaemonRuntime {
            state,
            snapshot: config,
            effective_api_transport: ApiTransport::NamedPipe,
        };
        Ok(Self {
            runtime,
            address,
            listener: Some(listener),
        })
    }

    async fn trust(&self, other: &Node) -> Result<()> {
        let mut bundle = other.runtime.state.export_trust_bundle().await?;
        bundle.network_address = other.address.to_string();
        self.runtime.state.import_trust_bundle(bundle, None).await?;
        Ok(())
    }

    async fn connected_to(&self, other: &Node) -> bool {
        let peer = &other.runtime.snapshot.machine_id;
        self.runtime.state.has_active_transport_session(peer)
            && self
                .runtime
                .state
                .get_peer(peer)
                .await
                .is_some_and(|p| p.connected)
    }

    async fn start_broker(
        &self,
        tasks: &mut JoinSet<Result<()>>,
        backend: Clipboard,
        wake: bool,
        traffic: Arc<Traffic>,
    ) -> Result<ControlPlaneServiceClient<Channel>> {
        let state = &self.runtime.state;
        let sid = current_user_sid_string()?;
        state.set_input_broker_allowed_user_sid(&sid);
        let pipe = format!("boundless-clipboard-bench-{}", uuid::Uuid::new_v4());
        let incoming =
            platform_windows::runtime::named_pipe_incoming_for_allowed_user(&pipe, &sid)?;
        let api = adapter_ipc_grpc::ControlPlaneApi::new(
            boundless_daemon::shared_control_plane_app(state.clone()),
        )
        .into_server();
        tasks.spawn(async move {
            tonic::transport::Server::builder()
                .add_service(CountedApi { api, traffic })
                .serve_with_incoming(incoming)
                .await?;
            Ok(())
        });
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
        anyhow::ensure!(
            attach.accepted,
            "verified fixture broker rejected: {}",
            attach.message
        );
        let mut input = client.clone();
        let token = attach.broker_token.clone();
        tasks.spawn(async move {
            loop {
                let reply = input
                    .exchange_input_broker(InputBrokerExchangeRequest {
                        broker_token: token.clone(),
                        ..Default::default()
                    })
                    .await?
                    .into_inner();
                anyhow::ensure!(reply.accepted, "fixture input heartbeat rejected");
                sleep(INPUT_BROKER_IDLE_POLL).await;
            }
        });
        let event = backend.wake.clone();
        let initialized = backend.initialized.clone();
        let control = client.clone();
        tasks.spawn(async move {
            run_clipboard_broker(client, attach.broker_token, backend, event, wake).await;
            Ok(())
        });
        timeout(Duration::from_secs(4), initialized.notified())
            .await
            .context("clipboard authorization and initial sequence")?;
        Ok(control)
    }
}

fn workload() -> Result<Vec<ClipboardPayload>> {
    (0..SAMPLES)
        .map(|id| {
            if id % 4 < 2 {
                return Ok(ClipboardPayload::Text(format!(
                    "synthetic clipboard {id:02} {}",
                    "x".repeat(128)
                )));
            }
            // Fixed-seed, incompressible RGBA exercises production chunk/credit handling.
            let mut rng = id as u32 + 1;
            let image = image::RgbaImage::from_fn(256, 128, |_, _| {
                rng ^= rng << 13;
                rng ^= rng >> 17;
                rng ^= rng << 5;
                image::Rgba(rng.to_le_bytes())
            });
            Ok(ClipboardPayload::Image(core_clipboard::images::encode_png(
                &image,
            )?))
        })
        .collect()
}

#[derive(Serialize)]
struct Sample {
    id: usize,
    source: usize,
    format: &'static str,
    bytes: usize,
    planned_us: u64,
    copied_us: u64,
    read_us: u64,
    applied_us: u64,
}

#[derive(Serialize)]
struct Block {
    wake: bool,
    stagger_ms: u64,
    duration_us: u64,
    exchange_rpcs: u64,
    ready_rpcs: u64,
    samples: Vec<Sample>,
}

async fn observe_copy(
    events: &mut mpsc::UnboundedReceiver<Observation>,
    id: usize,
    source: usize,
    payload: &ClipboardPayload,
) -> Result<(Instant, Instant)> {
    timeout(Duration::from_secs(4), async {
        let Some(Observation::Read {
            id: observed,
            side,
            at: read,
        }) = events.recv().await
        else {
            bail!("unexpected write before local read")
        };
        anyhow::ensure!(observed == id && side == source, "wrong local copy read");
        let Some(Observation::Write {
            payload: received,
            side,
            at: applied,
        }) = events.recv().await
        else {
            bail!("expected remote write")
        };
        anyhow::ensure!(
            received == *payload && side != source,
            "wrong receiving endpoint or payload"
        );
        Ok((read, applied))
    })
    .await
    .with_context(|| format!("sample {id} did not reach its receiver"))?
}

async fn measure(
    nodes: &[Node; 2],
    payloads: &[ClipboardPayload],
    wake: bool,
    stagger_ms: u64,
) -> Result<Block> {
    let mut tasks = JoinSet::new();
    let traffic = Arc::new(Traffic::default());
    let (tx, mut events) = mpsc::unbounded_channel();
    let desktops = [Clipboard::new(0, tx.clone()), Clipboard::new(1, tx)];
    nodes[0]
        .start_broker(&mut tasks, desktops[0].clone(), wake, traffic.clone())
        .await?;
    sleep(Duration::from_millis(stagger_ms)).await;
    nodes[1]
        .start_broker(&mut tasks, desktops[1].clone(), wake, traffic.clone())
        .await?;
    let clock = Instant::now();
    let initial_exchanges = traffic.exchanges.load(Ordering::Relaxed);
    let initial_readiness = traffic.ready_calls.load(Ordering::Relaxed);
    let micros = |at: Instant| at.duration_since(clock).as_micros() as u64;
    let mut deadline = clock;
    let mut samples = Vec::new();
    for (id, payload) in payloads.iter().enumerate() {
        // Absolute, varied arrival times independent of both broker clocks.
        deadline += Duration::from_millis(550 + (id as u64 * 71 % 191));
        sleep_until(deadline.into()).await;
        let source = id % 2;
        let copied = desktops[source].copy(id, payload.clone());
        anyhow::ensure!(
            copied.duration_since(deadline) < Duration::from_millis(100),
            "missed offered arrival schedule"
        );
        let (read, applied) = observe_copy(&mut events, id, source, payload).await?;
        let (format, bytes) = match payload {
            ClipboardPayload::Text(text) => ("text", text.len()),
            ClipboardPayload::Image(png) => ("png", png.len()),
        };
        samples.push(Sample {
            id,
            source,
            format,
            bytes,
            planned_us: micros(deadline),
            copied_us: micros(copied),
            read_us: micros(read),
            applied_us: micros(applied),
        });
    }
    sleep(Duration::from_millis(500)).await;
    anyhow::ensure!(
        events.try_recv().is_err(),
        "duplicate copy or apply after final sample"
    );
    anyhow::ensure!(
        tasks.try_join_next().is_none(),
        "a broker or server exited during the benchmark"
    );
    let block = Block {
        wake,
        stagger_ms,
        duration_us: micros(Instant::now()),
        exchange_rpcs: traffic.exchanges.load(Ordering::Relaxed) - initial_exchanges,
        ready_rpcs: traffic.ready_calls.load(Ordering::Relaxed) - initial_readiness,
        samples,
    };
    tasks.shutdown().await;
    Ok(block)
}

async fn with_pair<T>(run: impl std::ops::AsyncFnOnce(&[Node; 2]) -> Result<T>) -> Result<T> {
    let scratch = Scratch::new()?;
    let mut nodes = [
        Node::new(&scratch.0.join("a")).await?,
        Node::new(&scratch.0.join("b")).await?,
    ];
    nodes[0].trust(&nodes[1]).await?;
    nodes[1].trust(&nodes[0]).await?;
    for node in &mut nodes {
        network::start(
            node.runtime.state.clone(),
            vec![node.listener.take().unwrap()],
        );
    }
    let outcome = async {
        timeout(Duration::from_secs(10), async {
            loop {
                if nodes[0].connected_to(&nodes[1]).await && nodes[1].connected_to(&nodes[0]).await
                {
                    break;
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .context("establish benchmark peers over loopback TLS")?;
        run(&nodes).await
    }
    .await;
    for node in &nodes {
        shutdown_runtime(&node.runtime).await;
    }
    outcome
}

fn percentiles(mut samples: Vec<u64>) -> serde_json::Value {
    samples.sort_unstable();
    let rank = |p: usize| samples[(samples.len() * p).div_ceil(100) - 1];
    serde_json::json!({"n": samples.len(), "p50_us": rank(50), "p95_us": rank(95), "max_us": samples.last()})
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "uses a verified interactive Windows named pipe and two isolated loopback peers"]
async fn clipboard_toggle_named_pipe_privacy() -> Result<()> {
    with_pair(async |nodes| {
        let mut tasks = JoinSet::new();
        let (tx, mut events) = mpsc::unbounded_channel();
        let source = Clipboard::new(0, tx.clone());
        let traffic = Arc::new(Traffic::default());
        let mut control = nodes[0]
            .start_broker(&mut tasks, source.clone(), true, traffic.clone())
            .await?;
        nodes[1]
            .start_broker(&mut tasks, Clipboard::new(1, tx), true, Arc::default())
            .await?;

        let feature = |enabled| FeatureSetRequest {
            name: "share_clipboard".into(),
            enabled,
        };
        anyhow::ensure!(
            control.set_feature(feature(false)).await?.into_inner().ok,
            "disable rejected"
        );
        source.copy(0, ClipboardPayload::Text("copied while off".into()));
        let checks = traffic.ready_calls.load(Ordering::Relaxed);
        anyhow::ensure!(
            timeout(CLIPBOARD_BROKER_POLL * 3, events.recv())
                .await
                .is_err(),
            "observed a local content read or a remote write after disabling sharing"
        );
        anyhow::ensure!(
            traffic.ready_calls.load(Ordering::Relaxed) > checks,
            "disabled worker did not check policy"
        );

        let exchanges = traffic.exchanges.load(Ordering::Relaxed);
        anyhow::ensure!(
            control.set_feature(feature(true)).await?.into_inner().ok,
            "enable rejected"
        );
        timeout(Duration::from_secs(3), async {
            while traffic.exchanges.load(Ordering::Relaxed) == exchanges {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .context("first enabled exchange after rebasing the sequence")?;
        let fresh = ClipboardPayload::Text("copied after enabling".into());
        source.copy(1, fresh.clone());
        observe_copy(&mut events, 1, 0, &fresh).await?;
        anyhow::ensure!(
            timeout(CLIPBOARD_BROKER_POLL * 2, events.recv())
                .await
                .is_err(),
            "unexpected extra read or delivery"
        );
        tasks.shutdown().await;
        Ok(())
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "paired loopback Windows benchmark using two real named pipes and in-memory clipboards"]
async fn clipboard_wake_named_pipe_benchmark() -> Result<()> {
    let payloads = workload()?;
    let mut blocks = Vec::new();
    for (wake, phase) in [(false, 43), (true, 43), (true, 131), (false, 131)] {
        blocks.push(with_pair(async |nodes| measure(nodes, &payloads, wake, phase).await).await?);
    }
    let mut summaries = Vec::new();
    for wake in [false, true] {
        for format in ["text", "png"] {
            let samples = || {
                blocks
                    .iter()
                    .filter(|b| b.wake == wake)
                    .flat_map(|b| &b.samples)
                    .filter(|s| s.format == format)
            };
            summaries.push(serde_json::json!({
                "wake": wake, "format": format,
                "copy_to_apply": percentiles(samples().map(|s| s.applied_us - s.copied_us).collect()),
                "copy_to_read": percentiles(samples().map(|s| s.read_us - s.copied_us).collect()),
            }));
        }
    }
    println!(
        "CLIPBOARD_BROKER_SUMMARY {}",
        serde_json::to_string(&summaries)?
    );
    if let Some(path) = std::env::var_os("BOUNDLESS_CLIPBOARD_BENCH_REPORT") {
        let report = serde_json::json!({
            "schema_version": 1, "clock": "block-local monotonic microseconds",
            "path": "synthetic copy and notification, production tray and verified named pipe, paired loopback TLS, production receiver broker, synthetic guarded clipboard write",
            "debug_assertions": cfg!(debug_assertions), "summaries": summaries, "blocks": blocks,
        });
        std::fs::write(path, serde_json::to_vec_pretty(&report)?)?;
    }
    Ok(())
}
