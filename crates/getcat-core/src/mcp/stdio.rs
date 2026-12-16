//! Local subprocess Stdio MCP transport: newline-delimited JSON-RPC over `stdin`/`stdout`
//! with bounded `stderr` diagnostic capture and clean process termination.

use std::collections::HashMap;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader,
};
use tokio::process::{Child, Command};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use super::{
    McpCallError, McpError, McpOutcome, SESSION_VERSION, build_request_body, client_info,
    extract_result, is_notification,
};

const STDERR_CAP_BYTES: usize = 64 * 1024;
const MAX_BUFFERED_NOTIFICATIONS: usize = 500;
const GRACEFUL_EXIT_TIMEOUT: Duration = Duration::from_millis(300);

type PendingTx = oneshot::Sender<Result<(Value, Vec<Value>), McpError>>;

#[derive(Default)]
struct StdioRouterState {
    pending: HashMap<u64, PendingTx>,
    notifications: Vec<Value>,
    closed_error: Option<String>,
}

struct PendingGuard {
    id: u64,
    router: Arc<Mutex<StdioRouterState>>,
    armed: bool,
}

impl PendingGuard {
    fn disarm(mut self) {
        self.armed = false;
    }
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        if self.armed
            && let Ok(mut st) = self.router.lock()
        {
            st.pending.remove(&self.id);
        }
    }
}

#[derive(Debug, Clone)]
pub struct StdioLaunchConfig {
    pub command: String,
    pub args: Vec<String>,
    pub cwd: Option<String>,
    pub env: Vec<(String, String)>,
    pub inherit_env: bool,
}

struct StdioSession {
    stdin: Option<Box<dyn AsyncWrite + Unpin + Send>>,
    router: Arc<Mutex<StdioRouterState>>,
    stdout_task: JoinHandle<()>,
    stderr_task: Option<JoinHandle<()>>,
    child: Option<Child>,
    protocol_version: String,
}

impl Drop for StdioSession {
    fn drop(&mut self) {
        self.stdout_task.abort();
        if let Some(task) = self.stderr_task.take() {
            task.abort();
        }
    }
}

pub struct StdioTransport {
    config: Option<StdioLaunchConfig>,
    stderr_buf: Arc<Mutex<String>>,
    session: Option<StdioSession>,
}

impl StdioTransport {
    pub fn new(config: StdioLaunchConfig) -> Result<Self, McpError> {
        if config.command.trim().is_empty() {
            return Err(McpError::InvalidCommand(
                "MCP stdio command cannot be empty".into(),
            ));
        }
        Ok(Self {
            config: Some(config),
            stderr_buf: Arc::new(Mutex::new(String::new())),
            session: None,
        })
    }

    /// Wraps an already-open async writer/reader pair (used for deterministic tests).
    pub fn from_io<W, R>(writer: W, reader: R) -> Self
    where
        W: AsyncWrite + Unpin + Send + 'static,
        R: AsyncBufRead + Unpin + Send + 'static,
    {
        let stderr_buf = Arc::new(Mutex::new(String::new()));
        let router = Arc::new(Mutex::new(StdioRouterState::default()));
        let stdout_task = tokio::spawn(run_stdout_reader(
            reader,
            router.clone(),
            stderr_buf.clone(),
        ));
        Self {
            config: None,
            stderr_buf,
            session: Some(StdioSession {
                stdin: Some(Box::new(writer)),
                router,
                stdout_task,
                stderr_task: None,
                child: None,
                protocol_version: SESSION_VERSION.to_string(),
            }),
        }
    }

    pub fn stderr_snapshot(&self) -> String {
        self.stderr_buf
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default()
    }

    pub fn negotiated_protocol(&self) -> Option<&str> {
        self.session.as_ref().map(|s| s.protocol_version.as_str())
    }

    pub async fn initialize(
        &mut self,
        init_id: u64,
    ) -> Result<(Option<Value>, Option<String>), McpError> {
        if self.config.is_some() {
            self.close().await;
            if let Ok(mut buf) = self.stderr_buf.lock() {
                buf.clear();
            }
            self.spawn_child()?;
        }

        let res = self
            .request_traced(
                init_id,
                "initialize",
                json!({
                    "protocolVersion": SESSION_VERSION,
                    "capabilities": {},
                    "clientInfo": client_info(),
                }),
            )
            .await;

        let outcome = match res {
            Ok(outcome) => outcome,
            Err(err) => {
                // Give stderr reader a brief chance to drain immediate startup crash output.
                if self.stderr_snapshot().is_empty() {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                return Err(err.error);
            }
        };

        let negotiated = outcome.result["protocolVersion"]
            .as_str()
            .unwrap_or(SESSION_VERSION)
            .to_string();
        if let Some(session) = &mut self.session {
            session.protocol_version = negotiated.clone();
        }

        let note = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
        self.write_line(&note).await?;

        Ok((outcome.result.get("serverInfo").cloned(), Some(negotiated)))
    }

    pub async fn request_traced(
        &mut self,
        id: u64,
        method: &str,
        params: Value,
    ) -> Result<McpOutcome, Box<McpCallError>> {
        if self.session.is_none() {
            return Err(Box::new(McpCallError {
                error: McpError::NotInitialized,
                request: None,
                response: None,
            }));
        }

        let started = Instant::now();
        let body = build_request_body(id, method, params, false).map_err(|error| {
            Box::new(McpCallError {
                error,
                request: None,
                response: None,
            })
        })?;

        let router = self.session.as_ref().unwrap().router.clone();
        let (tx, rx) = oneshot::channel();
        {
            let mut st = router.lock().map_err(|_| {
                Box::new(McpCallError {
                    error: McpError::Transport("stdio router poisoned".into()),
                    request: Some(body.clone()),
                    response: None,
                })
            })?;
            if let Some(err) = &st.closed_error {
                return Err(Box::new(McpCallError {
                    error: McpError::ProcessExited(err.clone()),
                    request: Some(body.clone()),
                    response: None,
                }));
            }
            st.pending.insert(id, tx);
        }
        let guard = PendingGuard {
            id,
            router: router.clone(),
            armed: true,
        };

        self.write_line(&body).await.map_err(|error| {
            Box::new(McpCallError {
                error,
                request: Some(body.clone()),
                response: None,
            })
        })?;

        let awaited = rx.await.map_err(|_| {
            let reason = self.process_exit_message("process exited before responding");
            Box::new(McpCallError {
                error: McpError::ProcessExited(reason),
                request: Some(body.clone()),
                response: None,
            })
        })?;
        guard.disarm();

        let (msg, notifications) = awaited.map_err(|error| {
            Box::new(McpCallError {
                error,
                request: Some(body.clone()),
                response: None,
            })
        })?;
        let response = msg.clone();
        let result = extract_result(vec![msg], id).map_err(|error| {
            Box::new(McpCallError {
                error,
                request: Some(body.clone()),
                response: Some(response.clone()),
            })
        })?;
        Ok(McpOutcome {
            result,
            notifications,
            duration_ms: started.elapsed().as_millis() as u64,
            request: body,
            response,
        })
    }

    pub async fn close(&mut self) {
        let Some(mut session) = self.session.take() else {
            return;
        };
        // Closing stdin signals EOF to well-behaved MCP servers.
        session.stdin.take();
        if let Some(mut child) = session.child.take()
            && tokio::time::timeout(GRACEFUL_EXIT_TIMEOUT, child.wait())
                .await
                .is_err()
        {
            let _ = child.start_kill();
            let _ = child.wait().await;
        }
        session.stdout_task.abort();
        if let Some(task) = session.stderr_task.take() {
            task.abort();
        }
    }

    fn spawn_child(&mut self) -> Result<(), McpError> {
        let cfg = self
            .config
            .as_ref()
            .ok_or_else(|| McpError::InvalidCommand("missing stdio launch config".into()))?;
        let mut cmd = Command::new(cfg.command.trim());
        cmd.args(&cfg.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        {
            // CREATE_NO_WINDOW prevents spawning a console window for child MCP tools.
            cmd.creation_flags(0x0800_0000);
        }
        if !cfg.inherit_env {
            cmd.env_clear();
        }
        for (k, v) in &cfg.env {
            cmd.env(k, v);
        }
        if let Some(cwd) = &cfg.cwd
            && !cwd.trim().is_empty()
        {
            cmd.current_dir(cwd.trim());
        }

        let mut child = cmd.spawn().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                McpError::InvalidCommand(format!(
                    "command not found: '{}' (check PATH or use an absolute path)",
                    cfg.command.trim()
                ))
            } else {
                McpError::Transport(format!("failed to start '{}': {e}", cfg.command.trim()))
            }
        })?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| McpError::Transport("child stdin unavailable".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| McpError::Transport("child stdout unavailable".into()))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| McpError::Transport("child stderr unavailable".into()))?;

        let router = Arc::new(Mutex::new(StdioRouterState::default()));
        let stdout_task = tokio::spawn(run_stdout_reader(
            BufReader::new(stdout),
            router.clone(),
            self.stderr_buf.clone(),
        ));
        let stderr_task = tokio::spawn(run_stderr_reader(stderr, self.stderr_buf.clone()));

        self.session = Some(StdioSession {
            stdin: Some(Box::new(stdin)),
            router,
            stdout_task,
            stderr_task: Some(stderr_task),
            child: Some(child),
            protocol_version: SESSION_VERSION.to_string(),
        });
        Ok(())
    }

    async fn write_line(&mut self, value: &Value) -> Result<(), McpError> {
        let stderr_buf = self.stderr_buf.clone();
        let Some(session) = &mut self.session else {
            return Err(McpError::NotInitialized);
        };
        let Some(stdin) = &mut session.stdin else {
            return Err(McpError::ProcessExited("stdio stdin closed".into()));
        };
        let mut line = serde_json::to_string(value)
            .map_err(|e| McpError::InvalidResponse(format!("failed to serialize request: {e}")))?;
        line.push('\n');
        stdin.write_all(line.as_bytes()).await.map_err(|e| {
            McpError::ProcessExited(format_exit_message(&stderr_buf, &e.to_string()))
        })?;
        stdin.flush().await.map_err(|e| {
            McpError::ProcessExited(format_exit_message(&stderr_buf, &e.to_string()))
        })?;
        Ok(())
    }

    fn process_exit_message(&self, prefix: &str) -> String {
        format_exit_message(&self.stderr_buf, prefix)
    }
}

fn format_exit_message(stderr_buf: &Arc<Mutex<String>>, prefix: &str) -> String {
    let stderr = stderr_buf.lock().map(|s| s.clone()).unwrap_or_default();
    let tail = stderr.trim();
    if tail.is_empty() {
        prefix.to_string()
    } else {
        format!("{prefix}\n{tail}")
    }
}

async fn run_stdout_reader<R>(
    mut reader: R,
    router: Arc<Mutex<StdioRouterState>>,
    stderr_buf: Arc<Mutex<String>>,
) where
    R: AsyncBufRead + Unpin + Send,
{
    let mut line_bytes = Vec::new();
    let close_reason = loop {
        line_bytes.clear();
        match reader.read_until(b'\n', &mut line_bytes).await {
            Ok(0) => break "process exited (EOF)".to_string(),
            Ok(_) => {
                let raw = String::from_utf8_lossy(&line_bytes);
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    continue;
                }
                match serde_json::from_str::<Value>(trimmed) {
                    Ok(val) => {
                        if let Some(id) = val.get("id").and_then(Value::as_u64)
                            && (val.get("result").is_some() || val.get("error").is_some())
                        {
                            if let Ok(mut st) = router.lock() {
                                let notes = std::mem::take(&mut st.notifications);
                                if let Some(tx) = st.pending.remove(&id) {
                                    let _ = tx.send(Ok((val, notes)));
                                }
                            }
                        } else if is_notification(&val)
                            && let Ok(mut st) = router.lock()
                        {
                            if st.notifications.len() >= MAX_BUFFERED_NOTIFICATIONS {
                                st.notifications.remove(0);
                            }
                            st.notifications.push(val);
                        }
                    }
                    Err(_) => {
                        append_bounded(&stderr_buf, &format!("[stdout] {trimmed}\n"));
                    }
                }
            }
            Err(e) => break format!("stdout read error: {e}"),
        }
    };

    // Brief yield to let concurrent stderr chunks arrive before summarizing the exit error.
    tokio::time::sleep(Duration::from_millis(15)).await;
    let stderr_tail = stderr_buf
        .lock()
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let full_reason = if stderr_tail.is_empty() {
        close_reason
    } else {
        format!("{close_reason}\n{stderr_tail}")
    };

    if let Ok(mut st) = router.lock() {
        st.closed_error = Some(full_reason.clone());
        for (_, tx) in st.pending.drain() {
            let _ = tx.send(Err(McpError::ProcessExited(full_reason.clone())));
        }
    }
}

async fn run_stderr_reader(
    mut reader: tokio::process::ChildStderr,
    stderr_buf: Arc<Mutex<String>>,
) {
    let mut chunk = [0u8; 4096];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let text = String::from_utf8_lossy(&chunk[..n]);
                append_bounded(&stderr_buf, &text);
            }
        }
    }
}

fn append_bounded(buf: &Arc<Mutex<String>>, text: &str) {
    let Ok(mut guard) = buf.lock() else {
        return;
    };
    guard.push_str(text);
    if guard.len() > STDERR_CAP_BYTES {
        let mut drop_len = guard.len() - STDERR_CAP_BYTES;
        while drop_len < guard.len() && !guard.is_char_boundary(drop_len) {
            drop_len += 1;
        }
        guard.drain(..drop_len);
    }
}
