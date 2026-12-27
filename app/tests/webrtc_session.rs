use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use rustkvm::state::AppState;
use rustkvm::video;
use rustkvm::webrtc::{SessionConfig, get_active_session_count, new_session};
use webrtc::api::APIBuilder;
use webrtc::api::media_engine::MediaEngine;
use webrtc::data_channel::data_channel_message::DataChannelMessage;
use webrtc::peer_connection::RTCPeerConnection;
use webrtc::peer_connection::configuration::RTCConfiguration;
use webrtc::peer_connection::sdp::session_description::RTCSessionDescription;
use webrtc::rtp_transceiver::RTCRtpTransceiverInit;
use webrtc::rtp_transceiver::rtp_codec::{RTCRtpHeaderExtensionCapability, RTPCodecType};
use webrtc::rtp_transceiver::rtp_transceiver_direction::RTCRtpTransceiverDirection;

const PLAYOUT_DELAY_URI: &str = "http://www.webrtc.org/experiments/rtp-hdrext/playout-delay";

/// A browser stand-in: receives video and audio and opens the `rpc` channel.
struct Viewer {
    pc: RTCPeerConnection,
    notices: tokio::sync::mpsc::UnboundedReceiver<String>,
}

impl Viewer {
    async fn new() -> Self {
        let mut media = MediaEngine::default();
        media.register_default_codecs().unwrap();
        media
            .register_header_extension(
                RTCRtpHeaderExtensionCapability { uri: PLAYOUT_DELAY_URI.to_owned() },
                RTPCodecType::Video,
                None,
            )
            .unwrap();
        let api = APIBuilder::new().with_media_engine(media).build();
        let pc = api.new_peer_connection(RTCConfiguration::default()).await.unwrap();
        for kind in [RTPCodecType::Video, RTPCodecType::Audio] {
            let init = RTCRtpTransceiverInit {
                direction: RTCRtpTransceiverDirection::Recvonly,
                send_encodings: vec![],
            };
            pc.add_transceiver_from_kind(kind, Some(init)).await.unwrap();
        }
        let (tx, notices) = tokio::sync::mpsc::unbounded_channel();
        let rpc = pc.create_data_channel("rpc", None).await.unwrap();
        rpc.on_message(Box::new(move |msg: DataChannelMessage| {
            let _ = tx.send(String::from_utf8_lossy(&msg.data).into_owned());
            Box::pin(async {})
        }));
        Self { pc, notices }
    }

    async fn offer(&self) -> String {
        let offer = self.pc.create_offer(None).await.unwrap();
        let mut gathered = self.pc.gathering_complete_promise().await;
        self.pc.set_local_description(offer).await.unwrap();
        let _ = gathered.recv().await;
        let local = self.pc.local_description().await.unwrap();
        STANDARD.encode(serde_json::to_vec(&local).unwrap())
    }

    async fn accept(&self, answer: &RTCSessionDescription) {
        self.pc.set_remote_description(answer.clone()).await.unwrap();
    }

    async fn wait_for_takeover_notice(&mut self) {
        let notice = async {
            while let Some(text) = self.notices.recv().await {
                if text.contains("otherSessionConnected") {
                    return;
                }
            }
            panic!("the RPC channel closed without a takeover notice");
        };
        tokio::time::timeout(Duration::from_secs(10), notice).await.expect("no takeover notice");
    }
}

/// Answers `viewer` as the signaling handlers do.
async fn negotiate(app: &Arc<AppState>, viewer: &Viewer, id: &str) -> RTCSessionDescription {
    let config = SessionConfig { app_state: app.clone(), ..Default::default() };
    let session = new_session(config, id.to_owned()).await.unwrap();
    app.add_session(session.clone()).await;
    let answer = session.exchange_offer(&viewer.offer().await, true).await.unwrap();
    serde_json::from_slice(&STANDARD.decode(answer).unwrap()).unwrap()
}

async fn wait_until(what: &str, mut done: impl AsyncFnMut() -> bool) {
    for _ in 0..200 {
        if done().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting until {what}");
}

async fn has_sink() -> bool {
    video::get_video_stats().await.unwrap().has_sink
}

/// One test: the video output and the session counter are process-wide.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_viewer_takes_over_only_once_it_is_connected() {
    let app = Arc::new(AppState::new());
    let current = async || app.get_current_session().await;

    let mut first = Viewer::new().await;
    let answer = negotiate(&app, &first, "first").await;
    assert!(answer.sdp.contains(PLAYOUT_DELAY_URI), "the browser must learn the playout delay");
    assert_eq!(current().await, None, "answered, not connected");
    first.accept(&answer).await;
    wait_until("the first viewer is current", async || {
        current().await.as_deref() == Some("first") && has_sink().await
    })
    .await;
    assert_eq!(get_active_session_count(), 1);

    // The second viewer gets an answer but never applies it.
    let second = Viewer::new().await;
    let answer = negotiate(&app, &second, "second").await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(current().await.as_deref(), Some("first"));
    assert!(app.get_session("first").await.is_some(), "the working session must survive");

    second.accept(&answer).await;
    first.wait_for_takeover_notice().await;
    assert_eq!(current().await.as_deref(), Some("second"));

    // The first session closes after the second attached its tracks.
    wait_until("the first session is closed", async || {
        app.get_session("first").await.is_none() && get_active_session_count() == 1
    })
    .await;
    assert!(has_sink().await, "closing the old session must not cut off the new one");

    app.remove_session("second").await;
    wait_until("the output stops with the last viewer", async || !has_sink().await).await;
    assert_eq!(get_active_session_count(), 0);
    assert_eq!(current().await, None);
}
