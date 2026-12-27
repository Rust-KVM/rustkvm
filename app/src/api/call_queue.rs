use std::sync::Arc;

use futures::future::BoxFuture;
use tokio::sync::mpsc;
use tracing::warn;

use super::registry::{JsonRpcProcessor, RpcRegistry};
use super::types::{JsonRpcRequest, JsonRpcResponse};

/// Keyboard and mouse calls. They run one after another in arrival order, but
/// typing a long text does not hold up the other calls.
pub const INPUT_METHODS: &[&str] = &[
    "absMouseReport",
    "executeKeyboardMacro",
    "keyboardReport",
    "keypressReport",
    "mouseClick",
    "mouseMove",
    "pressCombo",
    "relMouseReport",
    "typeText",
    "wakeHost",
    "wheelReport",
];

/// Calls that wait for the screen or the network and that no other call
/// depends on. They run right away, next to everything else.
pub const INDEPENDENT_METHODS: &[&str] = &[
    "checkMountUrl",
    "checkPublicIPAddresses",
    "findScreenText",
    "getPublicIPAddresses",
    "getTailscaleStatus",
    "readScreenText",
    "renewDHCPLease",
    "testMqttConnection",
    "waitForText",
    "waitScreenStable",
];

const INPUT_QUEUE_LEN: usize = 256;

type Reply = Arc<dyn Fn(JsonRpcResponse) -> BoxFuture<'static, ()> + Send + Sync>;

/// Runs the calls of one connection. All methods not listed above run in
/// arrival order: a client may send a change and read it back without waiting.
pub struct CallQueue {
    processor: JsonRpcProcessor,
    reply: Reply,
    input: mpsc::Sender<JsonRpcRequest>,
}

impl CallQueue {
    pub fn new(
        registry: Arc<RpcRegistry>,
        reply: impl Fn(JsonRpcResponse) -> BoxFuture<'static, ()> + Send + Sync + 'static,
    ) -> Self {
        let processor = JsonRpcProcessor::new(registry);
        let reply: Reply = Arc::new(reply);
        let (input, mut calls) = mpsc::channel(INPUT_QUEUE_LEN);
        tokio::spawn({
            let (processor, reply) = (processor.clone(), reply.clone());
            async move {
                while let Some(request) = calls.recv().await {
                    // The connection is gone: nobody wants the rest typed.
                    if calls.is_closed() {
                        break;
                    }
                    reply(processor.run(request).await).await;
                }
            }
        });
        Self { processor, reply, input }
    }

    /// Returns once the next message may be read.
    pub async fn push(&self, message: &[u8]) {
        let request = match JsonRpcProcessor::parse(message) {
            Ok(request) => request,
            Err(response) => return (self.reply)(*response).await,
        };
        let method = request.method.as_str();
        if INPUT_METHODS.contains(&method) {
            if self.input.send(request).await.is_err() {
                warn!("input queue is closed");
            }
        } else if INDEPENDENT_METHODS.contains(&method) {
            let (processor, reply) = (self.processor.clone(), self.reply.clone());
            tokio::spawn(async move { reply(processor.run(request).await).await });
        } else {
            (self.reply)(self.processor.run(request).await).await;
        }
    }
}
