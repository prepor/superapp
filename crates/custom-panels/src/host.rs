//! Bounded host operations callable by custom panels (`sql.query`, `sql.schema`, `fetch`, `exec`).

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use superapp_core::default_registry;
use superapp_storage::{ReadOnlyQueryOpts, execute_readonly_sql, query::query_output_to_json};

const DEFAULT_FETCH_TIMEOUT_MS: u64 = 15_000;
const MAX_FETCH_TIMEOUT_MS: u64 = 60_000;
const MAX_FETCH_BODY_BYTES: usize = 2 * 1024 * 1024;

#[cfg(not(target_os = "android"))]
const DEFAULT_EXEC_TIMEOUT_MS: u64 = 15_000;
#[cfg(not(target_os = "android"))]
const MAX_EXEC_TIMEOUT_MS: u64 = 120_000;
#[cfg(not(target_os = "android"))]
const MAX_EXEC_OUTPUT_BYTES: usize = 256 * 1024;

#[derive(Debug, Deserialize)]
pub struct FetchRequest {
    pub url: String,
    #[serde(default)]
    pub method: Option<String>,
    #[serde(default)]
    pub headers: HashMap<String, String>,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default, rename = "timeoutMs")]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Serialize)]
pub struct FetchResult {
    pub status: u16,
    pub ok: bool,
    pub headers: HashMap<String, String>,
    pub body: String,
    pub truncated: bool,
}

#[derive(Debug, Deserialize)]
pub struct ExecRequest {
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
    #[serde(default)]
    pub stdin: Option<String>,
    #[serde(default, rename = "timeoutMs")]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Serialize)]
pub struct ExecResult {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
    #[serde(rename = "timedOut")]
    pub timed_out: bool,
}

pub fn run_sql_query(db_path: &Path, sql: &str, params: &[Value]) -> Result<Value, String> {
    let out = execute_readonly_sql(db_path, sql, params, &ReadOnlyQueryOpts::default())?;
    let mut val = query_output_to_json(&out);
    if let Some(obj) = val.as_object_mut() {
        // Expose friendly JS camelCase alias alongside snake_case.
        let rows_returned = obj
            .get("rows_returned")
            .cloned()
            .unwrap_or_else(|| json!(out.rows_returned));
        obj.insert("rowsReturned".into(), rows_returned);
    }
    Ok(val)
}

pub fn run_sql_schema(tables: Option<&[String]>) -> String {
    default_registry().describe_schema(None, tables)
}

pub async fn run_fetch(client: &reqwest::Client, req: FetchRequest) -> Result<FetchResult, String> {
    let parsed = reqwest::Url::parse(&req.url).map_err(|e| format!("invalid URL: {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(format!(
            "unsupported URL scheme '{}'; only http and https are allowed",
            parsed.scheme()
        ));
    }
    let method_str = req.method.as_deref().unwrap_or("GET").to_ascii_uppercase();
    let method = reqwest::Method::from_bytes(method_str.as_bytes())
        .map_err(|_| format!("invalid HTTP method '{method_str}'"))?;
    let timeout_ms = req
        .timeout_ms
        .unwrap_or(DEFAULT_FETCH_TIMEOUT_MS)
        .clamp(500, MAX_FETCH_TIMEOUT_MS);

    let mut builder = client
        .request(method, parsed)
        .timeout(Duration::from_millis(timeout_ms));
    for (k, v) in &req.headers {
        builder = builder.header(k.as_str(), v.as_str());
    }
    if let Some(body) = req.body {
        builder = builder.body(body);
    }

    let mut resp = builder
        .send()
        .await
        .map_err(|e| format!("fetch request failed: {e}"))?;
    let status = resp.status().as_u16();
    let ok = resp.status().is_success();
    let mut headers = HashMap::new();
    for (k, v) in resp.headers() {
        if let Ok(s) = v.to_str() {
            headers.insert(k.as_str().to_ascii_lowercase(), s.to_string());
        }
    }

    let mut buf = Vec::new();
    let mut truncated = false;
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("fetch read body failed: {e}"))?
    {
        let remaining = MAX_FETCH_BODY_BYTES.saturating_sub(buf.len());
        if remaining == 0 {
            truncated = true;
            break;
        }
        if chunk.len() > remaining {
            buf.extend_from_slice(&chunk[..remaining]);
            truncated = true;
            break;
        }
        buf.extend_from_slice(&chunk);
    }

    Ok(FetchResult {
        status,
        ok,
        headers,
        body: String::from_utf8_lossy(&buf).into_owned(),
        truncated,
    })
}

pub async fn run_exec(req: ExecRequest, allow_exec: bool) -> Result<ExecResult, String> {
    if !allow_exec || cfg!(target_os = "android") {
        return Err(
            r#"{"code":"platform_unsupported","platform":"android","message":"exec is only available on macOS desktop"}"#
                .into(),
        );
    }
    if req.program.trim().is_empty() {
        return Err("exec program cannot be empty".into());
    }

    #[cfg(target_os = "android")]
    {
        let _ = req;
        Err(
            r#"{"code":"platform_unsupported","platform":"android","message":"exec is only available on macOS desktop"}"#
                .into(),
        )
    }

    #[cfg(not(target_os = "android"))]
    {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::process::Command;

        let timeout_ms = req
            .timeout_ms
            .unwrap_or(DEFAULT_EXEC_TIMEOUT_MS)
            .clamp(250, MAX_EXEC_TIMEOUT_MS);

        let mut cmd = Command::new(&req.program);
        cmd.args(&req.args)
            .stdin(if req.stdin.is_some() {
                std::process::Stdio::piped()
            } else {
                std::process::Stdio::null()
            })
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);

        if let Some(ref cwd) = req.cwd {
            cmd.current_dir(cwd);
        }
        for (k, v) in &req.env {
            cmd.env(k, v);
        }

        #[cfg(unix)]
        {
            // Place the spawned command in its own process group so timeout / drop kills child
            // subtrees cleanly without leaving orphan background processes.
            cmd.process_group(0);
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("failed to spawn '{}': {e}", req.program))?;
        let pid = child.id();

        // RAII process-group cleanup guard: guarantees SIGKILL of the entire spawned process
        // group if this future is aborted/dropped (panel close, hot-reload, shutdown) OR after exit!
        #[cfg(unix)]
        let mut pg_guard = ProcessGroupGuard::new(pid);

        // Spawn stdin writer AND stdout/stderr readers CONCURRENTLY before waiting so large
        // bidirectional pipes (e.g. `exec("cat", [], { stdin: >128KB })`) NEVER deadlock!
        let stdin_pipe = child.stdin.take();
        let stdin_task = req.stdin.zip(stdin_pipe).map(|(stdin_text, mut pipe)| {
            tokio::spawn(async move {
                let _ = pipe.write_all(stdin_text.as_bytes()).await;
                let _ = pipe.shutdown().await;
            })
        });

        let mut stdout_pipe = child.stdout.take();
        let mut stderr_pipe = child.stderr.take();

        let stdout_task = tokio::spawn(async move {
            let mut out = Vec::new();
            if let Some(ref mut pipe) = stdout_pipe {
                let mut tmp = [0u8; 8192];
                while let Ok(n) = pipe.read(&mut tmp).await {
                    if n == 0 {
                        break;
                    }
                    let rem = MAX_EXEC_OUTPUT_BYTES.saturating_sub(out.len());
                    if rem > 0 {
                        out.extend_from_slice(&tmp[..n.min(rem)]);
                    }
                }
            }
            out
        });
        let stderr_task = tokio::spawn(async move {
            let mut out = Vec::new();
            if let Some(ref mut pipe) = stderr_pipe {
                let mut tmp = [0u8; 8192];
                while let Ok(n) = pipe.read(&mut tmp).await {
                    if n == 0 {
                        break;
                    }
                    let rem = MAX_EXEC_OUTPUT_BYTES.saturating_sub(out.len());
                    if rem > 0 {
                        out.extend_from_slice(&tmp[..n.min(rem)]);
                    }
                }
            }
            out
        });

        let wait_res = tokio::time::timeout(Duration::from_millis(timeout_ms), child.wait()).await;
        let (code, timed_out) = match wait_res {
            Ok(Ok(status)) => (status.code().unwrap_or(-1), false),
            Ok(Err(e)) => {
                if let Some(t) = stdin_task {
                    t.abort();
                }
                stdout_task.abort();
                stderr_task.abort();
                return Err(format!("wait failed: {e}"));
            }
            Err(_) => {
                if let Some(ref t) = stdin_task {
                    t.abort();
                }
                kill_process_group_gracefully(pid, &mut child).await;
                (-1, true)
            }
        };

        if let Some(t) = stdin_task {
            t.abort();
        }

        // Kill any surviving background descendants in the process group FIRST (immediately after
        // the direct child exits or times out) so stray grandchildren like `sh -c "echo hi; sleep 30 &"`
        // close their inherited pipe write-ends immediately — letting stdout/stderr readers hit EOF
        // cleanly and preserve ALL buffered output without timing out or discarding bytes!
        #[cfg(unix)]
        pg_guard.kill_now();

        let stdout_bytes = match tokio::time::timeout(Duration::from_millis(250), stdout_task).await
        {
            Ok(Ok(bytes)) => bytes,
            _ => Vec::new(),
        };
        let stderr_bytes = match tokio::time::timeout(Duration::from_millis(250), stderr_task).await
        {
            Ok(Ok(bytes)) => bytes,
            _ => Vec::new(),
        };

        Ok(ExecResult {
            code,
            stdout: String::from_utf8_lossy(&stdout_bytes).into_owned(),
            stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
            timed_out,
        })
    }
}

#[cfg(all(unix, not(target_os = "android")))]
struct ProcessGroupGuard {
    pgid: Option<libc::pid_t>,
}

#[cfg(all(unix, not(target_os = "android")))]
impl ProcessGroupGuard {
    fn new(pid: Option<u32>) -> Self {
        Self {
            pgid: pid.map(|p| -(p as libc::pid_t)),
        }
    }

    fn kill_now(&mut self) {
        if let Some(pgid) = self.pgid.take() {
            unsafe {
                libc::kill(pgid, libc::SIGKILL);
            }
        }
    }
}

#[cfg(all(unix, not(target_os = "android")))]
impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        self.kill_now();
    }
}

#[cfg(all(unix, not(target_os = "android")))]
async fn kill_process_group_gracefully(pid: Option<u32>, child: &mut tokio::process::Child) {
    if let Some(p) = pid {
        let pgid = -(p as libc::pid_t);
        unsafe {
            libc::kill(pgid, libc::SIGTERM);
        }
        if tokio::time::timeout(Duration::from_millis(150), child.wait())
            .await
            .is_ok()
        {
            unsafe {
                libc::kill(pgid, libc::SIGKILL);
            }
            return;
        }
        unsafe {
            libc::kill(pgid, libc::SIGKILL);
        }
    }
    let _ = child.kill().await;
    let _ = child.wait().await;
}

#[cfg(all(not(unix), not(target_os = "android")))]
async fn kill_process_group_gracefully(_pid: Option<u32>, child: &mut tokio::process::Child) {
    let _ = child.kill().await;
    let _ = child.wait().await;
}
