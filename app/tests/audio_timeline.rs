use std::time::Duration;

use rustkvm::pipeline::AudioTimeline;

const FRAME: Duration = Duration::from_millis(10);

fn ms(ms: u64) -> Duration {
    Duration::from_millis(ms)
}

#[test]
fn contiguous_frames_have_no_gap() {
    let mut timeline = AudioTimeline::default();
    for i in 0..100 {
        // Capture times are rounded to samples, never exactly 10 ms apart.
        let pts = ms(i * 10) + Duration::from_micros(i % 3 * 20);
        assert_eq!(timeline.gap_before(pts, FRAME), None);
    }
}

#[test]
fn a_lost_frame_is_reported_once() {
    let mut timeline = AudioTimeline::default();
    assert_eq!(timeline.gap_before(ms(0), FRAME), None);
    assert_eq!(timeline.gap_before(ms(30), FRAME), Some(ms(20)));
    assert_eq!(timeline.gap_before(ms(40), FRAME), None);
}

#[test]
fn small_losses_add_up_until_they_count() {
    let mut timeline = AudioTimeline::default();
    assert_eq!(timeline.gap_before(ms(0), FRAME), None);
    assert_eq!(timeline.gap_before(ms(13), FRAME), None);
    assert_eq!(timeline.gap_before(ms(26), FRAME), Some(ms(6)));
}

#[test]
fn a_restarted_pipeline_starts_over() {
    let mut timeline = AudioTimeline::default();
    assert_eq!(timeline.gap_before(ms(0), FRAME), None);
    assert_eq!(timeline.gap_before(ms(10), FRAME), None);
    assert_eq!(timeline.gap_before(ms(5_000), FRAME), Some(ms(4_980)));
    assert_eq!(timeline.gap_before(ms(0), FRAME), None);
    assert_eq!(timeline.gap_before(ms(10), FRAME), None);
    assert_eq!(timeline.gap_before(ms(40), FRAME), Some(ms(20)));
}
