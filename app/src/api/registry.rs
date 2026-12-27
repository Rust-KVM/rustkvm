use std::collections::HashMap;
use std::future::ready;
use std::sync::Arc;

use anyhow::{Result, anyhow};
use futures::future::BoxFuture;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tracing::{Instrument, debug, error, warn};
use webrtc::data_channel::data_channel_message::DataChannelMessage;

use super::types::{JsonRpcError, JsonRpcRequest, JsonRpcResponse};
use crate::session::Session;

type RpcHandler =
    Box<dyn Fn(Option<Value>) -> BoxFuture<'static, Result<Value>> + Send + Sync + 'static>;

/// Reads the parameters of a typed method. Missing or null parameters read as
/// `{}`, and `{"params": {...}}` as its content. When that fails it is retried
/// with whole floats and numeric strings turned into integers.
fn parse_params<P: DeserializeOwned>(params: Option<Value>) -> Result<P> {
    let params = match params {
        Some(Value::Object(mut map)) if map.len() == 1 => {
            map.remove("params").unwrap_or(Value::Object(map))
        }
        params => params.unwrap_or_default(),
    };
    let params = if params.is_null() { Value::Object(Default::default()) } else { params };

    P::deserialize(&params).or_else(|primary_error| {
        enhanced_parameter_conversion(&params)
            .map_err(|_| anyhow!("Parameter conversion failed: {primary_error}"))
    })
}

fn enhanced_parameter_conversion<P: DeserializeOwned>(params: &Value) -> Result<P> {
    match params {
        Value::Object(map) => {
            let converted_map = convert_object_values(map)?;
            let json_value = Value::Object(converted_map);
            serde_json::from_value(json_value)
                .map_err(|e| anyhow!("Object conversion failed: {}", e))
        }

        Value::Array(arr) => {
            let converted_array = convert_array_values(arr)?;
            let json_value = Value::Array(converted_array);
            serde_json::from_value(json_value)
                .map_err(|e| anyhow!("Array conversion failed: {}", e))
        }

        _ => {
            let converted_value = convert_scalar_value(params)?;
            serde_json::from_value(converted_value)
                .map_err(|e| anyhow!("Scalar conversion failed: {}", e))
        }
    }
}

fn convert_object_values(
    map: &serde_json::Map<String, Value>,
) -> Result<serde_json::Map<String, Value>> {
    let mut converted_map = serde_json::Map::new();

    for (key, value) in map {
        let converted_value = match value {
            Value::Number(n) if n.is_f64() => {
                if let Some(f_val) = n.as_f64() {
                    if f_val.fract() == 0.0 && f_val >= 0.0 && f_val <= u32::MAX as f64 {
                        Value::Number(serde_json::Number::from(f_val as u32))
                    } else {
                        value.clone()
                    }
                } else {
                    value.clone()
                }
            }

            Value::String(s) => {
                if let Ok(int_val) = s.parse::<i64>() {
                    Value::Number(serde_json::Number::from(int_val))
                } else if let Ok(float_val) = s.parse::<f64>() {
                    if let Some(number) = serde_json::Number::from_f64(float_val) {
                        Value::Number(number)
                    } else {
                        value.clone()
                    }
                } else {
                    value.clone()
                }
            }

            Value::Object(nested_map) => Value::Object(convert_object_values(nested_map)?),

            Value::Array(nested_array) => Value::Array(convert_array_values(nested_array)?),

            _ => value.clone(),
        };

        converted_map.insert(key.clone(), converted_value);
    }

    Ok(converted_map)
}

fn convert_array_values(arr: &[Value]) -> Result<Vec<Value>> {
    let mut converted_array = Vec::new();

    for value in arr {
        let converted_value = match value {
            Value::Number(n) if n.is_f64() => {
                if let Some(f_val) = n.as_f64() {
                    if (0.0..=255.0).contains(&f_val) && f_val.fract() == 0.0 {
                        Value::Number(serde_json::Number::from(f_val as u8))
                    } else {
                        value.clone()
                    }
                } else {
                    value.clone()
                }
            }

            Value::Object(nested_map) => Value::Object(convert_object_values(nested_map)?),

            Value::Array(nested_array) => Value::Array(convert_array_values(nested_array)?),

            _ => value.clone(),
        };

        converted_array.push(converted_value);
    }

    Ok(converted_array)
}

fn convert_scalar_value(value: &Value) -> Result<Value> {
    match value {
        Value::Number(n) if n.is_f64() => {
            if let Some(f_val) = n.as_f64() {
                if f_val.fract() == 0.0 && f_val >= i32::MIN as f64 && f_val <= i32::MAX as f64 {
                    Ok(Value::Number(serde_json::Number::from(f_val as i32)))
                } else {
                    Ok(value.clone())
                }
            } else {
                Ok(value.clone())
            }
        }

        Value::String(s) => {
            if let Ok(int_val) = s.parse::<i64>() {
                Ok(Value::Number(serde_json::Number::from(int_val)))
            } else if let Ok(float_val) = s.parse::<f64>() {
                if let Some(number) = serde_json::Number::from_f64(float_val) {
                    Ok(Value::Number(number))
                } else {
                    Ok(value.clone())
                }
            } else {
                Ok(value.clone())
            }
        }

        _ => Ok(value.clone()),
    }
}

pub struct RpcRegistry {
    handlers: HashMap<String, RpcHandler>,
}

impl RpcRegistry {
    pub fn new() -> Self {
        Self { handlers: HashMap::new() }
    }

    pub fn register_typed<P, R, F>(&mut self, method: &str, func: F)
    where
        P: DeserializeOwned,
        R: Serialize + Send + 'static,
        F: Fn(P) -> Result<R> + Send + Sync + 'static,
    {
        self.register_async_typed(method, move |params| ready(func(params)));
    }

    pub fn register_no_params<R, F>(&mut self, method: &str, func: F)
    where
        R: Serialize + Send + 'static,
        F: Fn() -> Result<R> + Send + Sync + 'static,
    {
        self.register_async_no_params(method, move || ready(func()));
    }

    pub fn register_async_typed<P, R, F, Fut>(&mut self, method: &str, func: F)
    where
        P: DeserializeOwned,
        R: Serialize,
        F: Fn(P) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<R>> + Send + 'static,
    {
        self.register_async(method, move |params| {
            let call = parse_params(params).map(&func);
            Box::pin(async move { to_result(call?.await?) })
        });
    }

    pub fn register_async_no_params<R, F, Fut>(&mut self, method: &str, func: F)
    where
        R: Serialize,
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<R>> + Send + 'static,
    {
        self.register_async(method, move |_params| {
            let call = func();
            Box::pin(async move { to_result(call.await?) })
        });
    }

    pub fn register_async<F>(&mut self, method: &str, func: F)
    where
        F: Fn(Option<Value>) -> BoxFuture<'static, Result<Value>> + Send + Sync + 'static,
    {
        self.handlers.insert(method.to_string(), Box::new(func));
    }

    pub fn method_names(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self.handlers.keys().map(String::as_str).collect();
        names.sort_unstable();
        names
    }

    pub async fn call(&self, method: &str, params: Option<Value>) -> Result<Value> {
        let handler =
            self.handlers.get(method).ok_or_else(|| anyhow!("Method not found: {method}"))?;
        crate::observability::metrics::RPC_CALLS_TOTAL.with_label_values(&[method]).inc();
        let _rpc_timer = crate::observability::metrics::RPC_LATENCY_SECONDS.start_timer();
        async { handler(params).await }.instrument(tracing::info_span!("rpc", %method)).await
    }
}

impl Default for RpcRegistry {
    fn default() -> Self {
        Self::new()
    }
}

fn to_result<R: Serialize>(result: R) -> Result<Value> {
    serde_json::to_value(result).map_err(|e| anyhow!("Serialization failed: {e}"))
}

pub struct JsonRpcProcessor {
    registry: Arc<RpcRegistry>,
}

impl JsonRpcProcessor {
    pub fn new(registry: Arc<RpcRegistry>) -> Self {
        Self { registry }
    }

    pub async fn handle_message(&self, message: DataChannelMessage, session: &Session) {
        let response = self.dispatch(&message.data).await;
        if let Err(e) = self.send_response(&response, session).await {
            error!("Failed to send RPC response: {}", e);
        }
    }

    pub async fn dispatch(&self, data: &[u8]) -> JsonRpcResponse {
        let request: JsonRpcRequest = match serde_json::from_slice(data) {
            Ok(req) => req,
            Err(e) => {
                warn!("Failed to parse JSON-RPC request: {}", e);
                return JsonRpcResponse {
                    jsonrpc: "2.0".to_string(),
                    result: None,
                    error: Some(JsonRpcError::parse_error()),
                    id: None,
                };
            }
        };

        debug!("Received RPC request: method={}, id={:?}", request.method, request.id);

        let Some(handler) = self.registry.handlers.get(&request.method) else {
            warn!("Method not found: {}", request.method);
            return JsonRpcResponse {
                jsonrpc: "2.0".to_string(),
                result: None,
                error: Some(JsonRpcError::method_not_found()),
                id: request.id,
            };
        };

        // Counted only for registered methods: the label comes from the client,
        // and every distinct value is a metric series kept for the process's life.
        crate::observability::metrics::RPC_CALLS_TOTAL.with_label_values(&[&request.method]).inc();
        let _rpc_timer = crate::observability::metrics::RPC_LATENCY_SECONDS.start_timer();
        let span = tracing::info_span!("rpc", method = %request.method, id = ?request.id);
        match async { handler(request.params).await }.instrument(span).await {
            Ok(result) => JsonRpcResponse {
                jsonrpc: "2.0".to_string(),
                result: Some(result),
                error: None,
                id: request.id,
            },
            Err(e) => {
                error!("RPC handler error: {}", e);
                JsonRpcResponse {
                    jsonrpc: "2.0".to_string(),
                    result: None,
                    error: Some(JsonRpcError::internal_error(Some(e.to_string()))),
                    id: request.id,
                }
            }
        }
    }

    async fn send_response(&self, response: &JsonRpcResponse, session: &Session) -> Result<()> {
        let response_json = serde_json::to_string(response)?;
        debug!("Sending JSON-RPC response: {}", response_json);

        if let Some(rpc_channel) = &session.rpc_channel {
            if let Err(e) = rpc_channel.send_text(response_json).await {
                return Err(anyhow!("Failed to send RPC response: {}", e));
            }
        } else {
            warn!("No RPC channel available for session: {}", session.id);
        }

        Ok(())
    }
}
