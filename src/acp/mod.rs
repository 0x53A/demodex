//! Antigravity ACP sessions: runs the unmodified `agy acp` binary inside a
//! Demodex VM over SSH stdio as a thin, human-driven interactive client.
//!
//! Demodex never injects system prompts, dynamic tools, autonomous goal loops,
//! queued auto-prompts, or OAuth tokens into ACP sessions. Antigravity owns its
//! own tools, system prompt, credentials, and conversation state in the VM.
mod rpc;
pub(crate) mod usage;

use crate::{App, manager::Manager, vm_provision::sh};
use anyhow::{Context, Result, bail, ensure};
use demodex_protocol::{AcpMcpServer, AcpSession, ModelChoice, NewAcpSession, Session, SessionDetail};
use rpc::AcpRpc;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};
use tokio::{process::Command, sync::Mutex};

/// Endpoint marker for Antigravity ACP sessions; they have no Codex app-server.
pub(crate) const ENDPOINT: &str = "acp:";

#[derive(Default)]
struct TurnState {
    id: String,
    agent_item_id: Option<String>,
    agent_text: String,
    thought_item_id: Option<String>,
    thought_text: String,
    /// `session/prompt` requests sent for this turn whose replies are still
    /// outstanding. agy answers an earlier prompt with `end_turn` as soon as a
    /// steering prompt arrives, so only the last reply finishes the turn.
    outstanding: u32,
}

impl TurnState {
    /// Completes the streamed reasoning/agent items so later output starts new
    /// items (after a steering message, or at the end of the turn).
    fn flush_items(&mut self, manager: &Manager, id: &str) {
        if let Some(thought_id) = self.thought_item_id.take() {
            let _ = manager.store.event(
                id,
                &json!({
                    "method": "item/completed",
                    "params": {
                        "turnId": self.id,
                        "item": { "id": thought_id, "type": "reasoning", "content": [std::mem::take(&mut self.thought_text)] }
                    }
                }),
            );
        }
        if let Some(agent_id) = self.agent_item_id.take() {
            let _ = manager.store.event(
                id,
                &json!({
                    "method": "item/completed",
                    "params": {
                        "turnId": self.id,
                        "item": { "id": agent_id, "type": "agentMessage", "text": std::mem::take(&mut self.agent_text) }
                    }
                }),
            );
        }
    }
}

pub(crate) struct LiveAcp {
    rpc: AcpRpc,
    _matrix_bridge: Option<crate::matrix::Bridge>,
    generation: String,
    acp_session_id: String,
    turn: Mutex<Option<TurnState>>,
    models: Mutex<Value>,
    modes: Mutex<Value>,
    model_config_id: Mutex<Option<String>>,
    mode_config_id: Mutex<Option<String>>,
}

#[derive(Default)]
pub(crate) struct AcpManager {
    live: Mutex<HashMap<String, Arc<LiveAcp>>>,
    connecting: Mutex<()>,
    usage: Arc<usage::UsageTracker>,
}

impl AcpManager {
    pub(crate) async fn usage_snapshot(&self) -> Value {
        self.usage.snapshot().await
    }

    pub(crate) async fn poll_usage(&self, app: &App) -> Result<()> {
        self.usage.poll(app).await
    }

    pub(crate) async fn refresh_usage(&self, app: &App, id: &str) -> Result<()> {
        self.usage.refresh(app, id).await
    }

    pub(crate) async fn shutdown(&self) {
        self.usage.shutdown().await;
        let mut sessions = self.live.lock().await;
        for (_, live) in sessions.drain() {
            live.rpc.close();
        }
    }

    pub(crate) async fn live(&self, id: &str) -> Result<Arc<LiveAcp>> {
        self.live
            .lock()
            .await
            .get(id)
            .cloned()
            .context("ACP session is disconnected; reconnect first")
    }
}

fn acp_session(manager: &Manager, id: &str) -> Result<(Session, AcpSession)> {
    let session = manager.store.get(id)?;
    let acp = session.acp.clone().context("not an Antigravity ACP session")?;
    Ok((session, acp))
}

fn validate_mcp_servers(servers: &[AcpMcpServer]) -> Result<()> {
    ensure!(servers.len() <= 32, "at most 32 MCP servers per session");
    let mut names = HashSet::new();
    for server in servers {
        let name = server.name.trim();
        ensure!(
            !name.is_empty() && name.chars().count() <= 80 && !name.chars().any(char::is_control),
            "MCP server name must be 1–80 printable characters"
        );
        ensure!(names.insert(name.to_owned()), "duplicate MCP server name: {name}");
        let target = server.target.trim();
        ensure!(
            !target.is_empty() && target.len() <= 2048 && !target.chars().any(char::is_control),
            "MCP server target must be a non-empty printable command or URL"
        );
        match server.transport.as_str() {
            "stdio" => {
                for arg in &server.args {
                    ensure!(
                        arg.len() <= 2048 && !arg.chars().any(char::is_control),
                        "MCP server arguments must not contain control characters"
                    );
                }
            }
            "http" => {
                ensure!(
                    target.starts_with("http://") || target.starts_with("https://"),
                    "HTTP MCP server target must start with http:// or https://"
                );
            }
            other => bail!("unsupported MCP transport: {other} (use stdio or http)"),
        }
    }
    Ok(())
}

fn acp_mcp_servers_json(servers: &[AcpMcpServer]) -> Value {
    Value::Array(
        servers
            .iter()
            .map(|server| match server.transport.as_str() {
                "http" => json!({
                    "type": "http",
                    "name": server.name.trim(),
                    "url": server.target.trim(),
                    "headers": [],
                }),
                _ => json!({
                    "name": server.name.trim(),
                    "command": server.target.trim(),
                    "args": server.args,
                    "env": [],
                }),
            })
            .collect(),
    )
}

pub(crate) async fn create(app: &App, input: NewAcpSession) -> Result<Session> {
    let name = input.name.trim();
    ensure!(
        !name.is_empty() && name.chars().count() <= 120,
        "session name must be 1–120 characters"
    );
    let cwd = input.cwd.trim();
    ensure!(
        cwd.starts_with('/') && !cwd.contains('\0') && !cwd.contains('\n'),
        "working directory must be an absolute VM path"
    );
    let mode = input
        .mode
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(mode) = mode {
        ensure!(
            mode.len() <= 64 && !mode.chars().any(char::is_control),
            "invalid ACP mode"
        );
    }
    validate_mcp_servers(&input.mcp_servers)?;
    app.manager.store.environment(&input.environment_id)?;
    let mut guest = app
        .orchestrator
        .guest_command(&input.environment_id, false)
        .await?;
    let output = guest
        .arg(format!("test -d {} && command -v agy >/dev/null", sh(cwd)))
        .output()
        .await?;
    ensure!(
        output.status.success(),
        "{} must be an existing VM directory, and antigravity-cli must be in the VM's packages",
        cwd
    );
    let session = app.manager.store.create_acp_session(
        name,
        &input.environment_id,
        cwd,
        mode,
        input.skip_permissions,
        &input.mcp_servers,
    )?;
    app.manager
        .store
        .set_acp_presentation(&session.id, &input.environment_id, cwd)?;
    if let Err(error) = connect(app, &session.id).await {
        tracing::warn!(session = %session.id, "initial ACP connect failed: {error:#}");
    }
    app.manager.changed();
    app.manager.store.get(&session.id)
}

pub(crate) async fn connect(app: &App, id: &str) -> Result<()> {
    let (_, acp) = acp_session(&app.manager, id)?;
    let bridge = app.manager.matrix.get().map(|_| {
        crate::matrix::Bridge::start(app.manager.clone(), id.to_owned())
    }).transpose()?;
    let forward = bridge.as_ref().map(crate::matrix::Bridge::forward);
    let mut command = app
        .orchestrator
        .guest_command_with_forward(&acp.environment_id, false, forward.as_deref())
        .await?;
    let agy_cmd = if acp.skip_permissions {
        "exec agy acp --dangerously-skip-permissions"
    } else {
        "exec agy acp"
    };
    let agy_cmd = bridge.as_ref().map_or_else(|| agy_cmd.to_owned(), |bridge| bridge.launch(agy_cmd));
    command.arg(format!(
        "cd {} && exec bash -lc {}",
        sh(&acp.cwd),
        sh(&agy_cmd)
    ));
    connect_with_bridge(&app.manager, id, command, bridge).await
}

#[cfg(test)]
pub(crate) async fn connect_with_command(
    manager: &Arc<Manager>,
    id: &str,
    command: Command,
) -> Result<()> {
    connect_with_bridge(manager, id, command, None).await
}

async fn connect_with_bridge(
    manager: &Arc<Manager>,
    id: &str,
    command: Command,
    bridge: Option<crate::matrix::Bridge>,
) -> Result<()> {
    let _connecting = manager.acp.connecting.lock().await;
    let (session, acp) = acp_session(manager, id)?;
    ensure!(!session.archived, "Restore the session before reconnecting it");
    if manager.acp.live.lock().await.contains_key(id) {
        return Ok(());
    }
    manager.store.status(id, "connecting", None)?;
    manager.changed();

    let generation = uuid::Uuid::new_v4().to_string();
    let outcome = async {
        let (rpc, mut events) = AcpRpc::spawn(command)?;
        let init = rpc
            .call(
                "initialize",
                json!({
                    "protocolVersion": 1,
                    "clientCapabilities": {
                        "fs": { "readTextFile": false, "writeTextFile": false },
                        "terminal": false
                    },
                    "clientInfo": {
                        "name": "demodex",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }),
            )
            .await
            .context("ACP initialize failed")?;

        let mcp_servers = acp_mcp_servers_json(&acp.mcp_servers);
        let (acp_session_id, session_reply) = if let Some(existing) = acp.acp_session_id.as_deref() {
            let can_resume = init["agentCapabilities"]["sessionCapabilities"]["resume"].is_object()
                || init["agentCapabilities"]["session_capabilities"]["resume"].is_object();
            let params = json!({
                "sessionId": existing,
                "cwd": acp.cwd,
                "mcpServers": mcp_servers,
            });
            if can_resume {
                match rpc.call("session/resume", params.clone()).await {
                    Ok(reply) => (existing.to_owned(), reply),
                    Err(resume_error) => {
                        tracing::debug!(session = %id, "session/resume failed, falling back to session/load: {resume_error:#}");
                        let reply = rpc
                            .call("session/load", params)
                            .await
                            .with_context(|| format!("ACP resume/load failed (resume: {resume_error:#})"))?;
                        (existing.to_owned(), reply)
                    }
                }
            } else {
                let reply = rpc
                    .call("session/load", params)
                    .await
                    .context("ACP session/load failed")?;
                (existing.to_owned(), reply)
            }
        } else {
            let reply = rpc
                .call(
                    "session/new",
                    json!({
                        "cwd": acp.cwd,
                        "mcpServers": mcp_servers,
                    }),
                )
                .await
                .context("ACP session/new failed")?;
            let sid = reply["sessionId"]
                .as_str()
                .filter(|s| !s.is_empty())
                .context("ACP session/new did not return sessionId")?
                .to_owned();
            manager.store.acp_session_id(id, &sid)?;
            (sid, reply)
        };

        let (models, model_config_id, current_model) = parse_models(&session_reply);
        let (modes, mode_config_id, current_mode) = parse_modes(&session_reply);
        if let Some(model) = current_model.as_deref() {
            manager.store.acp_model(id, Some(model))?;
        }

        // Apply an initial requested mode if the session doesn't already have it.
        let effective_mode = if let Some(requested) = acp.mode.as_deref()
            && current_mode.as_deref() != Some(requested)
        {
            if let Some(config_id) = mode_config_id.as_deref() {
                let _ = rpc
                    .call(
                        "session/set_config_option",
                        json!({"sessionId": acp_session_id, "configId": config_id, "value": requested}),
                    )
                    .await;
            } else {
                let _ = rpc
                    .call(
                        "session/set_mode",
                        json!({"sessionId": acp_session_id, "modeId": requested}),
                    )
                    .await;
            }
            Some(requested.to_owned())
        } else {
            current_mode
        };
        if let Some(mode) = effective_mode.as_deref() {
            manager.store.acp_mode(id, Some(mode))?;
        }

        let live = Arc::new(LiveAcp {
            rpc,
            _matrix_bridge: bridge,
            generation: generation.clone(),
            acp_session_id,
            turn: Mutex::new(None),
            models: Mutex::new(models),
            modes: Mutex::new(modes),
            model_config_id: Mutex::new(model_config_id),
            mode_config_id: Mutex::new(mode_config_id),
        });

        manager.acp.live.lock().await.insert(id.into(), live.clone());
        manager.store.status(id, "idle", None)?;
        manager.changed();

        let event_manager = manager.clone();
        let event_id = id.to_string();
        tokio::spawn(async move {
            let mut failure = "Antigravity ACP disconnected".to_string();
            while let Some(item) = events.recv().await {
                match item {
                    Ok(message) => {
                        if let Err(error) = handle_incoming(&event_manager, &event_id, &live, message).await {
                            failure = error.to_string();
                            break;
                        }
                    }
                    Err(error) => {
                        failure = error.to_string();
                        break;
                    }
                }
            }
            let mut sessions = event_manager.acp.live.lock().await;
            let current = sessions
                .get(&event_id)
                .is_some_and(|s| s.generation == live.generation);
            if current {
                sessions.remove(&event_id);
            }
            let _ = event_manager.store.disconnected(&event_id, &live.generation);
            if current {
                let _ = event_manager
                    .store
                    .status(&event_id, "disconnected", Some(&failure));
            }
            drop(sessions);
            event_manager.changed();
        });
        Ok(())
    }
    .await;

    if let Err(error) = &outcome {
        if let Some(live) = manager.acp.live.lock().await.remove(id) {
            live.rpc.close();
        }
        let _ = manager
            .store
            .status(id, "disconnected", Some(&format!("{error:#}")));
        let _ = manager.store.disconnected(id, &generation);
        manager.changed();
    }
    outcome
}

fn parse_models(reply: &Value) -> (Value, Option<String>, Option<String>) {
    // 1. Standard ACP `models`: { currentModelId, availableModels: [{ modelId, name, description }] }
    if let Some(models) = reply.get("models").filter(|v| v.is_object()) {
        let current = models["currentModelId"].as_str().map(str::to_owned);
        let data: Vec<Value> = models["availableModels"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|m| {
                let id = m["modelId"].as_str()?;
                let name = m["name"].as_str().filter(|s| !s.is_empty()).unwrap_or(id);
                Some(json!({
                    "model": id,
                    "displayName": name,
                    "supportedReasoningEfforts": [],
                    "serviceTiers": [],
                }))
            })
            .collect();
        return (json!({"data": data}), None, current);
    }
    // 2. ACP `configOptions` with category == "model"
    if let Some(options) = reply["configOptions"].as_array() {
        for opt in options {
            if opt["category"].as_str() == Some("model") || opt["id"].as_str() == Some("model") {
                let config_id = opt["id"].as_str().map(str::to_owned);
                let current = opt["currentValue"].as_str().map(str::to_owned);
                let data = flatten_config_options(&opt["options"])
                    .into_iter()
                    .map(|(value, name)| {
                        json!({
                            "model": value,
                            "displayName": name,
                            "supportedReasoningEfforts": [],
                            "serviceTiers": [],
                        })
                    })
                    .collect::<Vec<_>>();
                return (json!({"data": data}), config_id, current);
            }
        }
    }
    (json!({"data": []}), None, None)
}

fn parse_modes(reply: &Value) -> (Value, Option<String>, Option<String>) {
    // 1. Standard ACP `modes`: { currentModeId, availableModes: [{ id, name, description }] }
    if let Some(modes) = reply.get("modes").filter(|v| v.is_object()) {
        let current = modes["currentModeId"].as_str().map(str::to_owned);
        let available: Vec<Value> = modes["availableModes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|m| {
                let id = m["id"].as_str()?;
                let name = m["name"].as_str().filter(|s| !s.is_empty()).unwrap_or(id);
                Some(json!({"id": id, "name": name, "description": m["description"]}))
            })
            .collect();
        return (
            json!({"current": current, "available": available}),
            None,
            current,
        );
    }
    // 2. ACP `configOptions` with category == "mode"
    if let Some(options) = reply["configOptions"].as_array() {
        for opt in options {
            if opt["category"].as_str() == Some("mode") || opt["id"].as_str() == Some("mode") {
                let config_id = opt["id"].as_str().map(str::to_owned);
                let current = opt["currentValue"].as_str().map(str::to_owned);
                let available = flatten_config_options(&opt["options"])
                    .into_iter()
                    .map(|(value, name)| json!({"id": value, "name": name}))
                    .collect::<Vec<_>>();
                return (
                    json!({"current": current, "available": available}),
                    config_id,
                    current,
                );
            }
        }
    }
    (json!({"current": null, "available": []}), None, None)
}

fn flatten_config_options(options: &Value) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let Some(list) = options.as_array() else {
        return out;
    };
    for entry in list {
        if let Some(value) = entry["value"].as_str() {
            let name = entry["name"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or(value);
            out.push((value.to_owned(), name.to_owned()));
        } else if let Some(group) = entry["options"].as_array() {
            for item in group {
                if let Some(value) = item["value"].as_str() {
                    let name = item["name"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .unwrap_or(value);
                    out.push((value.to_owned(), name.to_owned()));
                }
            }
        }
    }
    out
}

async fn handle_incoming(
    manager: &Arc<Manager>,
    id: &str,
    live: &Arc<LiveAcp>,
    message: Value,
) -> Result<()> {
    let method = message["method"].as_str().unwrap_or_default();
    if let Some(rpc_id) = message.get("id").filter(|v| !v.is_null()).cloned() {
        if method == "session/request_permission" {
            let sessions = manager.acp.live.lock().await;
            if !sessions.get(id).is_some_and(|current| Arc::ptr_eq(current, live)) {
                return Ok(());
            }
            manager.store.request(id, &live.generation, &message)?;
            manager.store.status(id, "waiting", None)?;
            manager.session_changed(id, true);
        } else {
            let _ = live
                .rpc
                .reply_error(rpc_id, -32601, &format!("unsupported client method: {method}"))
                .await;
        }
        return Ok(());
    }

    if method != "session/update" {
        return Ok(());
    }
    let update = &message["params"]["update"];
    let kind = update["sessionUpdate"].as_str().unwrap_or_default();
    match kind {
        "agent_message_chunk" => {
            if let Some(text) = update["content"]["text"].as_str().filter(|s| !s.is_empty()) {
                let mut turn_guard = live.turn.lock().await;
                let Some(turn) = turn_guard.as_mut() else {
                    return Ok(());
                };
                let item_id = turn
                    .agent_item_id
                    .get_or_insert_with(|| format!("acp-msg-{}", uuid::Uuid::new_v4()))
                    .clone();
                turn.agent_text.push_str(text);
                let turn_id = turn.id.clone();
                drop(turn_guard);
                manager.store.event(
                    id,
                    &json!({
                        "method": "item/agentMessage/delta",
                        "params": { "turnId": turn_id, "itemId": item_id, "delta": text }
                    }),
                )?;
                manager.session_changed(id, false);
            }
        }
        "agent_thought_chunk" => {
            if let Some(text) = update["content"]["text"].as_str().filter(|s| !s.is_empty()) {
                let mut turn_guard = live.turn.lock().await;
                let Some(turn) = turn_guard.as_mut() else {
                    return Ok(());
                };
                let item_id = turn
                    .thought_item_id
                    .get_or_insert_with(|| format!("acp-thought-{}", uuid::Uuid::new_v4()))
                    .clone();
                turn.thought_text.push_str(text);
                let turn_id = turn.id.clone();
                drop(turn_guard);
                manager.store.event(
                    id,
                    &json!({
                        "method": "item/reasoning/textDelta",
                        "params": { "turnId": turn_id, "itemId": item_id, "contentIndex": 0, "delta": text }
                    }),
                )?;
                manager.session_changed(id, false);
            }
        }
        "tool_call" | "tool_call_update" => {
            let tool_id = update["toolCallId"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or("acp-tool");
            let status = update["status"].as_str().unwrap_or("in_progress");
            let turn_id = live
                .turn
                .lock()
                .await
                .as_ref()
                .map(|t| t.id.clone())
                .unwrap_or_default();
            let completed = matches!(status, "completed" | "failed");
            let item = acp_tool_item(tool_id, update);
            let method_name = if completed {
                "item/completed"
            } else {
                "item/started"
            };
            manager.store.event(
                id,
                &json!({
                    "method": method_name,
                    "params": { "turnId": turn_id, "item": item }
                }),
            )?;
            manager.session_changed(id, false);
        }
        "plan" => {
            let turn_id = live
                .turn
                .lock()
                .await
                .as_ref()
                .map(|t| t.id.clone())
                .unwrap_or_else(|| "acp".into());
            let plan: Vec<Value> = update["entries"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|entry| {
                    json!({
                        "step": entry["content"].as_str().unwrap_or(""),
                        "status": entry["status"].as_str().unwrap_or("pending"),
                    })
                })
                .collect();
            manager.store.event(
                id,
                &json!({
                    "method": "turn/plan/updated",
                    "params": { "turnId": turn_id, "plan": plan }
                }),
            )?;
            manager.session_changed(id, false);
        }
        "current_mode_update" => {
            if let Some(mode) = update["currentModeId"].as_str() {
                live.modes.lock().await["current"] = json!(mode);
                manager.store.acp_mode(id, Some(mode))?;
                manager.session_changed(id, true);
            }
        }
        "config_option_update" => {
            let wrapper = json!({"configOptions": update["configOptions"]});
            let (models, model_cfg, current_model) = parse_models(&wrapper);
            if !models["data"].as_array().is_none_or(|a| a.is_empty()) {
                *live.models.lock().await = models;
                *live.model_config_id.lock().await = model_cfg;
            }
            if let Some(model) = current_model.as_deref() {
                manager.store.acp_model(id, Some(model))?;
            }
            let (modes, mode_cfg, current_mode) = parse_modes(&wrapper);
            if !modes["available"].as_array().is_none_or(|a| a.is_empty()) {
                *live.modes.lock().await = modes;
                *live.mode_config_id.lock().await = mode_cfg;
            }
            if let Some(mode) = current_mode.as_deref() {
                manager.store.acp_mode(id, Some(mode))?;
            }
            manager.session_changed(id, true);
        }
        _ => {}
    }
    Ok(())
}

fn acp_tool_item(tool_id: &str, update: &Value) -> Value {
    let title = update["title"].as_str().unwrap_or("Tool call");
    let kind = update["kind"].as_str().unwrap_or("other");
    let status = update["status"].as_str().unwrap_or("in_progress");
    let output = extract_tool_output(&update["content"], &update["rawOutput"]);
    match kind {
        "execute" => {
            let command = update["rawInput"]["command"]
                .as_str()
                .or_else(|| update["rawInput"]["CommandLine"].as_str())
                .unwrap_or(title);
            json!({
                "id": tool_id,
                "type": "commandExecution",
                "command": command,
                "aggregatedOutput": output,
                "status": status,
            })
        }
        "search" | "fetch" => json!({
            "id": tool_id,
            "type": "webSearch",
            "query": title,
            "status": status,
        }),
        "edit" | "delete" | "move" => json!({
            "id": tool_id,
            "type": "fileChange",
            "status": status,
            "changes": update["locations"].as_array().map(|locs| {
                locs.iter().map(|loc| json!({"path": loc["path"].as_str().unwrap_or(title), "kind": kind})).collect::<Vec<_>>()
            }).unwrap_or_else(|| vec![json!({"path": title, "kind": kind})]),
        }),
        _ => json!({
            "id": tool_id,
            "type": "mcpToolCall",
            "server": "antigravity",
            "tool": title,
            "arguments": update["rawInput"],
            "result": if output.is_empty() { Value::Null } else { json!({"content": [{"type": "text", "text": output}]}) },
            "status": status,
        }),
    }
}

fn extract_tool_output(content: &Value, raw_output: &Value) -> String {
    let mut parts = Vec::new();
    if let Some(items) = content.as_array() {
        for item in items {
            if let Some(text) = item["content"]["text"].as_str() {
                parts.push(text.to_owned());
            } else if let Some(text) = item["text"].as_str() {
                parts.push(text.to_owned());
            }
        }
    }
    if parts.is_empty() {
        if let Some(s) = raw_output.as_str() {
            return s.to_owned();
        } else if !raw_output.is_null() {
            return serde_json::to_string_pretty(raw_output).unwrap_or_default();
        }
    }
    parts.join("\n")
}

pub(crate) async fn prompt(manager: &Arc<Manager>, id: &str, text: &str) -> Result<Value> {
    let sessions = manager.acp.live.lock().await;
    let (session, _) = acp_session(manager, id)?;
    ensure!(!session.archived, "Restore the session before sending messages");
    ensure!(!text.trim().is_empty(), "Message cannot be empty");
    let live = sessions.get(id).cloned().context("ACP session is disconnected; reconnect first")?;
    let user_item_id = format!("acp-user-{}", uuid::Uuid::new_v4());
    // Starting a turn or steering the active one: agy accepts a second
    // `session/prompt` during a turn and incorporates it after its current step.
    let (turn_id, steered) = {
        let mut turn = live.turn.lock().await;
        let steered = turn.is_some();
        if steered {
            ensure!(
                !manager.store.pending(id)?.iter().any(|p| p.state == "pending"),
                "Answer the pending permission request before sending another message"
            );
        }
        let state = turn.get_or_insert_with(|| TurnState {
            id: uuid::Uuid::new_v4().to_string(),
            ..Default::default()
        });
        let tid = state.id.clone();
        let recorded = (|| -> Result<()> {
            if steered {
                state.flush_items(manager, id);
            }
            manager.store.event(
                id,
                &json!({
                    "method": if steered { "demodex/promptSteered" } else { "demodex/promptAccepted" },
                    "params": { "turnId": tid, "text": text }
                }),
            )?;
            manager.store.event(
                id,
                &json!({
                    "method": "item/completed",
                    "params": {
                        "turnId": tid,
                        "item": {
                            "id": user_item_id,
                            "type": "userMessage",
                            "content": [{ "type": "text", "text": text }]
                        }
                    }
                }),
            )?;
            Ok(())
        })();
        if let Err(error) = recorded {
            if !steered {
                *turn = None;
            }
            return Err(error);
        }
        state.outstanding += 1;
        (tid, steered)
    };

    drop(sessions);

    if !steered {
        manager.store.status(id, "working", None)?;
    }
    manager.session_changed(id, true);

    let bg_manager = manager.clone();
    let bg_id = id.to_string();
    let bg_live = live.clone();
    let bg_turn_id = turn_id.clone();
    let prompt_text = text.to_owned();
    tokio::spawn(async move {
        let reply = bg_live
            .rpc
            .call_unbounded(
                "session/prompt",
                json!({
                    "sessionId": bg_live.acp_session_id,
                    "prompt": [{ "type": "text", "text": prompt_text }]
                }),
            )
            .await;

        let sessions = bg_manager.acp.live.lock().await;
        let mut turn = bg_live.turn.lock().await;
        let last = match turn.as_mut().filter(|state| state.id == bg_turn_id) {
            Some(state) => {
                state.outstanding = state.outstanding.saturating_sub(1);
                state.outstanding == 0
            }
            None => true,
        };
        if !last {
            // A later prompt is still running in this turn; agy ended this
            // request early to take the steering message. Only failures matter.
            if let Err(error) = reply {
                let _ = bg_manager.store.event(
                    &bg_id,
                    &json!({
                        "method": "error",
                        "params": { "error": { "message": format!("Antigravity prompt failed: {error:#}") }, "willRetry": false }
                    }),
                );
                drop(turn);
                drop(sessions);
                bg_manager.session_changed(&bg_id, true);
            }
            return;
        }
        if let Some(mut state) = turn.take() {
            state.flush_items(&bg_manager, &bg_id);
        }

        match reply {
            Ok(result) => {
                let stop_reason = result["stopReason"].as_str().unwrap_or("end_turn");
                let status = if stop_reason == "cancelled" {
                    "interrupted"
                } else {
                    "completed"
                };
                let _ = bg_manager.store.event(
                    &bg_id,
                    &json!({
                        "method": "turn/completed",
                        "params": { "turn": { "id": bg_turn_id, "status": status } }
                    }),
                );
            }
            Err(error) => {
                let _ = bg_manager.store.event(
                    &bg_id,
                    &json!({
                        "method": "turn/completed",
                        "params": {
                            "turn": {
                                "id": bg_turn_id,
                                "status": "failed",
                                "error": { "message": format!("{error:#}") }
                            }
                        }
                    }),
                );
            }
        }

        let still_current = sessions
            .get(&bg_id)
            .is_some_and(|s| s.generation == bg_live.generation);
        if still_current {
            let _ = bg_manager.store.status(&bg_id, "idle", None);
        }
        drop(turn);
        drop(sessions);
        bg_manager.session_changed(&bg_id, true);
    });

    Ok(json!({ "ok": true, "turnId": turn_id }))
}

pub(crate) async fn interrupt(manager: &Arc<Manager>, id: &str) -> Result<Value> {
    interrupt_with_grace(manager, id, Duration::from_secs(15)).await
}

async fn interrupt_with_grace(
    manager: &Arc<Manager>,
    id: &str,
    grace: Duration,
) -> Result<Value> {
    let live = manager.acp.live(id).await?;
    let turn = live.turn.lock().await;
    let Some(turn_id) = turn.as_ref().map(|turn| turn.id.clone()) else {
        return Ok(json!({ "ok": true }));
    };
    live.rpc
        .notify("session/cancel", json!({ "sessionId": live.acp_session_id }))
        .await?;
    drop(turn);

    let manager = manager.clone();
    let id = id.to_owned();
    tokio::spawn(async move {
        tokio::time::sleep(grace).await;
        let mut sessions = manager.acp.live.lock().await;
        if !sessions.get(&id).is_some_and(|current| Arc::ptr_eq(current, &live)) {
            return;
        }
        let turn = live.turn.lock().await;
        if turn.as_ref().is_none_or(|turn| turn.id != turn_id) {
            return;
        }
        sessions.remove(&id);
        live.rpc.close();
        let _ = manager.store.disconnected(&id, &live.generation);
        let _ = manager.store.status(
            &id,
            "disconnected",
            Some("Antigravity did not finish the turn after Interrupt. Reconnect to resume; the previous turn's outcome is unknown."),
        );
        manager.session_changed(&id, true);
    });
    Ok(json!({ "ok": true }))
}

pub(crate) async fn answer(
    manager: &Arc<Manager>,
    id: &str,
    key: &str,
    result: Value,
) -> Result<Value> {
    let live = manager.acp.live(id).await?;
    let rpc_id = manager.store.claim(id, key, &live.generation)?;
    if let Err(error) = live.rpc.reply(rpc_id, result).await {
        manager.session_changed(id, true);
        return Err(error.context("permission response delivery is uncertain; refusing to replay"));
    }
    let sessions = manager.acp.live.lock().await;
    if !sessions.get(id).is_some_and(|current| Arc::ptr_eq(current, &live)) {
        bail!("ACP connection changed before the permission response could be recorded");
    }
    manager.store.request_state(key, "resolved")?;
    let still_pending = manager
        .store
        .pending(id)?
        .iter()
        .any(|p| p.state == "pending");
    if !still_pending {
        let status = if live.turn.lock().await.is_some() {
            "working"
        } else {
            "idle"
        };
        manager.store.status(id, status, None)?;
    }
    manager.session_changed(id, true);
    Ok(json!({ "ok": true }))
}

pub(crate) async fn models(manager: &Arc<Manager>, id: &str) -> Result<Value> {
    let live = manager.acp.live(id).await?;
    let models = live.models.lock().await.clone();
    Ok(models)
}

pub(crate) async fn set_model(
    manager: &Arc<Manager>,
    id: &str,
    input: ModelChoice,
) -> Result<Value> {
    let live = manager.acp.live(id).await?;
    ensure!(
        live.turn.lock().await.is_none(),
        "Wait until the current turn finishes before changing the model"
    );
    let model_id = input.model.trim();
    ensure!(!model_id.is_empty(), "Model ID is required");
    if let Some(config_id) = live.model_config_id.lock().await.clone() {
        live.rpc
            .call(
                "session/set_config_option",
                json!({
                    "sessionId": live.acp_session_id,
                    "configId": config_id,
                    "value": model_id,
                }),
            )
            .await?;
    } else {
        live.rpc
            .call(
                "session/set_model",
                json!({
                    "sessionId": live.acp_session_id,
                    "modelId": model_id,
                }),
            )
            .await?;
    }
    manager.store.acp_model(id, Some(model_id))?;
    manager.session_changed(id, true);
    Ok(json!({ "ok": true, "model": model_id }))
}

pub(crate) async fn set_mode(manager: &Arc<Manager>, id: &str, mode: &str) -> Result<Value> {
    let live = manager.acp.live(id).await?;
    let mode = mode.trim();
    ensure!(
        !mode.is_empty() && mode.len() <= 64 && !mode.chars().any(char::is_control),
        "Invalid ACP mode"
    );
    if let Some(config_id) = live.mode_config_id.lock().await.clone() {
        live.rpc
            .call(
                "session/set_config_option",
                json!({
                    "sessionId": live.acp_session_id,
                    "configId": config_id,
                    "value": mode,
                }),
            )
            .await?;
    } else {
        live.rpc
            .call(
                "session/set_mode",
                json!({
                    "sessionId": live.acp_session_id,
                    "modeId": mode,
                }),
            )
            .await?;
    }
    live.modes.lock().await["current"] = json!(mode);
    manager.store.acp_mode(id, Some(mode))?;
    manager.session_changed(id, true);
    Ok(json!({ "ok": true, "mode": mode }))
}

/// Toggle `--dangerously-skip-permissions` on an idle ACP session.
/// If currently connected, restarts `agy acp` and resumes the saved ACP session.
pub(crate) async fn set_skip_permissions(
    app: &App,
    id: &str,
    skip_permissions: bool,
) -> Result<Value> {
    let was_connected = {
        let _connecting = app.manager.acp.connecting.lock().await;
        let (session, acp) = acp_session(&app.manager, id)?;
        ensure!(!session.archived, "Restore the session before changing permission settings");
        ensure!(
            !app.manager
                .store
                .pending(id)?
                .iter()
                .any(|p| matches!(p.state.as_str(), "pending" | "responding" | "delivered")),
            "Resolve pending decisions before changing permission settings"
        );
        if let Some(live) = app.manager.acp.live.lock().await.get(id).cloned() {
            ensure!(
                live.turn.lock().await.is_none(),
                "Wait until the current turn finishes before changing permission settings"
            );
        }
        if acp.skip_permissions == skip_permissions {
            return Ok(json!({ "ok": true, "skip_permissions": skip_permissions }));
        }
        app.manager.store.acp_skip_permissions(id, skip_permissions)?;
        let old = app.manager.acp.live.lock().await.remove(id);
        if let Some(live) = old {
            live.rpc.close();
            app.manager.store.disconnected(id, &live.generation)?;
            app.manager.store.status(id, "disconnected", None)?;
            true
        } else {
            false
        }
    };
    if was_connected {
        connect(app, id).await?;
    } else {
        app.manager.session_changed(id, true);
    }
    Ok(json!({ "ok": true, "skip_permissions": skip_permissions }))
}

pub(crate) async fn archive(manager: &Arc<Manager>, id: &str, archived: bool) -> Result<Value> {
    let _connecting = manager.acp.connecting.lock().await;
    let (session, _) = acp_session(manager, id)?;
    if archived {
        ensure!(
            matches!(session.status.as_str(), "idle" | "connected" | "disconnected"),
            "Stop the session before archiving it"
        );
        ensure!(
            !manager
                .store
                .pending(id)?
                .iter()
                .any(|p| matches!(p.state.as_str(), "pending" | "responding" | "delivered")),
            "Resolve pending decisions before archiving the session"
        );
        let mut sessions = manager.acp.live.lock().await;
        if let Some(live) = sessions.get(id) {
            ensure!(
                live.turn.lock().await.is_none(),
                "Stop the session before archiving it"
            );
        }
        if let Some(live) = sessions.remove(id) {
            live.rpc.close();
            manager.store.disconnected(id, &live.generation)?;
        }
        manager.store.status(id, "disconnected", None)?;
        manager.store.archive(id, true)?;
    } else {
        manager.store.archive(id, false)?;
    }
    manager.changed();
    Ok(json!({ "archived": archived }))
}

pub(crate) async fn detail(manager: &Arc<Manager>, id: &str) -> Result<SessionDetail> {
    let (session, acp) = acp_session(manager, id)?;
    let live = manager.acp.live.lock().await.get(id).cloned();
    let (connected, modes) = match live {
        Some(live) => (true, live.modes.lock().await.clone()),
        None => (false, json!({ "current": acp.mode, "available": [] })),
    };
    let controls = json!({
        "connected": connected,
        "acp": {
            "mode": acp.mode,
            "modes": modes,
            "model": acp.model,
            "skip_permissions": acp.skip_permissions,
            "mcp_servers": acp.mcp_servers,
        },
        "settings": {
            "effective": {
                "model": acp.model.clone().unwrap_or_default(),
                "effort": "",
                "serviceTier": "",
            }
        }
    });
    Ok(SessionDetail {
        session,
        pending: manager.store.pending(id)?,
        queued: Value::Null,
        queue_error: Value::Null,
        controls,
        background: Value::Null,
        target_selection: None,
        targets_pending: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;
    use std::path::Path;

    const MOCK_ACP_SERVER: &str = r#"
import json, sys

session_id = "acp-test-session-1"
mode = "default"
model = "gemini-2.5-pro"
held = None

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    method = msg.get("method")
    mid = msg.get("id")
    params = msg.get("params", {})
    if method == "initialize":
        send({
            "jsonrpc": "2.0",
            "id": mid,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {
                    "loadSession": True,
                    "sessionCapabilities": {"resume": {}, "load": {}},
                },
                "agentInfo": {"name": "Mock ACP", "version": "0.1.0"},
            },
        })
    elif method == "session/new":
        send({
            "jsonrpc": "2.0",
            "id": mid,
            "result": {
                "sessionId": session_id,
                "models": {
                    "currentModelId": model,
                    "availableModels": [
                        {"modelId": "gemini-2.5-pro", "name": "Gemini 2.5 Pro"},
                        {"modelId": "gemini-2.5-flash", "name": "Gemini 2.5 Flash"},
                    ],
                },
                "modes": {
                    "currentModeId": mode,
                    "availableModes": [
                        {"id": "default", "name": "Default"},
                        {"id": "plan", "name": "Plan"},
                    ],
                },
            },
        })
    elif method == "session/resume":
        send({"jsonrpc": "2.0", "id": mid, "error": {"code": -32601, "message": "Use session/load"}})
    elif method == "session/load":
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {"sessionId": session_id, "update": {
                "sessionUpdate": "agent_message_chunk",
                "content": {"type": "text", "text": "Already-saved history"},
            }},
        })
        send({
            "jsonrpc": "2.0",
            "id": mid,
            "result": {
                "models": {
                    "currentModelId": model,
                    "availableModels": [{"modelId": model, "name": model}],
                },
                "modes": {
                    "currentModeId": mode,
                    "availableModes": [{"id": "default", "name": "Default"}, {"id": "plan", "name": "Plan"}],
                },
            },
        })
    elif method == "session/set_mode":
        mode = params["modeId"]
        send({"jsonrpc": "2.0", "id": mid, "result": {}})
    elif method == "session/set_model":
        model = params["modelId"]
        send({"jsonrpc": "2.0", "id": mid, "result": {}})
    elif method == "session/prompt":
        text = params["prompt"][0]["text"]
        if held is not None:
            # Like agy: a prompt during a turn ends the earlier request early.
            send({"jsonrpc": "2.0", "id": held, "result": {"stopReason": "end_turn"}})
            held = None
        if text == "stalled-prompt":
            continue
        if text == "slow-prompt":
            send({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {"sessionId": session_id, "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": "First part"},
                }},
            })
            held = mid
            continue
        if "need-permission" in text:
            send({
                "jsonrpc": "2.0",
                "id": 99,
                "method": "session/request_permission",
                "params": {
                    "sessionId": session_id,
                    "toolCall": {"toolCallId": "tc-1", "title": "Run tests", "kind": "execute"},
                    "options": [
                        {"optionId": "allow-once", "name": "Allow once", "kind": "allow_once"},
                        {"optionId": "reject-once", "name": "Reject", "kind": "reject_once"},
                    ],
                },
            })
            # Wait for permission response on stdin
            reply_line = sys.stdin.readline()
            reply = json.loads(reply_line)
            outcome = reply["result"]["outcome"].get("optionId", "cancelled")
            send({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": session_id,
                    "update": {
                        "sessionUpdate": "agent_message_chunk",
                        "content": {"type": "text", "text": f"Permission: {outcome}"},
                    },
                },
            })
            send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
        else:
            send({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": session_id,
                    "update": {
                        "sessionUpdate": "agent_thought_chunk",
                        "content": {"type": "text", "text": "Thinking..."},
                    },
                },
            })
            send({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": session_id,
                    "update": {
                        "sessionUpdate": "agent_message_chunk",
                        "content": {"type": "text", "text": f"Echo: {text}"},
                    },
                },
            })
            send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
"#;

    fn mock_command() -> Command {
        let mut cmd = Command::new("python3");
        cmd.arg("-u").arg("-c").arg(MOCK_ACP_SERVER);
        cmd
    }

    #[tokio::test]
    async fn acp_lifecycle_streams_transcript_permissions_and_resume() -> Result<()> {
        let manager = Manager::new(Store::open(Path::new(":memory:"))?);
        let session = manager.store.create_acp_session(
            "ACP Test",
            "vm-1",
            "/workspace",
            Some("plan"),
            false,
            &[AcpMcpServer {
                name: "matrix".into(),
                transport: "stdio".into(),
                target: "matrix-mcp".into(),
                args: vec!["--room".into(), "spec".into()],
            }],
        )?;
        connect_with_command(&manager, &session.id, mock_command()).await?;

        let updated = manager.store.get(&session.id)?;
        assert_eq!(updated.status, "idle");
        let acp = updated.acp.expect("acp metadata");
        assert_eq!(acp.acp_session_id.as_deref(), Some("acp-test-session-1"));
        assert_eq!(acp.mode.as_deref(), Some("plan"));
        assert_eq!(acp.model.as_deref(), Some("gemini-2.5-pro"));

        // Send a prompt and wait for turn completion.
        prompt(&manager, &session.id, "hello world").await?;
        for _ in 0..50 {
            if manager.store.get(&session.id)?.status == "idle" {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(manager.store.get(&session.id)?.status, "idle");
        let snap = manager.store.conversation(&session.id)?;
        assert!(snap.items.iter().any(|i| i["type"] == "userMessage"));
        assert!(snap.items.iter().any(|i| i["type"] == "reasoning" && i["content"][0] == "Thinking..."));
        assert!(snap.items.iter().any(|i| i["type"] == "agentMessage" && i["text"] == "Echo: hello world"));

        // Steering: a second prompt during the turn joins it; agy's early
        // end_turn for the first request must not finish the turn.
        let started = prompt(&manager, &session.id, "slow-prompt").await?;
        tokio::time::timeout(Duration::from_secs(2), async {
            while !manager.store.conversation(&session.id)?.items.iter().any(|i| i["text"] == "First part") {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Ok::<_, anyhow::Error>(())
        }).await??;
        assert_eq!(manager.store.get(&session.id)?.status, "working");
        let steer = prompt(&manager, &session.id, "steer-now").await?;
        tokio::time::timeout(Duration::from_secs(2), async {
            while manager.store.get(&session.id)?.status != "idle" {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Ok::<_, anyhow::Error>(())
        }).await??;
        let snap = manager.store.conversation(&session.id)?;
        let position = |pred: &dyn Fn(&Value) -> bool| snap.items.iter().position(pred).expect("item");
        let first = position(&|i| i["type"] == "agentMessage" && i["text"] == "First part");
        let steered = position(&|i| i["type"] == "userMessage" && i["content"][0]["text"] == "steer-now");
        let after = position(&|i| i["type"] == "agentMessage" && i["text"] == "Echo: steer-now");
        assert!(first < steered && steered < after, "{:?}", snap.items);
        assert_eq!(started["turnId"], steer["turnId"]);
        assert!(!snap.items.iter().any(|i| matches!(i["type"].as_str(), Some("demodexTurnEnd" | "demodexError"))));

        // Model and mode switching
        let catalog = models(&manager, &session.id).await?;
        assert_eq!(catalog["data"].as_array().unwrap().len(), 2);
        set_model(
            &manager,
            &session.id,
            ModelChoice {
                model: "gemini-2.5-flash".into(),
                effort: String::new(),
                service_tier: None,
            },
        )
        .await?;
        assert_eq!(
            manager.store.get(&session.id)?.acp.unwrap().model.as_deref(),
            Some("gemini-2.5-flash")
        );
        set_mode(&manager, &session.id, "default").await?;
        assert_eq!(
            manager.store.get(&session.id)?.acp.unwrap().mode.as_deref(),
            Some("default")
        );

        // Permission round-trip
        prompt(&manager, &session.id, "need-permission").await?;
        let mut pending_key = None;
        for _ in 0..50 {
            let pending = manager.store.pending(&session.id)?;
            if let Some(p) = pending.into_iter().find(|p| p.state == "pending") {
                pending_key = Some(p.key);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let key = pending_key.expect("pending permission request");
        assert_eq!(manager.store.get(&session.id)?.status, "waiting");
        answer(
            &manager,
            &session.id,
            &key,
            json!({"outcome": {"outcome": "selected", "optionId": "allow-once"}}),
        )
        .await?;
        for _ in 0..50 {
            if manager.store.get(&session.id)?.status == "idle" {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let snap = manager.store.conversation(&session.id)?;
        assert!(snap.items.iter().any(|i| i["type"] == "agentMessage" && i["text"] == "Permission: allow-once"));

        // Archive disconnects cleanly; reconnect falls back from resume to load.
        archive(&manager, &session.id, true).await?;
        assert!(manager.store.get(&session.id)?.archived);
        archive(&manager, &session.id, false).await?;
        connect_with_command(&manager, &session.id, mock_command()).await?;
        assert_eq!(manager.store.get(&session.id)?.status, "idle");

        prompt(&manager, &session.id, "stalled-prompt").await?;
        // A prompt reserves its turn before persisting the working status.
        manager.store.status(&session.id, "idle", None)?;
        assert!(archive(&manager, &session.id, true).await.is_err());
        assert!(manager.acp.live(&session.id).await.is_ok());
        manager.store.status(&session.id, "working", None)?;
        let snap = manager.store.conversation(&session.id)?;
        assert!(!snap.items.iter().any(|item| item["text"] == "Already-saved history"));
        interrupt_with_grace(&manager, &session.id, Duration::from_millis(20)).await?;
        tokio::time::timeout(Duration::from_secs(2), async {
            while manager.store.get(&session.id)?.status != "disconnected" {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Ok::<_, anyhow::Error>(())
        }).await??;
        assert!(manager.acp.live(&session.id).await.is_err());
        assert!(manager.store.get(&session.id)?.error.unwrap().contains("outcome is unknown"));
        connect_with_command(&manager, &session.id, mock_command()).await?;
        assert_eq!(manager.store.get(&session.id)?.status, "idle");

        manager.acp.shutdown().await;
        Ok(())
    }
}
