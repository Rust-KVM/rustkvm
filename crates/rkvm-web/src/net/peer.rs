use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use futures::channel::mpsc;
use futures::{SinkExt, StreamExt};
use gloo_net::websocket::Message as WsMessage;
use gloo_net::websocket::futures::WebSocket;
use gloo_timers::future::TimeoutFuture;
use serde_json::{Value, json};
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{
    HtmlAudioElement, HtmlVideoElement, MediaStream, RtcDataChannel, RtcDataChannelInit,
    RtcDataChannelState, RtcIceCandidateInit, RtcIceConnectionState, RtcPeerConnection,
    RtcPeerConnectionIceEvent, RtcRtpTransceiverDirection, RtcRtpTransceiverInit, RtcSdpType,
    RtcSessionDescriptionInit, RtcTrackEvent,
};

pub struct Peer {
    pub pc: RtcPeerConnection,
    pub rpc: RtcDataChannel,
    pub hidrpc: RtcDataChannel,
    pub hidrpc_unreliable_nonordered: RtcDataChannel,
    pub terminal: RtcDataChannel,
    /// Outbound signaling queue; closing it stops the sender and ping tasks.
    signaling: mpsc::UnboundedSender<String>,
    /// The signaling socket itself. gloo's `Sink::close` is a no-op and its
    /// `WebSocket` has no `Drop`, so the socket is only closed through this.
    signaling_ws: web_sys::WebSocket,
}

impl Peer {
    pub fn close(&self) {
        for ch in [&self.rpc, &self.hidrpc, &self.hidrpc_unreliable_nonordered, &self.terminal] {
            ch.close();
        }
        self.pc.close();
        self.signaling.close_channel();
        let _ = self.signaling_ws.close();
    }
}

fn lost_message() -> String {
    crate::i18n::tr(
        "连接已断开：可能是其他客户端接管了这个会话，或者网络中断了。",
        "Connection lost: another client may have taken over this session, or the network dropped.",
    )
    .to_string()
}

/// Polls an established connection until it is lost or `cancelled` returns
/// true. Returns the user-facing reason when the connection is lost.
///
/// ICE `disconnected` can recover on its own, so it only counts as lost after
/// it persists for a few seconds; `failed`, `closed` or a closed RPC channel
/// (the device ends the session when another client takes over) count at once.
pub async fn watch(peer: &Peer, cancelled: impl Fn() -> bool) -> Option<String> {
    const TICK_MS: u32 = 500;
    const DISCONNECTED_TICKS: u32 = 6;
    let mut disconnected = 0;
    loop {
        TimeoutFuture::new(TICK_MS).await;
        if cancelled() {
            return None;
        }
        match peer.pc.ice_connection_state() {
            RtcIceConnectionState::Failed | RtcIceConnectionState::Closed => {
                return Some(lost_message());
            }
            RtcIceConnectionState::Disconnected => {
                disconnected += 1;
                if disconnected >= DISCONNECTED_TICKS {
                    return Some(lost_message());
                }
            }
            _ => disconnected = 0,
        }
        if matches!(
            peer.rpc.ready_state(),
            RtcDataChannelState::Closing | RtcDataChannelState::Closed
        ) {
            return Some(lost_message());
        }
    }
}

/// Asks the browser to play frames as soon as they decode. By default WebRTC
/// holds video in a jitter buffer (often 50-150 ms) to smooth playback, which
/// on a LAN only delays the host's cursor behind the user's hand.
/// `jitterBufferTarget` is the standard knob; `playoutDelayHint` is Chrome's
/// older one. Browsers without either simply ignore the extra property.
/// Audio keeps its buffer: without one it crackles on every late packet.
fn play_out_immediately(ev: &RtcTrackEvent) {
    let Ok(receiver) = js_sys::Reflect::get(ev, &"receiver".into()) else {
        return;
    };
    for key in ["jitterBufferTarget", "playoutDelayHint"] {
        let _ = js_sys::Reflect::set(&receiver, &key.into(), &0.into());
    }
}

/// Starts `audio` if the browser is holding it back. Sound may only start after
/// the user has clicked or pressed a key on the page, so this is called again on
/// such input; until then the browser refuses and the error means nothing.
pub fn play_audio(audio: &HtmlAudioElement) {
    if !audio.paused() || audio.muted() || audio.src_object().is_none() {
        return;
    }
    if let Ok(started) = audio.play() {
        spawn_local(async move {
            let _ = JsFuture::from(started).await;
        });
    }
}

/// Adds `stereo=1` to the Opus format in our offer. Without it Chrome and
/// Safari decode Opus to mono, whatever the device sends (RFC 7587, 6.1).
fn with_stereo_opus(sdp: &str) -> String {
    let fmtp = sdp.lines().find_map(|line| {
        let (payload_type, codec) = line.strip_prefix("a=rtpmap:")?.split_once(' ')?;
        codec.starts_with("opus/").then(|| format!("a=fmtp:{payload_type} "))
    });
    let Some(fmtp) = fmtp else { return sdp.to_string() };
    sdp.lines()
        .map(|line| {
            if line.starts_with(&fmtp) && !line.contains("stereo=") {
                format!("{line};stereo=1\r\n")
            } else {
                format!("{line}\r\n")
            }
        })
        .collect()
}

/// Connects to the device. Sound plays in its own element: a browser that will
/// not start sound yet pauses the whole element, and that must not be the
/// picture.
pub async fn connect(video: &HtmlVideoElement, audio: &HtmlAudioElement) -> Result<Peer, String> {
    let pc = RtcPeerConnection::new().map_err(js_err("RtcPeerConnection::new"))?;

    let tinit = RtcRtpTransceiverInit::new();
    tinit.set_direction(RtcRtpTransceiverDirection::Recvonly);
    let _ = pc.add_transceiver_with_str_and_init("video", &tinit);
    let _ = pc.add_transceiver_with_str_and_init("audio", &tinit);

    {
        let video = video.clone();
        let audio = audio.clone();
        let on_track = Closure::<dyn FnMut(RtcTrackEvent)>::new(move |ev: RtcTrackEvent| {
            let streams = ev.streams();
            let stream = streams.get(0).dyn_into::<MediaStream>().ok();
            if ev.track().kind() == "audio" {
                audio.set_src_object(stream.as_ref());
                play_audio(&audio);
            } else {
                play_out_immediately(&ev);
                video.set_src_object(stream.as_ref());
            }
        });
        pc.set_ontrack(Some(on_track.as_ref().unchecked_ref()));
        on_track.forget();
    }

    let rpc = pc.create_data_channel("rpc");
    let hidrpc = pc.create_data_channel("hidrpc");
    let no_init = RtcDataChannelInit::new();
    no_init.set_ordered(false);
    no_init.set_max_retransmits(0);
    let hidrpc_unreliable_nonordered =
        pc.create_data_channel_with_data_channel_dict("hidrpc-unreliable-nonordered", &no_init);
    let terminal = pc.create_data_channel("terminal");

    let (out_tx, mut out_rx) = mpsc::unbounded::<String>();

    {
        let tx = out_tx.clone();
        let on_cand = Closure::<dyn FnMut(RtcPeerConnectionIceEvent)>::new(
            move |ev: RtcPeerConnectionIceEvent| {
                if let Some(c) = ev.candidate() {
                    let msg = json!({
                        "type": "new-ice-candidate",
                        "data": {
                            "candidate": c.candidate(),
                            "sdpMid": c.sdp_mid(),
                            "sdpMLineIndex": c.sdp_m_line_index(),
                        }
                    });
                    let _ = tx.unbounded_send(msg.to_string());
                }
            },
        );
        pc.set_onicecandidate(Some(on_cand.as_ref().unchecked_ref()));
        on_cand.forget();
    }

    let offer = JsFuture::from(pc.create_offer())
        .await
        .map_err(js_err("createOffer"))?
        .unchecked_into::<RtcSessionDescriptionInit>();
    if let Some(sdp) = offer.get_sdp() {
        offer.set_sdp(&with_stereo_opus(&sdp));
    }
    JsFuture::from(pc.set_local_description(&offer))
        .await
        .map_err(js_err("setLocalDescription"))?;
    let local = pc.local_description().ok_or("no local description")?;
    let sd = STANDARD.encode(
        serde_json::to_vec(&json!({ "type": "offer", "sdp": local.sdp() }))
            .map_err(|e| format!("encode offer: {e}"))?,
    );

    let raw_ws = web_sys::WebSocket::new(&signaling_url()?).map_err(js_err("open signaling ws"))?;
    let ws = WebSocket::try_from(raw_ws.clone()).map_err(|e| format!("open signaling ws: {e}"))?;
    let (mut sink, mut stream) = ws.split();

    sink.send(WsMessage::Text(json!({ "type": "offer", "data": { "sd": sd } }).to_string()))
        .await
        .map_err(|e| {
            pc.close();
            let _ = raw_ws.close();
            format!("send offer: {e}")
        })?;

    spawn_local(async move {
        while let Some(text) = out_rx.next().await {
            if sink.send(WsMessage::Text(text)).await.is_err() {
                break;
            }
        }
    });

    {
        let tx = out_tx.clone();
        spawn_local(async move {
            loop {
                TimeoutFuture::new(750).await;
                if tx.unbounded_send("ping".to_string()).is_err() {
                    break;
                }
            }
        });
    }

    {
        let pc = pc.clone();
        spawn_local(async move {
            while let Some(Ok(msg)) = stream.next().await {
                let WsMessage::Text(text) = msg else { continue };
                if text == "pong" {
                    continue;
                }
                let Ok(value) = serde_json::from_str::<Value>(&text) else { continue };
                match value.get("type").and_then(Value::as_str) {
                    Some("answer") => {
                        if let Some(sdp) = decode_sdp(value.get("data")) {
                            let answer = RtcSessionDescriptionInit::new(RtcSdpType::Answer);
                            answer.set_sdp(&sdp);
                            let _ = JsFuture::from(pc.set_remote_description(&answer)).await;
                        }
                    }
                    Some("new-ice-candidate") => {
                        if let Some(init) = candidate_init(value.get("data")) {
                            let _ = JsFuture::from(
                                pc.add_ice_candidate_with_opt_rtc_ice_candidate_init(Some(&init)),
                            )
                            .await;
                        }
                    }
                    _ => {}
                }
            }
        });
    }

    for _ in 0..240 {
        match pc.ice_connection_state() {
            RtcIceConnectionState::Failed | RtcIceConnectionState::Closed => {
                pc.close();
                out_tx.close_channel();
                let _ = raw_ws.close();
                return Err(crate::i18n::tr("连接失败（ICE）", "ICE connection failed").to_string());
            }
            _ => {}
        }
        if rpc.ready_state() == RtcDataChannelState::Open {
            return Ok(Peer {
                pc,
                rpc,
                hidrpc,
                hidrpc_unreliable_nonordered,
                terminal,
                signaling: out_tx,
                signaling_ws: raw_ws,
            });
        }
        TimeoutFuture::new(100).await;
    }
    pc.close();
    out_tx.close_channel();
    let _ = raw_ws.close();
    Err(crate::i18n::tr("等待数据通道打开超时", "Timed out waiting for the data channel to open")
        .to_string())
}

fn signaling_url() -> Result<String, String> {
    let location = web_sys::window().ok_or("no window")?.location();
    let proto = location.protocol().map_err(|_| "no protocol")?;
    let host = location.host().map_err(|_| "no host")?;
    let scheme = if proto == "https:" { "wss" } else { "ws" };
    Ok(format!("{scheme}://{host}/webrtc/signaling/client"))
}

fn decode_sdp(data: Option<&Value>) -> Option<String> {
    let b64 = data?.as_str()?;
    let bytes = STANDARD.decode(b64).ok()?;
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    value.get("sdp").and_then(Value::as_str).map(str::to_string)
}

fn candidate_init(data: Option<&Value>) -> Option<RtcIceCandidateInit> {
    let data = data?;
    let candidate = data.get("candidate").and_then(Value::as_str).unwrap_or_default();
    let init = RtcIceCandidateInit::new(candidate);
    init.set_sdp_mid(data.get("sdpMid").and_then(Value::as_str));
    if let Some(idx) = data.get("sdpMLineIndex").and_then(Value::as_u64) {
        init.set_sdp_m_line_index(Some(idx as u16));
    }
    Some(init)
}

fn js_err(ctx: &'static str) -> impl Fn(wasm_bindgen::JsValue) -> String {
    move |e| format!("{ctx}: {e:?}")
}
