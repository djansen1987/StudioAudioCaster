use crate::opus::OpusStreamEncoder;
use crate::protocol::{
    VBAN_FRAMES_PER_PACKET, VbanPacketConfig, encode_vban_packet, pcm24_bytes, wave_header,
};
use crate::{AudioConsumer, AudioFrame, HostMetadata, TransportStats, host_metadata};
use axum::Router;
use axum::body::Body;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::{HeaderName, HeaderValue, StatusCode, header};
use axum::response::Response;
use axum::routing::get;
use bytes::Bytes;
use flacenc::bitsink::ByteSink;
use flacenc::component::{BitRepr, Stream, StreamInfo};
use flacenc::config::Encoder;
use flacenc::error::Verify;
use flacenc::source::{Fill, FrameBuf};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::convert::Infallible;
use std::fs::{self, OpenOptions};
use std::io;
use std::io::Write;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::net::{TcpListener as TokioTcpListener, UdpSocket};
use tokio::sync::{broadcast, mpsc as async_mpsc};

const AUDIO_BLOCK_FRAMES: usize = 128;
const BROADCAST_CAPACITY: usize = 128;
const FLAC_BROADCAST_CAPACITY: usize = 16;
const FLAC_BLOCK_FRAMES: usize = 1152;
const SLEEP_MILLIS: u64 = 1;
const LOG_MAX_BYTES: u64 = 512 * 1024;

#[derive(Clone, Debug)]
struct RuntimeLogger {
    sender: mpsc::SyncSender<String>,
}

impl RuntimeLogger {
    fn shared() -> Self {
        static LOGGER: OnceLock<RuntimeLogger> = OnceLock::new();
        LOGGER.get_or_init(Self::start).clone()
    }

    fn start() -> Self {
        let (sender, receiver) = mpsc::sync_channel(256);
        if let Err(error) = std::thread::Builder::new()
            .name("studio-audio-log".into())
            .spawn(move || write_runtime_logs(receiver))
        {
            eprintln!("Failed to start StudioAudioCaster logger: {error}");
        }
        Self { sender }
    }

    fn log(&self, message: impl Into<String>) {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let _ = self
            .sender
            .try_send(format!("{timestamp} {message}\n", message = message.into()));
    }
}

fn write_runtime_logs(receiver: mpsc::Receiver<String>) {
    let path = runtime_log_path();
    let old_path = path.with_extension("log.1");
    let Some(root) = path.parent() else {
        return;
    };
    if fs::create_dir_all(root).is_err() {
        return;
    }

    while let Ok(message) = receiver.recv() {
        if fs::metadata(&path)
            .map(|metadata| metadata.len() >= LOG_MAX_BYTES)
            .unwrap_or(false)
        {
            let _ = fs::remove_file(&old_path);
            let _ = fs::rename(&path, &old_path);
        }
        let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) else {
            continue;
        };
        let _ = file.write_all(message.as_bytes());
    }
}

fn runtime_log_path() -> std::path::PathBuf {
    let root = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("StudioAudioCaster");
    root.join("studio-audio-caster.log")
}

#[derive(Clone, Debug)]
pub struct AudioRuntimeConfig {
    pub sample_rate: u32,
    pub http_port: u16,
    pub jitter_ms: u32,
    pub web_enabled: bool,
    pub vban: Option<VbanPacketConfig>,
}

enum RuntimeCommand {
    SetVban(Option<VbanPacketConfig>),
    SetHttpPort(u16),
}

#[derive(Clone)]
pub struct RuntimeControl {
    commands: mpsc::Sender<RuntimeCommand>,
    jitter_ms: Arc<AtomicU32>,
    jitter_revision: Arc<AtomicU64>,
}

impl RuntimeControl {
    pub fn set_vban(&self, config: Option<VbanPacketConfig>) -> Result<(), &'static str> {
        self.commands
            .send(RuntimeCommand::SetVban(config))
            .map_err(|_| "Audio runtime is not available")
    }

    pub fn set_http_port(&self, port: u16) -> Result<(), &'static str> {
        self.commands
            .send(RuntimeCommand::SetHttpPort(port))
            .map_err(|_| "Audio runtime is not available")
    }

    pub fn set_jitter_ms(&self, jitter_ms: u32) {
        self.jitter_ms.store(jitter_ms, Ordering::Relaxed);
        self.jitter_revision.fetch_add(1, Ordering::Relaxed);
    }
}

#[derive(Debug, Serialize)]
pub struct RuntimeStatusSnapshot {
    pub starting: bool,
    pub running: bool,
    pub server_url: Option<String>,
    pub sample_rate: u32,
    pub websocket_clients: u64,
    pub dropped_client_blocks: u64,
    pub frames_dropped: u64,
    pub frames_drained: u64,
    pub packets_sent: u64,
    pub last_error: Option<String>,
}

#[derive(Debug)]
pub struct RuntimeStatus {
    starting: AtomicBool,
    running: AtomicBool,
    server_address: RwLock<Option<SocketAddr>>,
    sample_rate: AtomicU64,
    websocket_clients: AtomicU64,
    dropped_client_blocks: AtomicU64,
    packets_sent: AtomicU64,
    last_error: RwLock<Option<String>>,
    stream_title: RwLock<String>,
    track_name: RwLock<String>,
    daw: RwLock<String>,
    project: RwLock<String>,
    manual_project: RwLock<String>,
    transport: Arc<TransportStats>,
    logger: RuntimeLogger,
}

impl RuntimeStatus {
    pub fn new(transport: Arc<TransportStats>) -> Arc<Self> {
        Arc::new(Self {
            starting: AtomicBool::new(false),
            running: AtomicBool::new(false),
            server_address: RwLock::new(None),
            sample_rate: AtomicU64::new(0),
            websocket_clients: AtomicU64::new(0),
            dropped_client_blocks: AtomicU64::new(0),
            packets_sent: AtomicU64::new(0),
            last_error: RwLock::new(None),
            stream_title: RwLock::new("Studio Audio Caster".into()),
            track_name: RwLock::new(String::new()),
            daw: RwLock::new("VST3 host".into()),
            project: RwLock::new(String::new()),
            manual_project: RwLock::new(String::new()),
            transport,
            logger: RuntimeLogger::shared(),
        })
    }

    pub fn set_error(&self, error: impl Into<String>) {
        let error = error.into();
        self.logger.log(format!("ERROR: {error}"));
        *self.last_error.write() = Some(error);
    }

    pub fn clear_error(&self) {
        *self.last_error.write() = None;
    }

    pub fn set_stream_title(&self, title: impl Into<String>) {
        let title = title.into();
        *self.stream_title.write() = if title.trim().is_empty() {
            "Studio Audio Caster".into()
        } else {
            title
        };
    }

    pub fn set_track_name(&self, track_name: impl Into<String>) {
        *self.track_name.write() = track_name.into();
    }

    pub fn set_manual_project(&self, project: impl Into<String>) {
        *self.manual_project.write() = project.into();
    }

    pub fn update_host_metadata(&self, metadata: HostMetadata) {
        *self.daw.write() = metadata.daw;
        *self.project.write() = metadata.project;
    }

    fn metadata(&self) -> (String, String) {
        let project = self.manual_project.read();
        (
            self.daw.read().clone(),
            if project.trim().is_empty() {
                self.project.read().clone()
            } else {
                project.clone()
            },
        )
    }

    fn log(&self, message: impl Into<String>) {
        self.logger.log(message);
    }

    pub fn snapshot(&self) -> RuntimeStatusSnapshot {
        RuntimeStatusSnapshot {
            starting: self.starting.load(Ordering::Acquire),
            running: self.running.load(Ordering::Acquire),
            server_url: self
                .server_address
                .read()
                .map(|address| format!("http://{}:{}", address.ip(), address.port())),
            sample_rate: self.sample_rate.load(Ordering::Relaxed) as u32,
            websocket_clients: self.websocket_clients.load(Ordering::Relaxed),
            dropped_client_blocks: self.dropped_client_blocks.load(Ordering::Relaxed),
            frames_dropped: self.transport.frames_dropped(),
            frames_drained: self.transport.frames_drained(),
            packets_sent: self.packets_sent.load(Ordering::Relaxed),
            last_error: self.last_error.read().clone(),
        }
    }

    pub fn log_path(&self) -> String {
        runtime_log_path().to_string_lossy().into_owned()
    }
}

pub struct AudioRuntime {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    status: Arc<RuntimeStatus>,
    control: RuntimeControl,
    done_receiver: mpsc::Receiver<()>,
}

impl AudioRuntime {
    pub fn start(
        consumer: AudioConsumer,
        config: AudioRuntimeConfig,
        status: Arc<RuntimeStatus>,
    ) -> io::Result<Self> {
        status
            .sample_rate
            .store(u64::from(config.sample_rate), Ordering::Relaxed);
        status.starting.store(true, Ordering::Release);
        status.log(format!(
            "Starting runtime: sample_rate={} http_port={} web={} vban={}",
            config.sample_rate,
            config.http_port,
            config.web_enabled,
            config.vban.is_some()
        ));
        *status.server_address.write() = None;

        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        let thread_status = status.clone();
        let (command_sender, command_receiver) = mpsc::channel();
        let jitter_ms = Arc::new(AtomicU32::new(config.jitter_ms));
        let jitter_revision = Arc::new(AtomicU64::new(0));
        let control = RuntimeControl {
            commands: command_sender,
            jitter_ms: jitter_ms.clone(),
            jitter_revision: jitter_revision.clone(),
        };
        let (done_sender, done_receiver) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("studio-audio-runtime".into())
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build();
                let Ok(runtime) = runtime else {
                    thread_status.set_error("Failed to create the Tokio runtime");
                    thread_status.starting.store(false, Ordering::Release);
                    let _ = done_sender.send(());
                    return;
                };
                runtime.block_on(run_runtime(
                    consumer,
                    config,
                    thread_stop,
                    thread_status,
                    command_receiver,
                    jitter_ms,
                    jitter_revision,
                ));
                let _ = done_sender.send(());
            })
            .map_err(|error| {
                status.starting.store(false, Ordering::Release);
                status.set_error(format!("Failed to start audio runtime thread: {error}"));
                error
            })?;

        Ok(Self {
            stop,
            thread: Some(thread),
            status,
            control,
            done_receiver,
        })
    }

    pub fn status(&self) -> &Arc<RuntimeStatus> {
        &self.status
    }

    pub fn control(&self) -> RuntimeControl {
        self.control.clone()
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.status.starting.store(false, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            if self
                .done_receiver
                .recv_timeout(Duration::from_millis(250))
                .is_ok()
            {
                if thread.join().is_err() {
                    self.status.set_error("The audio runtime thread panicked");
                }
            } else {
                self.status
                    .log("Runtime stop timed out; detached worker will finish in the background");
            }
        }
        self.status.running.store(false, Ordering::Release);
        *self.status.server_address.write() = None;
    }
}

impl Drop for AudioRuntime {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Clone)]
struct AudioBlock {
    sequence: u64,
    frames: Arc<[AudioFrame]>,
}

#[derive(Clone)]
struct EncodedBlock {
    bytes: Arc<[u8]>,
}

#[derive(Clone)]
struct AppState {
    sample_rate: u32,
    jitter_ms: Arc<AtomicU32>,
    jitter_revision: Arc<AtomicU64>,
    pcm: broadcast::Sender<AudioBlock>,
    flac: broadcast::Sender<EncodedBlock>,
    flac_header: Arc<[u8]>,
    status: Arc<RuntimeStatus>,
}

async fn run_runtime(
    mut consumer: AudioConsumer,
    config: AudioRuntimeConfig,
    stop: Arc<AtomicBool>,
    status: Arc<RuntimeStatus>,
    command_receiver: mpsc::Receiver<RuntimeCommand>,
    jitter_ms: Arc<AtomicU32>,
    jitter_revision: Arc<AtomicU64>,
) {
    let (pcm_sender, _pcm_receiver) = broadcast::channel(BROADCAST_CAPACITY);
    let (flac_sender, _flac_receiver) = broadcast::channel(FLAC_BROADCAST_CAPACITY);
    let flac_header = if config.web_enabled {
        match encode_flac_header(config.sample_rate) {
            Ok(header) => header,
            Err(error) => {
                status.set_error(format!("FLAC initialization failed: {error}"));
                status.running.store(false, Ordering::Release);
                return;
            }
        }
    } else {
        Vec::new()
    };

    let app_state = AppState {
        sample_rate: config.sample_rate,
        jitter_ms,
        jitter_revision,
        pcm: pcm_sender.clone(),
        flac: flac_sender.clone(),
        flac_header: flac_header.into(),
        status: status.clone(),
    };

    let flac_task = if config.web_enabled {
        let flac_stop = stop.clone();
        let flac_status = status.clone();
        let flac_receiver = pcm_sender.subscribe();
        Some(tokio::task::spawn_blocking(move || {
            run_flac_encoder(
                flac_receiver,
                flac_sender,
                config.sample_rate,
                flac_stop,
                flac_status,
            );
        }))
    } else {
        None
    };
    let mut detected_host = host_metadata();
    status.update_host_metadata(detected_host.clone());

    let mut vban_task = None;
    if let Some(vban_config) = config.vban.clone() {
        let vban_receiver = pcm_sender.subscribe();
        let vban_stop = stop.clone();
        let vban_status = status.clone();
        vban_task = Some(tokio::spawn(run_vban_sender(
            vban_receiver,
            config.sample_rate,
            vban_config,
            vban_stop,
            vban_status,
        )));
    }

    let mut server_task = if config.web_enabled {
        let mut listener = None;
        for attempt in 0..20 {
            match TokioTcpListener::bind(("0.0.0.0", config.http_port)).await {
                Ok(bound) => {
                    *status.server_address.write() = bound.local_addr().ok();
                    listener = Some(bound);
                    break;
                }
                Err(error) if error.kind() == io::ErrorKind::AddrInUse && attempt < 19 => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(error) => {
                    status.set_error(format!(
                        "HTTP server could not bind port {}: {error}",
                        config.http_port
                    ));
                    break;
                }
            }
        }
        listener.map(|listener| tokio::spawn(serve(listener, app_state.clone())))
    } else {
        None
    };

    status.running.store(true, Ordering::Release);
    status.starting.store(false, Ordering::Release);
    status.log("Runtime is ready");
    let mut available = Vec::with_capacity(AUDIO_BLOCK_FRAMES * 4);
    let mut sequence = 0;
    let mut last_diagnostics = Instant::now();
    let mut last_input_drops = status.transport.frames_dropped();
    let mut last_client_drops = status.dropped_client_blocks.load(Ordering::Relaxed);
    while !stop.load(Ordering::Acquire) {
        while let Ok(command) = command_receiver.try_recv() {
            match command {
                RuntimeCommand::SetVban(new_config) => {
                    status.log(if new_config.is_some() {
                        "VBAN reconfiguration requested: enabled"
                    } else {
                        "VBAN reconfiguration requested: disabled"
                    });
                    if let Some(task) = vban_task.take() {
                        task.abort();
                    }
                    if let Some(vban_config) = new_config {
                        let receiver = pcm_sender.subscribe();
                        let vban_stop = stop.clone();
                        let vban_status = status.clone();
                        vban_task = Some(tokio::spawn(run_vban_sender(
                            receiver,
                            config.sample_rate,
                            vban_config,
                            vban_stop,
                            vban_status,
                        )));
                    }
                }
                RuntimeCommand::SetHttpPort(port) => {
                    match TokioTcpListener::bind(("0.0.0.0", port)).await {
                        Ok(listener) => {
                            if let Some(task) = server_task.take() {
                                task.abort();
                            }
                            *status.server_address.write() = listener.local_addr().ok();
                            server_task = Some(tokio::spawn(serve(listener, app_state.clone())));
                            status.clear_error();
                            status.log(format!("HTTP server rebound to port {port}"));
                        }
                        Err(error) => status
                            .set_error(format!("Could not change HTTP port to {port}: {error}")),
                    }
                }
            }
        }

        available.clear();
        consumer.drain_into(&mut available);

        for frames in available.chunks(AUDIO_BLOCK_FRAMES) {
            let block = AudioBlock {
                sequence,
                frames: frames.into(),
            };
            sequence = sequence.wrapping_add(1);
            let _ = pcm_sender.send(block);
        }

        if last_diagnostics.elapsed() >= Duration::from_secs(5) {
            let refreshed_host = host_metadata();
            if refreshed_host != detected_host {
                status.update_host_metadata(refreshed_host.clone());
                detected_host = refreshed_host;
            }
            let input_drops = status.transport.frames_dropped();
            let client_drops = status.dropped_client_blocks.load(Ordering::Relaxed);
            if input_drops != last_input_drops || client_drops != last_client_drops {
                status.log(format!(
                    "Audio diagnostics: input_drops={} (+{}) client_drops={} (+{}) websocket_clients={}",
                    input_drops,
                    input_drops.saturating_sub(last_input_drops),
                    client_drops,
                    client_drops.saturating_sub(last_client_drops),
                    status.websocket_clients.load(Ordering::Relaxed)
                ));
                last_input_drops = input_drops;
                last_client_drops = client_drops;
            }
            last_diagnostics = Instant::now();
        }

        tokio::time::sleep(Duration::from_millis(SLEEP_MILLIS)).await;
    }

    if let Some(task) = server_task {
        task.abort();
    }
    if let Some(task) = vban_task {
        task.abort();
    }
    if let Some(task) = flac_task {
        task.abort();
    }
    status.running.store(false, Ordering::Release);
    status.starting.store(false, Ordering::Release);
    status.log("Runtime stopped");
}

fn encode_flac_header(sample_rate: u32) -> Result<Vec<u8>, String> {
    let mut stream = Stream::new(sample_rate as usize, 2, 24).map_err(|error| error.to_string())?;
    stream
        .stream_info_mut()
        .set_block_sizes(FLAC_BLOCK_FRAMES, FLAC_BLOCK_FRAMES)
        .map_err(|error| error.to_string())?;
    let mut sink = ByteSink::new();
    stream.write(&mut sink).map_err(|error| error.to_string())?;
    Ok(sink.as_slice().to_vec())
}

fn run_flac_encoder(
    mut receiver: broadcast::Receiver<AudioBlock>,
    sender: broadcast::Sender<EncodedBlock>,
    sample_rate: u32,
    stop: Arc<AtomicBool>,
    status: Arc<RuntimeStatus>,
) {
    let encoder = Encoder::default();
    let Ok(encoder) = encoder.into_verified() else {
        status.set_error("The FLAC encoder configuration is invalid");
        return;
    };
    let stream_info = match StreamInfo::new(sample_rate as usize, 2, 24) {
        Ok(stream_info) => stream_info,
        Err(error) => {
            status.set_error(format!("FLAC stream metadata failed: {error}"));
            return;
        }
    };
    let mut frame_buffer = match FrameBuf::with_size(2, FLAC_BLOCK_FRAMES) {
        Ok(frame_buffer) => frame_buffer,
        Err(error) => {
            status.set_error(format!("FLAC frame allocation failed: {error}"));
            return;
        }
    };
    let mut samples = Vec::with_capacity(FLAC_BLOCK_FRAMES * 2);
    let mut frame_number = 0;

    while !stop.load(Ordering::Acquire) {
        let block = match receiver.try_recv() {
            Ok(block) => block,
            Err(broadcast::error::TryRecvError::Lagged(skipped)) => {
                status
                    .dropped_client_blocks
                    .fetch_add(skipped, Ordering::Relaxed);
                continue;
            }
            Err(broadcast::error::TryRecvError::Empty) => {
                std::thread::sleep(Duration::from_millis(SLEEP_MILLIS));
                continue;
            }
            Err(broadcast::error::TryRecvError::Closed) => break,
        };
        for frame in block.frames.iter() {
            for sample in frame.channels {
                samples.push((sample.clamp(-1.0, 1.0) * 8_388_607.0).round() as i32);
            }
        }

        while samples.len() >= FLAC_BLOCK_FRAMES * 2 {
            if let Err(error) = frame_buffer.fill_interleaved(&samples[..FLAC_BLOCK_FRAMES * 2]) {
                status.set_error(format!("FLAC frame input failed: {error}"));
                return;
            }
            let frame = match flacenc::encode_fixed_size_frame(
                &encoder,
                &frame_buffer,
                frame_number,
                &stream_info,
            ) {
                Ok(frame) => frame,
                Err(error) => {
                    status.set_error(format!("FLAC encoding failed: {error}"));
                    return;
                }
            };
            let mut sink = ByteSink::new();
            if let Err(error) = frame.write(&mut sink) {
                status.set_error(format!("FLAC frame output failed: {error}"));
                return;
            }
            let _ = sender.send(EncodedBlock {
                bytes: sink.as_slice().to_vec().into(),
            });
            frame_number = (frame_number + 1) & 0x7fff_ffff;
            samples.drain(..FLAC_BLOCK_FRAMES * 2);
        }
    }
}

async fn run_vban_sender(
    mut receiver: broadcast::Receiver<AudioBlock>,
    sample_rate: u32,
    config: VbanPacketConfig,
    stop: Arc<AtomicBool>,
    status: Arc<RuntimeStatus>,
) {
    let socket = match UdpSocket::bind(("0.0.0.0", 0)).await {
        Ok(socket) => socket,
        Err(error) => {
            status.set_error(format!("VBAN UDP initialization failed: {error}"));
            return;
        }
    };
    let destination = (config.destination, config.port);
    let mut pending = Vec::with_capacity(VBAN_FRAMES_PER_PACKET);
    let mut frame_counter = 0u32;

    while !stop.load(Ordering::Acquire) {
        let block = match receiver.recv().await {
            Ok(block) => block,
            Err(broadcast::error::RecvError::Lagged(skipped)) => {
                status
                    .dropped_client_blocks
                    .fetch_add(skipped, Ordering::Relaxed);
                continue;
            }
            Err(broadcast::error::RecvError::Closed) => break,
        };
        pending.extend_from_slice(&block.frames);

        while pending.len() >= VBAN_FRAMES_PER_PACKET {
            let packet_frames: Vec<_> = pending.drain(..VBAN_FRAMES_PER_PACKET).collect();
            let packet = match encode_vban_packet(
                &packet_frames,
                sample_rate,
                &config.stream_name,
                frame_counter,
            ) {
                Ok(packet) => packet,
                Err(error) => {
                    status.set_error(format!("VBAN packet encoding failed: {error}"));
                    return;
                }
            };
            match socket.send_to(&packet, destination).await {
                Ok(_) => {
                    status.packets_sent.fetch_add(1, Ordering::Relaxed);
                    frame_counter = frame_counter.wrapping_add(1);
                }
                Err(error) => {
                    status.set_error(format!("VBAN send failed: {error}"));
                }
            }
        }
    }
}

async fn serve(listener: TokioTcpListener, state: AppState) -> io::Result<()> {
    let app = Router::new()
        .route("/", get(index))
        .route("/player.js", get(player_js))
        .route("/audio-worklet.js", get(audio_worklet_js))
        .route("/analysis.js", get(analysis_js))
        .route("/logo.svg", get(logo_svg))
        .route("/favicon.svg", get(favicon_svg))
        .route("/manifest.webmanifest", get(manifest))
        .route("/service-worker.js", get(service_worker))
        .route("/info", get(info))
        .route("/health", get(health))
        .route("/ws", get(websocket))
        .route("/stream.wav", get(stream_wav))
        .route("/stream.flac", get(stream_flac))
        .route("/stream.opus", get(stream_opus))
        .with_state(state);

    axum::serve(listener, app).await
}

async fn index() -> Response {
    static_response(
        include_str!("../assets/index.html"),
        "text/html; charset=utf-8",
    )
}

async fn player_js() -> Response {
    static_response(
        include_str!("../assets/player.js"),
        "text/javascript; charset=utf-8",
    )
}

async fn audio_worklet_js() -> Response {
    static_response(
        include_str!("../assets/audio-worklet.js"),
        "text/javascript; charset=utf-8",
    )
}

async fn analysis_js() -> Response {
    static_response(
        include_str!("../assets/analysis.js"),
        "text/javascript; charset=utf-8",
    )
}

async fn logo_svg() -> Response {
    static_response(
        include_str!("../assets/logo.svg"),
        "image/svg+xml; charset=utf-8",
    )
}

async fn favicon_svg() -> Response {
    static_response(
        include_str!("../assets/favicon.svg"),
        "image/svg+xml; charset=utf-8",
    )
}

async fn manifest() -> Response {
    static_response(
        include_str!("../assets/manifest.webmanifest"),
        "application/manifest+json; charset=utf-8",
    )
}

async fn service_worker() -> Response {
    static_response(
        include_str!("../assets/service-worker.js"),
        "text/javascript; charset=utf-8",
    )
}

fn static_response(body: &'static str, content_type: &'static str) -> Response {
    Response::builder()
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CACHE_CONTROL, "no-cache")
        .body(Body::from(body))
        .expect("static responses have constant valid headers")
}

async fn info(State(state): State<AppState>) -> axum::Json<RuntimeInfo> {
    axum::Json(RuntimeInfo {
        sample_rate: state.sample_rate,
        web_player: true,
        jitter_ms: state.jitter_ms.load(Ordering::Relaxed),
        jitter_revision: state.jitter_revision.load(Ordering::Relaxed),
        stream_title: state.status.stream_title.read().clone(),
        track_name: state.status.track_name.read().clone(),
        daw: state.status.metadata().0,
        project: state.status.metadata().1,
    })
}

async fn health(State(state): State<AppState>) -> axum::Json<RuntimeStatusSnapshot> {
    axum::Json(state.status.snapshot())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RuntimeInfo {
    sample_rate: u32,
    web_player: bool,
    jitter_ms: u32,
    jitter_revision: u64,
    stream_title: String,
    track_name: String,
    daw: String,
    project: String,
}

async fn websocket(ws: WebSocketUpgrade, State(state): State<AppState>) -> Response {
    ws.on_upgrade(move |socket| send_websocket(socket, state))
}

async fn send_websocket(mut socket: WebSocket, state: AppState) {
    state
        .status
        .websocket_clients
        .fetch_add(1, Ordering::AcqRel);
    let mut receiver = state.pcm.subscribe();
    let mut sent_metadata = String::new();
    let mut next_metadata = Instant::now();
    while let Ok(block) = next_audio_block(&mut receiver, &state.status).await {
        if Instant::now() >= next_metadata {
            let (daw, project) = state.status.metadata();
            let metadata = serde_json::json!({
                "type": "metadata",
                "daw": daw,
                "project": project,
                "jitterMs": state.jitter_ms.load(Ordering::Relaxed),
                "jitterRevision": state.jitter_revision.load(Ordering::Relaxed)
            })
            .to_string();
            if metadata != sent_metadata
                && socket
                    .send(Message::Text(metadata.clone().into()))
                    .await
                    .is_ok()
            {
                sent_metadata = metadata;
            }
            next_metadata = Instant::now() + Duration::from_secs(2);
        }
        let packet = encode_websocket_packet(state.sample_rate, &block);
        if socket.send(Message::Binary(packet.into())).await.is_err() {
            break;
        }
    }
    state
        .status
        .websocket_clients
        .fetch_sub(1, Ordering::AcqRel);
}

fn encode_websocket_packet(sample_rate: u32, block: &AudioBlock) -> Vec<u8> {
    let mut packet = Vec::with_capacity(20 + block.frames.len() * 8);
    packet.extend_from_slice(b"SAC1");
    packet.extend_from_slice(&sample_rate.to_le_bytes());
    packet.extend_from_slice(&block.sequence.to_le_bytes());
    packet.extend_from_slice(&(block.frames.len() as u32).to_le_bytes());
    for frame in block.frames.iter() {
        for sample in frame.channels {
            packet.extend_from_slice(&sample.to_le_bytes());
        }
    }
    packet
}

async fn next_audio_block(
    receiver: &mut broadcast::Receiver<AudioBlock>,
    status: &RuntimeStatus,
) -> Result<AudioBlock, ()> {
    loop {
        match receiver.recv().await {
            Ok(block) => return Ok(block),
            Err(broadcast::error::RecvError::Lagged(skipped)) => {
                status
                    .dropped_client_blocks
                    .fetch_add(skipped, Ordering::Relaxed);
            }
            Err(broadcast::error::RecvError::Closed) => return Err(()),
        }
    }
}

async fn stream_wav(State(state): State<AppState>) -> Response {
    let header = wave_header(state.sample_rate);
    let mut receiver = state.pcm.subscribe();
    let icy_name = icy_name_from_status(&state.status);
    let stream = async_stream::stream! {
        yield Ok::<Bytes, Infallible>(Bytes::copy_from_slice(&header));
        while let Ok(block) = next_audio_block(&mut receiver, &state.status).await {
            yield Ok::<Bytes, Infallible>(pcm24_bytes(&block.frames).into());
        }
    };
    streaming_response("audio/wav", Body::from_stream(stream), icy_name)
}

async fn stream_flac(State(state): State<AppState>) -> Response {
    let mut receiver = state.flac.subscribe();
    let header = state.flac_header.clone();
    let icy_name = icy_name_from_status(&state.status);
    let stream = async_stream::stream! {
        yield Ok::<Bytes, Infallible>(Bytes::copy_from_slice(&header));
        loop {
            match receiver.recv().await {
                Ok(block) => yield Ok::<Bytes, Infallible>(Bytes::copy_from_slice(&block.bytes)),
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    state
                        .status
                        .dropped_client_blocks
                        .fetch_add(skipped, Ordering::Relaxed);
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    };
    streaming_response("audio/flac", Body::from_stream(stream), icy_name)
}

#[derive(Deserialize, Default)]
struct OpusQuery {
    bitrate: Option<u32>,
}

async fn stream_opus(Query(query): Query<OpusQuery>, State(state): State<AppState>) -> Response {
    let bitrate = query.bitrate.unwrap_or(128_000).clamp(64_000, 320_000);
    state
        .status
        .log(format!("Opus stream connected: bitrate={bitrate}"));
    let mut encoder = match OpusStreamEncoder::new(state.sample_rate, bitrate) {
        Ok(encoder) => encoder,
        Err(error) => {
            state
                .status
                .set_error(format!("Opus encoder initialization failed: {error}"));
            return Response::builder()
                .status(StatusCode::SERVICE_UNAVAILABLE)
                .body(Body::from("Opus encoder is unavailable"))
                .expect("constant error response is valid");
        }
    };
    let headers = match encoder.headers() {
        Ok(headers) => headers,
        Err(error) => {
            state
                .status
                .set_error(format!("Opus header generation failed: {error}"));
            return Response::builder()
                .status(StatusCode::SERVICE_UNAVAILABLE)
                .body(Body::from("Opus stream header failed"))
                .expect("constant error response is valid");
        }
    };

    let receiver = state.pcm.subscribe();
    let (sender, mut output) = async_mpsc::channel(8);
    let status = state.status.clone();
    tokio::task::spawn_blocking(move || {
        for header in headers {
            if sender.blocking_send(header).is_err() {
                return;
            }
        }
        let mut receiver = receiver;
        let mut frames_received = 0usize;
        let mut pages_sent = 0usize;
        while let Ok(page) = receiver.blocking_recv() {
            frames_received += page.frames.len();
            encoder.push(&page.frames);
            match encoder.next_page() {
                Ok(Some(bytes)) => {
                    if sender.blocking_send(bytes).is_err() {
                        break;
                    }
                    pages_sent += 1;
                    if pages_sent == 1 {
                        status.log(format!(
                            "Opus first audio page sent after {frames_received} input frames"
                        ));
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    status.set_error(format!("Opus encoding failed: {error}"));
                    break;
                }
            }
            while let Ok(page) = receiver.try_recv() {
                frames_received += page.frames.len();
                encoder.push(&page.frames);
            }
            while let Ok(Some(bytes)) = encoder.next_page() {
                if sender.blocking_send(bytes).is_err() {
                    return;
                }
                pages_sent += 1;
                if pages_sent == 1 {
                    status.log(format!(
                        "Opus first audio page sent after {frames_received} input frames"
                    ));
                }
            }
        }
        status.log(format!(
            "Opus stream disconnected: frames_received={frames_received} pages_sent={pages_sent}"
        ));
    });

    let stream = async_stream::stream! {
        while let Some(page) = output.recv().await {
            yield Ok::<Bytes, Infallible>(Bytes::from(page));
        }
    };
    streaming_response(
        "audio/ogg; codecs=opus",
        Body::from_stream(stream),
        icy_name_from_status(&state.status),
    )
}

fn streaming_response(content_type: &'static str, body: Body, icy_name: String) -> Response {
    let mut response = Response::new(body);
    *response.status_mut() = StatusCode::OK;
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-store, no-transform"),
    );
    response.headers_mut().insert(
        HeaderName::from_static("x-accel-buffering"),
        HeaderValue::from_static("no"),
    );
    if let Ok(value) = HeaderValue::from_str(&header_safe_text(&icy_name)) {
        response
            .headers_mut()
            .insert(HeaderName::from_static("icy-name"), value);
    }
    response
}

fn icy_name_from_status(status: &RuntimeStatus) -> String {
    let (daw, project) = status.metadata();
    if project.trim().is_empty() {
        daw
    } else {
        format!("{daw} - {project}")
    }
}

fn header_safe_text(value: &str) -> String {
    value
        .chars()
        .map(|character| if character.is_ascii() { character } else { '_' })
        .take(256)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Read, Write};
    use std::net::{Ipv4Addr, TcpListener, TcpStream, UdpSocket};
    use std::time::Instant;

    fn encode_test_flac() -> Vec<u8> {
        let header = encode_flac_header(48_000).unwrap();
        let config = Encoder::default().into_verified().unwrap();
        let stream_info = StreamInfo::new(48_000, 2, 24).unwrap();
        let mut frame_buffer = FrameBuf::with_size(2, FLAC_BLOCK_FRAMES).unwrap();
        let samples: Vec<i32> = (0..FLAC_BLOCK_FRAMES)
            .flat_map(|sample| {
                let value = (((sample % 1024) as i64) * 2048 - 1_048_576) as i32;
                [value, -value]
            })
            .collect();
        frame_buffer.fill_interleaved(&samples).unwrap();
        let frame =
            flacenc::encode_fixed_size_frame(&config, &frame_buffer, 0, &stream_info).unwrap();
        let mut sink = ByteSink::new();
        frame.write(&mut sink).unwrap();

        [header.as_slice(), sink.as_slice()].concat()
    }

    #[test]
    fn generated_flac_is_valid_and_decodable() {
        let encoded = encode_test_flac();
        assert!(encoded.starts_with(b"fLaC"));

        let mut reader = claxon::FlacReader::new(Cursor::new(encoded)).unwrap();
        assert_eq!(reader.streaminfo().sample_rate, 48_000);
        assert_eq!(reader.streaminfo().channels, 2);
        assert_eq!(reader.streaminfo().bits_per_sample, 24);
        assert!(reader.samples().next().unwrap().is_ok());
    }

    #[test]
    fn websocket_packet_has_a_twenty_byte_header() {
        let block = AudioBlock {
            sequence: 7,
            frames: Arc::from([AudioFrame {
                channels: [0.25, -0.5],
            }]),
        };
        let packet = encode_websocket_packet(96_000, &block);

        assert_eq!(&packet[..4], b"SAC1");
        assert_eq!(&packet[4..8], &96_000u32.to_le_bytes());
        assert_eq!(&packet[8..16], &7u64.to_le_bytes());
        assert_eq!(&packet[16..20], &1u32.to_le_bytes());
        assert_eq!(packet.len(), 28);
    }

    #[test]
    fn local_http_server_reports_runtime_and_streams_wav_header() {
        let stats = TransportStats::shared();
        let (mut producer, consumer) = crate::audio_transport(4096, stats.clone());
        let status = RuntimeStatus::new(stats);
        let mut runtime = AudioRuntime::start(
            consumer,
            AudioRuntimeConfig {
                sample_rate: 48_000,
                http_port: 0,
                jitter_ms: 60,
                web_enabled: true,
                vban: None,
            },
            status.clone(),
        )
        .unwrap();
        runtime.control().set_jitter_ms(120);

        let deadline = Instant::now() + Duration::from_secs(3);
        let port = loop {
            let snapshot = status.snapshot();
            if snapshot.running
                && let Some(url) = snapshot.server_url
            {
                break url.rsplit(':').next().unwrap().parse::<u16>().unwrap();
            }
            assert!(
                Instant::now() < deadline,
                "runtime did not start: {snapshot:?}"
            );
            std::thread::sleep(Duration::from_millis(5));
        };

        let mut info = TcpStream::connect(("127.0.0.1", port)).unwrap();
        info.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        info.write_all(b"GET /info HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .unwrap();
        let mut response = String::new();
        info.read_to_string(&mut response).unwrap();
        assert!(response.contains("HTTP/1.1 200 OK"));
        assert!(response.contains("\"sampleRate\":48000"));
        assert!(response.contains("\"jitterMs\":120"));
        assert!(response.contains("\"daw\""));
        assert!(response.contains("\"project\""));

        let replacement_listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let replacement_port = replacement_listener.local_addr().unwrap().port();
        drop(replacement_listener);
        runtime.control().set_http_port(replacement_port).unwrap();

        let rebind_deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if status
                .snapshot()
                .server_url
                .and_then(|url| url.rsplit(':').next()?.parse::<u16>().ok())
                == Some(replacement_port)
            {
                break;
            }
            assert!(
                Instant::now() < rebind_deadline,
                "runtime did not rebind HTTP listener"
            );
            std::thread::sleep(Duration::from_millis(5));
        }

        let mut rebind_info = TcpStream::connect(("127.0.0.1", replacement_port)).unwrap();
        rebind_info
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        rebind_info
            .write_all(b"GET /info HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .unwrap();
        let mut rebind_response = String::new();
        rebind_info.read_to_string(&mut rebind_response).unwrap();
        assert!(rebind_response.contains("HTTP/1.1 200 OK"));

        let mut wav = TcpStream::connect(("127.0.0.1", replacement_port)).unwrap();
        wav.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        wav.write_all(b"GET /stream.wav HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .unwrap();
        for sample in 0..128 {
            producer
                .push(AudioFrame {
                    channels: [sample as f32 / 128.0, -(sample as f32 / 128.0)],
                })
                .unwrap();
        }

        let mut response = Vec::new();
        let mut buffer = [0; 1024];
        let deadline = Instant::now() + Duration::from_secs(3);
        while !response.windows(4).any(|window| window == b"RIFF") && Instant::now() < deadline {
            let count = wav.read(&mut buffer).unwrap();
            if count == 0 {
                break;
            }
            response.extend_from_slice(&buffer[..count]);
        }
        assert!(response.windows(4).any(|window| window == b"RIFF"));
        let headers = String::from_utf8_lossy(&response).to_ascii_lowercase();
        assert!(headers.contains("icy-name:"));

        runtime.stop();
        assert!(!status.snapshot().running);
    }

    #[test]
    fn opus_stream_emits_ogg_opus_audio() {
        let stats = TransportStats::shared();
        let (mut producer, consumer) = crate::audio_transport(8192, stats.clone());
        let status = RuntimeStatus::new(stats);
        let mut runtime = AudioRuntime::start(
            consumer,
            AudioRuntimeConfig {
                sample_rate: 48_000,
                http_port: 0,
                jitter_ms: 60,
                web_enabled: true,
                vban: None,
            },
            status.clone(),
        )
        .unwrap();

        let deadline = Instant::now() + Duration::from_secs(3);
        let port = loop {
            let snapshot = status.snapshot();
            if snapshot.running
                && let Some(url) = snapshot.server_url
            {
                break url.rsplit(':').next().unwrap().parse::<u16>().unwrap();
            }
            assert!(Instant::now() < deadline, "runtime did not start");
            std::thread::sleep(Duration::from_millis(5));
        };

        let mut opus = TcpStream::connect(("127.0.0.1", port)).unwrap();
        opus.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        opus.write_all(
            b"GET /stream.opus?bitrate=64000 HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        )
        .unwrap();

        let mut response = Vec::new();
        let mut buffer = [0; 2048];
        let deadline = Instant::now() + Duration::from_secs(3);
        while !response.windows(8).any(|window| window == b"OpusHead") && Instant::now() < deadline
        {
            let count = opus.read(&mut buffer).unwrap();
            response.extend_from_slice(&buffer[..count]);
        }
        assert!(response.windows(8).any(|window| window == b"OpusHead"));
        assert!(
            String::from_utf8_lossy(&response)
                .to_ascii_lowercase()
                .contains("content-type: audio/ogg")
        );

        for sample in 0..1100 {
            producer
                .push(AudioFrame {
                    channels: [(sample as f32 * 0.01).sin(), (sample as f32 * 0.02).cos()],
                })
                .unwrap();
        }
        let audio_deadline = Instant::now() + Duration::from_secs(3);
        let initial_pages = response
            .windows(4)
            .filter(|window| *window == b"OggS")
            .count();
        while response
            .windows(4)
            .filter(|window| *window == b"OggS")
            .count()
            <= initial_pages
            && Instant::now() < audio_deadline
        {
            let count = opus.read(&mut buffer).unwrap();
            if count == 0 {
                break;
            }
            response.extend_from_slice(&buffer[..count]);
        }
        assert!(
            response
                .windows(4)
                .filter(|window| *window == b"OggS")
                .count()
                > initial_pages
        );
        let probe_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/opus-integration.ogg");
        std::fs::write(probe_path, &response).unwrap();

        runtime.stop();
    }

    #[test]
    fn vban_sender_transmits_a_complete_pcm_packet() {
        let receiver = UdpSocket::bind(("127.0.0.1", 0)).unwrap();
        receiver
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let destination_port = receiver.local_addr().unwrap().port();
        let stats = TransportStats::shared();
        let (mut producer, consumer) = crate::audio_transport(2048, stats.clone());
        let status = RuntimeStatus::new(stats);
        let mut runtime = AudioRuntime::start(
            consumer,
            AudioRuntimeConfig {
                sample_rate: 48_000,
                http_port: 0,
                jitter_ms: 60,
                web_enabled: false,
                vban: None,
            },
            status.clone(),
        )
        .unwrap();

        let deadline = Instant::now() + Duration::from_secs(3);
        while !status.snapshot().running && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        runtime
            .control()
            .set_vban(Some(VbanPacketConfig {
                destination: Ipv4Addr::LOCALHOST,
                port: destination_port,
                stream_name: "Studio Test".into(),
            }))
            .unwrap();
        for sample in 0..VBAN_FRAMES_PER_PACKET {
            producer
                .push(AudioFrame {
                    channels: [sample as f32 / 256.0, -(sample as f32 / 256.0)],
                })
                .unwrap();
        }

        let mut packet = [0; 2048];
        let received = receiver.recv(&mut packet).unwrap();
        assert_eq!(received, 28 + VBAN_FRAMES_PER_PACKET * 4);
        assert_eq!(&packet[..4], b"VBAN");
        assert_eq!(packet[4], 5);
        assert_eq!(packet[5], (VBAN_FRAMES_PER_PACKET - 1) as u8);
        assert_eq!(packet[6], 1);
        assert_eq!(packet[7], 1);
        assert_eq!(&packet[8..19], b"Studio Test");
        while status.snapshot().packets_sent == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(status.snapshot().packets_sent, 1);

        let stop_started = Instant::now();
        runtime.stop();
        assert!(stop_started.elapsed() < Duration::from_secs(1));
    }
}
