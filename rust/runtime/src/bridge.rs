use anyhow::{ensure, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch, Semaphore};
use tokio::task::{spawn_blocking, JoinHandle, JoinSet};
use tokio::time::{interval_at, timeout, Instant, MissedTickBehavior};
use variant1_kernel_supervisor::bridge::{Bridge, DEFAULT_MAX_FRAME_BYTES, HANDSHAKE, SCHEMA};

const IO_TIMEOUT: Duration = Duration::from_secs(5);
const SHUTDOWN_GRACE: Duration = Duration::from_secs(1);
const CONTROL_CONNECTIONS: usize = 8;

pub struct BridgeConfig {
    pub secret: Vec<u8>,
    pub nonce: String,
    pub generation: u64,
    pub max_frame_bytes: usize,
    pub cancellation_capacity: usize,
    pub max_in_flight: usize,
    pub wait_heartbeat: Duration,
}

impl BridgeConfig {
    pub fn new(secret: Vec<u8>, nonce: String, generation: u64) -> Self {
        Self {
            secret,
            nonce,
            generation,
            max_frame_bytes: DEFAULT_MAX_FRAME_BYTES,
            cancellation_capacity: 2048,
            max_in_flight: 8,
            wait_heartbeat: Duration::from_secs(20),
        }
    }

    fn codec(&self) -> Result<Bridge<'_>> {
        Ok(Bridge::new(
            &self.secret,
            &self.nonce,
            self.generation,
            self.max_frame_bytes,
        )?)
    }

    fn envelope(&self, id: &str, mut fields: Value) -> Value {
        fields["schema"] = SCHEMA.into();
        fields["nonce"] = self.nonce.as_str().into();
        fields["generation"] = self.generation.into();
        fields["request_id"] = id.into();
        fields
    }
}

pub type InvokeFuture = Pin<Box<dyn Future<Output = Result<Value>> + Send + 'static>>;

pub trait InvokeHandler: Send + Sync {
    fn invoke(&self, request: Value, cancellation: Cancellation) -> InvokeFuture;
    fn control_candidate(&self, _request: &Value) -> bool {
        false
    }
    fn terminal_observation(&self, _cell: &crate::kernel::CellRequest) -> Option<String> {
        None
    }
}

impl<F, Fut> InvokeHandler for F
where
    F: Fn(Value, Cancellation) -> Fut + Send + Sync,
    Fut: Future<Output = Result<Value>> + Send + 'static,
{
    fn invoke(&self, request: Value, cancellation: Cancellation) -> InvokeFuture {
        Box::pin(self(request, cancellation))
    }
}

#[derive(Clone)]
pub struct Cancellation {
    signal: watch::Sender<bool>,
    waiting_for_user: Arc<AtomicBool>,
}

impl Default for Cancellation {
    fn default() -> Self {
        Self::new()
    }
}

impl Cancellation {
    fn new() -> Self {
        Self {
            signal: watch::channel(false).0,
            waiting_for_user: Arc::default(),
        }
    }

    pub fn cancel(&self) {
        self.signal.send_replace(true);
    }

    pub fn is_cancelled(&self) -> bool {
        *self.signal.borrow()
    }

    pub async fn cancelled(&self) {
        let _ = self
            .signal
            .subscribe()
            .wait_for(|cancelled| *cancelled)
            .await;
    }

    pub fn set_waiting_for_user(&self, waiting: bool) {
        self.waiting_for_user.store(waiting, Ordering::Release);
    }
}

pub struct BridgeServer {
    endpoint: SocketAddr,
    shared: Arc<Shared>,
    listener: tokio::sync::Mutex<Option<JoinHandle<io::Result<()>>>>,
}

impl BridgeServer {
    pub async fn start(mut config: BridgeConfig, handler: Arc<dyn InvokeHandler>) -> Result<Self> {
        config.max_frame_bytes = config.max_frame_bytes.clamp(1024, u32::MAX as usize);
        config.max_in_flight = config.max_in_flight.clamp(1, 64);
        config.wait_heartbeat = config
            .wait_heartbeat
            .clamp(Duration::from_millis(10), Duration::from_secs(20));
        config.codec()?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let endpoint = listener.local_addr()?;
        let shared = Arc::new(Shared {
            slots: Semaphore::new(config.max_in_flight),
            controls: Semaphore::new(1),
            config: Arc::new(config),
            handler,
            registry: Mutex::default(),
            stop: watch::channel(false).0,
        });
        let task = tokio::spawn(Arc::clone(&shared).listen(listener));
        Ok(Self {
            endpoint,
            shared,
            listener: tokio::sync::Mutex::new(Some(task)),
        })
    }

    pub fn endpoint(&self) -> SocketAddr {
        self.endpoint
    }

    pub fn handshaken(&self) -> bool {
        self.shared.registry().handshaken
    }

    pub async fn register_execution(
        &self,
        execution_id: &str,
        outer_tool_call_id: &str,
    ) -> Result<()> {
        ensure!(
            !execution_id.is_empty() && !outer_tool_call_id.is_empty(),
            "missing kernel execution origin"
        );
        let mut registry = self.shared.registry();
        ensure!(!registry.closed, "kernel bridge is closed");
        ensure!(
            !registry.executions.contains_key(execution_id)
                && registry
                    .active
                    .values()
                    .all(|call| call.origin.execution_id != execution_id),
            "kernel execution is already admitted"
        );
        registry.executions.insert(
            execution_id.to_owned(),
            Arc::new(Origin {
                execution_id: execution_id.to_owned(),
                outer_tool_call_id: outer_tool_call_id.to_owned(),
            }),
        );
        Ok(())
    }

    pub async fn cancel_execution(&self, execution_id: &str, wait: Duration) -> bool {
        let pending = self.shared.registry().retire(execution_id);
        timeout(wait, async {
            for mut settled in pending {
                let _ = settled.changed().await;
            }
        })
        .await
        .is_ok()
    }

    pub async fn forget_execution(&self, execution_id: &str) {
        self.shared.registry().retire(execution_id);
    }

    pub async fn close(&self) -> Result<()> {
        self.shared.shutdown();
        let mut task = self.listener.lock().await;
        if let Some(listener) = task.as_mut() {
            let result = listener.await;
            task.take();
            result??;
        }
        Ok(())
    }
}

impl Drop for BridgeServer {
    fn drop(&mut self) {
        self.shared.shutdown();
    }
}

struct Shared {
    config: Arc<BridgeConfig>,
    handler: Arc<dyn InvokeHandler>,
    registry: Mutex<Registry>,
    slots: Semaphore,
    controls: Semaphore,
    stop: watch::Sender<bool>,
}

struct Origin {
    execution_id: String,
    outer_tool_call_id: String,
}

struct Active {
    control: bool,
    origin: Arc<Origin>,
    fingerprint: [u8; 32],
    cancellation: Cancellation,
    settled: watch::Sender<()>,
}

#[derive(Default)]
struct Registry {
    handshaken: bool,
    closed: bool,
    executions: HashMap<String, Arc<Origin>>,
    active: HashMap<String, Active>,
    pending: HashMap<String, Arc<Origin>>,
}

struct Invocation<'a> {
    control: bool,
    shared: &'a Shared,
    id: &'a str,
    cancellation: Cancellation,
}

impl Drop for Invocation<'_> {
    fn drop(&mut self) {
        self.shared.registry().active.remove(self.id);
    }
}

fn failure(code: &str, message: &str) -> Value {
    json!({"ok": false, "error": {"code": code, "message": message}})
}

fn protocol_error(message: &str) -> Value {
    failure("bridge_protocol_error", message)
}

fn cancelled() -> Value {
    failure(
        "cancelled",
        "The capability call was cancelled before admission.",
    )
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.chars().take(161).count() <= 160
}

impl Registry {
    fn retire(&mut self, execution_id: &str) -> Vec<watch::Receiver<()>> {
        self.executions.remove(execution_id);
        self.pending
            .retain(|_, origin| origin.execution_id != execution_id);
        self.active
            .values()
            .filter(|call| call.origin.execution_id == execution_id)
            .map(|call| {
                call.cancellation.cancel();
                call.settled.subscribe()
            })
            .collect()
    }

    fn cancel(&mut self, target: &str, origin: Arc<Origin>, capacity: usize) -> Value {
        if !valid_id(target) {
            return protocol_error("bridge cancellation target is invalid");
        }
        let active = self.active.get(target);
        let prior = active
            .map(|call| &call.origin)
            .or_else(|| self.pending.get(target));
        if prior.is_some_and(|owner| !Arc::ptr_eq(owner, &origin)) {
            return failure(
                "cancel_origin_mismatch",
                "Cancellation origin does not own the target request.",
            );
        }
        if let Some(call) = active {
            call.cancellation.cancel();
        } else if prior.is_none() {
            if self.pending.len() >= capacity {
                return failure(
                    "cancel_capacity_exhausted",
                    "Pending cancellation capacity is full.",
                );
            }
            self.pending.insert(target.to_owned(), origin);
        }
        json!({"ok": true, "target_request_id": target, "active": active.is_some()})
    }

    fn admit(
        &mut self,
        config: &BridgeConfig,
        id: &str,
        request: &Value,
        fingerprint: [u8; 32],
        control: bool,
    ) -> Dispatch {
        if self.closed {
            return Dispatch::Reply(protocol_error("kernel bridge is closed"));
        }
        if id.is_empty() {
            return Dispatch::Reply(protocol_error("bridge request ID is invalid"));
        }
        if request["generation"].as_u64() != Some(config.generation) {
            return Dispatch::Reply(protocol_error("bridge kernel generation is stale"));
        }
        let op = request["op"].as_str().unwrap_or_default();
        if op == "handshake" {
            if request["handshake"] != HANDSHAKE {
                return Dispatch::Reply(protocol_error("kernel bridge handshake is unsupported"));
            }
            self.handshaken = true;
            return Dispatch::Reply(json!({"ok": true, "handshake": HANDSHAKE}));
        }
        if !matches!(op, "invoke" | "invoke_many" | "cancel") {
            return Dispatch::Reply(protocol_error("kernel bridge operation is unsupported"));
        }
        if !self.handshaken {
            return Dispatch::Reply(protocol_error("kernel bridge handshake is incomplete"));
        }
        let execution_id = request["execution_id"].as_str().unwrap_or_default();
        let origin = self.executions.get(execution_id);
        if op == "cancel" {
            if execution_id.is_empty()
                || request["outer_tool_call_id"]
                    .as_str()
                    .is_none_or(str::is_empty)
            {
                return Dispatch::Reply(protocol_error("bridge cancellation origin is missing"));
            }
            let Some(origin) =
                origin.filter(|origin| request["outer_tool_call_id"] == origin.outer_tool_call_id)
            else {
                return Dispatch::Reply(failure(
                    "cancel_origin_mismatch",
                    "Cancellation origin is not admitted.",
                ));
            };
            let target = request["target_request_id"].as_str().unwrap_or_default();
            return Dispatch::Reply(self.cancel(
                target,
                Arc::clone(origin),
                config.cancellation_capacity,
            ));
        }
        let Some(origin) = origin else {
            return Dispatch::Reply(failure(
                "stale_execution_admission",
                "This call is outside the admitted cell.",
            ));
        };
        if request["outer_tool_call_id"] != origin.outer_tool_call_id {
            return Dispatch::Reply(failure(
                "outer_call_mismatch",
                "Kernel capability outer-call attribution is stale.",
            ));
        }
        if let Some(call) = self.active.get(id) {
            return Dispatch::Reply(if call.fingerprint == fingerprint {
                failure(
                    "duplicate_request_in_flight",
                    "Bridge request ID is already in flight.",
                )
            } else {
                failure(
                    "duplicate_request_conflict",
                    "Bridge request ID conflicts with the active payload.",
                )
            });
        }
        if let Some(owner) = self.pending.get(id) {
            if !Arc::ptr_eq(owner, origin) {
                return Dispatch::Reply(failure(
                    "cancel_origin_mismatch",
                    "Cancellation belongs to another execution.",
                ));
            }
            self.pending.remove(id);
            return Dispatch::Reply(cancelled());
        }
        let capacity = if control { 2 } else { config.max_in_flight * 2 };
        if self
            .active
            .values()
            .filter(|call| call.control == control)
            .count()
            >= capacity
        {
            return Dispatch::Reply(failure(
                "bridge_capacity_exhausted",
                "Bridge invocation queue is full.",
            ));
        }
        let cancellation = Cancellation::new();
        self.active.insert(
            id.to_owned(),
            Active {
                control,
                origin: Arc::clone(origin),
                fingerprint,
                cancellation: cancellation.clone(),
                settled: watch::channel(()).0,
            },
        );
        Dispatch::Invoke(cancellation)
    }
}

enum Dispatch {
    Reply(Value),
    Invoke(Cancellation),
}

impl Shared {
    fn registry(&self) -> MutexGuard<'_, Registry> {
        self.registry.lock().unwrap_or_else(|err| err.into_inner())
    }

    fn shutdown(&self) {
        let mut registry = self.registry();
        if registry.closed {
            return;
        }
        registry.closed = true;
        registry.handshaken = false;
        registry.executions.clear();
        registry.pending.clear();
        for call in registry.active.values() {
            call.cancellation.cancel();
        }
        self.stop.send_replace(true);
    }

    async fn listen(self: Arc<Self>, listener: TcpListener) -> io::Result<()> {
        let mut stop = self.stop.subscribe();
        let mut clients = JoinSet::new();
        let limit = self.config.max_in_flight * 2 + CONTROL_CONNECTIONS;
        let result = loop {
            tokio::select! {
                biased;
                _ = stop.wait_for(|closed| *closed) => break Ok(()),
                Some(_) = clients.join_next(), if !clients.is_empty() => {}
                accepted = listener.accept(), if clients.len() < limit => match accepted {
                    Ok((stream, _)) => {
                        clients.spawn(Arc::clone(&self).serve(stream));
                    }
                    Err(err) if err.kind() == io::ErrorKind::ConnectionAborted => continue,
                    Err(err) => break Err(err),
                }
            }
        };
        drop(listener);
        self.shutdown();
        if timeout(SHUTDOWN_GRACE, async {
            while clients.join_next().await.is_some() {}
        })
        .await
        .is_err()
        {
            clients.shutdown().await;
        }
        result
    }

    async fn serve(self: Arc<Self>, mut stream: TcpStream) -> Result<()> {
        let mut stop = self.stop.subscribe();
        let received = tokio::select! {
            biased;
            _ = stop.wait_for(|closed| *closed) => return Ok(()),
            result = timeout(IO_TIMEOUT, self.receive(&mut stream)) => result?,
        };
        let (request, fingerprint) = match received {
            Ok(packet) => packet,
            Err(err) => {
                return self
                    .send_control(&mut stream, "", protocol_error(&err.to_string()))
                    .await
            }
        };
        let id = request["request_id"]
            .as_str()
            .filter(|id| valid_id(id))
            .unwrap_or_default()
            .to_owned();
        let control = self.handler.control_candidate(&request);
        let dispatch = self
            .registry()
            .admit(&self.config, &id, &request, fingerprint, control);
        match dispatch {
            Dispatch::Reply(fields) => self.send_control(&mut stream, &id, fields).await,
            Dispatch::Invoke(cancellation) => {
                let call = Invocation {
                    control,
                    shared: &self,
                    id: &id,
                    cancellation,
                };
                call.run(&mut stream, request).await
            }
        }
    }

    async fn receive(&self, stream: &mut TcpStream) -> Result<(Value, [u8; 32])> {
        let size = stream.read_u32().await? as usize;
        ensure!(
            size > 0 && size <= self.config.max_frame_bytes,
            "bridge frame length is not admitted"
        );
        let mut body = vec![0; size];
        stream.read_exact(&mut body).await?;
        let config = Arc::clone(&self.config);
        let verify = move || -> Result<_> {
            let request = config.codec()?.authenticate(&body)?;
            let mut hash = Sha256::new();
            if matches!(request["op"].as_str(), Some("invoke" | "invoke_many")) {
                serde_json::to_writer(&mut hash, &request)?;
            }
            Ok((request, hash.finalize().into()))
        };
        if size > 64 * 1024 {
            spawn_blocking(verify).await?
        } else {
            verify()
        }
    }

    async fn send_control(&self, stream: &mut TcpStream, id: &str, fields: Value) -> Result<()> {
        let payload = self.config.envelope(id, fields);
        for frame in self.config.codec()?.response(payload)? {
            timeout(IO_TIMEOUT, stream.write_all(&frame?)).await??;
        }
        Ok(())
    }

    async fn send_result(&self, stream: &mut TcpStream, id: &str, fields: Value) -> Result<()> {
        let config = Arc::clone(&self.config);
        let payload = config.envelope(id, fields);
        let id = id.to_owned();
        let (tx, mut rx) = mpsc::channel(1);
        let producer = spawn_blocking(move || -> Result<()> {
            let codec = config.codec()?;
            let frames = match codec.response(payload) {
                Ok(frames) => frames,
                Err(err) => {
                    codec.response(config.envelope(&id, protocol_error(&err.to_string())))?
                }
            };
            for frame in frames {
                if tx.blocking_send(frame?).is_err() {
                    break;
                }
            }
            Ok(())
        });
        let sent = async {
            while let Some(frame) = rx.recv().await {
                timeout(IO_TIMEOUT, stream.write_all(&frame)).await??;
            }
            Ok(())
        }
        .await;
        drop(rx);
        producer.await??;
        sent
    }
}

impl Invocation<'_> {
    async fn invoke(&self, request: Value) -> Result<Value> {
        let slots = if self.control {
            &self.shared.controls
        } else {
            &self.shared.slots
        };
        let _permit = tokio::select! {
            biased;
            _ = self.cancellation.cancelled() => return Ok(cancelled()),
            permit = slots.acquire() => permit?,
        };
        if self.cancellation.is_cancelled() {
            return Ok(cancelled());
        }
        let result = self
            .shared
            .handler
            .invoke(request, self.cancellation.clone())
            .await?;
        ensure!(
            result["ok"].is_boolean()
                && [
                    "op",
                    "in_flight",
                    "waiting_for_user",
                    "response_stream",
                    "response_part"
                ]
                .iter()
                .all(|key| result.get(key).is_none()),
            "invalid bridge handler response"
        );
        Ok(result)
    }

    async fn run(&self, stream: &mut TcpStream, request: Value) -> Result<()> {
        let config = &self.shared.config;
        let period = config.wait_heartbeat;
        let mut heartbeat = interval_at(
            Instant::now() + period.min(Duration::from_millis(100)),
            period,
        );
        heartbeat.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let operation = self.invoke(request);
        tokio::pin!(operation);
        loop {
            tokio::select! {
                biased;
                result = &mut operation => {
                    let fields = result.unwrap_or_else(|err| failure("bridge_host_error", &err.to_string()));
                    return self.shared.send_result(stream, self.id, fields).await;
                }
                _ = stream.read_u8() => break,
                _ = heartbeat.tick() => {
                    let fields = json!({
                        "in_flight": true,
                        "waiting_for_user": self.cancellation.waiting_for_user.load(Ordering::Acquire),
                    });
                    let frame = config.codec()?.encode(config.envelope(self.id, fields))?;
                    if !matches!(timeout(IO_TIMEOUT, stream.write_all(&frame)).await, Ok(Ok(()))) {
                        break;
                    }
                }
            }
        }
        self.cancellation.cancel();
        let _ = timeout(SHUTDOWN_GRACE, operation).await;
        Ok(())
    }
}
