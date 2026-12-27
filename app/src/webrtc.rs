use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, LazyLock};

use anyhow::Context;
use tracing::{debug, info, warn};
use webrtc::api::APIBuilder;
use webrtc::api::interceptor_registry::register_default_interceptors;
use webrtc::api::media_engine::{MIME_TYPE_H264, MIME_TYPE_OPUS, MediaEngine};
use webrtc::api::setting_engine::SettingEngine;
use webrtc::data_channel::RTCDataChannel;
use webrtc::ice_transport::ice_candidate::RTCIceCandidate;
use webrtc::ice_transport::ice_connection_state::RTCIceConnectionState;
use webrtc::interceptor::registry::Registry;
use webrtc::peer_connection::configuration::RTCConfiguration;
use webrtc::peer_connection::peer_connection_state::RTCPeerConnectionState;
use webrtc::rtp_transceiver::rtp_codec::{
    RTCRtpCodecCapability, RTCRtpCodecParameters, RTCRtpHeaderExtensionCapability, RTPCodecType,
};
use webrtc::rtp_transceiver::rtp_transceiver_direction::RTCRtpTransceiverDirection;
use webrtc::rtp_transceiver::{RTCPFeedback, RTCRtpTransceiverInit};
use webrtc::track::track_local::TrackLocal;
use webrtc::track::track_local::track_local_static_sample::TrackLocalStaticSample;

use crate::data_channel::route_data_channel;
use crate::hardware::usb::storage as storage_mod;
use crate::pipeline::H264Profile;
use crate::session::Session;
use crate::state::AppState;
use crate::video;

#[derive(Debug, Clone)]
pub struct SessionConfig {
    pub ice_servers: Option<Vec<String>>,
    pub local_ip: Option<IpAddr>,
    pub is_cloud: bool,
    pub app_state: Arc<AppState>,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            ice_servers: None,
            local_ip: None,
            is_cloud: false,
            app_state: Arc::new(AppState::default()),
        }
    }
}

/// High profile, level 5.2: what mpph264enc produces by default.
const H264_HIGH_FMTP: &str =
    "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=640034";

const PLAYOUT_DELAY_URI: &str = "http://www.webrtc.org/experiments/rtp-hdrext/playout-delay";

/// The H.264 profile the video track sends with. Binding picks the first
/// negotiated codec matching [`H264_HIGH_FMTP`] (packetization-mode 1 and a
/// profile-level-id starting `6400`, level ignored), else the first negotiated
/// H.264 codec; this mirrors that choice so the encoder can follow it.
pub fn negotiated_h264_profile(codecs: &[RTCRtpCodecParameters]) -> Option<H264Profile> {
    let h264: Vec<_> = codecs
        .iter()
        .filter(|c| c.capability.mime_type.eq_ignore_ascii_case(MIME_TYPE_H264))
        .collect();
    let fmtp = |c: &RTCRtpCodecParameters, key: &str| {
        c.capability.sdp_fmtp_line.split(';').find_map(|kv| {
            let (k, v) = kv.split_once('=')?;
            (k.trim() == key).then(|| v.trim().to_owned())
        })
    };
    let is_high = |c: &&&RTCRtpCodecParameters| {
        fmtp(c, "packetization-mode").as_deref() == Some("1")
            && fmtp(c, "profile-level-id")
                .and_then(|p| p.get(0..4).map(|p| p.eq_ignore_ascii_case("6400")))
                .unwrap_or(false)
    };
    let bound = h264.iter().find(is_high).or_else(|| h264.first())?;
    H264Profile::from_profile_level_id(&fmtp(bound, "profile-level-id")?)
}

pub async fn new_session(config: SessionConfig, session_id: String) -> anyhow::Result<Session> {
    let mut setting_engine = SettingEngine::default();
    let mut ice_servers = vec![];

    info!("Creating new WebRTC session with id: {}", session_id);

    if config.is_cloud {
        if let Some(servers) = &config.ice_servers {
            ice_servers = servers
                .iter()
                .map(|url| webrtc::ice_transport::ice_server::RTCIceServer {
                    urls: vec![url.clone()],
                    ..Default::default()
                })
                .collect();
            info!("Using ICE servers provided by cloud: {:?}", servers);
        } else {
            info!("ICE servers not provided by cloud");
        }

        if let Some(local_ip) = config.local_ip {
            setting_engine.set_nat_1to1_ips(
                vec![local_ip.to_string()],
                webrtc::ice_transport::ice_candidate_type::RTCIceCandidateType::Srflx,
            );
            info!("Setting NAT 1-to-1 IPs with local IP: {}", local_ip);
        } else {
            info!("Local IP address not provided, won't set NAT 1-to-1 IPs");
        }
    }

    let mut media_engine = MediaEngine::default();
    let video_rtcp_feedback = vec![
        RTCPFeedback { typ: "nack".into(), parameter: "".into() },
        RTCPFeedback { typ: "nack".into(), parameter: "pli".into() },
        RTCPFeedback { typ: "ccm".into(), parameter: "fir".into() },
        RTCPFeedback { typ: "goog-remb".into(), parameter: "".into() },
        RTCPFeedback { typ: "transport-cc".into(), parameter: "".into() },
    ];
    media_engine
        .register_codec(
            RTCRtpCodecParameters {
                capability: RTCRtpCodecCapability {
                    mime_type: MIME_TYPE_H264.to_owned(),
                    clock_rate: 90_000,
                    channels: 0,
                    sdp_fmtp_line:
                        "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e034"
                            .to_owned(),
                    rtcp_feedback: video_rtcp_feedback.clone(),
                },
                payload_type: 102,
                ..Default::default()
            },
            RTPCodecType::Video,
        )
        .context("register H264 codec failed")?;
    // The encoder emits High profile; registering it lets a browser that
    // offers High (Chrome, Safari, Edge) negotiate the profile actually
    // sent. The Constrained Baseline entry above stays as the fallback for
    // offers without High, which keeps today's behaviour for them.
    media_engine
        .register_codec(
            RTCRtpCodecParameters {
                capability: RTCRtpCodecCapability {
                    mime_type: MIME_TYPE_H264.to_owned(),
                    clock_rate: 90_000,
                    channels: 0,
                    sdp_fmtp_line: H264_HIGH_FMTP.to_owned(),
                    rtcp_feedback: video_rtcp_feedback,
                },
                payload_type: 106,
                ..Default::default()
            },
            RTPCodecType::Video,
        )
        .context("register H264 High codec failed")?;
    media_engine
        .register_codec(
            RTCRtpCodecParameters {
                capability: RTCRtpCodecCapability {
                    mime_type: MIME_TYPE_OPUS.to_owned(),
                    clock_rate: 48_000,
                    channels: 2,
                    sdp_fmtp_line: "minptime=10;useinbandfec=1".to_owned(),
                    rtcp_feedback: vec![],
                },
                payload_type: 111,
                ..Default::default()
            },
            RTPCodecType::Audio,
        )
        .context("register Opus codec failed")?;
    // Used by the video writer to turn off the browser's playout buffer.
    media_engine
        .register_header_extension(
            RTCRtpHeaderExtensionCapability { uri: PLAYOUT_DELAY_URI.to_owned() },
            RTPCodecType::Video,
            None,
        )
        .context("register playout-delay extension failed")?;

    let mut registry = Registry::new();
    registry = register_default_interceptors(registry, &mut media_engine)
        .context("register_default_interceptors failed")?;

    let api = APIBuilder::new()
        .with_setting_engine(setting_engine)
        .with_media_engine(media_engine)
        .with_interceptor_registry(registry)
        .build();

    let configuration = RTCConfiguration { ice_servers, ..Default::default() };

    let peer_connection = Arc::new(api.new_peer_connection(configuration).await?);

    // The fmtp makes binding prefer a negotiated High profile payload; with
    // none it falls back to the first negotiated H264 payload, as before.
    let video_track = Arc::new(TrackLocalStaticSample::new(
        RTCRtpCodecCapability {
            mime_type: MIME_TYPE_H264.to_owned(),
            clock_rate: 90_000,
            sdp_fmtp_line: H264_HIGH_FMTP.to_owned(),
            ..Default::default()
        },
        "video".to_owned(),
        "rustkvm".to_owned(),
    ));

    let audio_track = Arc::new(TrackLocalStaticSample::new(
        RTCRtpCodecCapability {
            mime_type: MIME_TYPE_OPUS.to_owned(),
            clock_rate: 48000,
            channels: 2,
            sdp_fmtp_line: "minptime=10;useinbandfec=1".to_string(),
            ..Default::default()
        },
        "audio".to_owned(),
        "rustkvm".to_owned(),
    ));

    info!("Created video and audio tracks");

    let send_only = || RTCRtpTransceiverInit {
        direction: RTCRtpTransceiverDirection::Sendonly,
        send_encodings: vec![],
    };
    let video_transceiver = peer_connection
        .add_transceiver_from_track(
            Arc::clone(&video_track) as Arc<dyn TrackLocal + Send + Sync>,
            Some(send_only()),
        )
        .await?;
    let video_sender = video_transceiver.sender().await;
    // Weak: the ICE state handler below is reachable from the ICE agent, and the
    // sender (like the tracks bound to it) holds the transports that own the agent.
    let video_sender_for_profile = Arc::downgrade(&video_sender);

    let audio_transceiver = peer_connection
        .add_transceiver_from_track(
            Arc::clone(&audio_track) as Arc<dyn TrackLocal + Send + Sync>,
            Some(send_only()),
        )
        .await?;
    let audio_sender = audio_transceiver.sender().await;

    info!("Added video and audio tracks to peer connection");

    let senders = peer_connection.get_senders().await;
    info!("Peer connection senders after adding video track: {}", senders.len());
    for (i, sender) in senders.iter().enumerate() {
        if let Some(track) = sender.track().await {
            info!("Sender {}: track_id={}, kind={}", i, track.id(), track.kind());
        } else {
            info!("Sender {}: no track", i);
        }
    }

    tokio::spawn(async move {
        let mut rtcp_buf = vec![0u8; 1500];
        while let Ok((packets, _attributes)) = video_sender.read(&mut rtcp_buf).await {
            for pkt in packets {
                use webrtc::rtcp::payload_feedbacks::full_intra_request::FullIntraRequest;
                use webrtc::rtcp::payload_feedbacks::picture_loss_indication::PictureLossIndication;
                let any = pkt.as_any();
                if any.downcast_ref::<PictureLossIndication>().is_some()
                    || any.downcast_ref::<FullIntraRequest>().is_some()
                {
                    debug!("Received PLI/FIR — forcing keyframe");
                    video::force_video_keyframe().await;
                }
            }
        }
    });

    tokio::spawn(async move {
        let mut rtcp_buf = vec![0u8; 1500];
        while let Ok((packet, attributes)) = audio_sender.read(&mut rtcp_buf).await {
            debug!("Audio RTCP: {:?}, attributes: {:?}", packet, attributes);
        }
    });

    let mut session = Session::new(session_id);
    session.peer_connection = Some(Arc::clone(&peer_connection));
    session.video_track = Some(video_track);
    session.audio_track = Some(audio_track);

    let app_state_for_close = config.app_state.clone();

    let session_id_clone = session.id.clone();
    // Weak for the same reason as the sender: a strong ref here closes a cycle
    // through the agent that kept every ended session's ICE agent, UDP sockets
    // and buffers alive after pc.close().
    let video_track_clone = session.video_track.as_ref().map(Arc::downgrade);
    let audio_track_clone = session.audio_track.as_ref().map(Arc::downgrade);
    let is_connected = Arc::new(AtomicBool::new(false));

    peer_connection.on_ice_connection_state_change(Box::new(
        move |connection_state: RTCIceConnectionState| {
            let session_id = session_id_clone.clone();
            let video_track = video_track_clone.as_ref().and_then(std::sync::Weak::upgrade);
            let audio_track = audio_track_clone.as_ref().and_then(std::sync::Weak::upgrade);
            let video_sender = video_sender_for_profile.upgrade();
            let is_connected = is_connected.clone();
            let app_state = app_state_for_close.clone();
            Box::pin(async move {
                info!(
                    "ICE Connection State has changed: {} for session: {}",
                    connection_state, session_id
                );

                match connection_state {
                    RTCIceConnectionState::Connected => {
                        if !is_connected.swap(true, Ordering::AcqRel) {
                            info!("WebRTC session {} connected", session_id);
                            // Only now, not when the offer was answered: a viewer
                            // that never gets connected must not end the working one.
                            handle_session_takeover(app_state, &session_id).await;
                            increment_session_counter().await;
                            if let Some(sender) = &video_sender {
                                let codecs = sender.get_parameters().await.rtp_parameters.codecs;
                                match negotiated_h264_profile(&codecs) {
                                    Some(profile) => video::set_h264_profile(profile).await,
                                    None => warn!(
                                        "session {} negotiated no H.264 profile the encoder can produce",
                                        session_id
                                    ),
                                }
                            }
                            if let Some(track) = video_track.clone() {
                                video::attach_webrtc_sink(track).await;
                                info!("Video track attached to WebRTC session {}", session_id);
                            }
                            if let Some(track) = audio_track.clone() {
                                video::attach_audio_sink(track).await;
                                info!("Audio track attached to WebRTC session {}", session_id);
                            }
                        }
                    }
                    RTCIceConnectionState::Failed | RTCIceConnectionState::Closed => {
                        info!(
                            "ICE Connection State is {:?} for session {}, tearing down",
                            connection_state, session_id
                        );
                        remove_rpc_channel(&session_id);
                        video::detach_sinks(video_track.as_ref(), audio_track.as_ref()).await;

                        if is_connected.swap(false, Ordering::AcqRel)
                            && decrement_session_counter().await == 0
                        {
                            on_last_session_closed();
                        }

                        app_state.remove_session(&session_id).await;
                        info!("Removed session {} on ICE {:?}", session_id, connection_state);
                    }
                    _ => {}
                }
            })
        },
    ));

    // A keyframe requested at ICE "connected" is encoded before DTLS has
    // finished, so it never reaches the browser and the viewer waits for
    // the next periodic IDR. Ask again once the whole connection is up.
    let session_id_clone = session.id.clone();
    peer_connection.on_peer_connection_state_change(Box::new(
        move |state: RTCPeerConnectionState| {
            let session_id = session_id_clone.clone();
            Box::pin(async move {
                if state != RTCPeerConnectionState::Connected {
                    return;
                }
                video::force_new_viewer_keyframe().await;
                info!("forced keyframe for new session {}", session_id);
            })
        },
    ));

    let session_id_clone = session.id.clone();
    let app_state_clone = config.app_state.clone();
    let is_cloud = config.is_cloud;
    peer_connection.on_ice_candidate(Box::new(move |candidate: Option<RTCIceCandidate>| {
        let session_id = session_id_clone.clone();
        let app_state = app_state_clone.clone();
        Box::pin(async move {
            if let Some(candidate) = candidate {
                debug!("WebRTC peerConnection has a new ICE candidate: {:?}", candidate);

                if let Err(e) =
                    send_ice_candidate(&session_id, &candidate, is_cloud, &app_state).await
                {
                    warn!("Failed to send ICE candidate: {}", e);
                }
            } else {
                debug!("ICE gathering completed (candidate is None)");
            }
        })
    }));

    // This handler (and the data channel callbacks it installs) lives inside
    // the peer connection, so it must not hold the connection itself: that
    // cycle kept every closed session's ICE agent alive, and with it one
    // UDP socket per local address, because UDP conns only close on drop.
    let mut session_clone = session.clone();
    session_clone.peer_connection = None;
    peer_connection.on_data_channel(Box::new(move |data_channel: Arc<RTCDataChannel>| {
        let session = session_clone.clone();
        let label = data_channel.label().to_string();
        let channel_id = data_channel.id();
        Box::pin(async move {
            info!(
                "New DataChannel label='{}' id={} for session: {}",
                label, channel_id, session.id
            );

            route_data_channel(data_channel, &session).await;
        })
    }));

    Ok(session)
}

static SESSION_COUNTER: AtomicU32 = AtomicU32::new(0);

static RPC_CHANNELS: LazyLock<parking_lot::RwLock<HashMap<Arc<str>, Arc<RTCDataChannel>>>> =
    LazyLock::new(Default::default);

pub async fn trigger_ota_state_update() {
    let params = serde_json::json!({
        "updateAvailable": false,
        "currentVersion": crate::version::built_app_version(),
        "error": null
    });
    crate::api::events::emit("updateStatusChanged", params).await;
}

pub async fn trigger_video_state_update() {
    info!("Triggering video state update");
    video::trigger_video_state_update_rpc().await;
}

pub async fn trigger_usb_state_update() {
    let usb_devices = match crate::api::handlers::usb::get_usb_devices() {
        Ok(devices) => devices,
        Err(_) => crate::api::handlers::usb::UsbDevicesResponse {
            absolute_mouse: true,
            relative_mouse: false,
            keyboard: true,
            mass_storage: true,
        },
    };
    let usb_emulation = crate::api::handlers::usb::get_usb_emulation_state().unwrap_or(false);
    let params = serde_json::json!({
        "devices": usb_devices,
        "emulationEnabled": usb_emulation
    });
    crate::api::events::emit("usbStateChanged", params).await;
}

pub async fn on_active_sessions_changed() {
    let count = get_active_session_count();
    info!("Active sessions count changed to: {}", count);
    let params = serde_json::json!({
        "activeSessionCount": count,
        "hasActiveSessions": count > 0
    });
    crate::api::events::emit("sessionCountChanged", params).await;
}

pub fn get_active_session_count() -> u32 {
    SESSION_COUNTER.load(Ordering::Acquire)
}

/// Runs when the last connected session goes away: virtual media served from
/// that browser has no source left.
fn on_last_session_closed() {
    if let Some(st) = storage_mod::get_virtual_media_state()
        && matches!(st.source, storage_mod::VirtualMediaSource::WebRTC)
    {
        tokio::spawn(async move {
            if let Err(e) = storage_mod::unmount_image().await {
                warn!("failed to auto unmount WebRTC media: {}", e);
            } else {
                info!("auto unmounted WebRTC virtual media on last session close");
            }
        });
    }
}

pub async fn increment_session_counter() {
    SESSION_COUNTER.fetch_add(1, Ordering::AcqRel);
    on_active_sessions_changed().await;
}

/// Returns the number of connected sessions left.
pub async fn decrement_session_counter() -> u32 {
    // Never below zero, whatever order the ICE callbacks arrive in.
    let mut previous = SESSION_COUNTER.load(Ordering::Acquire);
    while previous > 0 {
        match SESSION_COUNTER.compare_exchange_weak(
            previous,
            previous - 1,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => break,
            Err(current) => previous = current,
        }
    }
    on_active_sessions_changed().await;
    previous.saturating_sub(1)
}

pub fn store_rpc_channel(session_id: Arc<str>, channel: Arc<RTCDataChannel>) {
    RPC_CHANNELS.write().insert(session_id, channel);
}

pub fn get_rpc_channel(session_id: &str) -> Option<Arc<RTCDataChannel>> {
    RPC_CHANNELS.read().get(session_id).cloned()
}

pub fn remove_rpc_channel(session_id: &str) -> Option<Arc<RTCDataChannel>> {
    RPC_CHANNELS.write().remove(session_id)
}

async fn send_ice_candidate(
    session_id: &str,
    candidate: &RTCIceCandidate,
    is_cloud: bool,
    app_state: &AppState,
) -> anyhow::Result<()> {
    let message = serde_json::json!({
        "type": "new-ice-candidate",
        "data": candidate.to_json()?
    });

    if is_cloud {
        crate::cloud::websocket::cloud_ws_send_json(&message).await
    } else if app_state.send_signaling(session_id, message.to_string()).await {
        Ok(())
    } else {
        anyhow::bail!("session {session_id} has no open signaling connection")
    }
}

/// How long the takeover notice may take before the old session is closed anyway.
const TAKEOVER_NOTICE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(1);

/// Makes `new_session_id` the current session. The session it replaces is
/// told (`otherSessionConnected`) and closed a second later, so its browser
/// can show the takeover notice instead of a dropped connection.
pub async fn handle_session_takeover(app_state: Arc<AppState>, new_session_id: &str) {
    let Some(old_id) = app_state.take_over(new_session_id.into()).await else { return };

    // Spawned: sending to a browser that has gone away can wait on its data
    // channel, and the new session must not wait for that.
    tokio::spawn(async move {
        let notice = async {
            let Some(channel) = get_rpc_channel(&old_id) else {
                warn!("No RPC channel available for old session {old_id}");
                return;
            };
            match crate::api::events::notify(
                &channel,
                "otherSessionConnected",
                serde_json::Value::Null,
            )
            .await
            {
                Ok(()) => info!("Sent otherSessionConnected to old session {old_id}"),
                Err(e) => warn!("Failed to send otherSessionConnected to session {old_id}: {e}"),
            }
        };
        if tokio::time::timeout(TAKEOVER_NOTICE_TIMEOUT, notice).await.is_err() {
            warn!("Timed out telling old session {old_id} about the takeover");
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        if app_state.remove_session(&old_id).await.is_some() {
            info!("Closed previous session {old_id}");
        }
    });
}
