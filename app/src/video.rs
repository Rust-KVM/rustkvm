use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, OnceLock};

use rkvm_proto::jsonrpc::{EVENT_VIDEO_INPUT_STATE, VIDEO_ERROR_NO_SIGNAL as NO_SIGNAL};
use tokio::sync::{RwLock, mpsc};
use tokio::time::{Duration, Instant, interval};
use tracing::{debug, info, warn};
use webrtc::media::Sample;
use webrtc::rtp::extension::HeaderExtension;
use webrtc::rtp::extension::playout_delay_extension::PlayoutDelayExtension;
use webrtc::track::track_local::track_local_static_sample::TrackLocalStaticSample;

use crate::hardware::v4l2::{
    CaptureProbe, NoTimings, RelockVerdict, RelockWatch, SignalVerdict, SignalWatch, pulse_hotplug,
};
use crate::observability::metrics::{
    VIDEO_CAPTURE_TO_SEND_SECONDS, VIDEO_FRAME_INTERVAL_SECONDS, VIDEO_FRAMES_DROPPED_TOTAL,
    VIDEO_WRITE_SECONDS,
};
use crate::pipeline::{
    AudioConfig, FrameGate, H264Profile, PipelineManager, VideoConfig, contains_h264_idr,
};

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct VideoInputState {
    pub ready: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub width: u32,
    pub height: u32,
    #[serde(rename = "fps")]
    pub frame_per_second: f64,
}

static LAST_VIDEO_STATE: RwLock<VideoInputState> = RwLock::const_new(VideoInputState {
    ready: false,
    error: None,
    width: 0,
    height: 0,
    frame_per_second: 0.0,
});

static VIDEO_SINK: parking_lot::RwLock<Option<Arc<TrackLocalStaticSample>>> =
    parking_lot::RwLock::new(None);
static AUDIO_SINK: parking_lot::RwLock<Option<Arc<TrackLocalStaticSample>>> =
    parking_lot::RwLock::new(None);

static AUDIO_FRAME_TX: tokio::sync::OnceCell<mpsc::Sender<bytes::Bytes>> =
    tokio::sync::OnceCell::const_new();

static AUDIO_ENABLED: AtomicBool = AtomicBool::new(true);

pub async fn set_audio_enabled(enabled: bool) {
    AUDIO_ENABLED.store(enabled, Ordering::Relaxed);
    sync_audio_active().await;
}

/// Runs audio capture exactly while it is enabled and a viewer has an audio
/// track attached.
async fn sync_audio_active() {
    if let Some(manager) = PIPELINE_MANAGER.lock().await.as_ref() {
        manager.set_audio_active(is_audio_enabled() && AUDIO_SINK.read().is_some());
    }
}

/// Runs the encoder exactly while a viewer has a video track attached. The
/// sink is read under the pipeline lock, so when one session ends while
/// another starts, whichever call comes last still sees the final state.
async fn sync_encoding_active() {
    if let Some(manager) = PIPELINE_MANAGER.lock().await.as_ref() {
        manager.set_encoding_active(VIDEO_SINK.read().is_some());
    }
}

pub fn is_audio_enabled() -> bool {
    AUDIO_ENABLED.load(Ordering::Relaxed)
}

static VIDEO_PIPELINE_STARTED: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();

static PIPELINE_MANAGER: tokio::sync::Mutex<Option<PipelineManager>> =
    tokio::sync::Mutex::const_new(None);

/// The H.264 profile the attached viewer negotiated. It overrides the
/// configured profile on the running encoder and on every rebuild, so the
/// bitstream always matches the payload type the browser decodes it as.
static H264_PROFILE: parking_lot::Mutex<Option<H264Profile>> = parking_lot::Mutex::new(None);

static PIPELINE_CONFIG: OnceLock<(VideoConfig, Option<AudioConfig>)> = OnceLock::new();
static SUPERVISOR_STOPPED: AtomicBool = AtomicBool::new(false);

const SUPERVISOR_PERIOD: Duration = Duration::from_secs(2);
/// No raw frame for this long while the receiver reports a signal means the
/// capture stream is wedged; repeat stalls back off like failed restarts.
const STALL_LIMIT: Duration = Duration::from_secs(10);
const RESTART_BACKOFF_BASE: Duration = Duration::from_secs(5);
const RESTART_BACKOFF_MAX: Duration = Duration::from_secs(300);

static VIDEO_STATE_TX: OnceLock<mpsc::UnboundedSender<VideoInputState>> = OnceLock::new();

fn send_video_state(state: VideoInputState) {
    if let Some(tx) = VIDEO_STATE_TX.get() {
        let _ = tx.send(state);
    }
}

struct VideoFrame {
    data: bytes::Bytes,
    pts_us: u64,
    captured_at: std::time::Instant,
}

/// Encoded frames that may wait for the WebRTC writer. Sending a 4K IDR
/// (about 1100 RTP packets) was measured at 25 to 100 ms on the RK3588, during
/// which up to six 60 fps frames arrive. The queue has to absorb that: a drop
/// costs another IDR, which is exactly the frame that is slow to send. Beyond
/// 8 frames (133 ms) the writer is really behind and frames are dropped.
const VIDEO_QUEUE_FRAMES: usize = 8;

/// Shortest time between two keyframes requested to recover from dropped
/// frames.
const KEYFRAME_RECOVERY_INTERVAL: Duration = Duration::from_secs(1);

/// A gap between encoded frames at least this long means the encoder was
/// paused, not that it stalled.
const ENCODER_PAUSE: Duration = Duration::from_secs(5);
type AudioFrame = bytes::Bytes;

static VIDEO_FRAME_TX: tokio::sync::OnceCell<mpsc::Sender<VideoFrame>> =
    tokio::sync::OnceCell::const_new();

/// Writes encoded frames to the current session's track. The sink is read per
/// frame rather than cached: a cached track kept feeding a taken-over session
/// for up to a second after the new one attached, delaying its first frame.
fn video_writer_loop(mut rx: mpsc::Receiver<VideoFrame>) {
    tokio::spawn(async move {
        let mut last_pts: Option<u64> = None;
        // Asks the browser to show each frame as soon as it is decoded. Without
        // it Chromium holds frames in a jitter buffer, and longer still when
        // audio arrives late, to keep the two in sync. A receiver-side
        // `jitterBufferTarget` of 0 changes nothing: it only sets the minimum.
        let play_at_once = [HeaderExtension::PlayoutDelay(PlayoutDelayExtension::new(0, 0))];
        while let Some(VideoFrame { data, pts_us: pts, captured_at }) = rx.recv().await {
            let dur = match last_pts {
                Some(prev) if pts > prev => Duration::from_micros(pts - prev),
                _ => Duration::from_millis(16),
            };
            last_pts = Some(pts);

            let Some(track) = VIDEO_SINK.read().clone() else { continue };
            let sample = Sample { data, duration: dur, ..Default::default() };
            let started = Instant::now();
            if let Err(e) = track.write_sample_with_extensions(&sample, &play_at_once).await {
                warn!("Failed to write video sample: {}", e);
            }
            VIDEO_WRITE_SECONDS.observe(started.elapsed().as_secs_f64());
            VIDEO_CAPTURE_TO_SEND_SECONDS.observe(captured_at.elapsed().as_secs_f64());
        }
    });
}

pub async fn init_video_state_updater() -> anyhow::Result<()> {
    let (tx, mut rx) = mpsc::unbounded_channel::<VideoInputState>();
    VIDEO_STATE_TX.set(tx).map_err(|_| anyhow::anyhow!("video state tx already set"))?;

    tokio::spawn(async move {
        while let Some(st) = rx.recv().await {
            *LAST_VIDEO_STATE.write().await = st.clone();
            info!(
                "Video state updated: {}x{} @ {:.2}fps, ready={}",
                st.width, st.height, st.frame_per_second, st.ready
            );
            trigger_video_state_update_rpc().await;
        }
    });

    Ok(())
}

pub async fn ensure_video_pipeline_started() -> anyhow::Result<()> {
    VIDEO_PIPELINE_STARTED
        .get_or_try_init(|| async {
            let (video_tx, video_rx) = mpsc::channel::<VideoFrame>(VIDEO_QUEUE_FRAMES);
            VIDEO_FRAME_TX
                .set(video_tx)
                .map_err(|_| anyhow::anyhow!("video frame tx already set"))?;
            video_writer_loop(video_rx);

            let (audio_tx, audio_rx) = mpsc::channel::<AudioFrame>(32);
            let _ = AUDIO_FRAME_TX.set(audio_tx);
            tokio::spawn(audio_frame_writer(audio_rx));

            Ok::<(), anyhow::Error>(())
        })
        .await
        .map(|_| ())
}

/// Makes the encoder emit `profile`, the H.264 profile a new viewer
/// negotiated. Called before the viewer's keyframe is requested, so its first
/// IDR already carries the new SPS.
pub async fn set_h264_profile(profile: H264Profile) {
    if H264_PROFILE.lock().replace(profile) == Some(profile) {
        return;
    }
    if let Some(manager) = PIPELINE_MANAGER.lock().await.as_ref() {
        manager.set_h264_profile(profile);
    }
    info!(profile = profile.as_gst_str(), "H.264 encoder profile set to match the viewer");
}

/// Switches video output to a new session's track. The keyframe for the new
/// viewer is requested once its connection is fully up (see webrtc.rs).
pub async fn attach_webrtc_sink(track: Arc<TrackLocalStaticSample>) {
    *VIDEO_SINK.write() = Some(track);
    sync_encoding_active().await;
}

pub async fn attach_audio_sink(track: Arc<TrackLocalStaticSample>) {
    *AUDIO_SINK.write() = Some(track);
    sync_audio_active().await;
}

/// Stops sending to the tracks of a session that ended. Tracks that a newer
/// session has already replaced are left alone: a reload closes the old session
/// while the new one connects, and must not cut off the new one's picture.
pub async fn detach_sinks(
    video: Option<&Arc<TrackLocalStaticSample>>,
    audio: Option<&Arc<TrackLocalStaticSample>>,
) {
    clear_sink(&VIDEO_SINK, video);
    clear_sink(&AUDIO_SINK, audio);
    sync_encoding_active().await;
    sync_audio_active().await;
}

fn clear_sink(
    sink: &parking_lot::RwLock<Option<Arc<TrackLocalStaticSample>>>,
    ended: Option<&Arc<TrackLocalStaticSample>>,
) {
    let mut current = sink.write();
    if let (Some(track), Some(ended)) = (current.as_ref(), ended)
        && Arc::ptr_eq(track, ended)
    {
        *current = None;
    }
}

async fn audio_frame_writer(mut rx: mpsc::Receiver<AudioFrame>) {
    const AUDIO_FRAME_DURATION: Duration = Duration::from_millis(10);

    // Read the sink per frame for the same reason as the video writer.
    while let Some(data) = rx.recv().await {
        if !is_audio_enabled() {
            continue;
        }
        let Some(track) = AUDIO_SINK.read().clone() else { continue };
        let sample = Sample { data, duration: AUDIO_FRAME_DURATION, ..Default::default() };
        if let Err(e) = track.write_sample(&sample).await {
            warn!("error writing audio sample: {}", e);
        }
    }
}

#[tracing::instrument(skip_all)]
pub async fn start_native_video_with_cli(cli: &crate::cli::Cli) -> anyhow::Result<()> {
    ensure_video_pipeline_started().await?;

    let video_config = VideoConfig::from_cli(&cli.video, cli.quality);

    let audio_enabled = crate::config::get_config_manager().get().await.audio_enabled;
    AUDIO_ENABLED.store(audio_enabled, Ordering::Relaxed);

    let audio_config = Some(AudioConfig::from_cli(&cli.audio));
    let _ = PIPELINE_CONFIG.set((video_config.clone(), audio_config.clone()));

    start_pipeline(video_config, audio_config).await?;

    info!(
        "GStreamer pipeline started: {} encoder, quality={:.2}",
        cli.video.video_encoder.codec_name(),
        cli.quality
    );
    Ok(())
}

async fn start_pipeline(
    mut video_config: VideoConfig,
    audio_config: Option<AudioConfig>,
) -> anyhow::Result<()> {
    if matches!(video_config.encoder, crate::cli::VideoEncoder::H264)
        && let Some(profile) = *H264_PROFILE.lock()
    {
        video_config.profile = Some(profile.as_gst_str().to_owned());
    }
    let is_h264 = matches!(video_config.encoder, crate::cli::VideoEncoder::H264);
    let manager = PipelineManager::new(video_config, audio_config)?;
    let runtime = tokio::runtime::Handle::current();
    let mut gate = FrameGate::default();
    let mut next_recovery: Option<Instant> = None;
    let mut last_frame: Option<Instant> = None;
    manager.set_video_callback(move |data, pts_us, captured_at| {
        let Some(tx) = VIDEO_FRAME_TX.get() else { return };
        // The encoder is paused while nobody watches; that is not a stall.
        let now = Instant::now();
        if let Some(gap) = last_frame.replace(now).map(|last| now - last)
            && gap < ENCODER_PAUSE
        {
            VIDEO_FRAME_INTERVAL_SECONDS.observe(gap.as_secs_f64());
        }
        // Only H.264 keyframes are recognised; other codecs are never held back.
        if !gate.admit(|| !is_h264 || contains_h264_idr(&data)) {
            VIDEO_FRAMES_DROPPED_TOTAL.inc();
            return;
        }
        if tx.try_send(VideoFrame { data, pts_us, captured_at }).is_err() {
            VIDEO_FRAMES_DROPPED_TOTAL.inc();
            if gate.frame_dropped() && is_h264 {
                // A keyframe is the largest frame there is: asking for one on
                // every drop would keep a slow link overloaded for good.
                let wait = next_recovery
                    .map(|at| at.saturating_duration_since(Instant::now()))
                    .unwrap_or_default();
                next_recovery = Some(Instant::now() + wait + KEYFRAME_RECOVERY_INTERVAL);
                warn!(
                    wait_ms = wait.as_millis() as u64,
                    "WebRTC writer is behind, dropped an encoded frame; requesting a keyframe"
                );
                runtime.spawn(async move {
                    tokio::time::sleep(wait).await;
                    force_new_viewer_keyframe().await;
                });
            }
        }
    });

    if let Some(tx) = AUDIO_FRAME_TX.get() {
        let tx_clone = tx.clone();
        manager.set_audio_callback(move |data| {
            let _ = tx_clone.try_send(data);
        });
    }

    if let Some(state_tx) = VIDEO_STATE_TX.get() {
        let state_tx_clone = state_tx.clone();
        manager.set_state_callback(move |state| {
            let _ = state_tx_clone.send(state);
        })?;
    }

    manager.start()?;
    // A restarted pipeline comes up paused; resume it if a viewer is attached.
    manager.set_encoding_active(VIDEO_SINK.read().is_some());
    manager.set_audio_active(is_audio_enabled() && AUDIO_SINK.read().is_some());

    *PIPELINE_MANAGER.lock().await = Some(manager);
    Ok(())
}

async fn stop_pipeline() {
    if let Some(manager) = PIPELINE_MANAGER.lock().await.take() {
        match tokio::time::timeout(
            std::time::Duration::from_secs(5),
            tokio::task::spawn_blocking(move || manager.stop()),
        )
        .await
        {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(e))) => warn!("Error stopping pipeline: {}", e),
            Ok(Err(e)) => warn!("Pipeline stop task panicked: {}", e),
            Err(_) => warn!("Pipeline stop timed out after 5s; continuing"),
        }
    }
}

/// Held for a whole stop + start. Without it a restartVideoPipeline call and the
/// supervisor (which sees the pipeline down mid-restart) rebuilt concurrently: two
/// encoders, the capture queue busy, and no frames until the stall check rebuilt
/// it again about 10 s later.
static RESTART_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Tears down and rebuilds the capture/encode pipeline with the boot-time configuration,
/// keeping any attached WebRTC sink so connected viewers resume on the next keyframe.
pub async fn restart_video_pipeline() -> anyhow::Result<()> {
    let _restart = RESTART_LOCK.lock().await;
    restart_pipeline_locked().await
}

async fn restart_pipeline_locked() -> anyhow::Result<()> {
    let (video_config, audio_config) = PIPELINE_CONFIG
        .get()
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("video pipeline was never configured"))?;
    stop_pipeline().await;
    crate::observability::metrics::VIDEO_PIPELINE_RESTARTS_TOTAL.inc();
    start_pipeline(video_config, audio_config).await?;
    info!("video pipeline restarted");
    Ok(())
}

pub async fn is_video_pipeline_running() -> bool {
    PIPELINE_MANAGER.lock().await.as_ref().is_some_and(PipelineManager::is_video_running)
}

pub fn restart_backoff(consecutive_failures: u32) -> Duration {
    RESTART_BACKOFF_BASE
        .saturating_mul(1u32 << consecutive_failures.min(16))
        .min(RESTART_BACKOFF_MAX)
}

/// How long hot-plug detect stays low on a software replug. Long enough for
/// the source to register an unplug.
const REPLUG_LOW: Duration = Duration::from_secs(2);

/// State the supervisor keeps between ticks.
struct LiveCheck {
    probe: Option<Arc<CaptureProbe>>,
    probe_error_logged: bool,
    relock_events: Option<Arc<AtomicU32>>,
    relock: RelockWatch,
    signal: SignalWatch,
    last_frames: u64,
    last_progress: Instant,
    stall_restarts: u32,
    caps_logged: bool,
}

impl LiveCheck {
    fn new() -> Self {
        Self {
            probe: None,
            probe_error_logged: false,
            relock_events: None,
            relock: RelockWatch::default(),
            signal: SignalWatch::default(),
            last_frames: 0,
            last_progress: Instant::now(),
            stall_restarts: 0,
            caps_logged: false,
        }
    }

    /// Forgets everything tied to the pipeline that was just replaced.
    fn pipeline_replaced(&mut self) {
        self.last_frames = 0;
        self.last_progress = Instant::now();
        self.caps_logged = false;
    }

    fn probe(&mut self, device: &str) -> Option<Arc<CaptureProbe>> {
        if self.probe.is_none() {
            match CaptureProbe::open(device) {
                Ok(p) => {
                    let p = Arc::new(p);
                    if p.has_events() {
                        info!("watching the HDMI receiver for relock storms");
                        self.relock_events = Some(spawn_relock_counter(p.clone()));
                    } else {
                        warn!(
                            "capture node has no source-change events; relock storms go undetected"
                        );
                    }
                    self.probe = Some(p);
                }
                Err(e) => {
                    if !self.probe_error_logged {
                        warn!(error = %format!("{e:#}"), "cannot open capture node for monitoring");
                        self.probe_error_logged = true;
                    }
                }
            }
        }
        self.probe.clone()
    }

    /// Replugs the source when the receiver is stuck relocking.
    async fn check_relock(&mut self) {
        let Some(counter) = &self.relock_events else { return };
        let events = counter.swap(0, Ordering::Relaxed);
        if events > 0 {
            info!(events, "HDMI receiver reported a source change");
        }
        match self.relock.observe(std::time::Instant::now(), events) {
            RelockVerdict::Quiet => {}
            RelockVerdict::Storm { events } => {
                debug!(events, "HDMI receiver still relocking; waiting before the next replug");
            }
            RelockVerdict::Replug { events, attempt } => {
                warn!(events, attempt, "HDMI receiver is stuck relocking, replugging the source");
                match tokio::task::spawn_blocking(|| pulse_hotplug(REPLUG_LOW)).await {
                    Ok(Ok(())) => info!("software replug done"),
                    Ok(Err(e)) => warn!(error = %format!("{e:#}"), "software replug failed"),
                    Err(e) => warn!(error = %e, "software replug task failed"),
                }
                // The signal drops while HPD is low; don't count that as a stall.
                self.last_progress = Instant::now();
            }
        }
    }

    /// Reports the lost signal. The pipeline's caps keep the last format, so
    /// without this the state stays "ready" and viewers see a black picture
    /// with no hint that the source stopped sending. Checked every tick, as a
    /// pipeline rebuilt without a signal reports its stale caps as ready again.
    async fn signal_lost(&self) {
        let current = get_video_state().await;
        if current.error.as_deref() == Some(NO_SIGNAL) {
            return;
        }
        warn!(
            width = current.width,
            height = current.height,
            "HDMI receiver has no signal; the source is off, asleep or sending elsewhere"
        );
        send_video_state(VideoInputState {
            ready: false,
            error: Some(NO_SIGNAL.to_owned()),
            width: 0,
            height: 0,
            frame_per_second: 0.0,
        });
    }

    /// Reports the capture format again once frames flow after a lost signal.
    /// The encoder's caps only notify on a change, so a signal that returns
    /// in the same mode would otherwise stay reported as lost. Only called
    /// when the capture format matches the receiver's mode, so it never
    /// reports a format the source stopped sending.
    async fn signal_back(&self) {
        if get_video_state().await.error.as_deref() != Some(NO_SIGNAL) {
            return;
        }
        let state = PIPELINE_MANAGER.lock().await.as_ref().and_then(PipelineManager::capture_state);
        let Some(state) = state else { return };
        info!(width = state.width, height = state.height, "HDMI signal is back");
        send_video_state(state);
    }

    /// Returns why the running pipeline must be rebuilt, if it must.
    async fn check(&mut self, device: &str) -> Option<String> {
        let (frames, caps, captured) = {
            let guard = PIPELINE_MANAGER.lock().await;
            let m = guard.as_ref()?;
            let captured = m.capture_state().map(|s| (s.width, s.height));
            (m.raw_frames(), m.capture_caps(), captured)
        };
        if !self.caps_logged
            && let Some(caps) = caps
        {
            info!(%caps, "capture caps negotiated");
            if !caps.contains("NV12") {
                warn!("capture source is not NV12; frames are converted in software");
            }
            self.caps_logged = true;
        }

        let probe = self.probe(device);
        self.check_relock().await;

        // Queried every tick, not only on a stall: after a mode change the
        // old pipeline keeps delivering frames in the old format, so frame
        // progress alone never shows it.
        let signal = match probe {
            Some(p) => tokio::task::spawn_blocking(move || p.query()).await.ok(),
            None => None,
        };
        let timings = signal.map_or(Err(NoTimings::Unknown), |s| s.timings);
        let advanced = frames != self.last_frames;
        if advanced {
            self.last_frames = frames;
            self.last_progress = Instant::now();
            self.stall_restarts = 0;
        }
        match self.signal.observe(std::time::Instant::now(), advanced, captured, timings) {
            SignalVerdict::Live => {
                self.signal_back().await;
                return None;
            }
            SignalVerdict::Settling => return None,
            SignalVerdict::ModeChanged { captured, timings, attempt } => {
                return Some(format!(
                    "HDMI source switched to {}x{} while capturing {}x{} (attempt {attempt})",
                    timings.width, timings.height, captured.0, captured.1
                ));
            }
            SignalVerdict::ModeStuck { captured, timings } => {
                warn!(
                    source_width = timings.width,
                    source_height = timings.height,
                    capture_width = captured.0,
                    capture_height = captured.1,
                    "rebuilding did not pick up the HDMI source's mode; giving up until it changes"
                );
                if advanced {
                    self.signal_back().await;
                }
                return None;
            }
            // Without a signal there is nothing to capture; wait for it to return.
            SignalVerdict::NoSignal { report } => {
                self.last_progress = Instant::now();
                if report {
                    self.signal_lost().await;
                }
                return None;
            }
            SignalVerdict::NoFrames => {}
        }
        let limit = STALL_LIMIT.max(restart_backoff(self.stall_restarts));
        let stalled = self.last_progress.elapsed();
        if stalled >= limit {
            self.stall_restarts = self.stall_restarts.saturating_add(1);
            let source = signal.map_or_else(|| "unknown".to_owned(), |s| s.to_string());
            return Some(format!("no raw frame for {}s, source {source}", stalled.as_secs()));
        }
        None
    }
}

/// Counts the receiver's source-change events on a thread of its own: the
/// kernel keeps only the newest pending event, so a 2 s supervisor tick
/// would see at most one of a once-a-second storm.
fn spawn_relock_counter(probe: Arc<CaptureProbe>) -> Arc<AtomicU32> {
    let count = Arc::new(AtomicU32::new(0));
    let out = count.clone();
    let spawned = std::thread::Builder::new().name("hdmirx-events".into()).spawn(move || {
        while !SUPERVISOR_STOPPED.load(Ordering::Relaxed) {
            let n = probe.take_source_changes();
            if n > 0 {
                count.fetch_add(n, Ordering::Relaxed);
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    });
    if let Err(e) = spawned {
        warn!(error = %e, "cannot start the HDMI event thread");
    }
    out
}

/// Keeps the capture pipeline healthy. It rebuilds the pipeline when its bus
/// loop has died (GStreamer error, EOS, or a failed start at boot), when
/// capture stalls while a signal is present, or when the source switches to a
/// mode the running pipeline does not capture, and replugs the HDMI source in
/// software when the receiver is stuck in a relock loop. Failed restarts back
/// off exponentially.
pub fn spawn_video_supervisor() {
    tokio::spawn(async move {
        let mut tick = interval(SUPERVISOR_PERIOD);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut failures = 0u32;
        let mut live = LiveCheck::new();
        loop {
            tick.tick().await;
            if SUPERVISOR_STOPPED.load(Ordering::SeqCst) {
                return;
            }
            let Some((video_config, _)) = PIPELINE_CONFIG.get() else { continue };
            let restarted = {
                // Someone else is rebuilding right now; look again next tick.
                let Ok(_restart) = RESTART_LOCK.try_lock() else { continue };
                if is_video_pipeline_running().await {
                    failures = 0;
                    let Some(reason) = live.check(&video_config.device).await else { continue };
                    warn!(%reason, "rebuilding the video pipeline");
                } else {
                    warn!(failures, "video pipeline is down, restarting");
                }
                live.pipeline_replaced();
                restart_pipeline_locked().await
            };
            match restarted {
                Ok(()) => failures = 0,
                Err(e) => {
                    let delay = restart_backoff(failures);
                    failures = failures.saturating_add(1);
                    warn!(error = %format!("{e:#}"), retry_in_secs = delay.as_secs(), "video pipeline restart failed");
                    tokio::time::sleep(delay).await;
                }
            }
        }
    });
}

pub async fn shutdown_video_pipeline() {
    info!("Shutting down video pipeline...");

    SUPERVISOR_STOPPED.store(true, Ordering::SeqCst);
    stop_pipeline().await;

    *VIDEO_SINK.write() = None;

    info!("Video pipeline shutdown complete");
}

/// The next raw (NV12) frame from the capture pipeline, taken before the
/// encoder valve so it works while no viewer is connected.
pub async fn capture_raw_frame() -> anyhow::Result<gstreamer::Sample> {
    // A pipeline rebuild (restartVideoPipeline, signal change, self-heal) briefly
    // leaves no pipeline or drops pending requests; wait it out instead of failing
    // screenshots and OCR that land in that window.
    let deadline = tokio::time::Instant::now() + RAW_FRAME_RESTART_GRACE;
    loop {
        let rx = PIPELINE_MANAGER.lock().await.as_ref().map(PipelineManager::request_raw_frame);
        let err = match rx {
            None => anyhow::anyhow!("Pipeline not initialized"),
            Some(rx) => match tokio::time::timeout(Duration::from_secs(2), rx).await {
                Ok(Ok(sample)) => return Ok(sample),
                Ok(Err(_)) => anyhow::anyhow!("Video pipeline stopped before a frame arrived"),
                Err(_) => anyhow::bail!("No video frame within 2s"),
            },
        };
        if tokio::time::Instant::now() >= deadline {
            return Err(err);
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// How long `capture_raw_frame` waits for a pipeline that is being rebuilt.
const RAW_FRAME_RESTART_GRACE: Duration = Duration::from_secs(5);

pub async fn capture_screenshot_jpeg() -> anyhow::Result<bytes::Bytes> {
    let sample = capture_raw_frame().await?;
    tokio::task::spawn_blocking(move || crate::pipeline::encode_jpeg(&sample))
        .await
        .map_err(|e| anyhow::anyhow!("join error: {e}"))?
}

pub async fn force_video_keyframe() {
    let manager = PIPELINE_MANAGER.lock().await;
    if let Some(manager) = manager.as_ref() {
        manager.force_keyframe();
    }
}

/// Uncoalesced keyframe request for a viewer whose connection just came up.
pub async fn force_new_viewer_keyframe() {
    if let Some(manager) = PIPELINE_MANAGER.lock().await.as_ref() {
        manager.force_keyframe_now();
    }
}

pub async fn update_video_quality(quality: f32) -> anyhow::Result<()> {
    if !(0.0..=1.0).contains(&quality) {
        anyhow::bail!("Quality must be between 0.0 and 1.0");
    }

    let manager = PIPELINE_MANAGER.lock().await;
    if let Some(manager) = manager.as_ref() {
        let base_bitrate = 20_000_000u32;
        let base_max_bitrate = 60_000_000u32;
        let q = quality.clamp(0.1, 2.0);
        let new_bitrate = (base_bitrate as f32 * q) as u32;
        let new_max_bitrate = (base_max_bitrate as f32 * q) as u32;

        manager.set_video_bitrate(new_bitrate, new_max_bitrate)?;
        info!(
            "Updated video quality to {:.2}, bitrate: {}, max: {}",
            quality, new_bitrate, new_max_bitrate
        );
    } else {
        anyhow::bail!("Pipeline not initialized");
    }
    Ok(())
}

pub async fn get_video_stats() -> anyhow::Result<VideoStats> {
    let state = get_video_state().await;
    let stats = VideoStats {
        ready: state.ready,
        error: state.error.clone(),
        width: state.width,
        height: state.height,
        fps: state.frame_per_second,
        has_sink: VIDEO_SINK.read().is_some(),
        pipeline_started: VIDEO_PIPELINE_STARTED.get().is_some(),
    };
    Ok(stats)
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct VideoStats {
    pub ready: bool,
    pub error: Option<String>,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub has_sink: bool,
    pub pipeline_started: bool,
}

pub async fn get_video_state() -> VideoInputState {
    LAST_VIDEO_STATE.read().await.clone()
}

pub async fn trigger_video_state_update_rpc() {
    let video_state = LAST_VIDEO_STATE.read().await.clone();
    debug!("Triggering video state update: {:?}", video_state);
    crate::api::events::emit(EVENT_VIDEO_INPUT_STATE, video_state).await;
}
