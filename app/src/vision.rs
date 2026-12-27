use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use gstreamer as gst;
use gstreamer_video as gst_video;
use gstreamer_video::VideoFrameExt;
use once_cell::sync::Lazy;
use rkvm_vision::signature::{StableWatch, fingerprint, luma_grid};
use rkvm_vision::{
    Detail, Engine, Needle, Nv12Frame, OcrOptions, OcrResult, Rect, TextMatch, Timings,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, OwnedMutexGuard};
use tokio::time::Instant;

/// Models, dictionary and (optionally) `librknnrt.so`; see docs/vision.md.
pub const MODEL_DIR: &str = "/userdata/rustkvm/vision";

const STABLE_GRID: (usize, usize) = (32, 18);
/// A caret blinking in one cell moves its mean by about 1.
const STABLE_THRESHOLD: u8 = 3;
const STABLE_POLL: Duration = Duration::from_millis(200);

static ENGINE: Lazy<Mutex<Option<Arc<Engine>>>> = Lazy::new(|| Mutex::new(None));

/// The last read: reused while the screen stays pixel-identical and the
/// options match.
struct LastRead {
    fingerprint: u64,
    options: OcrOptions,
    result: OcrResult,
}

static LAST_READ: Lazy<parking_lot::Mutex<Option<LastRead>>> =
    Lazy::new(|| parking_lot::Mutex::new(None));

/// Loads the OCR engine on first use; a failed load is retried next time.
async fn engine() -> Result<Arc<Engine>> {
    let mut slot = ENGINE.lock().await;
    if let Some(engine) = slot.as_ref() {
        return Ok(engine.clone());
    }
    let engine = tokio::task::spawn_blocking(|| Engine::load(Path::new(MODEL_DIR)))
        .await
        .map_err(|e| anyhow!("join error: {e}"))?
        .context("OCR engine unavailable (see docs/vision.md)")?;
    let engine = Arc::new(engine);
    *slot = Some(engine.clone());
    Ok(engine)
}

/// Reads the screen text, or returns the previous read (`cached: true`)
/// when the screen, or the region read, has not changed by a single pixel
/// since then.
pub async fn read_screen_text(options: OcrOptions) -> Result<OcrResult> {
    let engine = engine().await?;
    if let Some(stable_ms) = options.wait_stable_ms {
        wait_screen_stable(WaitStableParams {
            timeout_ms: stable_ms.saturating_mul(3).max(WaitStableParams::default().timeout_ms),
            stable_ms,
        })
        .await?;
    }
    let buffer = FRAME_COPY.clone().lock_owned().await;
    let sample = crate::video::capture_raw_frame().await?;
    read_frame(engine, sample, buffer, OcrOptions { wait_stable_ms: None, ..options }).await
}

/// Reads the text of one captured frame.
async fn read_frame(
    engine: Arc<Engine>,
    sample: gst::Sample,
    mut buffer: OwnedMutexGuard<Vec<u8>>,
    options: OcrOptions,
) -> Result<OcrResult> {
    tokio::task::spawn_blocking(move || {
        let started = std::time::Instant::now();
        let (width, height) = copy_nv12(&sample, &mut buffer)?;
        // The capture driver has a handful of buffers; give this one back
        // before the slow part instead of keeping it for the whole read.
        drop(sample);
        let (y, uv) = buffer.split_at(width as usize * height as usize);
        let full = Rect::new(0, 0, width, height);
        let area = options.region.and_then(|r| r.clamp_to(width, height)).unwrap_or(full);
        let print = fingerprint(y, width as usize, area);
        let copy_ms = elapsed_ms(started);
        if let Some(last) = LAST_READ.lock().as_ref()
            && last.fingerprint == print
            && last.options == options
        {
            return Ok(OcrResult {
                cached: true,
                timings: Timings { total_ms: elapsed_ms(started), ..Timings::default() },
                ..last.result.clone()
            });
        }
        let frame = Nv12Frame::new(width, height, y, width as usize, uv, width as usize)?;
        let mut result = engine.ocr(&frame, &options)?;
        result.timings.prepare_ms += copy_ms;
        result.timings.total_ms += copy_ms;
        *LAST_READ.lock() = Some(LastRead { fingerprint: print, options, result: result.clone() });
        Ok(result)
    })
    .await
    .map_err(|e| anyhow!("join error: {e}"))?
}

fn elapsed_ms(since: std::time::Instant) -> u32 {
    since.elapsed().as_millis().min(u128::from(u32::MAX)) as u32
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FindTextParams {
    pub text: String,
    #[serde(default)]
    pub detail: Detail,
    #[serde(default)]
    pub region: Option<Rect>,
}

pub async fn find_screen_text(params: FindTextParams) -> Result<Vec<TextMatch>> {
    let needle = needle(&params.text)?;
    let result = read_screen_text(OcrOptions {
        detail: params.detail,
        region: params.region,
        ..OcrOptions::default()
    })
    .await?;
    Ok(needle.find_in(&result.lines))
}

fn needle(text: &str) -> Result<Needle> {
    Needle::new(text).context("text must not be empty")
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WaitForTextParams {
    pub text: String,
    #[serde(default)]
    pub detail: Detail,
    #[serde(default)]
    pub region: Option<Rect>,
    #[serde(default = "default_wait_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default = "default_wait_interval_ms")]
    pub interval_ms: u64,
}

fn default_wait_timeout_ms() -> u64 {
    10_000
}

fn default_wait_interval_ms() -> u64 {
    500
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WaitForTextResult {
    pub found: bool,
    pub waited_ms: u64,
    /// Reads made, including ones answered from the cache.
    pub reads: u32,
    pub matches: Vec<TextMatch>,
}

/// Reads the screen until `text` shows up or `timeout_ms` passes. Unchanged
/// screens are answered from the last read, so polling costs a capture.
///
/// A missing picture is part of what this waits through: a rebooting machine
/// drops the HDMI signal and comes back in another mode. It is an error only
/// if there is still no picture when the time is up.
pub async fn wait_for_text(params: WaitForTextParams) -> Result<WaitForTextResult> {
    let needle = needle(&params.text)?;
    let timeout = Duration::from_millis(params.timeout_ms.clamp(100, 300_000));
    let interval = Duration::from_millis(params.interval_ms.clamp(100, 10_000));
    let options =
        OcrOptions { detail: params.detail, region: params.region, ..OcrOptions::default() };
    let engine = engine().await?;
    let started = Instant::now();
    let mut reads = 0;
    loop {
        let buffer = FRAME_COPY.clone().lock_owned().await;
        let read = match crate::video::capture_raw_frame().await {
            Ok(sample) => {
                let result = read_frame(engine.clone(), sample, buffer, options.clone()).await?;
                reads += 1;
                Ok(needle.find_in(&result.lines))
            }
            Err(e) => {
                drop(buffer);
                Err(e)
            }
        };
        let waited_ms = started.elapsed().as_millis() as u64;
        let timed_out = started.elapsed() >= timeout;
        match read {
            Ok(matches) if timed_out || !matches.is_empty() => {
                let found = !matches.is_empty();
                return Ok(WaitForTextResult { found, waited_ms, reads, matches });
            }
            Err(e) if timed_out => {
                return Err(e.context(format!("text not found in {waited_ms} ms")));
            }
            _ => tokio::time::sleep(interval).await,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WaitStableParams {
    pub timeout_ms: u64,
    pub stable_ms: u64,
}

impl Default for WaitStableParams {
    fn default() -> Self {
        Self { timeout_ms: 10_000, stable_ms: 1_000 }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WaitStableResult {
    pub stable: bool,
    pub waited_ms: u64,
}

/// Waits until the screen has not changed for `stable_ms`, or `timeout_ms`.
/// Losing the picture counts as a change, see [`wait_for_text`].
pub async fn wait_screen_stable(params: WaitStableParams) -> Result<WaitStableResult> {
    let timeout = Duration::from_millis(params.timeout_ms.clamp(100, 120_000));
    let stable_for = Duration::from_millis(params.stable_ms.clamp(100, 60_000));
    let started = Instant::now();
    let mut watch = StableWatch::new(STABLE_THRESHOLD);
    loop {
        let quiet = match crate::video::capture_raw_frame().await {
            Ok(sample) => {
                let grid = tokio::task::spawn_blocking(move || luma_grid_from_sample(&sample))
                    .await
                    .map_err(|e| anyhow!("join error: {e}"))??;
                Ok(watch.observe(std::time::Instant::now(), grid))
            }
            Err(e) => {
                watch.reset();
                Err(e)
            }
        };
        let waited_ms = started.elapsed().as_millis() as u64;
        let timed_out = started.elapsed() >= timeout;
        match quiet {
            Ok(quiet) if quiet >= stable_for => {
                return Ok(WaitStableResult { stable: true, waited_ms });
            }
            Ok(_) if timed_out => return Ok(WaitStableResult { stable: false, waited_ms }),
            Err(e) if timed_out => {
                return Err(e.context(format!("screen not stable in {waited_ms} ms")));
            }
            _ => tokio::time::sleep(STABLE_POLL).await,
        }
    }
}

fn nv12_frame(sample: &gst::Sample) -> Result<gst_video::VideoFrameRef<&gst::BufferRef>> {
    let caps = sample.caps().context("raw frame has no caps")?;
    let info = gst_video::VideoInfo::from_caps(caps).context("raw frame caps")?;
    if info.format() != gst_video::VideoFormat::Nv12 {
        bail!("raw frame is {:?}, expected NV12", info.format());
    }
    let buffer = sample.buffer().context("raw frame has no buffer")?;
    gst_video::VideoFrameRef::from_buffer_ref_readable(buffer, &info)
        .map_err(|e| anyhow!("map raw frame: {e}"))
}

fn plane<'a>(
    frame: &'a gst_video::VideoFrameRef<&gst::BufferRef>,
    index: u32,
) -> Result<(&'a [u8], usize)> {
    let data = frame.plane_data(index).map_err(|e| anyhow!("raw frame plane {index}: {e}"))?;
    let stride = frame.plane_stride().get(index as usize).copied().unwrap_or(0);
    Ok((data, usize::try_from(stride).context("negative stride")?))
}

/// The frame being read, reused across reads: one 4K frame is 12 MB. Taken
/// before the frame is captured, so reads that queue up behind another one
/// see the screen as it is when their turn comes, and none of them keeps a
/// capture buffer while it waits.
static FRAME_COPY: Lazy<Arc<Mutex<Vec<u8>>>> = Lazy::new(Arc::default);

/// Copies the frame of `sample` into `copy` as NV12 without row padding and
/// returns its size.
///
/// The capture buffer is uncached DMA memory: bilinear sampling straight
/// from it reads every byte from DRAM, which is several times slower than
/// one streaming row copy into a reused buffer and sampling from that.
fn copy_nv12(sample: &gst::Sample, copy: &mut Vec<u8>) -> Result<(u32, u32)> {
    let frame = nv12_frame(sample)?;
    let (w, h) = (frame.width() as usize, frame.height() as usize);
    let (y, y_stride) = plane(&frame, 0)?;
    let (uv, uv_stride) = plane(&frame, 1)?;
    copy.resize(w * h * 3 / 2, 0);
    let (y_copy, uv_copy) = copy.split_at_mut(w * h);
    for (dst, src) in y_copy.chunks_exact_mut(w).zip(y.chunks(y_stride)) {
        dst.copy_from_slice(src.get(..w).context("short luma row")?);
    }
    for (dst, src) in uv_copy.chunks_exact_mut(w).zip(uv.chunks(uv_stride)) {
        dst.copy_from_slice(src.get(..w).context("short chroma row")?);
    }
    Ok((frame.width(), frame.height()))
}

fn luma_grid_from_sample(sample: &gst::Sample) -> Result<Vec<u8>> {
    let frame = nv12_frame(sample)?;
    let (y, stride) = plane(&frame, 0)?;
    let (cols, rows) = STABLE_GRID;
    Ok(luma_grid(y, stride, frame.width() as usize, frame.height() as usize, cols, rows))
}
