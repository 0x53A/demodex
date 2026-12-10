//! Newline-delimited JSON-RPC 2.0 transport over stdio for `agy acp`.
use anyhow::{Context, Result, anyhow};
use futures_util::StreamExt;
use tokio_util::codec::{FramedRead, LinesCodec};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    process::Stdio,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::AsyncWriteExt,
    process::Command,
    sync::{mpsc, oneshot},
};

type Reply = oneshot::Sender<Result<Value>>;
type Waiters = Arc<Mutex<HashMap<u64, Reply>>>;

struct PendingCall<'a> {
    waiters: &'a Waiters,
    id: u64,
}
impl Drop for PendingCall<'_> {
    fn drop(&mut self) {
        self.waiters.lock().unwrap().remove(&self.id);
    }
}

struct Outgoing {
    line: String,
    starts_prompt: bool,
    sent: oneshot::Sender<Result<()>>,
}

#[derive(Debug)]
pub struct AcpRemoteError(pub Value);
impl std::fmt::Display for AcpRemoteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(message) = self.0["message"].as_str() {
            write!(f, "Antigravity ACP: {message}")
        } else {
            write!(f, "Antigravity ACP: {}", self.0)
        }
    }
}
impl std::error::Error for AcpRemoteError {}

pub struct AcpRpc {
    out: mpsc::Sender<Outgoing>,
    pending: Waiters,
    next: AtomicU64,
    task: tokio::task::AbortHandle,
    stderr_task: tokio::task::AbortHandle,
}

impl Drop for AcpRpc {
    fn drop(&mut self) {
        self.task.abort();
        self.stderr_task.abort();
    }
}

impl AcpRpc {
    pub fn close(&self) {
        self.task.abort();
        self.stderr_task.abort();
        for (_, sender) in self.pending.lock().unwrap().drain() {
            let _ = sender.send(Err(anyhow!("ACP connection closed by manager")));
        }
    }

    pub fn spawn(mut command: Command) -> Result<(Self, mpsc::Receiver<Result<Value>>)> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .context("spawn agy acp")?;
        let mut stdin = child.stdin.take().context("missing ACP stdin")?;
        let stdout = child.stdout.take().context("missing ACP stdout")?;
        let stderr = child.stderr.take().context("missing ACP stderr")?;

        let stderr_task = tokio::spawn(async move {
            let mut lines = FramedRead::new(stderr, LinesCodec::new_with_max_length(64 * 1024));
            while let Some(line) = lines.next().await {
                let Ok(line) = line else { continue };
                let trimmed = line.trim();
                if !trimmed.is_empty() {
                    tracing::debug!(target: "demodex::acp::stderr", "{trimmed}");
                }
            }
        });

        let (out, mut commands) = mpsc::channel::<Outgoing>(64);
        let (events, receiver) = mpsc::channel(10_000);
        let pending: Waiters = Arc::new(Mutex::new(HashMap::new()));
        let waiters = pending.clone();

        let task = tokio::spawn(async move {
            // Keep child alive for the lifetime of this task; kill_on_drop cleans it up.
            let mut child = child;
            let mut lines = FramedRead::new(stdout, LinesCodec::new_with_max_length(16 * 1024 * 1024));
            let mut prompt_sent = false;
            let outcome: Result<()> = async {
                loop {
                    tokio::select! {
                        command = commands.recv() => {
                            let Some(command) = command else { return Ok(()); };
                            match async {
                                stdin.write_all(command.line.as_bytes()).await?;
                                stdin.write_all(b"\n").await?;
                                stdin.flush().await
                            }.await {
                                Ok(()) => {
                                    prompt_sent |= command.starts_prompt;
                                    let _ = command.sent.send(Ok(()));
                                }
                                Err(error) => {
                                    let _ = command.sent.send(Err(anyhow!(error.to_string())));
                                    return Err(error.into());
                                }
                            }
                        }
                        line = lines.next() => {
                            let Some(line) = line.transpose().context("read ACP stdout")? else {
                                let status = child.try_wait().ok().flatten();
                                return Err(anyhow!("agy acp exited{}", status.map(|s| format!(" ({s})")).unwrap_or_default()));
                            };
                            let trimmed = line.trim();
                            if trimmed.is_empty() {
                                continue;
                            }
                            let Ok(message) = serde_json::from_str::<Value>(trimmed) else {
                                tracing::debug!(target: "demodex::acp", "ignoring non-JSON stdout line");
                                continue;
                            };
                            if message.get("method").is_none() {
                                if let Some(id) = message["id"].as_u64() {
                                    let waiter = waiters.lock().unwrap().remove(&id);
                                    if let Some(waiter) = waiter {
                                        let reply = if let Some(error) = message.get("error").filter(|value| !value.is_null()) {
                                            Err(anyhow::Error::new(AcpRemoteError(error.clone())))
                                        } else {
                                            Ok(message["result"].clone())
                                        };
                                        let _ = waiter.send(reply);
                                    }
                                }
                            } else {
                                // History replay can arrive before the first live prompt.
                                if !prompt_sent && message["method"] == "session/update"
                                    && matches!(message["params"]["update"]["sessionUpdate"].as_str(),
                                        Some("agent_message_chunk" | "agent_thought_chunk"))
                                {
                                    continue;
                                }
                                events
                                    .try_send(Ok(message))
                                    .context("ACP event consumer fell behind; disconnecting instead of stalling RPC")?;
                            }
                        }
                    }
                }
            }
            .await;

            let _ = child.start_kill();
            let reason = outcome
                .err()
                .map(|e| e.to_string())
                .unwrap_or_else(|| "ACP connection closed".into());
            for (_, sender) in waiters.lock().unwrap().drain() {
                let _ = sender.send(Err(anyhow!(reason.clone())));
            }
            let _ = events.send(Err(anyhow!(reason))).await;
        });

        Ok((
            Self {
                out,
                pending,
                next: AtomicU64::new(1),
                task: task.abort_handle(),
                stderr_task: stderr_task.abort_handle(),
            },
            receiver,
        ))
    }

    async fn send_raw(&self, message: Value) -> Result<()> {
        let starts_prompt = message["method"] == "session/prompt";
        let line = serde_json::to_string(&message)?;
        let (sent, received) = oneshot::channel();
        tokio::time::timeout(Duration::from_secs(15), async {
            self.out
                .send(Outgoing { line, starts_prompt, sent })
                .await
                .context("ACP connection unavailable")?;
            received
                .await
                .context("ACP connection closed before send acknowledgement")?
        })
        .await
        .context("ACP send timed out; delivery is unknown, do not automatically retry")?
    }

    pub async fn notify(&self, method: &str, params: Value) -> Result<()> {
        self.send_raw(json!({"jsonrpc": "2.0", "method": method, "params": params}))
            .await
    }

    pub async fn reply(&self, id: Value, result: Value) -> Result<()> {
        self.send_raw(json!({"jsonrpc": "2.0", "id": id, "result": result}))
            .await
    }

    pub async fn reply_error(&self, id: Value, code: i64, message: &str) -> Result<()> {
        self.send_raw(json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}))
            .await
    }

    pub async fn call(&self, method: &str, params: Value) -> Result<Value> {
        self.call_timeout(method, params, Duration::from_secs(60)).await
    }

    pub async fn call_timeout(&self, method: &str, params: Value, timeout: Duration) -> Result<Value> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, sender);
        let _guard = PendingCall {
            waiters: &self.pending,
            id,
        };
        self.send_raw(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await?;
        tokio::time::timeout(timeout, receiver)
            .await
            .with_context(|| format!("ACP call {method} timed out"))?
            .context("ACP connection closed before reply")?
    }

    /// Long-running call (such as `session/prompt`) without a fixed reply timeout.
    pub async fn call_unbounded(&self, method: &str, params: Value) -> Result<Value> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, sender);
        let _guard = PendingCall {
            waiters: &self.pending,
            id,
        };
        self.send_raw(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await?;
        receiver
            .await
            .context("ACP connection closed before reply")?
    }
}
