use std::sync::Arc;
use std::time::Duration;

use rustkvm::api::call_queue::{CallQueue, INDEPENDENT_METHODS, INPUT_METHODS};
use rustkvm::api::{RpcRegistry, create_default_registry};
use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc};

/// A queue whose `typeText` and `waitForText` take until `release` is notified,
/// and the ids of its replies in the order they are sent.
fn queue(release: &Arc<Notify>) -> (CallQueue, mpsc::UnboundedReceiver<u64>) {
    let mut registry = RpcRegistry::new();
    for method in ["typeText", "waitForText"] {
        let release = release.clone();
        registry.register_async_no_params(method, move || {
            let release = release.clone();
            async move {
                release.notified().await;
                Ok(Value::Null)
            }
        });
    }
    registry.register_no_params("mouseClick", || Ok(Value::Null));
    registry.register_no_params("ping", || Ok("pong"));

    let (replies, received) = mpsc::unbounded_channel();
    let queue = CallQueue::new(Arc::new(registry), move |response| {
        let id = response.id.as_ref().and_then(Value::as_u64).expect("reply id");
        replies.send(id).expect("reply receiver");
        Box::pin(async {})
    });
    (queue, received)
}

async fn push(queue: &CallQueue, id: u64, method: &str) {
    let call = json!({"jsonrpc": "2.0", "method": method, "id": id}).to_string();
    tokio::time::timeout(Duration::from_secs(5), queue.push(call.as_bytes()))
        .await
        .expect("a slow call must not hold up reading the next one");
}

#[tokio::test]
async fn waiting_for_the_screen_does_not_hold_up_other_calls() {
    let release = Arc::new(Notify::new());
    let (queue, mut replies) = queue(&release);
    push(&queue, 1, "waitForText").await;
    push(&queue, 2, "ping").await;
    push(&queue, 3, "mouseClick").await;
    assert_eq!((replies.recv().await, replies.recv().await), (Some(2), Some(3)));
    release.notify_one();
    assert_eq!(replies.recv().await, Some(1));
}

#[tokio::test]
async fn input_keeps_its_order_and_does_not_hold_up_other_calls() {
    let release = Arc::new(Notify::new());
    let (queue, mut replies) = queue(&release);
    push(&queue, 1, "typeText").await;
    push(&queue, 2, "mouseClick").await;
    push(&queue, 3, "ping").await;
    assert_eq!(replies.recv().await, Some(3));
    release.notify_one();
    assert_eq!((replies.recv().await, replies.recv().await), (Some(1), Some(2)));
}

#[tokio::test]
async fn queued_input_is_dropped_with_the_connection() {
    let release = Arc::new(Notify::new());
    let (queue, mut replies) = queue(&release);
    push(&queue, 1, "typeText").await;
    push(&queue, 2, "mouseClick").await;
    tokio::task::yield_now().await;
    drop(queue);
    release.notify_one();
    assert_eq!(replies.recv().await, Some(1));
    assert_eq!(replies.recv().await, None);
}

#[test]
fn listed_methods_exist() {
    let registry = create_default_registry();
    let names = registry.method_names();
    for method in INPUT_METHODS.iter().chain(INDEPENDENT_METHODS) {
        assert!(names.contains(method), "{method} is not registered");
    }
}
