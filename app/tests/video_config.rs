use rustkvm::cli::VideoEncoder;
use rustkvm::pipeline::VideoConfig;

fn config(bitrate: u32, max_bitrate: u32) -> VideoConfig {
    VideoConfig { bitrate, max_bitrate, ..Default::default() }
}

#[test]
fn stream_quality_scales_the_configured_bitrates() {
    let half = config(8_000_000, 12_000_000).with_stream_quality(0.5);
    assert_eq!((half.bitrate, half.max_bitrate), (4_000_000, 6_000_000));

    let full = config(8_000_000, 12_000_000).with_stream_quality(1.0);
    assert_eq!((full.bitrate, full.max_bitrate), (8_000_000, 12_000_000));
}

#[test]
fn stream_quality_never_reaches_zero_bitrate() {
    let lowest = config(20_000_000, 60_000_000).with_stream_quality(0.0);
    assert_eq!((lowest.bitrate, lowest.max_bitrate), (2_000_000, 6_000_000));
}

#[test]
fn gop_defaults_by_codec_and_honours_the_configured_length() {
    let gop = |gop_size, encoder| VideoConfig { gop_size, encoder, ..Default::default() }.gop();
    assert_eq!(gop(None, VideoEncoder::H264), 18_000);
    assert_eq!(gop(None, VideoEncoder::H265), 600);
    assert_eq!(gop(Some(120), VideoEncoder::H264), 120);
    assert_eq!(gop(Some(-1), VideoEncoder::H264), 60, "-1 means one IDR per second");
}
