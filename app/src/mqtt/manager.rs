use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::Result;
use parking_lot::Mutex;
use rumqttc::{AsyncClient, Event, EventLoop, Incoming, MqttOptions, Outgoing, QoS, Transport};
use serde::Serialize;
use serde_json as json;
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::{MissedTickBehavior, interval, sleep, timeout};
use tracing::{error, info, warn};

use super::tls::build_tls_config;
use super::types::{MqttConfig, MqttStatusPayload, validate_base_topic};

const STATUS_INTERVAL: Duration = Duration::from_secs(15);
const PUBLISH_TIMEOUT: Duration = Duration::from_secs(5);
/// Shorter than the 5 s the web UI waits for `setMqttSettings`.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(3);
const RETRY_MIN: Duration = Duration::from_secs(5);
const RETRY_MAX: Duration = Duration::from_secs(60);
const COMMAND_QUEUE: usize = 32;

/// Options for the real connection and for the settings test, so the test takes the same path.
pub(super) async fn connect_options(cfg: &MqttConfig, client_id: String) -> MqttOptions {
    let port = if cfg.port == 0 { 1883 } else { cfg.port };
    let mut options = MqttOptions::new(client_id, &cfg.broker, port);
    options.set_keep_alive(Duration::from_secs(30));
    // A persistent session makes the broker queue commands while the device is offline and
    // deliver them on reconnect, so a power button press would run long after it was meant.
    options.set_clean_session(true);
    options.set_max_packet_size(256 * 1024, 256 * 1024);
    if !cfg.username.is_empty() {
        options.set_credentials(&cfg.username, &cfg.password);
    }
    if cfg.use_tls {
        let tls = build_tls_config(cfg.tls_insecure).await;
        options.set_transport(Transport::tls_with_config(tls.into()));
    }
    options
}

pub(super) struct MqttManager {
    pub(super) client: AsyncClient,
    pub(super) device_id: String,
    pub(super) base_topic: String,
    pub(super) enable_ha_discovery: bool,
    pub(super) enable_actions: bool,
    pub(super) last_vm_options: Mutex<Vec<String>>,
    connected: AtomicBool,
    last_error: Mutex<String>,
    reconnected: Notify,
}

/// A running client and its two tasks. The event loop task only moves packets; everything
/// that takes time (commands, publishing) runs in the worker, so it cannot stall the link.
pub(super) struct Connection {
    pub(super) manager: Arc<MqttManager>,
    stop: oneshot::Sender<bool>,
    worker: JoinHandle<()>,
    eventloop: JoinHandle<()>,
}

impl Connection {
    pub(super) async fn open(cfg: &MqttConfig, device_id: String) -> Result<Self> {
        let mut base_topic =
            if cfg.base_topic.is_empty() { "rustkvm".to_string() } else { cfg.base_topic.clone() };
        validate_base_topic(&base_topic)?;
        if !base_topic.contains(&device_id) {
            base_topic = format!("{base_topic}/{device_id}");
        }

        let mut options = connect_options(cfg, format!("rustkvm-{device_id}")).await;
        options.set_last_will(rumqttc::LastWill::new(
            format!("{base_topic}/status"),
            json::to_vec(&MqttStatusPayload { online: false })?,
            QoS::AtLeastOnce,
            true,
        ));

        let (client, eventloop) = AsyncClient::new(options, 100);
        let manager = Arc::new(MqttManager {
            client,
            device_id,
            base_topic,
            enable_ha_discovery: cfg.enable_ha_discovery,
            enable_actions: cfg.enable_actions,
            last_vm_options: Mutex::new(Vec::new()),
            connected: AtomicBool::new(false),
            last_error: Mutex::new(String::new()),
            reconnected: Notify::new(),
        });

        let (commands_tx, commands_rx) = mpsc::channel(COMMAND_QUEUE);
        let (stop, stopped) = oneshot::channel();
        Ok(Self {
            worker: tokio::spawn(Arc::clone(&manager).run_worker(commands_rx, stopped)),
            eventloop: tokio::spawn(Arc::clone(&manager).run_eventloop(eventloop, commands_tx)),
            stop,
            manager,
        })
    }

    /// Leaves the broker with a DISCONNECT, so it does not publish the last will. With
    /// `clear_topics` every retained message of this device is removed first.
    pub(super) async fn close(mut self, clear_topics: bool) {
        let _ = self.stop.send(clear_topics);
        let finished = timeout(CLOSE_TIMEOUT, async {
            let _ = (&mut self.worker).await;
            if self.manager.is_connected() {
                let _ = (&mut self.eventloop).await;
            }
        })
        .await;
        if finished.is_err() {
            warn!("MQTT client did not stop in time, dropping the connection");
        }
        self.worker.abort();
        self.eventloop.abort();
    }
}

impl MqttManager {
    pub(super) fn topic(&self, path: &str) -> String {
        format!("{}/{path}", self.base_topic)
    }

    pub(super) fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Relaxed)
    }

    pub(super) fn last_error(&self) -> String {
        self.last_error.lock().clone()
    }

    pub(super) async fn publish_json<T: Serialize>(&self, topic: &str, payload: &T) {
        match json::to_vec(payload) {
            Ok(data) => self.publish_raw(topic, data).await,
            Err(e) => error!("Failed to marshal MQTT payload for topic {}: {}", topic, e),
        }
    }

    /// An empty retained message deletes the retained message on the broker.
    pub(super) async fn clear_topic(&self, topic: &str) {
        self.publish_raw(topic, Vec::new()).await;
    }

    async fn publish_raw(&self, topic: &str, payload: Vec<u8>) {
        if !self.is_connected() {
            return;
        }
        let publish = self.client.publish(topic, QoS::AtLeastOnce, true, payload);
        match timeout(PUBLISH_TIMEOUT, publish).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => error!("Failed to publish MQTT message to {}: {}", topic, e),
            Err(_) => warn!("MQTT publish timed out for topic {}", topic),
        }
    }

    async fn run_eventloop(self: Arc<Self>, mut eventloop: EventLoop, commands: CommandSender) {
        let mut retry = RETRY_MIN;
        let mut leaving = false;
        loop {
            match eventloop.poll().await {
                Ok(Event::Incoming(Incoming::ConnAck(_))) => {
                    info!(device_id = %self.device_id, "connected to MQTT broker");
                    retry = RETRY_MIN;
                    self.last_error.lock().clear();
                    self.connected.store(true, Ordering::Relaxed);
                    self.reconnected.notify_one();
                }
                // Retained commands are replayed on every connect; a retained "reboot" would
                // never let the device stay up.
                Ok(Event::Incoming(Incoming::Publish(publish))) if publish.retain => {
                    warn!("ignored retained MQTT command on {}", publish.topic);
                }
                Ok(Event::Incoming(Incoming::Publish(publish))) => {
                    if let Err(e) = commands.try_send(publish) {
                        warn!("dropped MQTT command: {e}");
                    }
                }
                // Closing now, with acknowledgements still unread, would reset the connection
                // and the broker would drop our last messages. It closes its side when done.
                Ok(Event::Outgoing(Outgoing::Disconnect)) => leaving = true,
                Ok(_) => {}
                Err(_) if leaving => break,
                Err(e) => {
                    warn!("MQTT connection failed, retrying in {} s: {e}", retry.as_secs());
                    self.connected.store(false, Ordering::Relaxed);
                    *self.last_error.lock() = e.to_string();
                    sleep(retry).await;
                    retry = (retry * 2).min(RETRY_MAX);
                }
            }
        }
    }

    async fn run_worker(
        self: Arc<Self>,
        mut commands: CommandReceiver,
        mut stopped: oneshot::Receiver<bool>,
    ) {
        let mut ticker = interval(STATUS_INTERVAL);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                clear_topics = &mut stopped => {
                    self.leave(clear_topics.unwrap_or(false)).await;
                    break;
                }
                () = self.reconnected.notified() => {
                    self.on_connect().await;
                    ticker.reset();
                }
                _ = ticker.tick() => {
                    if self.is_connected() {
                        self.publish_states().await;
                    }
                }
                Some(command) = commands.recv() => {
                    let payload = String::from_utf8_lossy(&command.payload);
                    self.handle_command(&command.topic, payload.trim()).await;
                }
            }
        }
    }

    async fn on_connect(&self) {
        self.publish_online(true).await;
        if self.enable_ha_discovery {
            self.publish_ha_discovery().await;
        }
        if self.enable_actions {
            self.subscribe_commands().await;
        }
        self.publish_states().await;
    }

    async fn leave(&self, clear_topics: bool) {
        if !self.is_connected() {
            return;
        }
        if clear_topics {
            self.clear_all_topics().await;
        } else {
            self.publish_online(false).await;
        }
        let _ = self.client.disconnect().await;
    }
}

type CommandSender = mpsc::Sender<rumqttc::Publish>;
type CommandReceiver = mpsc::Receiver<rumqttc::Publish>;
