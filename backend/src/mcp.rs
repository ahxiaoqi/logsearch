use crate::{
    api::{AppState, compile_tail_filter, refresh_index_metadata},
    search::{AroundRequest, SearchRequest},
    tail::{TailLine, initial_tail_snapshot, resolve_tail_path},
    watcher::{DiscoveredFileKind, DiscoveredFileSource, discover_files},
};
use axum::{
    Json,
    body::Bytes,
    extract::State,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use regex::Regex;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{Value, json};

const PROTOCOL_VERSION: &str = "2025-03-26";
const SERVER_NAME: &str = "logsearch";
const SERVER_VERSION: &str = "0.1.0";

const INSTRUCTIONS: &str = "Use list_log_files first to discover log file ids and paths. Then call tail_logs to inspect the newest lines of a hot log file, or search_logs to find matching lines across indexed files. Pass exclude to search_logs or tail_logs to filter out noisy heartbeat or polling log lines (for example \"heartbeat|healthcheck\"). Use read_log_around with a hit's path, line number and offset to inspect surrounding lines such as stack traces.";

pub async fn handle_mcp_get() -> Response {
    (
        StatusCode::METHOD_NOT_ALLOWED,
        [(header::ALLOW, "POST, DELETE")],
    )
        .into_response()
}

pub async fn handle_mcp_delete() -> StatusCode {
    StatusCode::OK
}

pub async fn handle_mcp_post(State(state): State<AppState>, body: Bytes) -> Response {
    let message: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(err) => {
            return rpc_error_response(
                StatusCode::BAD_REQUEST,
                Value::Null,
                -32700,
                format!("parse error: {err}"),
            );
        }
    };

    let Some(object) = message.as_object() else {
        return rpc_error_response(
            StatusCode::BAD_REQUEST,
            Value::Null,
            -32600,
            "invalid request: expected a JSON object",
        );
    };

    let id = object.get("id").filter(|value| !value.is_null()).cloned();
    let Some(method) = object.get("method").and_then(Value::as_str) else {
        return rpc_error_response(
            StatusCode::BAD_REQUEST,
            id.unwrap_or(Value::Null),
            -32600,
            "invalid request: missing method",
        );
    };
    let params = object.get("params").unwrap_or(&Value::Null);

    // JSON-RPC notifications (such as notifications/initialized) have no id and
    // expect no response body.
    let Some(id) = id else {
        let _ = method;
        return StatusCode::ACCEPTED.into_response();
    };

    match dispatch(&state, method, params).await {
        Ok(result) => (
            StatusCode::OK,
            Json(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": result,
            })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::OK,
            Json(json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {
                    "code": err.code,
                    "message": err.message,
                },
            })),
        )
            .into_response(),
    }
}

struct RpcError {
    code: i64,
    message: String,
}

impl RpcError {
    fn invalid_params(message: impl Into<String>) -> Self {
        Self {
            code: -32602,
            message: message.into(),
        }
    }

    fn method_not_found(method: &str) -> Self {
        Self {
            code: -32601,
            message: format!("method not found: {method}"),
        }
    }
}

fn rpc_error_response(
    status: StatusCode,
    id: Value,
    code: i64,
    message: impl Into<String>,
) -> Response {
    let message = message.into();
    (
        status,
        Json(json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": code,
                "message": message,
            },
        })),
    )
        .into_response()
}

async fn dispatch(state: &AppState, method: &str, params: &Value) -> Result<Value, RpcError> {
    match method {
        "initialize" => Ok(json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": { "tools": {} },
            "serverInfo": {
                "name": SERVER_NAME,
                "version": SERVER_VERSION,
            },
            "instructions": INSTRUCTIONS,
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tool_definitions() })),
        "tools/call" => call_tool(state, params).await,
        _ => Err(RpcError::method_not_found(method)),
    }
}

fn tool_definitions() -> Value {
    json!([
        {
            "name": "list_log_files",
            "description": "List discovered log files with their ids, paths, kinds, existence flags and sources. Call this first to discover file ids for tail_logs.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "kind": {
                        "type": "string",
                        "enum": ["all", "hot", "compressed"],
                        "default": "all",
                        "description": "Filter by file kind: all files, hot (uncompressed) files, or compressed archives."
                    }
                }
            }
        },
        {
            "name": "tail_logs",
            "description": "Return the last N lines of a hot log file, with optional grep and exclude filters. Use exclude to drop noisy heartbeat or polling lines.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file_id": {
                        "type": "string",
                        "description": "Log file id from list_log_files."
                    },
                    "lines": {
                        "type": "integer",
                        "default": 100,
                        "minimum": 1,
                        "maximum": 1000,
                        "description": "Number of most recent lines to return (clamped to 1..=1000)."
                    },
                    "grep": {
                        "type": "string",
                        "description": "Only keep lines matching this pattern. Treated as a regex when regex is true, otherwise as a literal substring."
                    },
                    "exclude": {
                        "type": "string",
                        "description": "Drop lines matching this pattern. Treated as a regex when regex is true, otherwise as a literal substring."
                    },
                    "regex": {
                        "type": "boolean",
                        "default": false,
                        "description": "Interpret grep and exclude as regular expressions instead of literal substrings."
                    },
                    "case_insensitive": {
                        "type": "boolean",
                        "default": true,
                        "description": "Match grep and exclude case-insensitively."
                    },
                    "max_line_chars": {
                        "type": "integer",
                        "default": 1000,
                        "minimum": 0,
                        "description": "Maximum characters per line before truncation; 0 means unlimited."
                    }
                },
                "required": ["file_id"]
            }
        },
        {
            "name": "search_logs",
            "description": "Search indexed log files for a query and return matching lines with context. Use exclude to filter noisy heartbeat or polling lines.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "Search query. Treated as a regex when regex is true, otherwise as a literal substring."
                    },
                    "file_ids": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Restrict the search to these log file ids. Omit to search all indexed files."
                    },
                    "regex": {
                        "type": "boolean",
                        "default": false,
                        "description": "Interpret the query and exclude as regular expressions."
                    },
                    "case_insensitive": {
                        "type": "boolean",
                        "default": true,
                        "description": "Match the query and exclude case-insensitively."
                    },
                    "whole_word": {
                        "type": "boolean",
                        "default": false,
                        "description": "Only match whole words."
                    },
                    "exclude": {
                        "type": "string",
                        "description": "Drop hits whose line matches this pattern."
                    },
                    "limit": {
                        "type": "integer",
                        "default": 30,
                        "minimum": 1,
                        "maximum": 200,
                        "description": "Maximum number of hits to return (clamped to 1..=200)."
                    },
                    "context_before": {
                        "type": "integer",
                        "default": 2,
                        "minimum": 0,
                        "maximum": 20,
                        "description": "Context lines before each hit (clamped to 0..=20)."
                    },
                    "context_after": {
                        "type": "integer",
                        "default": 2,
                        "minimum": 0,
                        "maximum": 20,
                        "description": "Context lines after each hit (clamped to 0..=20)."
                    },
                    "max_line_chars": {
                        "type": "integer",
                        "default": 1000,
                        "minimum": 0,
                        "description": "Maximum characters per line before truncation; 0 means unlimited."
                    }
                },
                "required": ["query"]
            }
        },
        {
            "name": "read_log_around",
            "description": "Read lines around a specific line in a log file. Useful for inspecting stack traces around a search hit.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Path of the log file, as returned by search_logs or list_log_files."
                    },
                    "line_no": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Center line number (1-based)."
                    },
                    "offset": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Byte offset of the line, as returned by search_logs."
                    },
                    "compressed": {
                        "type": "boolean",
                        "default": false,
                        "description": "Whether the log file is compressed."
                    },
                    "before": {
                        "type": "integer",
                        "default": 30,
                        "minimum": 0,
                        "maximum": 200,
                        "description": "Number of lines before line_no to include (clamped to 0..=200)."
                    },
                    "after": {
                        "type": "integer",
                        "default": 30,
                        "minimum": 0,
                        "maximum": 200,
                        "description": "Number of lines after line_no to include (clamped to 0..=200)."
                    },
                    "max_line_chars": {
                        "type": "integer",
                        "default": 2000,
                        "minimum": 0,
                        "description": "Maximum characters per line before truncation; 0 means unlimited."
                    }
                },
                "required": ["path", "line_no", "offset"]
            }
        }
    ])
}

async fn call_tool(state: &AppState, params: &Value) -> Result<Value, RpcError> {
    let Some(object) = params.as_object() else {
        return Err(RpcError::invalid_params("params must be an object"));
    };
    let Some(name) = object.get("name").and_then(Value::as_str) else {
        return Err(RpcError::invalid_params(
            "params.name is required and must be a string",
        ));
    };
    let arguments = object
        .get("arguments")
        .filter(|value| !value.is_null())
        .cloned()
        .unwrap_or_else(|| json!({}));

    match name {
        "list_log_files" => list_log_files(state, arguments).await,
        "tail_logs" => tail_logs(state, arguments).await,
        "search_logs" => search_logs(state, arguments).await,
        "read_log_around" => read_log_around(state, arguments).await,
        _ => Err(RpcError::invalid_params(format!("unknown tool: {name}"))),
    }
}

fn parse_args<T: DeserializeOwned>(arguments: Value) -> Result<T, RpcError> {
    serde_json::from_value(arguments)
        .map_err(|err| RpcError::invalid_params(format!("invalid tool arguments: {err}")))
}

fn tool_ok(text: String) -> Value {
    json!({
        "content": [{ "type": "text", "text": text }],
        "isError": false,
    })
}

fn tool_error(message: impl Into<String>) -> Value {
    json!({
        "content": [{ "type": "text", "text": message.into() }],
        "isError": true,
    })
}

fn default_true() -> bool {
    true
}

fn default_tail_lines() -> usize {
    100
}

fn default_engine_limit() -> usize {
    30
}

fn default_search_context() -> usize {
    2
}

fn default_around_window() -> usize {
    30
}

fn default_tail_max_line_chars() -> usize {
    1_000
}

fn default_search_max_line_chars() -> usize {
    1_000
}

fn default_around_max_line_chars() -> usize {
    2_000
}

#[derive(Debug, Deserialize)]
struct ListLogFilesArgs {
    #[serde(default)]
    kind: Option<String>,
}

async fn list_log_files(state: &AppState, arguments: Value) -> Result<Value, RpcError> {
    let args: ListLogFilesArgs = parse_args(arguments)?;
    let kind = args.kind.unwrap_or_else(|| "all".to_string());
    if !matches!(kind.as_str(), "all" | "hot" | "compressed") {
        return Err(RpcError::invalid_params(format!(
            "kind must be one of \"all\", \"hot\", or \"compressed\", got {kind:?}"
        )));
    }

    let files = discover_files(&state.config)
        .into_iter()
        .filter(|file| match kind.as_str() {
            "hot" => file.kind == DiscoveredFileKind::Hot,
            "compressed" => file.kind.is_compressed(),
            _ => true,
        })
        .collect::<Vec<_>>();

    let mut text = format!(
        "Discovered {} log file(s) (kind: {kind}):\n",
        files.len()
    );
    for (index, file) in files.iter().enumerate() {
        let directory_id = match &file.source {
            DiscoveredFileSource::Directory { directory_id } => directory_id.as_str(),
            DiscoveredFileSource::ConfiguredFile => "-",
        };
        text.push_str(&format!(
            "{}. id: {} | path: {} | kind: {} | exists: {} | source: {} | directoryId: {}\n",
            index + 1,
            file.id,
            file.path.display(),
            file.kind.as_str(),
            file.exists,
            file.source.as_str(),
            directory_id,
        ));
    }

    Ok(tool_ok(text))
}

#[derive(Debug, Deserialize)]
struct TailLogsArgs {
    file_id: String,
    #[serde(default = "default_tail_lines")]
    lines: usize,
    #[serde(default)]
    grep: Option<String>,
    #[serde(default)]
    exclude: Option<String>,
    #[serde(default)]
    regex: bool,
    #[serde(default = "default_true")]
    case_insensitive: bool,
    #[serde(default = "default_tail_max_line_chars")]
    max_line_chars: usize,
}

fn compile_optional_filter(
    pattern: Option<&str>,
    regex: bool,
    case_insensitive: bool,
) -> Result<Option<Regex>, RpcError> {
    let Some(pattern) = pattern.filter(|pattern| !pattern.is_empty()) else {
        return Ok(None);
    };
    compile_tail_filter(pattern, regex, case_insensitive)
        .map(Some)
        .map_err(|err| {
            RpcError::invalid_params(format!("invalid filter pattern {pattern:?}: {err}"))
        })
}

async fn tail_logs(state: &AppState, arguments: Value) -> Result<Value, RpcError> {
    let args: TailLogsArgs = parse_args(arguments)?;
    let lines = args.lines.clamp(1, 1_000);
    let grep = compile_optional_filter(args.grep.as_deref(), args.regex, args.case_insensitive)?;
    let exclude =
        compile_optional_filter(args.exclude.as_deref(), args.regex, args.case_insensitive)?;

    let path = match resolve_tail_path(&state.config, &args.file_id) {
        Ok(path) => path,
        Err(err) => return Ok(tool_error(err.to_string())),
    };

    let payload = match tokio::task::spawn_blocking(move || initial_tail_snapshot(&path, lines))
        .await
    {
        Ok(Ok(payload)) => payload,
        Ok(Err(err)) => return Ok(tool_error(format!("failed to tail log file: {err}"))),
        Err(err) => return Ok(tool_error(format!("failed to tail log file: {err}"))),
    };

    let total_lines = payload.lines.len();
    let matching_lines = payload
        .lines
        .iter()
        .filter(|line| {
            grep.as_ref()
                .is_none_or(|pattern| pattern.is_match(&line.content))
        })
        .filter(|line| {
            exclude
                .as_ref()
                .is_none_or(|pattern| !pattern.is_match(&line.content))
        })
        .collect::<Vec<_>>();

    let mut text = String::new();
    text.push_str(&format!("fileId: {}\n", args.file_id));
    text.push_str(&format!("path: {}\n", payload.path.display()));
    text.push_str(&format!("offset: {}\n", payload.offset));
    text.push_str(&format!("nextLineNo: {}\n", payload.next_line_no));
    text.push_str(&format!("totalLines: {total_lines}\n"));
    text.push_str(&format!("matchedLines: {}\n", matching_lines.len()));
    append_tail_lines(&mut text, &matching_lines, args.max_line_chars);

    Ok(tool_ok(text))
}

fn append_tail_lines(text: &mut String, lines: &[&TailLine], max_line_chars: usize) {
    if lines.is_empty() {
        text.push_str("(no matching lines)\n");
        return;
    }
    for line in lines {
        text.push_str(&format!(
            "L{}: {}\n",
            line.line_no,
            truncate_line(&line.content, max_line_chars)
        ));
    }
}

#[derive(Debug, Deserialize)]
struct SearchLogsArgs {
    query: String,
    #[serde(default)]
    file_ids: Vec<String>,
    #[serde(default)]
    regex: bool,
    #[serde(default = "default_true")]
    case_insensitive: bool,
    #[serde(default)]
    whole_word: bool,
    #[serde(default)]
    exclude: Option<String>,
    #[serde(default = "default_engine_limit")]
    limit: usize,
    #[serde(default = "default_search_context")]
    context_before: usize,
    #[serde(default = "default_search_context")]
    context_after: usize,
    #[serde(default = "default_search_max_line_chars")]
    max_line_chars: usize,
}

async fn search_logs(state: &AppState, arguments: Value) -> Result<Value, RpcError> {
    let args: SearchLogsArgs = parse_args(arguments)?;
    let limit = args.limit.clamp(1, 200);
    let context_before = args.context_before.clamp(0, 20);
    let context_after = args.context_after.clamp(0, 20);
    let exclude = compile_optional_filter(args.exclude.as_deref(), args.regex, args.case_insensitive)?;

    let request = SearchRequest {
        query: args.query,
        regex: args.regex,
        case_insensitive: args.case_insensitive,
        whole_word: args.whole_word,
        limit,
        cursor: None,
        file_ids: args.file_ids,
        context_before,
        context_after,
    };
    crate::search::build_regex(&request)
        .map_err(|err| RpcError::invalid_params(format!("invalid query pattern: {err}")))?;

    if let Err(err) = refresh_index_metadata(state) {
        return Ok(tool_error(format!(
            "failed to refresh index metadata: {err}"
        )));
    }

    let (hits, elapsed_ms, truncated, _has_next, _next_cursor) = match state.index.search(&request)
    {
        Ok(result) => result,
        Err(err) => return Ok(tool_error(format!("search failed: {err}"))),
    };

    let hits = hits
        .into_iter()
        .filter(|hit| {
            exclude
                .as_ref()
                .is_none_or(|pattern| !pattern.is_match(&hit.content))
        })
        .collect::<Vec<_>>();

    let mut text = format!(
        "Search {:?}: {} hit(s), {} ms, truncated: {truncated}\n",
        request.query,
        hits.len(),
        elapsed_ms
    );
    if hits.is_empty() {
        text.push_str("(no matches)\n");
        return Ok(tool_ok(text));
    }

    for hit in &hits {
        text.push_str("---\n");
        text.push_str(&format!("path: {}\n", hit.path));
        text.push_str(&format!("lineNo: {}\n", hit.line_no));
        text.push_str(&format!("offset: {}\n", hit.offset));
        text.push_str(&format!("fileId: {}\n", hit.file_id));
        text.push_str(&format!("kind: {}\n", hit.kind));
        let mut printed_center = false;
        for context in &hit.context {
            let is_center = context.line_no == hit.line_no;
            if is_center {
                printed_center = true;
            }
            let marker = if is_center { ">" } else { " " };
            text.push_str(&format!(
                "  {marker} L{}: {}\n",
                context.line_no,
                truncate_line(&context.content, args.max_line_chars)
            ));
        }
        if !printed_center {
            text.push_str(&format!(
                "  > L{}: {}\n",
                hit.line_no,
                truncate_line(&hit.content, args.max_line_chars)
            ));
        }
    }

    Ok(tool_ok(text))
}

#[derive(Debug, Deserialize)]
struct ReadLogAroundArgs {
    path: String,
    line_no: u64,
    offset: u64,
    #[serde(default)]
    compressed: bool,
    #[serde(default = "default_around_window")]
    before: usize,
    #[serde(default = "default_around_window")]
    after: usize,
    #[serde(default = "default_around_max_line_chars")]
    max_line_chars: usize,
}

async fn read_log_around(state: &AppState, arguments: Value) -> Result<Value, RpcError> {
    let args: ReadLogAroundArgs = parse_args(arguments)?;
    let request = AroundRequest {
        path: args.path,
        line_no: args.line_no,
        offset: args.offset,
        compressed: args.compressed,
        before: args.before.clamp(0, 200),
        after: args.after.clamp(0, 200),
    };
    request
        .validate()
        .map_err(|err| RpcError::invalid_params(err.to_string()))?;

    let response = match state.index.read_around(&request) {
        Ok(response) => response,
        Err(err) => return Ok(tool_error(format!("failed to read log context: {err}"))),
    };

    let mut text = format!(
        "path: {}\ncenterLineNo: {}\ncenterOffset: {}\nhasBefore: {}\nhasAfter: {}\n",
        response.path,
        response.center_line_no,
        response.center_offset,
        response.has_before,
        response.has_after,
    );
    if response.lines.is_empty() {
        text.push_str("(no lines found)\n");
        return Ok(tool_ok(text));
    }
    for line in &response.lines {
        let marker = if line.line_no == response.center_line_no {
            ">"
        } else {
            " "
        };
        text.push_str(&format!(
            "{marker} L{}: {}\n",
            line.line_no,
            truncate_line(&line.content, args.max_line_chars)
        ));
    }

    Ok(tool_ok(text))
}

fn truncate_line(content: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return content.to_string();
    }
    let mut output = String::new();
    for (index, ch) in content.chars().enumerate() {
        if index == max_chars {
            output.push_str("... [truncated]");
            return output;
        }
        output.push(ch);
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        api::{AppState, router},
        config::{AppConfig, IndexConfig, LogFileConfig, ServerConfig},
        index::LogSearchIndex,
    };
    use axum::{
        body::{Body, to_bytes},
        http::Request,
    };
    use std::{path::PathBuf, sync::Arc};
    use tower::ServiceExt;

    fn test_app() -> (axum::Router, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let logs_dir = dir.path().join("logs");
        std::fs::create_dir(&logs_dir).unwrap();
        let log_path = logs_dir.join("app.log");
        let content = (1..=10)
            .map(|line_no| format!("2026-01-01 INFO line {line_no} alpha\n"))
            .collect::<String>();
        let content = format!(
            "{content}2026-01-01 ERROR boom\n  at handler.rs:10\n  at main.rs:2\n"
        );
        std::fs::write(&log_path, content).unwrap();
        std::fs::create_dir_all(dir.path().join("static")).unwrap();
        std::fs::write(dir.path().join("static").join("index.html"), "").unwrap();

        let config = Arc::new(AppConfig {
            server: ServerConfig::default(),
            index: IndexConfig {
                dir: dir.path().join("index"),
            },
            files: vec![LogFileConfig {
                id: "app".to_string(),
                path: log_path,
            }],
            directories: Vec::new(),
        });
        let index = Arc::new(LogSearchIndex::open_or_create(&config.index.dir).unwrap());
        let static_dir: PathBuf = dir.path().join("static");
        (router(AppState { config, index }, static_dir), dir)
    }

    async fn post_mcp(app: &axum::Router, payload: Value) -> (StatusCode, Value) {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/mcp")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(payload.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap()
        };
        (status, value)
    }

    async fn call_tool(
        app: &axum::Router,
        name: &str,
        arguments: Value,
    ) -> Value {
        let (status, response) = post_mcp(
            app,
            json!({
                "jsonrpc": "2.0",
                "id": 7,
                "method": "tools/call",
                "params": { "name": name, "arguments": arguments },
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        response["result"].clone()
    }

    #[tokio::test]
    async fn get_mcp_returns_method_not_allowed() {
        let (app, _dir) = test_app();
        let response = app
            .oneshot(Request::builder().uri("/mcp").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(response.headers().get(header::ALLOW).unwrap(), "POST, DELETE");
    }

    #[tokio::test]
    async fn delete_mcp_returns_ok() {
        let (app, _dir) = test_app();
        let response = app
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri("/mcp")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn initialize_returns_protocol_and_tools_capability() {
        let (app, _dir) = test_app();
        let (status, response) = post_mcp(
            &app,
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {},
            }),
        )
        .await;

        assert_eq!(status, StatusCode::OK);
        assert_eq!(response["jsonrpc"], "2.0");
        assert_eq!(response["id"], 1);
        assert_eq!(response["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(response["result"]["capabilities"]["tools"], json!({}));
        assert_eq!(response["result"]["serverInfo"]["name"], "logsearch");
        assert_eq!(response["result"]["serverInfo"]["version"], "0.1.0");
        let instructions = response["result"]["instructions"].as_str().unwrap();
        assert!(instructions.contains("list_log_files"));
        assert!(instructions.contains("tail_logs"));
        assert!(instructions.contains("search_logs"));
        assert!(instructions.contains("exclude"));
        assert!(instructions.contains("read_log_around"));
    }

    #[tokio::test]
    async fn notification_returns_accepted_with_empty_body() {
        let (app, _dir) = test_app();
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/mcp")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({
                            "jsonrpc": "2.0",
                            "method": "notifications/initialized",
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::ACCEPTED);
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert!(bytes.is_empty());
    }

    #[tokio::test]
    async fn ping_returns_empty_object() {
        let (app, _dir) = test_app();
        let (status, response) = post_mcp(
            &app,
            json!({ "jsonrpc": "2.0", "id": "p", "method": "ping" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(response["result"], json!({}));
    }

    #[tokio::test]
    async fn tools_list_exposes_four_complete_tools() {
        let (app, _dir) = test_app();
        let (status, response) = post_mcp(
            &app,
            json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
        )
        .await;

        assert_eq!(status, StatusCode::OK);
        let tools = response["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 4);
        let names = tools
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            names,
            vec!["list_log_files", "tail_logs", "search_logs", "read_log_around"]
        );
        for tool in tools {
            assert_eq!(tool["inputSchema"]["type"], "object");
            assert!(tool["inputSchema"]["properties"].is_object());
        }
        assert_eq!(tools[1]["inputSchema"]["required"], json!(["file_id"]));
        assert_eq!(tools[2]["inputSchema"]["required"], json!(["query"]));
        assert_eq!(
            tools[3]["inputSchema"]["required"],
            json!(["path", "line_no", "offset"])
        );
    }

    #[tokio::test]
    async fn list_log_files_tool_lists_configured_files() {
        let (app, _dir) = test_app();
        let result = call_tool(&app, "list_log_files", json!({})).await;

        assert_eq!(result["isError"], false);
        let text = result["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("id: app"));
        assert!(text.contains("kind: hot"));
        assert!(text.contains("exists: true"));
        assert!(text.contains("source: file"));
        assert!(text.contains("directoryId: -"));
        assert!(text.contains("app.log"));
    }

    #[tokio::test]
    async fn tail_logs_tool_returns_filtered_lines() {
        let (app, _dir) = test_app();
        let result = call_tool(
            &app,
            "tail_logs",
            json!({
                "file_id": "app",
                "lines": 3,
                "grep": "ERROR|handler",
                "regex": true,
                "max_line_chars": 12,
            }),
        )
        .await;

        assert_eq!(result["isError"], false);
        let text = result["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("fileId: app"));
        assert!(text.contains("totalLines: 3"));
        assert!(text.contains("matchedLines: 2"));
        assert!(text.contains("L11: 2026-01-01 E... [truncated]"));
        assert!(text.contains("L12:"));
        assert!(!text.contains("L13:"));

        let excluded = call_tool(
            &app,
            "tail_logs",
            json!({
                "file_id": "app",
                "lines": 20,
                "exclude": "alpha",
            }),
        )
        .await;
        let text = excluded["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("L13:"));
        assert!(!text.contains("L1: 2026-01-01 INFO line 1 alpha"));
    }

    #[tokio::test]
    async fn tail_logs_tool_reports_unknown_file_as_tool_error() {
        let (app, _dir) = test_app();
        let result = call_tool(&app, "tail_logs", json!({ "file_id": "missing" })).await;
        assert_eq!(result["isError"], true);
    }

    #[tokio::test]
    async fn search_logs_tool_returns_hits_with_context_and_exclude() {
        let (app, _dir) = test_app();
        let result = call_tool(
            &app,
            "search_logs",
            json!({
                "query": "line",
                "limit": 3,
                "context_before": 0,
                "context_after": 0,
                "exclude": "line 10",
            }),
        )
        .await;

        assert_eq!(result["isError"], false);
        let text = result["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("path:"));
        assert!(text.contains("lineNo:"));
        assert!(text.contains("offset:"));
        assert!(!text.contains("line 10"));
        assert!(text.contains("line 9"));
    }

    #[tokio::test]
    async fn read_log_around_tool_marks_center_line() {
        let (app, _dir) = test_app();
        let result = call_tool(
            &app,
            "read_log_around",
            json!({
                "path": _dir.path().join("logs").join("app.log").to_string_lossy(),
                "line_no": 11,
                "offset": 0,
                "before": 1,
                "after": 2,
            }),
        )
        .await;

        assert_eq!(result["isError"], false);
        let text = result["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("centerLineNo: 11"));
        assert!(text.contains("> L11: 2026-01-01 ERROR boom"));
        assert!(text.contains("  L12:"));
        assert!(text.contains("  L13:"));
    }

    #[tokio::test]
    async fn unknown_method_returns_method_not_found_error() {
        let (app, _dir) = test_app();
        let (status, response) = post_mcp(
            &app,
            json!({ "jsonrpc": "2.0", "id": 3, "method": "does/not/exist" }),
        )
        .await;

        assert_eq!(status, StatusCode::OK);
        assert_eq!(response["error"]["code"], -32601);
    }

    #[tokio::test]
    async fn invalid_tool_arguments_return_invalid_params_error() {
        let (app, _dir) = test_app();
        let (status, response) = post_mcp(
            &app,
            json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": { "name": "tail_logs", "arguments": {} },
            }),
        )
        .await;

        assert_eq!(status, StatusCode::OK);
        assert_eq!(response["error"]["code"], -32602);
    }

    #[test]
    fn truncate_line_is_char_safe_and_respects_zero() {
        assert_eq!(truncate_line("abcdef", 0), "abcdef");
        assert_eq!(truncate_line("abcdef", 3), "abc... [truncated]");
        assert_eq!(truncate_line("abcdef", 6), "abcdef");
        assert_eq!(truncate_line("日志信息", 2), "日志... [truncated]");
    }
}
