use std::fmt;
use std::sync::Arc;

use tracing::info;
use webrtc::data_channel::RTCDataChannel;
use webrtc::peer_connection::RTCPeerConnection;
use webrtc::track::track_local::track_local_static_sample::TrackLocalStaticSample;

/// Upper bound on waiting for host and server-reflexive candidates.
const GATHERING_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

#[derive(Clone)]
pub struct Session {
    pub id: Arc<str>,
    pub peer_connection: Option<Arc<RTCPeerConnection>>,
    pub video_track: Option<Arc<TrackLocalStaticSample>>,
    pub audio_track: Option<Arc<TrackLocalStaticSample>>,
    pub rpc_channel: Option<Arc<RTCDataChannel>>,
}

impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Session")
            .field("id", &self.id)
            .field("has_peer_connection", &self.peer_connection.is_some())
            .field("has_rpc_channel", &self.rpc_channel.is_some())
            .finish_non_exhaustive()
    }
}

impl fmt::Display for Session {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "id={}", self.id,)
    }
}

impl Session {
    pub fn new(id: impl Into<Arc<str>>) -> Self {
        Self {
            id: id.into(),
            peer_connection: None,
            video_track: None,
            audio_track: None,
            rpc_channel: None,
        }
    }

    #[tracing::instrument(skip_all, fields(session = %self.id))]
    /// Applies a base64 JSON offer and returns the base64 JSON answer. With
    /// `wait_for_candidates` the answer carries every local ICE candidate, for
    /// signaling paths that cannot trickle them afterwards (`POST /webrtc/session`).
    ///
    /// A failed offer closes the connection: the caller drops the session, and a
    /// connection that was never closed is never freed.
    pub async fn exchange_offer(
        &self,
        offer_str: &str,
        wait_for_candidates: bool,
    ) -> anyhow::Result<String> {
        let answer = self.answer_offer(offer_str, wait_for_candidates).await;
        if answer.is_err()
            && let Some(peer_conn) = &self.peer_connection
            && let Err(e) = peer_conn.close().await
        {
            tracing::warn!("closing session {} after a failed offer: {e}", self.id);
        }
        answer
    }

    async fn answer_offer(
        &self,
        offer_str: &str,
        wait_for_candidates: bool,
    ) -> anyhow::Result<String> {
        use base64::Engine as _;
        use base64::engine::general_purpose;

        let offer_bytes = general_purpose::STANDARD.decode(offer_str)?;
        let offer: webrtc::peer_connection::sdp::session_description::RTCSessionDescription =
            serde_json::from_slice(&offer_bytes)?;

        if let Some(peer_conn) = &self.peer_connection {
            peer_conn.set_remote_description(offer).await?;

            let answer = peer_conn.create_answer(None).await?;

            let mut gathered = peer_conn.gathering_complete_promise().await;
            peer_conn.set_local_description(answer).await?;
            if wait_for_candidates
                && tokio::time::timeout(GATHERING_TIMEOUT, gathered.recv()).await.is_err()
            {
                tracing::warn!(
                    "ICE gathering for session {} timed out; answering with what we have",
                    self.id
                );
            }

            if let Some(local_desc) = peer_conn.local_description().await {
                let local_desc_bytes = serde_json::to_vec(&local_desc)?;
                let answer_str = general_purpose::STANDARD.encode(local_desc_bytes);
                Ok(answer_str)
            } else {
                anyhow::bail!("Failed to get local description")
            }
        } else {
            anyhow::bail!("No peer connection available")
        }
    }

    pub async fn add_ice_candidate(&self, candidate_str: &str) -> anyhow::Result<()> {
        let candidate: webrtc::ice_transport::ice_candidate::RTCIceCandidateInit =
            serde_json::from_str(candidate_str)?;

        if let Some(peer_conn) = &self.peer_connection {
            peer_conn.add_ice_candidate(candidate).await?;
            info!("Added ICE candidate to session: {}", self.id);
            Ok(())
        } else {
            anyhow::bail!("No peer connection available")
        }
    }
}
