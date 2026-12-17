use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::Router;
use base64::{engine::general_purpose::STANDARD as BASE64_STANDARD, Engine as _};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;

use crate::ai_pool::ImageData;
use crate::db::{AiConfig, Database, KnowledgeIndexStatus, Note};
use crate::settings::{defaults, keys, SettingsManager};
use crate::DATABASE;

const MCP_HOST: &str = "127.0.0.1";
const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &[
    "2024-11-05",
    "2025-03-26",
    "2025-06-18",
    "2025-11-25",
    "2026-07-28",
];
const DEFAULT_PROTOCOL_VERSION: &str = "2025-06-18";
const DEFAULT_AGENT_STEP_BUDGET: i64 = 3;
const MAX_CHAT_IMAGES: usize = 8;
const MAX_CHAT_IMAGE_BYTES: usize = 10 * 1024 * 1024;
const SUPPORTED_IMAGE_MIMES: &[&str] = &[
    "image/png",
    "image/jpeg",
    "image/jpg",
    "image/gif",
    "image/webp",
    "image/bmp",
    "image/tiff",
];

const NOTE_SECTION_KEYS: &[&str] = &[
    "visual_summary",
    "full_summary",
    "detailed_reading",
    "highlights",
    "quick_notes",
    "ai_note_markdown",
    "panoramic_blueprint",
    "flashcards",
    "suggested_questions",
    "custom_summary",
];

const DEFAULT_NOTE_SECTIONS: &[&str] = &[
    "visual_summary",
    "full_summary",
    "detailed_reading",
    "highlights",
    "quick_notes",
];

struct RunningServer {
    port: u16,
    shutdown_tx: Option<tokio::sync::oneshot::Sender<()>>,
    task: JoinHandle<()>,
}

static MCP_SERVER: OnceLock<Mutex<Option<RunningServer>>> = OnceLock::new();
static MCP_LAST_ERROR: OnceLock<std::sync::Mutex<Option<String>>> = OnceLock::new();

fn server_state() -> &'static Mutex<Option<RunningServer>> {
    MCP_SERVER.get_or_init(|| Mutex::new(None))
}

fn last_error_state() -> &'static std::sync::Mutex<Option<String>> {
    MCP_LAST_ERROR.get_or_init(|| std::sync::Mutex::new(None))
}

fn set_last_error(error: Option<String>) {
    if let Ok(mut guard) = last_error_state().lock() {
        *guard = error;
    }
}

fn get_last_error() -> Option<String> {
    last_error_state().lock().ok().and_then(|guard| guard.clone())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerStatus {
    pub enabled: bool,
    pub running: bool,
    pub host: String,
    pub port: u16,
    pub endpoint: String,
    pub token: String,
    pub last_error: Option<String>,
}

fn validate_port(port: u16) -> Result<(), String> {
    if port < 1024 {
        return Err("端口需在 1024-65535 之间".to_string());
    }
    Ok(())
}

fn configured_port() -> u16 {
    let port: u16 = SettingsManager::get_int(keys::MCP_PORT, defaults::MCP_PORT);
    if port == 0 {
        defaults::MCP_PORT
    } else {
        port
    }
}

fn configured_token() -> String {
    SettingsManager::get_string(keys::MCP_TOKEN, defaults::MCP_TOKEN)
        .trim()
        .to_string()
}

fn endpoint_for(port: u16) -> String {
    format!("http://{}:{}/mcp", MCP_HOST, port)
}

pub async fn start_server(port: u16) -> Result<(), String> {
    validate_port(port)?;
    let mut guard = server_state().lock().await;

    if let Some(existing) = guard.as_ref() {
        if existing.port == port {
            return Ok(());
        }
        stop_running_server(&mut guard).await;
    }

    let listener = tokio::net::TcpListener::bind((MCP_HOST, port))
        .await
        .map_err(|error| {
            format!(
                "无法监听 {}:{}，端口可能已被占用或无权访问: {}",
                MCP_HOST, port, error
            )
        })?;
    let active_port = listener
        .local_addr()
        .map(|addr| addr.port())
        .unwrap_or(port);
    let router = build_router();
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();

    let task = tokio::spawn(async move {
        let server = axum::serve(listener, router.into_make_service()).with_graceful_shutdown(
            async move {
                let _ = shutdown_rx.await;
            },
        );
        if let Err(error) = server.await {
            tracing::error!("[mcp] MCP HTTP 服务异常退出: {}", error);
            set_last_error(Some(format!("MCP 服务异常退出: {}", error)));
        }
    });

    *guard = Some(RunningServer {
        port: active_port,
        shutdown_tx: Some(shutdown_tx),
        task,
    });
    tracing::info!("[mcp] 知识库 MCP 服务已启动: {}", endpoint_for(active_port));
    Ok(())
}

async fn stop_running_server(state: &mut Option<RunningServer>) {
    if let Some(mut server) = state.take() {
        if let Some(tx) = server.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if tokio::time::timeout(Duration::from_secs(3), &mut server.task)
            .await
            .is_err()
        {
            server.task.abort();
        }
    }
}

pub async fn stop_server() {
    let mut guard = server_state().lock().await;
    stop_running_server(&mut guard).await;
}

pub async fn running_port() -> Option<u16> {
    server_state().lock().await.as_ref().map(|server| server.port)
}

pub async fn get_status() -> McpServerStatus {
    let port = configured_port();
    let token = configured_token();
    let enabled = SettingsManager::get_bool(keys::MCP_ENABLED, defaults::MCP_ENABLED);
    let last_error = get_last_error();
    let running_port_value = running_port().await;
    let active_port = running_port_value.unwrap_or(port);

    McpServerStatus {
        enabled,
        running: running_port_value.is_some(),
        host: MCP_HOST.to_string(),
        port: active_port,
        endpoint: endpoint_for(active_port),
        token,
        last_error,
    }
}

pub async fn auto_start_if_enabled() {
    if !SettingsManager::get_bool(keys::MCP_ENABLED, defaults::MCP_ENABLED) {
        return;
    }
    let port = configured_port();
    if let Err(error) = start_server(port).await {
        tracing::error!("[mcp] 自动启动知识库 MCP 服务失败: {}", error);
        set_last_error(Some(error));
        let _ = SettingsManager::set_value(keys::MCP_ENABLED, false);
    } else {
        set_last_error(None);
    }
}

#[tauri::command]
pub async fn knowledge_base_mcp_get_status() -> Result<McpServerStatus, String> {
    Ok(get_status().await)
}

#[tauri::command]
pub async fn knowledge_base_mcp_set_enabled(enabled: bool) -> Result<McpServerStatus, String> {
    if enabled {
        let port = configured_port();
        if let Err(error) = start_server(port).await {
            set_last_error(Some(error.clone()));
            let _ = SettingsManager::set_value(keys::MCP_ENABLED, false);
            return Err(error);
        }
        SettingsManager::set_value(keys::MCP_ENABLED, true).map_err(|e| e.to_string())?;
        set_last_error(None);
    } else {
        stop_server().await;
        SettingsManager::set_value(keys::MCP_ENABLED, false).map_err(|e| e.to_string())?;
    }

    Ok(get_status().await)
}

#[tauri::command]
pub async fn knowledge_base_mcp_update_config(
    port: u16,
    token: String,
) -> Result<McpServerStatus, String> {
    validate_port(port)?;

    if let Some(old_port) = running_port().await {
        if old_port != port {
            stop_server().await;
            if let Err(error) = start_server(port).await {
                let message = match start_server(old_port).await {
                    Ok(()) => error,
                    Err(rollback_error) => format!(
                        "{}；恢复旧端口 {} 失败: {}",
                        error, old_port, rollback_error
                    ),
                };
                set_last_error(Some(message.clone()));
                return Err(message);
            }
        }
    }

    SettingsManager::set_value(keys::MCP_PORT, port).map_err(|e| e.to_string())?;
    let trimmed_token = token.trim().to_string();
    SettingsManager::set_value(keys::MCP_TOKEN, trimmed_token.as_str())
        .map_err(|e| e.to_string())?;
    set_last_error(None);

    Ok(get_status().await)
}

// ============================================================================
// HTTP / JSON-RPC handling
// ============================================================================

fn build_router() -> Router {
    Router::new().route(
        "/mcp",
        post(handle_mcp_post)
            .get(handle_mcp_get)
            .delete(handle_mcp_delete),
    )
}

fn json_http_response(status: StatusCode, value: Value) -> Response {
    let body = serde_json::to_vec(&value).unwrap_or_else(|_| b"{}".to_vec());
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

fn rpc_error_value(id: Value, code: i32, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message.into()
        }
    })
}

#[derive(Debug)]
struct RpcError {
    code: i32,
    message: String,
}

impl RpcError {
    fn new(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

fn negotiate_protocol_version(requested: &str) -> String {
    if SUPPORTED_PROTOCOL_VERSIONS.contains(&requested) {
        requested.to_string()
    } else {
        DEFAULT_PROTOCOL_VERSION.to_string()
    }
}

fn check_request_headers(headers: &HeaderMap) -> Option<Response> {
    if let Some(origin) = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
    {
        let origin_lower = origin.trim().to_ascii_lowercase();
        let allowed = origin_lower.starts_with("http://localhost")
            || origin_lower.starts_with("http://127.0.0.1")
            || origin_lower.starts_with("http://[::1]")
            || origin_lower.starts_with("tauri://localhost")
            || origin_lower.starts_with("https://tauri.localhost");
        if !allowed {
            return Some(json_http_response(
                StatusCode::FORBIDDEN,
                rpc_error_value(Value::Null, -32000, "Origin not allowed"),
            ));
        }
    }

    if let Some(version) = headers
        .get("mcp-protocol-version")
        .and_then(|value| value.to_str().ok())
    {
        if !SUPPORTED_PROTOCOL_VERSIONS.contains(&version.trim()) {
            return Some(json_http_response(
                StatusCode::BAD_REQUEST,
                rpc_error_value(
                    Value::Null,
                    -32600,
                    format!("Unsupported MCP-Protocol-Version: {}", version),
                ),
            ));
        }
    }

    let token = configured_token();
    if !token.is_empty() {
        let authorized = headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim().split_once(' '))
            .map(|(scheme, credentials)| {
                scheme.eq_ignore_ascii_case("bearer") && credentials.trim() == token
            })
            .unwrap_or(false);
        if !authorized {
            let mut response = json_http_response(
                StatusCode::UNAUTHORIZED,
                json!({
                    "error": "unauthorized",
                    "message": "缺少或无效的访问令牌"
                }),
            );
            response.headers_mut().insert(
                header::WWW_AUTHENTICATE,
                HeaderValue::from_static("Bearer"),
            );
            return Some(response);
        }
    }

    None
}

async fn handle_mcp_post(headers: HeaderMap, body: Bytes) -> Response {
    if let Some(response) = check_request_headers(&headers) {
        return response;
    }

    let payload: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(error) => {
            return json_http_response(
                StatusCode::BAD_REQUEST,
                rpc_error_value(Value::Null, -32700, format!("Parse error: {}", error)),
            );
        }
    };

    if !payload.is_object() {
        return json_http_response(
            StatusCode::BAD_REQUEST,
            rpc_error_value(Value::Null, -32600, "Invalid Request"),
        );
    }

    let method = payload
        .get("method")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let id = payload.get("id").cloned();
    let params = payload.get("params").cloned().unwrap_or(Value::Null);

    let Some(method) = method else {
        if payload.get("result").is_some() || payload.get("error").is_some() {
            return StatusCode::ACCEPTED.into_response();
        }
        return json_http_response(
            StatusCode::BAD_REQUEST,
            rpc_error_value(id.unwrap_or(Value::Null), -32600, "Invalid Request"),
        );
    };

    // JSON-RPC notifications (no id) are accepted with 202 and no body.
    let Some(id) = id else {
        return StatusCode::ACCEPTED.into_response();
    };

    let session_id = if method == "initialize" {
        Some(uuid::Uuid::new_v4().to_string())
    } else {
        None
    };

    let mut response = match dispatch_request(&method, &params).await {
        Ok(result) => json_http_response(
            StatusCode::OK,
            json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        ),
        Err(error) => json_http_response(
            StatusCode::OK,
            rpc_error_value(id, error.code, error.message),
        ),
    };

    if let Some(session_id) = session_id {
        if let Ok(value) = HeaderValue::from_str(&session_id) {
            response.headers_mut().insert("mcp-session-id", value);
        }
    }

    response
}

async fn handle_mcp_get(headers: HeaderMap) -> Response {
    if let Some(response) = check_request_headers(&headers) {
        return response;
    }
    let mut response = json_http_response(
        StatusCode::METHOD_NOT_ALLOWED,
        json!({ "error": "SSE stream is not supported; use POST /mcp" }),
    );
    response
        .headers_mut()
        .insert(header::ALLOW, HeaderValue::from_static("POST, DELETE"));
    response
}

async fn handle_mcp_delete(headers: HeaderMap) -> Response {
    if let Some(response) = check_request_headers(&headers) {
        return response;
    }
    StatusCode::OK.into_response()
}

async fn dispatch_request(method: &str, params: &Value) -> Result<Value, RpcError> {
    match method {
        "initialize" => {
            let requested = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or(DEFAULT_PROTOCOL_VERSION);
            let protocol_version = negotiate_protocol_version(requested);
            Ok(json!({
                "protocolVersion": protocol_version,
                "capabilities": {
                    "tools": { "listChanged": false }
                },
                "serverInfo": {
                    "name": "vnote-knowledge-base",
                    "title": "VNote 知识库",
                    "version": env!("CARGO_PKG_VERSION")
                },
                "instructions": "这是 VNote 本地知识库 MCP 服务。可使用 knowledge_base_search 做语义与关键词混合检索，使用 knowledge_base_list_notes / knowledge_base_get_note / knowledge_base_list_collections 浏览笔记，使用 knowledge_base_get_stats 查看统计，使用 knowledge_base_chat 让 VNote 内置模型基于知识库证据回答问题。问答支持 standard（标准模式）与 agent（Agent 多步检索模式），并可附带 data URL 或本地绝对路径图片。"
            }))
        }
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tool_definitions() })),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            if !is_known_tool(name) {
                return Err(RpcError::new(-32602, format!("Unknown tool: {}", name)));
            }
            let arguments = match params.get("arguments") {
                None | Some(Value::Null) => json!({}),
                Some(value) => value.clone(),
            };
            if !arguments.is_object() {
                return Ok(tool_error("参数 `arguments` 必须为对象"));
            }
            match call_tool(name, &arguments).await {
                Ok(data) => Ok(tool_success(data)),
                Err(message) => Ok(tool_error(&message)),
            }
        }
        _ => Err(RpcError::new(
            -32601,
            format!("Method not found: {}", method),
        )),
    }
}

// ============================================================================
// MCP tool definitions
// ============================================================================

fn is_known_tool(name: &str) -> bool {
    matches!(
        name,
        "knowledge_base_search"
            | "knowledge_base_list_notes"
            | "knowledge_base_get_note"
            | "knowledge_base_list_collections"
            | "knowledge_base_get_stats"
            | "knowledge_base_chat"
    )
}

fn tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "knowledge_base_search",
            "title": "检索知识库",
            "description": "在 VNote 本地知识库中检索与查询最相关的知识片段（基于笔记 visual_summary 的向量 + BM25 混合检索）。返回分块内容、所属笔记 ID/标题和相关性分数。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "检索查询语句，例如用户问题或关键词"
                    },
                    "top_k": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 50,
                        "default": 8,
                        "description": "返回的最大结果数量，默认 8"
                    }
                },
                "required": ["query"]
            },
            "annotations": { "readOnlyHint": true }
        }),
        json!({
            "name": "knowledge_base_list_notes",
            "title": "列出知识库笔记",
            "description": "列出 VNote 笔记的标题、时间、索引状态、分块数量与所属合集，支持按标题关键词、合集与是否已索引过滤。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "keyword": {
                        "type": "string",
                        "description": "按笔记标题模糊匹配的关键词（不区分大小写）"
                    },
                    "collection_id": {
                        "type": "string",
                        "description": "只返回指定合集（含子合集）中的笔记"
                    },
                    "only_indexed": {
                        "type": "boolean",
                        "default": false,
                        "description": "为 true 时只返回已完成知识库索引的笔记"
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 100,
                        "default": 20,
                        "description": "每页返回数量，默认 20，最大 100"
                    },
                    "offset": {
                        "type": "integer",
                        "minimum": 0,
                        "default": 0,
                        "description": "分页偏移量，默认 0"
                    }
                }
            },
            "annotations": { "readOnlyHint": true }
        }),
        json!({
            "name": "knowledge_base_get_note",
            "title": "获取笔记详情",
            "description": "根据笔记 ID 获取 VNote 笔记的详细信息与指定章节内容。默认返回 visual_summary、full_summary、detailed_reading、highlights、quick_notes。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "note_id": {
                        "type": "string",
                        "description": "笔记 ID（可先用 knowledge_base_list_notes 获取）"
                    },
                    "sections": {
                        "type": "array",
                        "items": {
                            "type": "string",
                            "enum": NOTE_SECTION_KEYS
                        },
                        "description": "需要返回的章节列表；不传时返回默认章节"
                    }
                },
                "required": ["note_id"]
            },
            "annotations": { "readOnlyHint": true }
        }),
        json!({
            "name": "knowledge_base_list_collections",
            "title": "列出合集",
            "description": "列出 VNote 中所有合集（文件夹）的 ID、名称、描述、父合集与笔记数量。",
            "inputSchema": {
                "type": "object",
                "properties": {}
            },
            "annotations": { "readOnlyHint": true }
        }),
        json!({
            "name": "knowledge_base_get_stats",
            "title": "知识库统计",
            "description": "获取 VNote 知识库的统计信息：笔记总数、含视觉化总结的笔记数、已索引笔记数与知识分块总数。",
            "inputSchema": {
                "type": "object",
                "properties": {}
            },
            "annotations": { "readOnlyHint": true }
        }),
        json!({
            "name": "knowledge_base_chat",
            "title": "知识库问答",
            "description": "基于 VNote 知识库检索结果，调用 VNote 已配置的 AI 模型生成带有来源引用的回答。支持 standard（标准模式，默认）与 agent（Agent 多步检索模式）；可附带图片（data URL 或本地绝对路径）。不会创建或修改知识库对话会话。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "question": {
                        "type": "string",
                        "description": "要询问知识库的问题"
                    },
                    "mode": {
                        "type": "string",
                        "enum": ["standard", "agent"],
                        "default": "standard",
                        "description": "问答模式：standard 为标准模式，agent 为 Agent 多步规划与多轮检索模式"
                    },
                    "step_budget": {
                        "type": "integer",
                        "minimum": 2,
                        "maximum": 4,
                        "default": 3,
                        "description": "仅 agent 模式生效，最大检索轮数，默认 3"
                    },
                    "images": {
                        "type": "array",
                        "items": { "type": "string" },
                        "maxItems": MAX_CHAT_IMAGES,
                        "description": "可选，图片列表。每项为 data URL（如 data:image/png;base64,...）或本地图片绝对路径（如 D:/images/chart.png）。最多 8 张，单张不超过 10 MB，支持 png/jpeg/gif/webp/bmp/tiff；需要所选模型支持视觉输入。"
                    },
                    "model_id": {
                        "type": "string",
                        "description": "可选，指定使用的 AI 模型配置 ID；默认使用 VNote 默认 AI 模型"
                    },
                    "system_prompt": {
                        "type": "string",
                        "description": "可选，附加给回答模型的额外要求"
                    },
                    "top_k": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 20,
                        "default": 8,
                        "description": "每条检索查询返回的知识库证据数量上限，默认 8"
                    }
                },
                "required": ["question"]
            },
            "annotations": { "readOnlyHint": true }
        }),
    ]
}

fn tool_success(structured: Value) -> Value {
    let text = serde_json::to_string_pretty(&structured)
        .unwrap_or_else(|_| structured.to_string());
    json!({
        "content": [{ "type": "text", "text": text }],
        "structuredContent": structured,
        "isError": false
    })
}

fn tool_error(message: &str) -> Value {
    json!({
        "content": [{ "type": "text", "text": message }],
        "isError": true
    })
}

async fn call_tool(name: &str, args: &Value) -> Result<Value, String> {
    match name {
        "knowledge_base_search" => tool_search(args).await,
        "knowledge_base_list_notes" => tool_list_notes(args).await,
        "knowledge_base_get_note" => tool_get_note(args).await,
        "knowledge_base_list_collections" => tool_list_collections(args).await,
        "knowledge_base_get_stats" => tool_get_stats(args).await,
        "knowledge_base_chat" => tool_chat(args).await,
        _ => Err(format!("未知工具: {}", name)),
    }
}

fn get_db() -> Result<&'static Database, String> {
    DATABASE.get().ok_or_else(|| "数据库尚未初始化".to_string())
}

fn arg_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str)
}

fn required_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    arg_str(args, key)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("参数 `{}` 必须是非空字符串", key))
}

fn optional_int(
    args: &Value,
    key: &str,
    default: i64,
    min: i64,
    max: i64,
) -> Result<i64, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(value) => {
            let parsed = value
                .as_i64()
                .or_else(|| value.as_u64().and_then(|v| i64::try_from(v).ok()))
                .ok_or_else(|| format!("参数 `{}` 必须是整数", key))?;
            if parsed < min || parsed > max {
                return Err(format!("参数 `{}` 需在 {}-{} 之间", key, min, max));
            }
            Ok(parsed)
        }
    }
}

fn optional_bool(args: &Value, key: &str) -> Result<bool, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(value)) => Ok(*value),
        Some(_) => Err(format!("参数 `{}` 必须是布尔值", key)),
    }
}

struct NoteIndexInfo {
    status: String,
    chunk_count: i32,
    needs_reindex: bool,
    completed_at: Option<String>,
    error_message: Option<String>,
}

fn build_note_index_info(note: &Note, status: Option<&KnowledgeIndexStatus>) -> NoteIndexInfo {
    let needs_reindex = if let Some(info) = status {
        if info.status == "completed" {
            match (&info.content_hash, &note.visual_summary) {
                (Some(indexed_hash), Some(visual_summary))
                    if !visual_summary.trim().is_empty() =>
                {
                    super::indexing::compute_content_hash(visual_summary) != *indexed_hash
                }
                _ => false,
            }
        } else {
            false
        }
    } else {
        false
    };

    NoteIndexInfo {
        status: status
            .map(|info| info.status.clone())
            .unwrap_or_else(|| "none".to_string()),
        chunk_count: status.map(|info| info.chunk_count).unwrap_or(0),
        needs_reindex,
        completed_at: status.and_then(|info| info.completed_at.clone()),
        error_message: status.and_then(|info| info.error_message.clone()),
    }
}

fn collections_for_note_json(db: &Database, note_id: &str) -> Vec<Value> {
    db.get_collections_for_note(note_id)
        .unwrap_or_default()
        .into_iter()
        .map(|collection| {
            json!({
                "id": collection.id,
                "name": collection.name
            })
        })
        .collect()
}

async fn tool_search(args: &Value) -> Result<Value, String> {
    let query = required_str(args, "query")?;
    let top_k = optional_int(args, "top_k", 8, 1, 50)? as i32;
    let results = super::search::search(query, Some(top_k)).await?;
    let count = results.len();

    Ok(json!({
        "query": query,
        "top_k": top_k,
        "count": count,
        "results": results
    }))
}

async fn tool_list_notes(args: &Value) -> Result<Value, String> {
    let db = get_db()?;
    let keyword = arg_str(args, "keyword")
        .map(|value| value.trim().to_lowercase())
        .filter(|value| !value.is_empty());
    let collection_id = arg_str(args, "collection_id")
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let only_indexed = optional_bool(args, "only_indexed")?;
    let limit = optional_int(args, "limit", 20, 1, 100)? as usize;
    let offset = optional_int(args, "offset", 0, 0, 1_000_000)? as usize;

    let allowed_note_ids: Option<HashSet<String>> = match collection_id {
        Some(id) => {
            if db
                .get_collection_by_id(id)
                .map_err(|e| e.to_string())?
                .is_none()
            {
                return Err(format!("合集不存在: {}", id));
            }
            Some(
                db.get_all_note_ids_in_collection_tree(id)
                    .map_err(|e| e.to_string())?
                    .into_iter()
                    .collect(),
            )
        }
        None => None,
    };

    let notes = db.get_all_notes().map_err(|e| e.to_string())?;
    let statuses = db
        .get_all_knowledge_index_statuses()
        .map_err(|e| e.to_string())?;
    let status_map: HashMap<String, KnowledgeIndexStatus> = statuses
        .into_iter()
        .map(|status| (status.note_id.clone(), status))
        .collect();

    let mut filtered: Vec<&Note> = notes
        .iter()
        .filter(|note| {
            if let Some(ids) = &allowed_note_ids {
                if !ids.contains(&note.id) {
                    return false;
                }
            }
            if let Some(keyword) = &keyword {
                if !note.title.to_lowercase().contains(keyword) {
                    return false;
                }
            }
            if only_indexed {
                match status_map.get(&note.id) {
                    Some(info) if info.status == "completed" => {}
                    _ => return false,
                }
            }
            true
        })
        .collect();
    filtered.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));

    let total = filtered.len();
    let page: Vec<Value> = filtered
        .iter()
        .skip(offset)
        .take(limit)
        .map(|note| {
            let info = build_note_index_info(note, status_map.get(&note.id));
            json!({
                "note_id": note.id,
                "title": note.title,
                "created_at": note.created_at,
                "updated_at": note.updated_at,
                "has_visual_summary": note
                    .visual_summary
                    .as_ref()
                    .is_some_and(|value| !value.trim().is_empty()),
                "index_status": info.status,
                "chunk_count": info.chunk_count,
                "needs_reindex": info.needs_reindex,
                "collections": collections_for_note_json(db, &note.id)
            })
        })
        .collect();
    let count = page.len();

    Ok(json!({
        "total": total,
        "limit": limit,
        "offset": offset,
        "count": count,
        "notes": page
    }))
}

fn parse_sections(args: &Value) -> Result<Vec<String>, String> {
    let raw_items: Vec<&str> = match args.get("sections") {
        None | Some(Value::Null) => DEFAULT_NOTE_SECTIONS.to_vec(),
        Some(Value::String(value)) => vec![value.as_str()],
        Some(Value::Array(items)) => {
            let mut values = Vec::with_capacity(items.len());
            for item in items {
                let name = item
                    .as_str()
                    .ok_or_else(|| "参数 `sections` 必须是字符串数组".to_string())?;
                values.push(name);
            }
            values
        }
        Some(_) => return Err("参数 `sections` 必须是字符串数组".to_string()),
    };

    let mut sections = Vec::new();
    for name in raw_items {
        if !NOTE_SECTION_KEYS.contains(&name) {
            return Err(format!(
                "不支持的 section: {}，可选值: {}",
                name,
                NOTE_SECTION_KEYS.join(", ")
            ));
        }
        if !sections.iter().any(|existing: &String| existing == name) {
            sections.push(name.to_string());
        }
    }
    Ok(sections)
}

async fn tool_get_note(args: &Value) -> Result<Value, String> {
    let db = get_db()?;
    let note_id = required_str(args, "note_id")?;
    let note = db
        .get_note_by_id(note_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("笔记不存在: {}", note_id))?;
    let sections = parse_sections(args)?;

    let mut sections_obj = serde_json::Map::new();
    for section in &sections {
        let text = match section.as_str() {
            "visual_summary" => note.visual_summary.as_deref(),
            "full_summary" => note.full_summary.as_deref(),
            "detailed_reading" => note.detailed_reading.as_deref(),
            "highlights" => note.highlights.as_deref(),
            "quick_notes" => note.quick_notes.as_deref(),
            "ai_note_markdown" => note.ai_note_markdown.as_deref(),
            "panoramic_blueprint" => note.panoramic_blueprint.as_deref(),
            "flashcards" => note.flashcards.as_deref(),
            "suggested_questions" => note.suggested_questions.as_deref(),
            "custom_summary" => note.custom_summary.as_deref(),
            _ => None,
        };
        sections_obj.insert(
            section.clone(),
            text.map(Value::from).unwrap_or(Value::Null),
        );
    }

    let status = db
        .get_knowledge_index_status(&note.id)
        .map_err(|e| e.to_string())?;
    let info = build_note_index_info(&note, status.as_ref());

    Ok(json!({
        "note_id": note.id,
        "title": note.title,
        "created_at": note.created_at,
        "updated_at": note.updated_at,
        "collections": collections_for_note_json(db, &note.id),
        "index_status": info.status,
        "chunk_count": info.chunk_count,
        "needs_reindex": info.needs_reindex,
        "index_completed_at": info.completed_at,
        "index_error_message": info.error_message,
        "sections": Value::Object(sections_obj)
    }))
}

async fn tool_list_collections(_args: &Value) -> Result<Value, String> {
    let db = get_db()?;
    let collections = db.get_all_collections().map_err(|e| e.to_string())?;
    let items: Vec<Value> = collections
        .into_iter()
        .map(|collection| {
            json!({
                "id": collection.id,
                "name": collection.name,
                "description": collection.description,
                "parent_id": collection.parent_id,
                "item_count": collection.item_count,
                "created_at": collection.created_at,
                "updated_at": collection.updated_at
            })
        })
        .collect();
    let count = items.len();

    Ok(json!({
        "count": count,
        "collections": items
    }))
}

async fn tool_get_stats(_args: &Value) -> Result<Value, String> {
    let stats = super::knowledge_base_get_stats()?;
    serde_json::to_value(stats).map_err(|e| e.to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum McpChatMode {
    Standard,
    Agent,
}

impl McpChatMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Agent => "agent",
        }
    }
}

fn parse_chat_mode(args: &Value) -> Result<McpChatMode, String> {
    match arg_str(args, "mode")
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        None => Ok(McpChatMode::Standard),
        Some(value) => match value.to_ascii_lowercase().as_str() {
            "standard" => Ok(McpChatMode::Standard),
            "agent" => Ok(McpChatMode::Agent),
            _ => Err(format!(
                "不支持的 mode: {}，可选值: standard, agent",
                value
            )),
        },
    }
}

fn parse_chat_images(args: &Value) -> Result<Vec<ImageData>, String> {
    let raw_items: Vec<String> = match args.get("images") {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::String(value)) => vec![value.clone()],
        Some(Value::Array(items)) => {
            let mut values = Vec::with_capacity(items.len());
            for item in items {
                let value = item.as_str().ok_or_else(|| {
                    "参数 `images` 的每一项必须是字符串（data URL 或本地图片绝对路径）"
                        .to_string()
                })?;
                values.push(value.to_string());
            }
            values
        }
        Some(_) => {
            return Err("参数 `images` 必须是字符串数组（data URL 或本地图片绝对路径）".to_string())
        }
    };

    if raw_items.is_empty() {
        return Ok(Vec::new());
    }
    if raw_items.len() > MAX_CHAT_IMAGES {
        return Err(format!("图片数量最多 {} 张", MAX_CHAT_IMAGES));
    }

    let mut images = Vec::with_capacity(raw_items.len());
    for (index, item) in raw_items.iter().enumerate() {
        let data =
            resolve_chat_image(item.trim()).map_err(|error| format!("第 {} 张图片无效: {}", index + 1, error))?;
        images.push(ImageData { data });
    }
    Ok(images)
}

fn resolve_chat_image(input: &str) -> Result<String, String> {
    if input.is_empty() {
        return Err("图片内容不能为空".to_string());
    }
    let is_data_url = input
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("data:"));
    if is_data_url {
        validate_data_url_image(input)
    } else {
        load_local_image(input)
    }
}

fn is_supported_image_mime(mime: &str) -> bool {
    SUPPORTED_IMAGE_MIMES.contains(&mime)
}

fn validate_data_url_image(input: &str) -> Result<String, String> {
    let (header, payload) = input
        .split_once(',')
        .ok_or_else(|| "data URL 缺少逗号分隔的数据部分".to_string())?;
    let header_lower = header.trim().to_ascii_lowercase();
    if !header_lower.starts_with("data:image/") {
        return Err("data URL 必须使用 data:image/...;base64,... 格式".to_string());
    }
    if !header_lower.ends_with(";base64") {
        return Err("data URL 必须使用 base64 编码".to_string());
    }
    let meta = header_lower
        .strip_prefix("data:")
        .unwrap_or("")
        .strip_suffix(";base64")
        .unwrap_or("");
    let mime = meta.split(';').next().unwrap_or("").trim();
    if !is_supported_image_mime(mime) {
        return Err(format!(
            "不支持的图片类型: {}，支持 {}",
            if mime.is_empty() { "(空)" } else { mime },
            SUPPORTED_IMAGE_MIMES.join(", ")
        ));
    }

    let compact: String = payload
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect();
    if compact.is_empty() {
        return Err("data URL 的 base64 数据为空".to_string());
    }
    if compact.len() > MAX_CHAT_IMAGE_BYTES / 3 * 4 + 64 {
        return Err(format!(
            "单张图片不能超过 {} MB",
            MAX_CHAT_IMAGE_BYTES / 1024 / 1024
        ));
    }
    let decoded = BASE64_STANDARD
        .decode(compact.as_bytes())
        .map_err(|error| format!("data URL 的 base64 数据无效: {}", error))?;
    if decoded.is_empty() {
        return Err("data URL 的图片数据为空".to_string());
    }
    if decoded.len() > MAX_CHAT_IMAGE_BYTES {
        return Err(format!(
            "单张图片不能超过 {} MB",
            MAX_CHAT_IMAGE_BYTES / 1024 / 1024
        ));
    }

    Ok(format!("data:{};base64,{}", mime, compact))
}

fn detect_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some("image/png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else if bytes.starts_with(b"BM") {
        Some("image/bmp")
    } else if bytes.starts_with(&[0x49, 0x49, 0x2A, 0x00])
        || bytes.starts_with(&[0x4D, 0x4D, 0x00, 0x2A])
    {
        Some("image/tiff")
    } else {
        None
    }
}

fn load_local_image(input: &str) -> Result<String, String> {
    let path = Path::new(input);
    if !path.is_absolute() {
        return Err("本地图片路径必须是绝对路径（例如 D:/images/chart.png）".to_string());
    }
    let metadata = std::fs::metadata(path)
        .map_err(|error| format!("无法读取本地图片 {}: {}", input, error))?;
    if !metadata.is_file() {
        return Err(format!("本地路径不是文件: {}", input));
    }
    if metadata.len() == 0 {
        return Err(format!("本地图片文件为空: {}", input));
    }
    if metadata.len() > MAX_CHAT_IMAGE_BYTES as u64 {
        return Err(format!(
            "单张图片不能超过 {} MB",
            MAX_CHAT_IMAGE_BYTES / 1024 / 1024
        ));
    }
    let bytes =
        std::fs::read(path).map_err(|error| format!("读取本地图片 {} 失败: {}", input, error))?;
    let mime = detect_image_mime(&bytes).ok_or_else(|| {
        format!(
            "无法识别本地图片格式: {}，支持 {}",
            input,
            SUPPORTED_IMAGE_MIMES.join(", ")
        )
    })?;
    let encoded = BASE64_STANDARD.encode(&bytes);
    Ok(format!("data:{};base64,{}", mime, encoded))
}

struct ChatRetrievalOutcome {
    results: Vec<super::types::KnowledgeSearchResult>,
    system_prompt: Option<String>,
    extra: Value,
}

async fn retrieve_chat_context(
    config: &AiConfig,
    question: &str,
    mode: McpChatMode,
    top_k: i32,
    step_budget: i64,
    system_prompt: Option<&str>,
    abort_flag: &Arc<AtomicBool>,
) -> Result<ChatRetrievalOutcome, String> {
    match mode {
        McpChatMode::Standard => {
            let expanded = super::chat::expand_queries(config, question, abort_flag).await;
            let mut queries = vec![question.to_string()];
            queries.extend(expanded);
            let results =
                super::chat::search_multi_queries(&queries, Some(top_k), abort_flag).await?;
            let rag_context = super::chat::build_standard_context(&results, system_prompt);
            let system_prompt =
                crate::prompts::build_knowledge_base_chat_system_prompt(Some(rag_context));
            Ok(ChatRetrievalOutcome {
                results,
                system_prompt,
                extra: json!({ "queries": queries }),
            })
        }
        McpChatMode::Agent => {
            let step_budget = step_budget as i32;
            let plan =
                super::chat::generate_agent_plan(config, question, step_budget, abort_flag).await;
            let mut aggregated = Vec::new();
            let mut seen = HashSet::new();
            let mut rounds = Vec::new();
            for iteration in 1..=step_budget {
                let queries = super::chat::generate_agent_queries(
                    config,
                    question,
                    &plan,
                    iteration,
                    &aggregated,
                    abort_flag,
                )
                .await;
                let round_results =
                    super::chat::search_multi_queries(&queries, Some(top_k), abort_flag).await?;
                let mut added = 0usize;
                for result in round_results {
                    if seen.insert(result.chunk_id.clone()) {
                        aggregated.push(result);
                        added += 1;
                    }
                }
                rounds.push(json!({
                    "iteration": iteration,
                    "queries": queries,
                    "new_results": added,
                    "total_results": aggregated.len()
                }));
            }
            let rag_context = super::chat::build_agent_context(&plan, &aggregated, system_prompt);
            let system_prompt = crate::prompts::build_chat_system_prompt(Some(rag_context));
            Ok(ChatRetrievalOutcome {
                results: aggregated,
                system_prompt,
                extra: json!({
                    "plan": plan,
                    "step_budget": step_budget,
                    "rounds": rounds
                }),
            })
        }
    }
}

async fn tool_chat(args: &Value) -> Result<Value, String> {
    let question = required_str(args, "question")?.to_string();
    let mode = parse_chat_mode(args)?;
    let top_k = optional_int(args, "top_k", 8, 1, 20)? as i32;
    let step_budget = optional_int(args, "step_budget", DEFAULT_AGENT_STEP_BUDGET, 2, 4)?;
    let model_id = arg_str(args, "model_id")
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let system_prompt = arg_str(args, "system_prompt")
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let images = parse_chat_images(args)?;
    let image_count = images.len();

    let db = get_db()?;
    let config = if let Some(id) = model_id {
        db.get_ai_config_by_id(id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("指定的 AI 模型不存在: {}", id))?
    } else {
        db.get_default_ai_config()
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "未配置默认 AI 模型，请在 VNote 设置中配置".to_string())?
    };

    let abort_flag = Arc::new(AtomicBool::new(false));
    let outcome = retrieve_chat_context(
        &config,
        &question,
        mode,
        top_k,
        step_budget,
        system_prompt,
        &abort_flag,
    )
    .await?;

    let answer = crate::ai_pool::execute_chat_messages_and_collect(
        config.clone(),
        outcome.system_prompt,
        vec![("user".to_string(), question.clone())],
        if images.is_empty() {
            None
        } else {
            Some(images)
        },
        &abort_flag,
    )
    .await?;

    let mut payload = json!({
        "question": question,
        "mode": mode.as_str(),
        "answer": answer,
        "model": config.model,
        "image_count": image_count,
        "source_count": outcome.results.len(),
        "sources": outcome.results
    });
    if let (Some(target), Some(extra)) = (payload.as_object_mut(), outcome.extra.as_object()) {
        for (key, value) in extra {
            target.insert(key.clone(), value.clone());
        }
    }

    Ok(payload)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn negotiate_protocol_version_echoes_supported_version() {
        assert_eq!(negotiate_protocol_version("2025-06-18"), "2025-06-18");
        assert_eq!(negotiate_protocol_version("2025-03-26"), "2025-03-26");
    }

    #[test]
    fn negotiate_protocol_version_falls_back_to_default() {
        assert_eq!(
            negotiate_protocol_version("1999-01-01"),
            DEFAULT_PROTOCOL_VERSION
        );
    }

    #[test]
    fn tool_definitions_expose_expected_tools() {
        let definitions = tool_definitions();
        let names: Vec<&str> = definitions
            .iter()
            .filter_map(|definition| definition.get("name").and_then(Value::as_str))
            .collect();
        for expected in [
            "knowledge_base_search",
            "knowledge_base_list_notes",
            "knowledge_base_get_note",
            "knowledge_base_list_collections",
            "knowledge_base_get_stats",
            "knowledge_base_chat",
        ] {
            assert!(names.contains(&expected), "missing tool: {}", expected);
        }
        for definition in &definitions {
            assert!(definition.get("description").is_some());
            assert!(definition.get("inputSchema").is_some());
        }
    }

    #[test]
    fn validate_port_rejects_privileged_ports() {
        assert!(validate_port(8765).is_ok());
        assert!(validate_port(1024).is_ok());
        assert!(validate_port(80).is_err());
        assert!(validate_port(0).is_err());
    }

    #[test]
    fn optional_int_validates_range() {
        let args = json!({ "top_k": 0 });
        assert!(optional_int(&args, "top_k", 8, 1, 50).is_err());
        let args = json!({ "top_k": 10 });
        assert_eq!(optional_int(&args, "top_k", 8, 1, 50).unwrap(), 10);
        let args = json!({});
        assert_eq!(optional_int(&args, "top_k", 8, 1, 50).unwrap(), 8);
    }

    #[tokio::test]
    async fn dispatch_initialize_ping_and_tools_list() {
        let init = dispatch_request(
            "initialize",
            &json!({ "protocolVersion": "2025-06-18" }),
        )
        .await
        .unwrap();
        assert_eq!(init["protocolVersion"], "2025-06-18");
        assert_eq!(init["capabilities"]["tools"]["listChanged"], false);
        assert_eq!(init["serverInfo"]["name"], "vnote-knowledge-base");

        let ping = dispatch_request("ping", &json!({})).await.unwrap();
        assert_eq!(ping, json!({}));

        let tools = dispatch_request("tools/list", &json!({})).await.unwrap();
        assert_eq!(tools["tools"].as_array().unwrap().len(), 6);
    }

    #[tokio::test]
    async fn dispatch_unknown_method_returns_method_not_found() {
        let error = dispatch_request("unknown/method", &json!({}))
            .await
            .err()
            .expect("unknown method should fail");
        assert_eq!(error.code, -32601);
    }

    #[tokio::test]
    async fn dispatch_unknown_tool_returns_invalid_params() {
        let error = dispatch_request(
            "tools/call",
            &json!({ "name": "not_exists", "arguments": {} }),
        )
        .await
        .err()
        .expect("unknown tool should fail");
        assert_eq!(error.code, -32602);
    }

    #[test]
    fn request_headers_reject_non_local_origin() {
        let mut headers = HeaderMap::new();
        headers.insert(header::ORIGIN, HeaderValue::from_static("https://evil.example"));
        let response = check_request_headers(&headers).expect("origin should be rejected");
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[test]
    fn request_headers_reject_unsupported_protocol_version() {
        let mut headers = HeaderMap::new();
        headers.insert("mcp-protocol-version", HeaderValue::from_static("1999-01-01"));
        let response = check_request_headers(&headers).expect("version should be rejected");
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[test]
    fn parse_sections_defaults_and_validates() {
        let default_sections = parse_sections(&json!({})).unwrap();
        assert_eq!(default_sections.len(), DEFAULT_NOTE_SECTIONS.len());
        let custom = parse_sections(&json!({ "sections": ["visual_summary", "unknown"] }))
            .unwrap_err();
        assert!(custom.contains("unknown"));
    }

    #[test]
    fn parse_chat_mode_accepts_standard_and_agent() {
        assert_eq!(parse_chat_mode(&json!({})).unwrap(), McpChatMode::Standard);
        assert_eq!(
            parse_chat_mode(&json!({ "mode": "standard" })).unwrap(),
            McpChatMode::Standard
        );
        assert_eq!(
            parse_chat_mode(&json!({ "mode": "Agent" })).unwrap(),
            McpChatMode::Agent
        );
        assert!(parse_chat_mode(&json!({ "mode": "unknown" })).is_err());
    }

    #[test]
    fn chat_tool_schema_includes_mode_and_images() {
        let definitions = tool_definitions();
        let chat = definitions
            .iter()
            .find(|definition| definition["name"] == "knowledge_base_chat")
            .expect("chat tool definition");
        let properties = &chat["inputSchema"]["properties"];
        assert_eq!(properties["mode"]["enum"], json!(["standard", "agent"]));
        assert_eq!(properties["images"]["type"], "array");
        assert_eq!(properties["images"]["items"]["type"], "string");
        assert_eq!(properties["images"]["maxItems"], MAX_CHAT_IMAGES);
        assert_eq!(properties["step_budget"]["maximum"], 4);
    }

    #[test]
    fn parse_chat_images_supports_data_url_and_local_path() {
        let png_bytes = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        let data_url = format!("data:image/png;base64,{}", BASE64_STANDARD.encode(png_bytes));
        let args = json!({ "images": [data_url] });
        let parsed = parse_chat_images(&args).unwrap();
        assert_eq!(parsed.len(), 1);
        assert!(parsed[0].data.starts_with("data:image/png;base64,"));

        let mut file = tempfile::Builder::new()
            .suffix(".png")
            .tempfile()
            .expect("temp png");
        std::io::Write::write_all(&mut file, &png_bytes).expect("write temp png");
        let path = file.path().to_string_lossy().to_string();
        let args = json!({ "images": [path] });
        let parsed = parse_chat_images(&args).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(
            parsed[0].data,
            format!("data:image/png;base64,{}", BASE64_STANDARD.encode(png_bytes))
        );
    }

    #[test]
    fn parse_chat_images_rejects_invalid_inputs() {
        assert!(parse_chat_images(&json!({ "images": "relative/chart.png" })).is_err());
        assert!(parse_chat_images(&json!({ "images": ["data:text/plain;base64,aGVsbG8="] })).is_err());
        assert!(parse_chat_images(&json!({ "images": [123] })).is_err());
        let too_many: Vec<String> = (0..=MAX_CHAT_IMAGES).map(|_| "data:image/png;base64,AAAA".to_string()).collect();
        assert!(parse_chat_images(&json!({ "images": too_many })).is_err());
    }

    #[tokio::test]
    async fn http_flow_initialize_tools_list_and_shutdown() {
        let probe = std::net::TcpListener::bind("127.0.0.1:0").expect("bind probe listener");
        let port = probe.local_addr().unwrap().port();
        drop(probe);

        start_server(port).await.expect("start mcp server");
        let url = endpoint_for(port);
        let client = reqwest::Client::new();

        let init_response = client
            .post(&url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-06-18",
                    "capabilities": {},
                    "clientInfo": { "name": "mcp-test", "version": "1.0.0" }
                }
            }))
            .send()
            .await
            .expect("initialize request");
        assert_eq!(init_response.status(), reqwest::StatusCode::OK);
        assert!(init_response.headers().get("mcp-session-id").is_some());
        let init_body: Value = init_response.json().await.expect("initialize json");
        assert_eq!(init_body["result"]["protocolVersion"], "2025-06-18");

        let tools_response = client
            .post(&url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", "2025-06-18")
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/list",
                "params": {}
            }))
            .send()
            .await
            .expect("tools/list request");
        assert_eq!(tools_response.status(), reqwest::StatusCode::OK);
        let tools_body: Value = tools_response.json().await.expect("tools/list json");
        assert_eq!(tools_body["result"]["tools"].as_array().unwrap().len(), 6);

        let notification_response = client
            .post(&url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .json(&json!({
                "jsonrpc": "2.0",
                "method": "notifications/initialized"
            }))
            .send()
            .await
            .expect("notification request");
        assert_eq!(notification_response.status(), reqwest::StatusCode::ACCEPTED);

        let get_response = client.get(&url).send().await.expect("GET request");
        assert_eq!(get_response.status(), reqwest::StatusCode::METHOD_NOT_ALLOWED);

        stop_server().await;
        assert!(
            std::net::TcpListener::bind(("127.0.0.1", port)).is_ok(),
            "port should be released after stopping server"
        );
    }
}
