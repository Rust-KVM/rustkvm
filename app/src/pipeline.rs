use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};

use anyhow::{Context, Result};
use futures_util::StreamExt;
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use gstreamer_video as gst_video;
use tracing::{debug, error, info, warn};

use crate::video::VideoInputState;

type RawFrameWaiters = parking_lot::Mutex<Vec<tokio::sync::oneshot::Sender<gst::Sample>>>;

#[derive(Debug, Clone)]
pub struct VideoConfig {
    pub device: String,
    pub encoder: crate::cli::VideoEncoder,
    pub bitrate: u32,
    pub max_bitrate: u32,
    pub gop_size: Option<i32>,
    pub rc_mode: crate::cli::RateControlMode,
    pub level: String,
    pub profile: Option<String>,
    pub fps: u32,
}

/// H.264 profiles mpph264enc can produce.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum H264Profile {
    /// Emitted as Constrained Baseline (constraint_set0 and set1 both set).
    Baseline,
    Main,
    High,
}

impl H264Profile {
    #[inline]
    pub const fn as_gst_str(self) -> &'static str {
        match self {
            Self::Baseline => "baseline",
            Self::Main => "main",
            Self::High => "high",
        }
    }

    /// Profile named by an SDP `profile-level-id` (RFC 6184: profile_idc,
    /// profile-iop and level_idc as hex). Profiles the encoder cannot produce,
    /// such as High 4:4:4, yield `None`.
    pub fn from_profile_level_id(profile_level_id: &str) -> Option<Self> {
        let profile_idc = u8::from_str_radix(profile_level_id.get(0..2)?, 16).ok()?;
        match profile_idc {
            0x42 => Some(Self::Baseline),
            0x4d => Some(Self::Main),
            0x64 => Some(Self::High),
            _ => None,
        }
    }
}

impl Default for VideoConfig {
    fn default() -> Self {
        Self {
            device: "/dev/video0".to_string(),
            encoder: crate::cli::VideoEncoder::default(),
            bitrate: 20_000_000,
            max_bitrate: 60_000_000,
            gop_size: None,
            rc_mode: crate::cli::RateControlMode::default(),
            level: "5.2".to_string(),
            profile: None,
            fps: 60,
        }
    }
}

impl VideoConfig {
    pub fn from_cli(args: &crate::cli::VideoArgs, quality: f32) -> Self {
        let q = quality.clamp(0.1, 2.0);
        Self {
            device: args.video_device.clone(),
            encoder: args.video_encoder,
            bitrate: (args.video_bitrate as f32 * q) as u32,
            max_bitrate: (args.video_max_bitrate as f32 * q) as u32,
            gop_size: args.video_gop,
            rc_mode: args.video_rc_mode,
            level: args.video_level.clone(),
            profile: args.video_profile.clone(),
            fps: args.video_fps.max(1),
        }
    }
}

#[derive(Debug, Clone)]
pub struct AudioConfig {
    pub device: String,
    pub sample_rate: u32,
    pub channels: u32,
    pub bitrate: i32,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self { device: "hw:0,0".to_string(), sample_rate: 48000, channels: 2, bitrate: 64000 }
    }
}

impl AudioConfig {
    pub fn from_cli(args: &crate::cli::AudioArgs) -> Self {
        Self {
            device: args.audio_device.clone(),
            sample_rate: args.audio_sample_rate,
            channels: args.audio_channels,
            bitrate: args.audio_bitrate,
        }
    }
}

/// Seconds between periodic IDRs when no GOP is configured. A 4K IDR is
/// several hundred KB and takes ~25 ms to send, so the frames behind it arrive
/// late; at one IDR per second that is a visible hitch every second (measured
/// on the T6: frame-gap p99 46 ms at 1 s, 16.6 ms at 10 s). Viewers that lose
/// a frame ask for an IDR with a PLI, so a long GOP does not delay recovery.
const GOP_SECONDS: i32 = 10;

/// Minimum spacing of keyframes forced by viewer requests (PLI/FIR), so one
/// misbehaving client cannot make the encoder emit nothing but IDRs.
const KEYFRAME_MIN_INTERVAL: std::time::Duration = std::time::Duration::from_millis(500);

pub struct VideoPipeline {
    pipeline: gst::Pipeline,
    appsink: gst_app::AppSink,
    encoder: gst::Element,
    valve: gst::Element,
    running: Arc<AtomicBool>,
    /// The task reading the pipeline's bus, ended by `stop`.
    bus_watcher: parking_lot::Mutex<Option<tokio::task::JoinHandle<()>>>,
    raw_frame_waiters: Arc<RawFrameWaiters>,
    raw_frame_requested: Arc<AtomicBool>,
    /// When the oldest unanswered keyframe request was made; the encoder
    /// output probe logs how long it took to produce the keyframe.
    keyframe_requested_at: Arc<parking_lot::Mutex<Option<std::time::Instant>>>,
    /// When a keyframe was last forced, to rate-limit PLI-driven requests.
    keyframe_forced_at: parking_lot::Mutex<Option<std::time::Instant>>,
    capture_src: gst::Element,
    /// Raw frames the capture source has pushed, paused encoding included.
    raw_frames: Arc<AtomicU64>,
}

impl VideoPipeline {
    pub fn new(config: VideoConfig) -> Result<Self> {
        if config.bitrate == 0 || config.max_bitrate == 0 {
            anyhow::bail!("Bitrate must be non-zero");
        }
        if config.max_bitrate < config.bitrate {
            anyhow::bail!("Max bitrate must be >= bitrate");
        }
        if let Some(gop) = config.gop_size
            && gop == 0
        {
            anyhow::bail!("GOP size must be non-zero (-1 for FPS, positive for specific value)");
        }
        let pipeline = gst::Pipeline::new();

        let v4l2src = gst::ElementFactory::make("v4l2src")
            .name("capture_src")
            .property("device", &config.device)
            .build()
            .context("Failed to create v4l2src")?;

        let videoconvert = gst::ElementFactory::make("videoconvert")
            .build()
            .context("Failed to create videoconvert")?;

        let nv12_caps = gst::ElementFactory::make("capsfilter")
            .name("nv12_capsfilter")
            .build()
            .context("Failed to create nv12 capsfilter")?;

        let nv12_caps_spec =
            gst_video::VideoCapsBuilder::new().format(gst_video::VideoFormat::Nv12).build();
        nv12_caps.set_property("caps", &nv12_caps_spec);

        let videorate = gst::ElementFactory::make("videorate")
            .property("drop-only", true)
            .build()
            .context("Failed to create videorate")?;

        let rate_caps = gst::ElementFactory::make("capsfilter")
            .name("rate_capsfilter")
            .build()
            .context("Failed to create framerate capsfilter")?;
        let rate_caps_spec = gst_video::VideoCapsBuilder::new()
            .framerate(gst::Fraction::new(config.fps as i32, 1))
            .build();
        rate_caps.set_property("caps", &rate_caps_spec);

        let queue = gst::ElementFactory::make("queue")
            .property("max-size-buffers", 2u32)
            .property_from_str("leaky", "downstream")
            .build()
            .context("Failed to create queue")?;

        // Gates the encoder: while nobody is watching it drops raw frames so the
        // hardware encoder and its output thread sit idle. Sticky events (caps)
        // still pass, so the encoder stays negotiated and video state, dynamic
        // GOP and the screenshot probe keep working. Starts closed.
        let valve = gst::ElementFactory::make("valve")
            .name("encode_valve")
            .property_from_str("drop-mode", "forward-sticky-events")
            .property("drop", true)
            .build()
            .context("Failed to create valve")?;

        let encoder_name = config.encoder.gst_element_name();
        info!("Creating {} encoder for {}", encoder_name, config.encoder.codec_name());

        let mut encoder_builder = gst::ElementFactory::make(encoder_name)
            .name(encoder_name)
            .property_from_str("rc-mode", config.rc_mode.as_gst_str())
            .property_from_str("level", &config.level)
            .property("bps", config.bitrate)
            .property("bps-max", config.max_bitrate);

        if let Some(ref profile) = config.profile {
            encoder_builder = encoder_builder.property_from_str("profile", profile);
        }

        let encoder = encoder_builder
            .build()
            .with_context(|| format!("Failed to create {}", encoder_name))?;

        if let Some(gop) = config.gop_size {
            encoder.set_property("gop", gop);
        }

        let keyframe_requested_at: Arc<parking_lot::Mutex<Option<std::time::Instant>>> =
            Arc::default();
        let probe_requested_at = keyframe_requested_at.clone();
        let is_h264 = matches!(config.encoder, crate::cli::VideoEncoder::H264);
        let last_profile_idc = AtomicU8::new(0);
        encoder.static_pad("src").context("Encoder has no src pad")?.add_probe(
            gst::PadProbeType::BUFFER,
            move |_pad, info| {
                // Decide by the bitstream, not the buffer flags: the MPP encoder
                // does not reliably clear DELTA_UNIT on IDR frames.
                if is_h264
                    && let Some(buffer) = info.buffer()
                    && let Ok(map) = buffer.map_readable()
                    && contains_h264_idr(map.as_slice())
                {
                    if let Some(idc) = h264_sps_profile_idc(map.as_slice())
                        && last_profile_idc.swap(idc, Ordering::Relaxed) != idc
                    {
                        info!(profile_idc = idc, "encoder SPS profile");
                    }
                    let delta = buffer.flags().contains(gst::BufferFlags::DELTA_UNIT);
                    match probe_requested_at.lock().take() {
                        Some(at) => info!(
                            elapsed_ms = at.elapsed().as_millis() as u64,
                            delta_flag = delta,
                            "encoder emitted IDR after request"
                        ),
                        None => debug!(delta_flag = delta, "encoder emitted periodic IDR"),
                    }
                }
                gst::PadProbeReturn::Ok
            },
        );

        let parser_name = config.encoder.parser_element_name();
        let parser = gst::ElementFactory::make(parser_name)
            .property("config-interval", -1i32)
            .property("disable-passthrough", true)
            .build()
            .with_context(|| format!("Failed to create {}", parser_name))?;

        let appsink = gst_app::AppSink::builder()
            .name("video_appsink")
            .sync(false)
            .buffer_list(false)
            .max_buffers(2)
            .drop(true)
            .build();

        pipeline
            .add_many([
                &v4l2src,
                &videoconvert,
                &nv12_caps,
                &videorate,
                &rate_caps,
                &queue,
                &valve,
                &encoder,
                &parser,
                appsink.upcast_ref(),
            ])
            .context("Failed to add elements to pipeline")?;

        gst::Element::link_many([
            &v4l2src,
            &videoconvert,
            &nv12_caps,
            &videorate,
            &rate_caps,
            &queue,
            &valve,
            &encoder,
            &parser,
            appsink.upcast_ref(),
        ])
        .context("Failed to link video pipeline elements")?;

        // Counts raw frames for the supervisor's stall check.
        let raw_frames = Arc::new(AtomicU64::new(0));
        let probe_frames = raw_frames.clone();
        v4l2src.static_pad("src").context("v4l2src has no src pad")?.add_probe(
            gst::PadProbeType::BUFFER,
            move |_pad, _info| {
                probe_frames.fetch_add(1, Ordering::Relaxed);
                gst::PadProbeReturn::Ok
            },
        );

        let raw_frame_waiters: Arc<RawFrameWaiters> = Arc::default();
        let raw_frame_requested = Arc::new(AtomicBool::new(false));
        // The probe only takes a buffer ref when a snapshot is pending, so the
        // steady-state cost per frame is a single relaxed atomic load.
        let probe_waiters = raw_frame_waiters.clone();
        let probe_requested = raw_frame_requested.clone();
        // On the valve's input, so snapshots work while encoding is paused.
        valve.static_pad("sink").context("Valve has no sink pad")?.add_probe(
            gst::PadProbeType::BUFFER,
            move |pad, info| {
                if !probe_requested.swap(false, Ordering::AcqRel) {
                    return gst::PadProbeReturn::Ok;
                }
                if let Some(buffer) = info.buffer() {
                    let caps = pad.current_caps();
                    let sample =
                        gst::Sample::builder().buffer(buffer).caps_if_some(caps.as_ref()).build();
                    for tx in std::mem::take(&mut *probe_waiters.lock()) {
                        let _ = tx.send(sample.clone());
                    }
                }
                gst::PadProbeReturn::Ok
            },
        );

        let running = Arc::new(AtomicBool::new(false));
        let encoder_for_state = encoder.clone();

        if config.gop_size.is_none() {
            let encoder_clone = encoder;
            let pipeline_weak = pipeline.downgrade();

            tokio::spawn(async move {
                tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;

                tokio::task::spawn_blocking(move || {
                    if let Some(_pipeline) = pipeline_weak.upgrade()
                        && let Some(src_pad) = encoder_clone.static_pad("sink")
                        && let Some(caps) = src_pad.current_caps()
                        && let Ok(info) = gst_video::VideoInfo::from_caps(&caps)
                    {
                        let fps = info.fps();
                        let gop = (fps.numer() / fps.denom().max(1)).max(1) * GOP_SECONDS;
                        encoder_clone.set_property("gop", gop);
                        info!(
                            "Set dynamic GOP to {} based on source {:.1}fps",
                            gop,
                            fps.numer() as f64 / fps.denom() as f64
                        );
                    }
                })
                .await
                .ok();
            });
        }

        Ok(Self {
            pipeline,
            appsink,
            encoder: encoder_for_state,
            valve,
            running,
            bus_watcher: parking_lot::Mutex::new(None),
            raw_frame_waiters,
            raw_frame_requested,
            keyframe_requested_at,
            keyframe_forced_at: parking_lot::Mutex::new(None),
            capture_src: v4l2src,
            raw_frames,
        })
    }

    pub fn request_raw_frame(&self) -> tokio::sync::oneshot::Receiver<gst::Sample> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.raw_frame_waiters.lock().push(tx);
        self.raw_frame_requested.store(true, Ordering::Release);
        rx
    }

    pub fn start(&self) -> Result<()> {
        info!("Setting video pipeline to PLAYING state...");

        let state_result = self.pipeline.set_state(gst::State::Playing);
        match state_result {
            Ok(_) => info!("Video pipeline state change to PLAYING succeeded"),
            Err(e) => {
                error!("Video pipeline state change failed: {:?}", e);
                anyhow::bail!("Failed to set pipeline to PLAYING state");
            }
        }

        self.running.store(true, Ordering::SeqCst);
        info!("Video pipeline started, appsink should start receiving frames");
        Ok(())
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    /// Opens or closes the encoder valve. Returns whether this changed it.
    pub fn set_encoding_active(&self, active: bool) -> bool {
        let drop = !active;
        if self.valve.property::<bool>("drop") == drop {
            return false;
        }
        self.valve.set_property("drop", drop);
        info!(active, "video encoding {}", if active { "resumed" } else { "paused" });
        true
    }

    pub fn stop(&self) -> Result<()> {
        self.running.store(false, Ordering::SeqCst);
        if let Some(watcher) = self.bus_watcher.lock().take() {
            watcher.abort();
        }

        self.pipeline
            .set_state(gst::State::Null)
            .context("Failed to set pipeline to NULL state")?;

        info!("Video pipeline stopped");
        Ok(())
    }

    pub fn set_frame_callback<F>(&self, mut callback: F)
    where
        F: FnMut(bytes::Bytes, u64) + Send + 'static,
    {
        tracing::info!("Setting video frame callback on appsink");

        let start_time = std::time::Instant::now();
        let first_frame = Arc::new(AtomicBool::new(false));

        self.appsink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |appsink| {
                    tracing::debug!("Video appsink new_sample callback triggered");
                    let sample = appsink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    let buffer = sample.buffer_owned().ok_or(gst::FlowError::Error)?;

                    if !first_frame.swap(true, Ordering::Relaxed) {
                        tracing::info!("First video frame received from GStreamer");
                    }

                    let pts_us = if let Some(pts) = buffer.pts() {
                        pts.nseconds() / 1000
                    } else {
                        start_time.elapsed().as_micros() as u64
                    };

                    let mapped =
                        buffer.into_mapped_buffer_readable().map_err(|_| gst::FlowError::Error)?;
                    let bytes = bytes::Bytes::from_owner(mapped);

                    crate::observability::metrics::VIDEO_FRAMES_TOTAL.inc();
                    callback(bytes, pts_us);

                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );
    }

    pub fn set_state_callback<F>(&self, callback: F) -> Result<()>
    where
        F: FnMut(VideoInputState) + Send + 'static,
    {
        let bus = self.pipeline.bus().context("Video pipeline has no bus")?;
        let callback = Arc::new(parking_lot::Mutex::new(callback));

        // Report the format when the encoder input negotiates it, and again
        // whenever the source changes it.
        let sink = self.encoder.static_pad("sink").context("Video encoder has no sink pad")?;
        let on_caps = callback.clone();
        sink.connect_caps_notify(move |pad| {
            let Some(caps) = pad.current_caps() else { return };
            let Ok(info) = gst_video::VideoInfo::from_caps(&caps) else { return };
            let fps = info.fps();
            let state = VideoInputState {
                ready: true,
                error: None,
                width: info.width(),
                height: info.height(),
                frame_per_second: fps.numer() as f64 / fps.denom().max(1) as f64,
            };
            debug!(
                "Video format negotiated: {}x{} @ {:.1}fps",
                state.width, state.height, state.frame_per_second
            );
            (on_caps.lock())(state);
        });

        let running = self.running.clone();
        let mut messages = bus.stream();
        let watcher = tokio::spawn(async move {
            while let Some(msg) = messages.next().await {
                match msg.view() {
                    gst::MessageView::Error(err) => {
                        error!(
                            "GStreamer error from {:?}: {} ({:?})",
                            err.src().map(|s| s.path_string()),
                            err.error(),
                            err.debug()
                        );
                        (callback.lock())(VideoInputState {
                            ready: false,
                            error: Some(err.error().to_string()),
                            width: 0,
                            height: 0,
                            frame_per_second: 0.0,
                        });
                        running.store(false, Ordering::SeqCst);
                        break;
                    }
                    gst::MessageView::Warning(w) => {
                        warn!(
                            "GStreamer warning from {:?}: {}",
                            w.src().map(|s| s.path_string()),
                            w.error()
                        );
                    }
                    gst::MessageView::Eos(_) => {
                        info!("GStreamer pipeline EOS");
                        running.store(false, Ordering::SeqCst);
                        break;
                    }
                    _ => {}
                }
            }
        });
        if let Some(previous) = self.bus_watcher.lock().replace(watcher) {
            previous.abort();
        }
        Ok(())
    }
}

impl Drop for VideoPipeline {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

/// How much captured audio may wait inside the pipeline, in microseconds. It
/// adds no delay: every 10 ms period is read as soon as it is there. It is how
/// long the capture or encoder thread may be held up before samples are lost,
/// and each loss makes the browser buffer more audio.
const AUDIO_BUFFER_US: i64 = 200_000;
const AUDIO_PERIOD_US: i64 = 10_000;

/// Captures and encodes HDMI audio. Built once and kept stopped: it only
/// plays while [`AudioPipeline::sync_active`] finds somebody listening, so an
/// idle device does not capture, encode Opus and chase capture overruns for
/// nobody.
pub struct AudioPipeline {
    appsink: gst_app::AppSink,
    control: Arc<AudioControl>,
    /// The task reading the pipeline's bus, ended by `stop`.
    bus_watcher: parking_lot::Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl AudioPipeline {
    pub fn new(config: AudioConfig) -> Result<Self> {
        if config.sample_rate == 0 {
            anyhow::bail!("Sample rate must be non-zero");
        }
        if config.channels == 0 {
            anyhow::bail!("Channels must be non-zero");
        }
        if config.bitrate < 4000 || config.bitrate > 650000 {
            anyhow::bail!("Opus bitrate must be in range 4000-650000");
        }
        let pipeline = gst::Pipeline::new();

        let alsasrc = gst::ElementFactory::make("alsasrc")
            .property("device", &config.device)
            .property("buffer-time", AUDIO_BUFFER_US)
            .property("latency-time", AUDIO_PERIOD_US)
            .build()
            .context("Failed to create alsasrc")?;

        let audioconvert = gst::ElementFactory::make("audioconvert")
            .build()
            .context("Failed to create audioconvert")?;

        let audioresample = gst::ElementFactory::make("audioresample")
            .build()
            .context("Failed to create audioresample")?;

        // As deep as the capture buffer: after a stall that whole backlog
        // arrives at once.
        let queue = gst::ElementFactory::make("queue")
            .property("max-size-buffers", (AUDIO_BUFFER_US / AUDIO_PERIOD_US) as u32)
            .property("max-size-bytes", 0u32)
            .property("max-size-time", 0u64)
            .property_from_str("leaky", "downstream")
            .build()
            .context("Failed to create audio queue")?;

        let opusenc = gst::ElementFactory::make("opusenc")
            .property("bitrate", config.bitrate)
            .property_from_str("frame-size", "10")
            .property("complexity", 4i32)
            .property("inband-fec", true)
            .property("dtx", false)
            .property_from_str("audio-type", "restricted-lowdelay")
            .build()
            .context("Failed to create opusenc")?;

        let appsink = gst_app::AppSink::builder()
            .name("audio_appsink")
            .sync(false)
            .buffer_list(false)
            .max_buffers(1)
            .drop(true)
            .build();

        pipeline
            .add_many([
                &alsasrc,
                &audioconvert,
                &audioresample,
                &queue,
                &opusenc,
                appsink.upcast_ref(),
            ])
            .context("Failed to add elements to audio pipeline")?;

        gst::Element::link_many([
            &alsasrc,
            &audioconvert,
            &audioresample,
            &queue,
            &opusenc,
            appsink.upcast_ref(),
        ])
        .context("Failed to link audio pipeline elements")?;

        Ok(Self {
            appsink,
            control: Arc::new(AudioControl {
                pipeline,
                running: AtomicBool::new(false),
                active: parking_lot::Mutex::new(false),
                restarting: AtomicBool::new(false),
                failures: Arc::default(),
                runtime: tokio::runtime::Handle::current(),
            }),
            bus_watcher: parking_lot::Mutex::new(None),
        })
    }

    /// Starts watching the pipeline's bus. Capture itself starts with
    /// [`Self::sync_active`].
    pub fn start(&self) -> Result<()> {
        if self.control.running.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        let bus = self.control.pipeline.bus().context("Audio pipeline has no bus")?;
        let control = self.control.clone();

        let mut messages = bus.stream();
        let watcher = tokio::spawn(async move {
            let mut overruns = OverrunWindow::default();
            while let Some(msg) = messages.next().await {
                match msg.view() {
                    gst::MessageView::Error(err) => {
                        // The first one names the cause; a source without audio
                        // repeats it every second.
                        if control.failures.load(Ordering::Relaxed) <= 1 {
                            error!(
                                "GStreamer audio error from {:?}: {} ({:?})",
                                err.src().map(|s| s.path_string()),
                                err.error(),
                                err.debug()
                            );
                        }
                        control.restart("error");
                    }
                    gst::MessageView::Warning(w) => {
                        debug!(
                            "GStreamer audio warning from {:?}: {}",
                            w.src().map(|s| s.path_string()),
                            w.error()
                        );
                        let from_capture =
                            w.src().is_some_and(|s| s.path_string().contains("GstAlsaSrc"));
                        if from_capture
                            && w.error().to_string().contains("Can't record audio fast enough")
                            && overruns.record(std::time::Instant::now())
                        {
                            control.restart("capture overrun");
                        }
                    }
                    gst::MessageView::Eos(_) => control.restart("EOS"),
                    _ => {}
                }
            }
        });
        *self.bus_watcher.lock() = Some(watcher);
        Ok(())
    }

    /// Starts or stops capture and encoding to match `wanted`, which is asked
    /// once this call has its turn, so overlapping calls all end in the latest
    /// state. A pipeline that cannot start now (no audio on the HDMI input,
    /// device busy) is retried in the background for as long as it stays
    /// active.
    ///
    /// Blocks: stopping waits for the read in progress on the ALSA device, up
    /// to 10 s when the HDMI source has stopped its audio clock.
    pub fn sync_active(&self, wanted: impl FnOnce() -> bool) {
        self.control.sync_active(wanted);
    }

    pub fn stop(&self) -> Result<()> {
        self.control.running.store(false, Ordering::SeqCst);
        if let Some(watcher) = self.bus_watcher.lock().take() {
            watcher.abort();
        }

        let mut active = self.control.active.lock();
        *active = false;
        self.control
            .pipeline
            .set_state(gst::State::Null)
            .context("Failed to set audio pipeline to NULL state")?;

        info!("Audio pipeline stopped");
        Ok(())
    }

    /// Hands every encoded Opus frame to `callback` with its capture time.
    pub fn set_callback<F>(&self, mut callback: F)
    where
        F: FnMut(bytes::Bytes, std::time::Duration) + Send + 'static,
    {
        let first_frame = Arc::new(AtomicBool::new(false));
        let failures = self.control.failures.clone();

        self.appsink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |appsink| {
                    let sample = appsink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    let buffer = sample.buffer_owned().ok_or(gst::FlowError::Error)?;

                    if !first_frame.swap(true, Ordering::Relaxed) {
                        tracing::info!("First audio frame received from GStreamer");
                    }
                    failures.store(0, Ordering::Relaxed);

                    let pts = buffer.pts().unwrap_or_default().into();
                    let mapped =
                        buffer.into_mapped_buffer_readable().map_err(|_| gst::FlowError::Error)?;
                    let bytes = bytes::Bytes::from_owner(mapped);

                    crate::observability::metrics::AUDIO_FRAMES_TOTAL.inc();
                    callback(bytes, pts);

                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );
    }
}

impl Drop for AudioPipeline {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

/// Every state change of the audio pipeline goes through here.
struct AudioControl {
    pipeline: gst::Pipeline,
    /// Set from `start` to `stop`; a stopped pipeline stays stopped.
    running: AtomicBool,
    /// Whether the pipeline should be playing. The lock is held across every
    /// state change, so a restart cannot bring back a pipeline that was
    /// deactivated meanwhile. That can take seconds: never lock it on the
    /// async runtime.
    active: parking_lot::Mutex<bool>,
    /// A restart is scheduled and absorbs further requests.
    restarting: AtomicBool,
    /// Restarts since the last encoded frame. Shared with the appsink callback,
    /// which must not hold the pipeline it belongs to.
    failures: Arc<AtomicU32>,
    runtime: tokio::runtime::Handle,
}

impl AudioControl {
    fn sync_active(self: &Arc<Self>, wanted: impl FnOnce() -> bool) {
        let mut active = self.active.lock();
        let wanted = self.running.load(Ordering::SeqCst) && wanted();
        if std::mem::replace(&mut *active, wanted) == wanted {
            return;
        }
        if wanted {
            info!("audio capture started");
            self.failures.store(0, Ordering::Relaxed);
            if let Err(e) = self.pipeline.set_state(gst::State::Playing) {
                self.restart(&format!("start failed: {e}"));
            }
        } else {
            let _ = self.pipeline.set_state(gst::State::Null);
            info!("audio capture stopped");
        }
    }

    /// Takes the pipeline to NULL and back to PLAYING in a second, if it is
    /// still meant to be active then.
    fn restart(self: &Arc<Self>, reason: &str) {
        if self.restarting.swap(true, Ordering::SeqCst) {
            return;
        }
        // Once, then every minute: a source without audio fails like this
        // for as long as it is watched.
        let failures = self.failures.fetch_add(1, Ordering::Relaxed);
        if failures.is_multiple_of(60) {
            warn!(reason, failures, "restarting the audio pipeline");
        }
        let control = self.clone();
        self.runtime.spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            let _ = tokio::task::spawn_blocking(move || {
                let active = control.active.lock();
                let _ = control.pipeline.set_state(gst::State::Null);
                // Before PLAYING, or an error it causes at once is absorbed
                // and nothing retries.
                control.restarting.store(false, Ordering::SeqCst);
                if *active && let Err(e) = control.pipeline.set_state(gst::State::Playing) {
                    control.restart(&format!("start failed: {e}"));
                }
            })
            .await;
        });
    }
}

/// Counts alsasrc "can't record fast enough" warnings. More than
/// [`Self::LIMIT`] of them within [`Self::WINDOW`] means capture is not
/// keeping up (or the HDMI source stopped its audio clock) and only a restart
/// resynchronises it.
#[derive(Debug, Default)]
pub struct OverrunWindow {
    started: Option<std::time::Instant>,
    count: u32,
}

impl OverrunWindow {
    pub const WINDOW: std::time::Duration = std::time::Duration::from_secs(2);
    pub const LIMIT: u32 = 10;

    /// Records one warning. Returns whether the pipeline should be restarted.
    pub fn record(&mut self, now: std::time::Instant) -> bool {
        if self.started.is_none_or(|t| now.duration_since(t) > Self::WINDOW) {
            self.started = Some(now);
            self.count = 0;
        }
        self.count += 1;
        self.count > Self::LIMIT
    }
}

/// Finds audio that was lost between two encoded frames, from their capture
/// times.
///
/// RTP timestamps are otherwise counted from the frames that are sent, so every
/// lost sample makes all later audio look late to the browser. It answers by
/// buffering more: 5% loss was measured to push its audio buffer target from 20
/// to 200 ms.
#[derive(Debug, Default)]
pub struct AudioTimeline {
    next: std::time::Duration,
}

impl AudioTimeline {
    /// Records a frame of length `duration` captured at `pts`. Returns how much
    /// audio is missing before it, once that is at least half a frame. A `pts`
    /// that goes backwards comes from a restarted pipeline and starts over.
    pub fn gap_before(
        &mut self,
        pts: std::time::Duration,
        duration: std::time::Duration,
    ) -> Option<std::time::Duration> {
        let gap = pts.checked_sub(self.next).filter(|gap| *gap >= duration / 2);
        let restarted = pts + duration / 2 <= self.next;
        self.next = if gap.is_some() || restarted { pts } else { self.next } + duration;
        gap
    }
}

pub struct PipelineManager {
    video: VideoPipeline,
    audio: Option<Arc<AudioPipeline>>,
}

impl PipelineManager {
    pub fn new(video_config: VideoConfig, audio_config: Option<AudioConfig>) -> Result<Self> {
        gst::init().context("Failed to initialize GStreamer")?;

        let video = VideoPipeline::new(video_config)?;
        let audio = audio_config.map(AudioPipeline::new).transpose()?.map(Arc::new);

        Ok(Self { video, audio })
    }

    pub fn start(&self) -> Result<()> {
        self.video.start()?;
        if let Some(audio) = &self.audio {
            if let Err(e) = audio.start() {
                warn!("Audio pipeline failed to start (continuing without audio): {e:#}");
            }
        }
        Ok(())
    }

    pub fn audio(&self) -> Option<Arc<AudioPipeline>> {
        self.audio.clone()
    }

    pub fn stop(&self) -> Result<()> {
        self.video.stop()?;
        if let Some(audio) = &self.audio {
            audio.stop()?;
        }
        Ok(())
    }

    pub fn is_video_running(&self) -> bool {
        self.video.is_running()
    }

    pub fn set_video_callback<F>(&self, callback: F)
    where
        F: FnMut(bytes::Bytes, u64) + Send + 'static,
    {
        self.video.set_frame_callback(callback);
    }

    pub fn set_state_callback<F>(&self, callback: F) -> Result<()>
    where
        F: FnMut(VideoInputState) + Send + 'static,
    {
        self.video.set_state_callback(callback)
    }

    pub fn set_audio_callback<F>(&self, callback: F)
    where
        F: FnMut(bytes::Bytes, std::time::Duration) + Send + 'static,
    {
        if let Some(audio) = &self.audio {
            audio.set_callback(callback);
        }
    }

    pub fn set_video_bitrate(&self, bitrate: u32, max_bitrate: u32) -> Result<()> {
        if let Some(encoder) = self
            .video
            .pipeline
            .by_name("mpph264enc")
            .or_else(|| self.video.pipeline.by_name("mpph265enc"))
        {
            encoder.set_property("bps", bitrate);
            encoder.set_property("bps-max", max_bitrate);
            Ok(())
        } else {
            anyhow::bail!("Video encoder not found in pipeline")
        }
    }

    /// Switches the H.264 encoder's profile; mpph264enc applies it from the
    /// next frame. A no-op when the pipeline encodes another codec.
    pub fn set_h264_profile(&self, profile: H264Profile) {
        if let Some(encoder) = self.video.pipeline.by_name("mpph264enc") {
            encoder.set_property_from_str("profile", profile.as_gst_str());
        }
    }

    pub fn request_raw_frame(&self) -> tokio::sync::oneshot::Receiver<gst::Sample> {
        self.video.request_raw_frame()
    }

    /// Raw frames captured since this pipeline was built.
    pub fn raw_frames(&self) -> u64 {
        self.video.raw_frames.load(Ordering::Relaxed)
    }

    /// The caps the capture source negotiated, once it has.
    pub fn capture_caps(&self) -> Option<String> {
        self.video.capture_src.static_pad("src")?.current_caps().map(|c| c.to_string())
    }

    /// The format the capture source negotiated, as a ready video state.
    pub fn capture_state(&self) -> Option<VideoInputState> {
        let caps = self.video.capture_src.static_pad("src")?.current_caps()?;
        let info = gst_video::VideoInfo::from_caps(&caps).ok()?;
        let fps = info.fps();
        Some(VideoInputState {
            ready: true,
            error: None,
            width: info.width(),
            height: info.height(),
            frame_per_second: fps.numer() as f64 / fps.denom().max(1) as f64,
        })
    }

    /// Requests an IDR from the encoder.
    ///
    /// The request carries the current running time. An "as soon as possible"
    /// request (no running time) only works once per pipeline: GstVideoEncoder
    /// keeps it pending until the encoder outputs a frame flagged as a sync
    /// point, which the MPP encoder never does, and while one is pending it
    /// ignores every later ASAP request. Timed requests are only compared with
    /// the last forced request, so each one goes through.
    ///
    /// Requests are skipped while an earlier one is still waiting for its IDR
    /// (up to a GOP), so a burst of browser PLIs costs one keyframe, and so
    /// the encoder's never-cleared request queue grows by a few entries per
    /// session rather than per PLI.
    pub fn force_keyframe(&self) {
        {
            let requested_at = self.video.keyframe_requested_at.lock();
            if requested_at.is_some_and(|at| at.elapsed() < std::time::Duration::from_secs(1)) {
                debug!("keyframe already requested, waiting for it");
                return;
            }
        }
        if self
            .video
            .keyframe_forced_at
            .lock()
            .is_some_and(|at| at.elapsed() < KEYFRAME_MIN_INTERVAL)
        {
            debug!("keyframe forced recently, skipping request");
            return;
        }
        self.force_keyframe_now();
    }

    /// Like [`Self::force_keyframe`] but never coalesced: a new viewer needs
    /// an IDR encoded after its connection is up, even if one is in flight.
    pub fn force_keyframe_now(&self) {
        *self.video.keyframe_forced_at.lock() = Some(std::time::Instant::now());
        self.video.keyframe_requested_at.lock().get_or_insert_with(std::time::Instant::now);
        let mut builder = gst_video::UpstreamForceKeyUnitEvent::builder().all_headers(true);
        if let Some(running_time) = self.video.encoder.current_running_time() {
            builder = builder.running_time(running_time);
        }
        let handled = self.video.encoder.send_event(builder.build());
        info!(handled, "keyframe requested");
        if !handled {
            warn!("force-keyframe event was not handled by encoder");
        }
    }

    /// Resumes encoding for a viewer (with a keyframe so it can decode at once)
    /// or pauses it when nobody is watching.
    pub fn set_encoding_active(&self, active: bool) {
        if self.video.set_encoding_active(active) && active {
            self.force_keyframe_now();
        }
    }
}

/// Keeps a viewer's decoder consistent when an encoded frame has to be dropped.
///
/// Every H.264 P frame references the one before it, and a frame dropped before
/// packetisation leaves no gap in the RTP sequence numbers, so the browser
/// neither notices nor asks for a keyframe: it shows a broken or frozen picture
/// until the next periodic IDR, up to a whole GOP later. After a drop the gate
/// therefore holds back every frame until the next keyframe, and tells the
/// caller to request one.
#[derive(Debug, Default)]
pub struct FrameGate {
    awaiting_keyframe: bool,
}

impl FrameGate {
    /// Whether the next frame may be sent. `is_keyframe` is only evaluated
    /// while the gate is waiting for one.
    pub fn admit(&mut self, is_keyframe: impl FnOnce() -> bool) -> bool {
        if self.awaiting_keyframe && is_keyframe() {
            self.awaiting_keyframe = false;
        }
        !self.awaiting_keyframe
    }

    /// Records that an admitted frame could not be sent. Returns whether a
    /// keyframe must be requested now (once per gap).
    pub fn frame_dropped(&mut self) -> bool {
        !std::mem::replace(&mut self.awaiting_keyframe, true)
    }
}

/// Whether an Annex B H.264 access unit is an IDR: the first slice NAL found
/// is type 5. Stops at the first slice, so a P frame costs only its headers.
pub fn contains_h264_idr(data: &[u8]) -> bool {
    for w in data.windows(4) {
        if w[0] == 0 && w[1] == 0 && w[2] == 1 {
            match w[3] & 0x1f {
                5 => return true,
                1 => return false,
                _ => {}
            }
        }
    }
    false
}

/// The profile_idc of the first SPS in an Annex B access unit, if any comes
/// before the first slice.
fn h264_sps_profile_idc(data: &[u8]) -> Option<u8> {
    for (i, w) in data.windows(4).enumerate() {
        if w[0] == 0 && w[1] == 0 && w[2] == 1 {
            match w[3] & 0x1f {
                7 => return data.get(i + 4).copied(),
                1 | 5 => return None,
                _ => {}
            }
        }
    }
    None
}

/// A JPEG encoder pipeline kept across screenshots. mppjpegenc copies each
/// input frame into a dma-heap buffer that is not released when its pipeline is
/// torn down, so building a pipeline per screenshot leaked one raw frame
/// (12 MB at 4K) per call. Rebuilt only when the input caps change or an
/// encode fails.
struct JpegEncoder {
    pipeline: gst::Pipeline,
    appsrc: gst_app::AppSrc,
    appsink: gst_app::AppSink,
    caps: gst::Caps,
}

static JPEG_ENCODER: parking_lot::Mutex<Option<JpegEncoder>> = parking_lot::Mutex::new(None);

impl JpegEncoder {
    fn new(caps: &gst::Caps) -> Result<Self> {
        let encoder = gst::ElementFactory::make("mppjpegenc")
            .build()
            .or_else(|_| gst::ElementFactory::make("jpegenc").build())
            .context("No JPEG encoder available (mppjpegenc or jpegenc)")?;

        let pipeline = gst::Pipeline::new();
        let appsrc = gst_app::AppSrc::builder().caps(caps).format(gst::Format::Time).build();
        let videoconvert = gst::ElementFactory::make("videoconvert")
            .build()
            .context("Failed to create videoconvert")?;
        let appsink = gst_app::AppSink::builder().sync(false).build();

        pipeline
            .add_many([appsrc.upcast_ref(), &videoconvert, &encoder, appsink.upcast_ref()])
            .context("Failed to add elements to JPEG pipeline")?;
        gst::Element::link_many([
            appsrc.upcast_ref(),
            &videoconvert,
            &encoder,
            appsink.upcast_ref(),
        ])
        .context("Failed to link JPEG pipeline elements")?;

        pipeline
            .set_state(gst::State::Playing)
            .context("Failed to set JPEG pipeline to PLAYING state")?;
        Ok(Self { pipeline, appsrc, appsink, caps: caps.clone() })
    }

    fn encode(&self, sample: &gst::Sample) -> Result<gst::Sample> {
        self.appsrc.push_sample(sample).map_err(|e| anyhow::anyhow!("push raw frame: {e:?}"))?;
        self.appsink
            .try_pull_sample(gst::ClockTime::from_seconds(5))
            .context("JPEG encode produced no output within 5s")
    }
}

impl Drop for JpegEncoder {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

pub fn encode_jpeg(sample: &gst::Sample) -> Result<bytes::Bytes> {
    let caps = sample.caps_owned().context("Raw frame has no caps")?;
    let encoded = {
        let mut slot = JPEG_ENCODER.lock();
        if slot.as_ref().is_none_or(|enc| enc.caps != caps) {
            // Drop the old pipeline before building its replacement.
            *slot = None;
            *slot = Some(JpegEncoder::new(&caps)?);
        }
        let encoded = match slot.as_ref() {
            Some(enc) => enc.encode(sample),
            None => Err(anyhow::anyhow!("JPEG encoder unavailable")),
        };
        if encoded.is_err() {
            // A late output from a failed encode must not answer the next request.
            *slot = None;
        }
        encoded
    };

    let buffer = encoded?.buffer_owned().context("JPEG sample has no buffer")?;
    let mapped = buffer
        .into_mapped_buffer_readable()
        .map_err(|_| anyhow::anyhow!("Failed to map JPEG buffer"))?;
    Ok(bytes::Bytes::from_owner(mapped))
}
