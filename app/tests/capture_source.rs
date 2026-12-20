use std::time::{Duration, Instant};

use rustkvm::hardware::v4l2::{
    DvTimings, NoTimings, RelockVerdict, RelockWatch, SignalVerdict, SignalWatch, parse_bt_timings,
    parse_pix_format,
};

const NV12: u32 = u32::from_le_bytes(*b"NV12");

fn put(buf: &mut [u8], offset: usize, value: u32) {
    buf[offset..offset + 4].copy_from_slice(&value.to_ne_bytes());
}

#[test]
fn parses_mplane_and_single_plane_formats() {
    let mut fmt = [0u8; 200];
    put(&mut fmt, 0, 3840);
    put(&mut fmt, 4, 2160);
    put(&mut fmt, 8, NV12);
    put(&mut fmt, 20, 12_441_600);
    put(&mut fmt, 24, 3840);
    let mp = parse_pix_format(true, &fmt);
    assert_eq!(
        (mp.width, mp.height, mp.bytesperline, mp.sizeimage),
        (3840, 2160, 3840, 12_441_600)
    );
    assert_eq!(mp.fourcc_str(), "NV12");

    let mut fmt = [0u8; 200];
    put(&mut fmt, 0, 1920);
    put(&mut fmt, 4, 1080);
    put(&mut fmt, 8, NV12);
    put(&mut fmt, 16, 1920);
    put(&mut fmt, 20, 3_110_400);
    let sp = parse_pix_format(false, &fmt);
    assert_eq!((sp.width, sp.bytesperline, sp.sizeimage), (1920, 1920, 3_110_400));
}

#[test]
fn parses_bt_timings() {
    let mut data = [0u8; 128];
    put(&mut data, 0, 3840);
    put(&mut data, 4, 2160);
    data[16..24].copy_from_slice(&594_000_000u64.to_ne_bytes());
    let t = parse_bt_timings(&data);
    assert_eq!(
        t,
        DvTimings { width: 3840, height: 2160, interlaced: false, pixelclock: 594_000_000 }
    );
}

/// Feeds one event per second, like the relock loop seen on the T6, and
/// returns the verdict of each second.
fn storm(watch: &mut RelockWatch, start: Instant, secs: u64) -> Vec<RelockVerdict> {
    (0..secs).map(|s| watch.observe(start + Duration::from_secs(s), 1)).collect()
}

#[test]
fn a_replug_or_mode_change_is_not_a_storm() {
    let mut watch = RelockWatch::default();
    let t = Instant::now();
    for s in 0..3 {
        assert_eq!(watch.observe(t + Duration::from_secs(s), 1), RelockVerdict::Quiet);
    }
    for s in 3..60 {
        assert_eq!(watch.observe(t + Duration::from_secs(s), 0), RelockVerdict::Quiet);
    }
}

#[test]
fn a_relock_loop_triggers_a_replug_then_backs_off() {
    let mut watch = RelockWatch::default();
    let t = Instant::now();
    let verdicts = storm(&mut watch, t, 120);
    let replugs: Vec<_> = verdicts
        .iter()
        .enumerate()
        .filter_map(|(s, v)| match v {
            RelockVerdict::Replug { attempt, .. } => Some((s, *attempt)),
            _ => None,
        })
        .collect();
    // First replug once the window holds THRESHOLD events, the next ones
    // 30 s and then 60 s later.
    assert_eq!(replugs, vec![(5, 1), (35, 2), (95, 3)]);
    assert!(matches!(verdicts[20], RelockVerdict::Storm { .. }));
}

#[test]
fn backoff_resets_after_the_input_settles() {
    let mut watch = RelockWatch::default();
    let t = Instant::now();
    storm(&mut watch, t, 6);
    let later = t + Duration::from_secs(6) + RelockWatch::SETTLE;
    assert_eq!(watch.observe(later, 0), RelockVerdict::Quiet);
    let verdicts = storm(&mut watch, later + Duration::from_secs(1), 6);
    assert_eq!(verdicts[5], RelockVerdict::Replug { events: 6, attempt: 1 });
}

fn mode(width: u32, height: u32) -> Result<DvTimings, NoTimings> {
    Ok(DvTimings { width, height, interlaced: false, pixelclock: 148_500_000 })
}

/// One supervisor tick every 2 s, like the video supervisor.
fn tick(start: Instant, n: u64) -> Instant {
    start + Duration::from_secs(2 * n)
}

#[test]
fn frames_in_the_receivers_mode_are_live() {
    let mut watch = SignalWatch::default();
    let t = Instant::now();
    for n in 0..10 {
        let v = watch.observe(tick(t, n), true, Some((1920, 1080)), mode(1920, 1080));
        assert_eq!(v, SignalVerdict::Live);
    }
}

#[test]
fn a_mode_change_with_frames_still_flowing_rebuilds() {
    // The Pi switched from 640x480 to 1080p; the old pipeline kept capturing
    // 640x480 frames and nothing rebuilt it.
    let mut watch = SignalWatch::default();
    let t = Instant::now();
    assert_eq!(
        watch.observe(tick(t, 0), true, Some((640, 480)), mode(640, 480)),
        SignalVerdict::Live
    );
    assert_eq!(
        watch.observe(tick(t, 1), true, Some((640, 480)), mode(1920, 1080)),
        SignalVerdict::Settling
    );
    let SignalVerdict::ModeChanged { captured, timings, attempt } =
        watch.observe(tick(t, 2), true, Some((640, 480)), mode(1920, 1080))
    else {
        panic!("expected a rebuild");
    };
    assert_eq!((captured, (timings.width, timings.height), attempt), ((640, 480), (1920, 1080), 1));
    // The rebuilt pipeline negotiates, then captures the new mode.
    assert_eq!(watch.observe(tick(t, 3), true, None, mode(1920, 1080)), SignalVerdict::Live);
    assert_eq!(
        watch.observe(tick(t, 4), true, Some((1920, 1080)), mode(1920, 1080)),
        SignalVerdict::Live
    );
}

#[test]
fn a_single_odd_reading_is_not_a_mode_change() {
    let mut watch = SignalWatch::default();
    let t = Instant::now();
    for n in 0..20 {
        let timings = if n % 3 == 0 { mode(1280, 720) } else { mode(1920, 1080) };
        let v = watch.observe(tick(t, n), true, Some((1920, 1080)), timings);
        assert!(matches!(v, SignalVerdict::Live | SignalVerdict::Settling), "tick {n}: {v:?}");
    }
}

#[test]
fn a_mode_rebuild_that_does_not_take_backs_off_then_gives_up() {
    let mut watch = SignalWatch::default();
    let t = Instant::now();
    let verdicts: Vec<_> = (0..200)
        .map(|n| watch.observe(tick(t, n), true, Some((640, 480)), mode(1920, 1080)))
        .collect();
    let rebuilds: Vec<_> = verdicts
        .iter()
        .enumerate()
        .filter_map(|(n, v)| match v {
            SignalVerdict::ModeChanged { attempt, .. } => Some((n, *attempt)),
            _ => None,
        })
        .collect();
    // Confirmed on the second tick, then 10 s and 20 s apart.
    assert_eq!(rebuilds, vec![(1, 1), (6, 2), (16, 3)]);
    let stuck: Vec<_> = verdicts
        .iter()
        .enumerate()
        .filter(|(_, v)| matches!(v, SignalVerdict::ModeStuck { .. }))
        .map(|(n, _)| n)
        .collect();
    assert_eq!(stuck.len(), 1, "{stuck:?}");
    // Once given up the old format is reported again rather than nothing.
    assert_eq!(verdicts[199], SignalVerdict::Live);
}

#[test]
fn interlaced_modes_are_not_compared() {
    let mut watch = SignalWatch::default();
    let t = Instant::now();
    let interlaced =
        Ok(DvTimings { width: 1920, height: 1080, interlaced: true, pixelclock: 74_250_000 });
    for n in 0..10 {
        assert_eq!(
            watch.observe(tick(t, n), true, Some((1920, 540)), interlaced),
            SignalVerdict::Live
        );
    }
}

#[test]
fn a_short_dropout_is_not_reported_as_lost() {
    let mut watch = SignalWatch::default();
    let t = Instant::now();
    let captured = Some((640, 480));
    assert_eq!(watch.observe(tick(t, 0), true, captured, mode(640, 480)), SignalVerdict::Live);
    assert_eq!(
        watch.observe(tick(t, 1), false, captured, Err(NoTimings::NoLock)),
        SignalVerdict::NoSignal { report: false }
    );
    assert_eq!(watch.observe(tick(t, 2), true, captured, mode(640, 480)), SignalVerdict::Live);
    assert_eq!(
        watch.observe(tick(t, 3), false, captured, Err(NoTimings::NoLink)),
        SignalVerdict::NoSignal { report: false }
    );
}

#[test]
fn a_lasting_loss_is_reported_on_the_third_tick() {
    let mut watch = SignalWatch::default();
    let t = Instant::now();
    let verdicts: Vec<_> = (0..5)
        .map(|n| watch.observe(tick(t, n), false, Some((1920, 1080)), Err(NoTimings::NoLink)))
        .collect();
    assert_eq!(
        verdicts,
        vec![
            SignalVerdict::NoSignal { report: false },
            SignalVerdict::NoSignal { report: false },
            SignalVerdict::NoSignal { report: true },
            SignalVerdict::NoSignal { report: true },
            SignalVerdict::NoSignal { report: true },
        ]
    );
}

#[test]
fn an_unexplained_query_failure_is_left_to_the_stall_check() {
    let mut watch = SignalWatch::default();
    let t = Instant::now();
    for n in 0..5 {
        assert_eq!(
            watch.observe(tick(t, n), false, Some((1920, 1080)), Err(NoTimings::Unknown)),
            SignalVerdict::NoFrames
        );
    }
}
