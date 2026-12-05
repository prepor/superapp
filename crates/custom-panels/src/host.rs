//! Bounded host operations callable by custom panels (`sql.query`, `sql.schema`, `fetch`, `exec`).

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use superapp_core::{
    AGENT_MODELS, CustomPanelAiFormat, CustomPanelAiRequest, CustomPanelAiToolMode,
    CustomPanelCapability, default_registry,
};
use superapp_storage::{
    ReadOnlyQueryOpts, execute_readonly_sql, execute_readonly_sql_with_deps,
    query::query_output_to_json,
};

const MAX_AI_PROMPT_BYTES: usize = 64 * 1024;
const MAX_AI_CONTENT_BYTES: usize = 256 * 1024;
const MAX_AI_SYSTEM_BYTES: usize = 16 * 1024;
const MAX_AI_SCHEMA_BYTES: usize = 32 * 1024;
const DEFAULT_AI_MAX_ROUNDS: u8 = 8;
const MAX_AI_ROUNDS: u8 = 15;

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
    Ok(sql_output_to_js_value(&out))
}

pub fn run_sql_query_with_deps(
    db_path: &Path,
    sql: &str,
    params: &[Value],
) -> Result<(Value, BTreeSet<String>), String> {
    let with_deps =
        execute_readonly_sql_with_deps(db_path, sql, params, &ReadOnlyQueryOpts::default())?;
    Ok((sql_output_to_js_value(&with_deps.output), with_deps.tables_read))
}

fn sql_output_to_js_value(out: &superapp_storage::SqlQueryOutput) -> Value {
    let mut val = query_output_to_json(out);
    if let Some(obj) = val.as_object_mut() {
        // Expose friendly JS camelCase alias alongside snake_case.
        let rows_returned = obj
            .get("rows_returned")
            .cloned()
            .unwrap_or_else(|| json!(out.rows_returned));
        obj.insert("rowsReturned".into(), rows_returned);
    }
    val
}

/// Deterministic 128-bit FNV-1a hash over canonical JSON output for reactive SQL change diffing.
pub fn hash_json_value(val: &Value) -> u128 {
    const FNV128_OFFSET: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    const FNV128_PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;
    let s = serde_json::to_string(val).unwrap_or_default();
    let mut h = FNV128_OFFSET;
    for &b in s.as_bytes() {
        h ^= u128::from(b);
        h = h.wrapping_mul(FNV128_PRIME);
    }
    h
}

/// Resolves a model shorthand (`"haiku" | "sonnet" | "opus"`) or full Claude model ID.
pub fn resolve_panel_ai_model(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("model must not be empty when specified".into());
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "opus" | "opus-5.5" | "opus-5-5" => return Ok("claude-opus-5-5".into()),
        "sonnet" | "sonnet-5.5" | "sonnet-5-5" => return Ok("claude-sonnet-5-5".into()),
        "haiku" | "haiku-5.5" | "haiku-5-5" => return Ok("claude-haiku-5-5".into()),
        _ => {}
    }
    if let Some(opt) = AGENT_MODELS
        .iter()
        .find(|m| m.id.eq_ignore_ascii_case(trimmed))
    {
        return Ok(opt.id.to_string());
    }
    let allowed: Vec<&str> = AGENT_MODELS.iter().map(|m| m.id).collect();
    Err(format!(
        "Unsupported model '{trimmed}'. Use 'haiku', 'sonnet', 'opus', or one of: {}",
        allowed.join(", ")
    ))
}

/// Parses and validates an `ai.ask(...)` JS payload against panel capabilities before dispatch.
pub fn parse_ai_ask_request(
    args_json: &str,
    capabilities: &[CustomPanelCapability],
) -> Result<CustomPanelAiRequest, (String, String)> {
    let has_ai = capabilities.contains(&CustomPanelCapability::Ai);
    let has_ai_actions = capabilities.contains(&CustomPanelCapability::AiActions);
    if !has_ai && !has_ai_actions {
        return Err((
            "capability_denied".into(),
            "Panel lacks 'ai' or 'ai_actions' capability for ai.ask()".into(),
        ));
    }

    let parsed: Value = serde_json::from_str(args_json)
        .map_err(|e| ("invalid_args".into(), format!("Invalid ai.ask() arguments: {e}")))?;
    let Some(obj) = parsed.as_object() else {
        return Err((
            "invalid_args".into(),
            "ai.ask() arguments must be an object or prompt string".into(),
        ));
    };

    let prompt = obj
        .get("prompt")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    if prompt.is_empty() {
        return Err((
            "invalid_args".into(),
            "ai.ask() requires a non-empty 'prompt' string".into(),
        ));
    }
    if prompt.len() > MAX_AI_PROMPT_BYTES {
        return Err((
            "invalid_args".into(),
            format!("ai.ask() prompt exceeds {} KiB limit", MAX_AI_PROMPT_BYTES / 1024),
        ));
    }

    let content = match obj.get("content") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            if s.len() > MAX_AI_CONTENT_BYTES {
                return Err((
                    "invalid_args".into(),
                    format!(
                        "ai.ask() content exceeds {} KiB limit",
                        MAX_AI_CONTENT_BYTES / 1024
                    ),
                ));
            }
            if s.is_empty() {
                None
            } else {
                Some(s.clone())
            }
        }
        Some(other) => {
            let s = other.to_string();
            if s.len() > MAX_AI_CONTENT_BYTES {
                return Err((
                    "invalid_args".into(),
                    format!(
                        "ai.ask() content exceeds {} KiB limit",
                        MAX_AI_CONTENT_BYTES / 1024
                    ),
                ));
            }
            Some(s)
        }
    };

    let system = match obj.get("system") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.len() > MAX_AI_SYSTEM_BYTES {
                return Err((
                    "invalid_args".into(),
                    format!(
                        "ai.ask() system instruction exceeds {} KiB limit",
                        MAX_AI_SYSTEM_BYTES / 1024
                    ),
                ));
            }
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        }
        Some(_) => {
            return Err((
                "invalid_args".into(),
                "ai.ask() 'system' must be a string".into(),
            ));
        }
    };

    let format = match obj.get("format") {
        None | Some(Value::Null) => CustomPanelAiFormat::Text,
        Some(Value::String(s)) => match s.trim().to_ascii_lowercase().as_str() {
            "text" | "markdown" | "md" => CustomPanelAiFormat::Text,
            "json" => {
                return Err((
                    "invalid_schema".into(),
                    "Structured JSON output requires `{ type: \"json\", schema: { type: \"object\", ... } }`".into(),
                ));
            }
            other => {
                return Err((
                    "invalid_args".into(),
                    format!("Unsupported ai.ask() format '{other}'; expected 'text' or {{ type: 'json', schema }}"),
                ));
            }
        },
        Some(Value::Object(fobj)) => {
            let ty = fobj
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            match ty.as_str() {
                "text" | "markdown" => CustomPanelAiFormat::Text,
                "json" | "json_schema" => {
                    let Some(schema_val) = fobj.get("schema") else {
                        return Err((
                            "invalid_schema".into(),
                            "format.schema is required when format.type is 'json'".into(),
                        ));
                    };
                    if !schema_val.is_object() {
                        return Err((
                            "invalid_schema".into(),
                            "format.schema must be a JSON Schema object".into(),
                        ));
                    }
                    let schema_json = serde_json::to_string(schema_val).map_err(|e| {
                        ("invalid_schema".into(), format!("serialize format.schema: {e}"))
                    })?;
                    if schema_json.len() > MAX_AI_SCHEMA_BYTES {
                        return Err((
                            "invalid_schema".into(),
                            format!(
                                "format.schema exceeds {} KiB limit",
                                MAX_AI_SCHEMA_BYTES / 1024
                            ),
                        ));
                    }
                    let name = fobj
                        .get("name")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    CustomPanelAiFormat::Json { name, schema_json }
                }
                other => {
                    return Err((
                        "invalid_args".into(),
                        format!("Unsupported format.type '{other}'; expected 'text' or 'json'"),
                    ));
                }
            }
        }
        Some(_) => {
            return Err((
                "invalid_args".into(),
                "ai.ask() 'format' must be 'text' or { type: 'json', schema }".into(),
            ));
        }
    };

    let tools = match obj.get("tools") {
        None | Some(Value::Null) => {
            if has_ai_actions {
                CustomPanelAiToolMode::Full
            } else {
                CustomPanelAiToolMode::ReadOnly
            }
        }
        Some(Value::String(s)) => match s.trim().to_ascii_lowercase().as_str() {
            "none" => CustomPanelAiToolMode::None,
            "read" | "read_only" | "readonly" => CustomPanelAiToolMode::ReadOnly,
            "full" | "all" | "agent" => {
                if !has_ai_actions {
                    return Err((
                        "capability_denied".into(),
                        "Panel requires 'ai_actions' capability for tools: 'full' (current panel only has 'ai' for read-only/none)".into(),
                    ));
                }
                CustomPanelAiToolMode::Full
            }
            other => {
                return Err((
                    "invalid_args".into(),
                    format!("Unsupported tools mode '{other}'; expected 'none', 'read', or 'full'"),
                ));
            }
        },
        Some(_) => {
            return Err((
                "invalid_args".into(),
                "ai.ask() 'tools' must be 'none', 'read', or 'full'".into(),
            ));
        }
    };

    let model = match obj.get("model") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.trim().is_empty() => None,
        Some(Value::String(s)) => {
            let resolved = resolve_panel_ai_model(s).map_err(|e| ("invalid_args".into(), e))?;
            Some(resolved)
        }
        Some(_) => {
            return Err((
                "invalid_args".into(),
                "ai.ask() 'model' must be a string ('haiku' | 'sonnet' | 'opus' | model ID)".into(),
            ));
        }
    };

    let max_rounds = obj
        .get("maxRounds")
        .or_else(|| obj.get("max_rounds"))
        .and_then(Value::as_u64)
        .map(|n| n.clamp(1, u64::from(MAX_AI_ROUNDS)) as u8)
        .unwrap_or(DEFAULT_AI_MAX_ROUNDS);

    Ok(CustomPanelAiRequest {
        prompt,
        content,
        system,
        format,
        tools,
        model,
        max_rounds,
    })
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
