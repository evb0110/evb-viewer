//! Newline-delimited JSON-RPC to a provider child: correlated requests with
//! a timeout, notifications and server requests to the driver. A malformed
//! or oversized line ends the stream; the driver reports the exit once.
use super::super::process::{Line, Provider, Spec};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Duration,
};

pub enum Incoming {
    Notification(String, Value),
    /// A request from the provider; the driver answers through `respond`.
    Request(Value, String),
    Exited(String),
    /// Queued by the driver itself: the provider did not start the turn.
    Refused(String),
}

type Pending = Arc<Mutex<HashMap<u64, mpsc::Sender<Result<Value, String>>>>>;

#[derive(Clone)]
pub struct Rpc {
    provider: Arc<Mutex<Provider>>,
    pending: Pending,
    next: Arc<Mutex<u64>>,
}

impl Rpc {
    pub fn spawn(spec: Spec, incoming: mpsc::Sender<Incoming>) -> std::io::Result<Self> {
        let (lines, received) = mpsc::channel();
        let provider = Arc::new(Mutex::new(Provider::spawn(spec, lines)?));
        let pending: Pending = Arc::default();
        // The reader must not keep the process alive once its owner drops it.
        let weak = Arc::downgrade(&provider);
        let rpc = Self {
            provider: provider.clone(),
            pending: pending.clone(),
            next: Arc::new(Mutex::new(0)),
        };
        thread::Builder::new()
            .name("evb-provider-rpc".into())
            .spawn(move || {
                let reason = loop {
                    let line = match received.recv() {
                        Ok(Line::Text(line)) => line,
                        Ok(Line::Oversized) => {
                            break "the provider sent an oversized message".to_owned();
                        }
                        Ok(Line::Closed) | Err(_) => {
                            let detail = weak
                                .upgrade()
                                .and_then(|p| p.lock().ok().map(|p| p.diagnostic()))
                                .unwrap_or_default();
                            break if detail.is_empty() {
                                "the provider exited".to_owned()
                            } else {
                                format!("the provider exited: {detail}")
                            };
                        }
                    };
                    let Ok(message) = serde_json::from_str::<Value>(&line) else {
                        break "the provider sent malformed output".to_owned();
                    };
                    let method = message
                        .get("method")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    match (message.get("id").cloned(), method) {
                        (Some(id), Some(method)) => {
                            if incoming.send(Incoming::Request(id, method)).is_err() {
                                return;
                            }
                        }
                        (None, Some(method)) => {
                            let params = message.get("params").cloned().unwrap_or(Value::Null);
                            if incoming
                                .send(Incoming::Notification(method, params))
                                .is_err()
                            {
                                return;
                            }
                        }
                        (Some(id), None) => {
                            let waiter = id
                                .as_u64()
                                .and_then(|id| pending.lock().unwrap().remove(&id));
                            if let Some(waiter) = waiter {
                                let reply = match message.get("error") {
                                    Some(error) => Err(error["message"]
                                        .as_str()
                                        .unwrap_or("request failed")
                                        .to_owned()),
                                    None => {
                                        Ok(message.get("result").cloned().unwrap_or(Value::Null))
                                    }
                                };
                                let _ = waiter.send(reply);
                            }
                        }
                        (None, None) => {}
                    }
                };
                for (_, waiter) in pending.lock().unwrap().drain() {
                    let _ = waiter.send(Err(reason.clone()));
                }
                let _ = incoming.send(Incoming::Exited(reason));
            })?;
        Ok(rpc)
    }

    fn write(&self, message: &Value) -> Result<(), String> {
        self.provider
            .lock()
            .unwrap()
            .write_line(&message.to_string())
            .map_err(|e| format!("the provider stopped reading: {e}"))
    }

    pub fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        let id = {
            let mut next = self.next.lock().unwrap();
            *next += 1;
            *next
        };
        let (send, receive) = mpsc::channel();
        self.pending.lock().unwrap().insert(id, send);
        if let Err(error) =
            self.write(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
        {
            self.pending.lock().unwrap().remove(&id);
            return Err(error);
        }
        match receive.recv_timeout(timeout) {
            Ok(reply) => reply,
            Err(_) => {
                self.pending.lock().unwrap().remove(&id);
                Err(format!("{method} timed out after {}s.", timeout.as_secs()))
            }
        }
    }

    pub fn notify(&self, method: &str, params: Option<Value>) -> Result<(), String> {
        let mut message = json!({"jsonrpc": "2.0", "method": method});
        if let Some(params) = params {
            message["params"] = params;
        }
        self.write(&message)
    }

    pub fn respond(&self, id: Value, result: Result<Value, (i64, &str)>) {
        let message = match result {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Err((code, text)) => {
                json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": text}})
            }
        };
        let _ = self.write(&message);
    }

    pub fn process_id(&self) -> u32 {
        self.provider.lock().unwrap().id()
    }

    pub fn stop(&self) {
        self.provider
            .lock()
            .unwrap()
            .stop(Duration::from_millis(500));
    }
}
