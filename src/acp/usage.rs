//! Activity-driven Antigravity subscription usage via the unmodified CLI's
//! `agy usage --json` inside the running VM (Antigravity CLI v1.5.22 or later).
//!
//! Never scrapes OAuth tokens or calls Google APIs directly, never sends an LLM
//! turn, and never polls while all Antigravity sessions remain idle: refreshes
//! at most every 5 minutes while any Antigravity session is active, plus once
//! when the last active session transitions back to idle.
use crate::App;
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::Mutex;

const ACTIVE_POLL_INTERVAL: Duration = Duration::from_secs(300);
const IDLE_TRANSITION_DEBOUNCE: Duration = Duration::from_secs(5);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
const VM_START_TIMEOUT: Duration = Duration::from_secs(600);
const MAX_OUTPUT_BYTES: usize = 256 * 1024;

#[derive(Default)]
struct State {
    was_active: bool,
    last_vm: Option<String>,
    last_checked: Option<Instant>,
    snapshot: Value,
}

#[derive(Default)]
pub(crate) struct UsageTracker {
    state: Mutex<State>,
    worker: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

impl UsageTracker {
    pub(crate) async fn snapshot(&self) -> Value {
        self.state.lock().await.snapshot.clone()
    }

    pub(crate) async fn shutdown(&self) {
        if let Some(task) = self.worker.lock().await.take() {
            task.abort();
            let _ = task.await;
        }
    }

    pub(crate) async fn refresh(self: &Arc<Self>, app: &App, id: &str) -> Result<()> {
        let mut worker = self.worker.lock().await;
        ensure!(
            worker.as_ref().is_none_or(|task| task.is_finished()),
            "An Antigravity quota refresh is already running"
        );
        let vm = app.manager.store.environment(id)?;
        ensure!(
            vm.config
                .packages
                .iter()
                .any(|package| package == "antigravity-cli"),
            "The VM does not have Antigravity CLI configured"
        );
        if !matches!(
            vm.status.as_str(),
            "running" | "starting" | "building packages" | "booting" | "provisioning"
        ) {
            app.orchestrator.start(id).await?;
        }
        *worker = Some(
            self.spawn_refresh(app, id.to_owned(), vm.status != "running")
                .await,
        );
        Ok(())
    }

    pub(crate) async fn poll(self: &Arc<Self>, app: &App) -> Result<()> {
        let mut worker = self.worker.lock().await;
        let sessions = app.manager.store.list()?;
        let mut active_vm: Option<String> = None;
        let mut fallback_vm: Option<String> = None;

        for session in sessions.iter().filter(|s| !s.archived) {
            if let Some(acp) = &session.acp {
                if matches!(session.status.as_str(), "working" | "waiting") {
                    active_vm = Some(acp.environment_id.clone());
                    break;
                }
                if fallback_vm.is_none() && session.status != "disconnected" {
                    fallback_vm = Some(acp.environment_id.clone());
                }
            } else if let Some(terminal) = &session.terminal {
                if terminal.state == "running" && terminal.activity.as_deref() == Some("working") {
                    active_vm = Some(terminal.environment_id.clone());
                    break;
                }
                if fallback_vm.is_none() && terminal.state == "running" {
                    fallback_vm = Some(terminal.environment_id.clone());
                }
            }
        }

        let any_active = active_vm.is_some();
        let target_vm = {
            let mut state = self.state.lock().await;
            let went_idle = state.was_active && !any_active;
            state.was_active = any_active;
            if let Some(vm) = &active_vm {
                state.last_vm = Some(vm.clone());
            } else if let Some(vm) = &fallback_vm
                && state.last_vm.is_none()
            {
                state.last_vm = Some(vm.clone());
            }

            if worker.as_ref().is_some_and(|task| !task.is_finished()) {
                return Ok(());
            }
            let should_fetch = if any_active {
                state
                    .last_checked
                    .is_none_or(|at| at.elapsed() >= ACTIVE_POLL_INTERVAL)
            } else if went_idle {
                state
                    .last_checked
                    .is_none_or(|at| at.elapsed() >= IDLE_TRANSITION_DEBOUNCE)
            } else {
                false
            };

            if !should_fetch {
                return Ok(());
            }
            let Some(vm) = active_vm.or(fallback_vm).or_else(|| state.last_vm.clone()) else {
                return Ok(());
            };
            vm
        };

        *worker = Some(self.spawn_refresh(app, target_vm, false).await);
        Ok(())
    }

    async fn spawn_refresh(
        self: &Arc<Self>,
        app: &App,
        target_vm: String,
        wait_for_vm: bool,
    ) -> tokio::task::JoinHandle<()> {
        self.state.lock().await.snapshot["refreshing"] = json!(true);
        let _ = app.manager.notices.send(demodex_protocol::Notice::Runtime);
        let tracker = self.clone();
        let app = app.clone();
        tokio::spawn(async move {
            let result = async {
                if wait_for_vm {
                    tokio::time::timeout(VM_START_TIMEOUT, wait_for_running_vm(&app, &target_vm))
                        .await
                        .context("Timed out waiting for the Antigravity VM to start")??;
                }
                fetch_from_vm(&app, &target_vm).await
            }
            .await;
            let mut snapshot = match result {
                Ok(snapshot) => snapshot,
                Err(error) => {
                    tracing::debug!(vm = %target_vm, "Antigravity usage refresh failed: {error:#}");
                    json!({
                        "available": true,
                        "windows": [],
                        "checked_at": now_unix(),
                        "error": format!("Antigravity usage unavailable: {error:#}"),
                    })
                }
            };
            snapshot["environment_id"] = json!(target_vm);
            {
                let mut state = tracker.state.lock().await;
                state.last_checked = Some(Instant::now());
                state.snapshot = snapshot;
            }
            let notice = if wait_for_vm {
                demodex_protocol::Notice::Changed
            } else {
                demodex_protocol::Notice::Runtime
            };
            let _ = app.manager.notices.send(notice);
        })
    }
}

async fn wait_for_running_vm(app: &App, id: &str) -> Result<()> {
    loop {
        let vm = app.manager.store.environment(id)?;
        match vm.status.as_str() {
            "running" => return Ok(()),
            "starting" | "building packages" | "booting" | "provisioning" => {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            status => bail!(
                "VM is {status}: {}",
                vm.error.as_deref().unwrap_or("startup did not complete")
            ),
        }
    }
}

async fn fetch_from_vm(app: &App, environment_id: &str) -> Result<Value> {
    let mut command = app
        .orchestrator
        .guest_command(environment_id, false)
        .await?;
    let output = tokio::time::timeout(
        COMMAND_TIMEOUT,
        command
            .arg("bash -lc 'agy usage --json'")
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .context("agy usage timed out")??;
    ensure!(
        output.stdout.len() <= MAX_OUTPUT_BYTES,
        "agy usage output exceeded size limit"
    );
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr.trim();
        if detail.is_empty() {
            bail!("agy exited with {}", output.status);
        }
        bail!("{}", detail.chars().take(200).collect::<String>());
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_usage_output(&stdout)
}

pub(crate) fn parse_usage_output(stdout: &str) -> Result<Value> {
    let trimmed = stdout.trim();
    ensure!(!trimmed.is_empty(), "empty agy usage output");
    let raw: Value = serde_json::from_str(trimmed).or_else(|_| {
        // If stdout has additional lines, try the last valid JSON line.
        trimmed
            .lines()
            .rev()
            .find_map(|line| serde_json::from_str::<Value>(line.trim()).ok())
            .context("agy usage did not return JSON")
    })?;

    // Unwrap common CLI JSON envelopes if present.
    let payload = unwrap_payload(raw.pointer("/command/data").unwrap_or(&raw));
    let mut windows = Vec::new();
    collect_buckets(&payload, None, &mut windows);

    let response = if windows.is_empty() {
        payload
            .as_str()
            .or_else(|| raw["response"].as_str())
            .or_else(|| raw["result"].as_str())
            .or_else(|| raw["text"].as_str())
            .filter(|s| !s.trim().is_empty())
    } else {
        None
    };
    if let Some(response) = response {
        windows.extend(response.lines().filter_map(parse_text_row));
    }
    let summary = response
        .filter(|_| windows.is_empty())
        .map(|response| response.trim().chars().take(1000).collect::<String>());

    Ok(json!({
        "available": true,
        "summary": summary,
        "windows": windows,
        "checked_at": now_unix(),
    }))
}

fn parse_text_row(line: &str) -> Option<Value> {
    let [group, limit, remaining, reset]: [&str; 4] = line
        .split('\t')
        .map(str::trim)
        .collect::<Vec<_>>()
        .try_into()
        .ok()?;
    let window = match limit {
        "Weekly Limit Remaining" => "weekly",
        "Five Hour Limit Remaining" => "5h",
        _ => return None,
    };
    let remaining = remaining.strip_suffix('%')?.parse::<f64>().ok()?;
    if !(0.0..=100.0).contains(&remaining) {
        return None;
    }
    extract_bucket(
        &json!({"window":window,"remaining_percent":remaining,"reset_time":reset}),
        Some(group),
    )
}

fn unwrap_payload(value: &Value) -> Value {
    for key in ["usage", "quota", "data", "result", "response", "output"] {
        if let Some(inner) = value.get(key) {
            if let Some(text) = inner.as_str()
                && let Ok(parsed) = serde_json::from_str::<Value>(text.trim())
            {
                return parsed;
            }
            if inner.is_object() || inner.is_array() {
                return inner.clone();
            }
        }
    }
    value.clone()
}

fn collect_buckets(value: &Value, fallback_name: Option<&str>, out: &mut Vec<Value>) {
    match value {
        Value::Array(items) => {
            for item in items {
                collect_buckets(item, fallback_name, out);
            }
        }
        Value::Object(map) => {
            if let Some(bucket) = extract_bucket(value, fallback_name) {
                out.push(bucket);
                return;
            }
            let group = map
                .get("buckets")
                .and_then(|_| value["name"].as_str())
                .or(fallback_name);
            for key in ["buckets", "groups", "windows", "quotas", "models", "limits"] {
                if let Some(child) = map.get(key) {
                    collect_buckets(child, group, out);
                }
            }
            if out.is_empty() {
                for (k, v) in map {
                    if v.is_object() || v.is_array() {
                        collect_buckets(v, Some(k.as_str()), out);
                    }
                }
            }
        }
        _ => {}
    }
}

fn extract_bucket(obj: &Value, fallback_name: Option<&str>) -> Option<Value> {
    let remaining_fraction = obj["remaining_fraction"]
        .as_f64()
        .or_else(|| obj["remainingFraction"].as_f64())
        .filter(|n| n.is_finite() && (0.0..=1.0).contains(n));
    let used_percent = remaining_fraction
        .map(|rem| ((1.0 - rem) * 100.0).clamp(0.0, 100.0))
        .or_else(|| {
            obj["used_percent"]
                .as_f64()
                .or_else(|| obj["usedPercent"].as_f64())
                .or_else(|| obj["utilization"].as_f64())
                .filter(|n| n.is_finite() && (0.0..=100.0).contains(n))
        })
        .or_else(|| {
            obj["remaining_percent"]
                .as_f64()
                .or_else(|| obj["remainingPercent"].as_f64())
                .filter(|n| n.is_finite() && (0.0..=100.0).contains(n))
                .map(|rem| (100.0 - rem).clamp(0.0, 100.0))
        });

    let resets_at = obj["reset_time"]
        .as_str()
        .or_else(|| obj["resetTime"].as_str())
        .or_else(|| obj["resets_at"].as_str())
        .or_else(|| obj["resetsAt"].as_str())
        .filter(|s| !s.is_empty() && s.len() <= 64)
        .map(str::to_owned);

    if used_percent.is_none() && resets_at.is_none() {
        return None;
    }

    let window_label = obj["window"]
        .as_str()
        .or_else(|| obj["period"].as_str())
        .unwrap_or("");
    let duration_minutes = obj["duration_minutes"]
        .as_i64()
        .or_else(|| obj["durationMinutes"].as_i64())
        .or_else(|| match window_label.to_lowercase().as_str() {
            "5h" | "5 hours" | "five_hour" | "five-hour" => Some(300),
            "weekly" | "7d" | "7 days" | "seven_day" | "seven-day" => Some(10080),
            _ => None,
        });

    let name = fallback_name
        .or_else(|| obj["name"].as_str())
        .or_else(|| obj["group"].as_str())
        .or_else(|| obj["label"].as_str())
        .or_else(|| obj["model_group"].as_str())
        .or_else(|| obj["modelGroup"].as_str())
        .or_else(|| obj["id"].as_str())
        .unwrap_or("Antigravity");

    Some(json!({
        "name": name,
        "window": if window_label.is_empty() { Value::Null } else { json!(window_label) },
        "duration_minutes": duration_minutes,
        "used_percent": used_percent,
        "resets_at": resets_at,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_grouped_command_data_over_rounded_text_and_token_usage() {
        let output = json!({
            "status": "SUCCESS",
            "response": "Gemini Models\tWeekly Limit Remaining\t43%\t2026-12-13T16:54:59Z",
            "usage": {"total_tokens": 0},
            "command": {"name": "usage", "data": {"groups": [
                {"name": "Gemini Models", "buckets": [
                    {"name": "Weekly Limit Remaining", "window": "weekly",
                     "remaining_fraction": 0.4325, "reset_time": "2026-12-13T16:54:59Z"},
                    {"name": "Five Hour Limit Remaining", "window": "5h",
                     "remaining_fraction": 1.0, "reset_time": "2026-12-11T00:06:17Z"}
                ]},
                {"name": "Claude and GPT models", "buckets": [
                    {"name": "Weekly Limit Remaining", "window": "weekly",
                     "remaining_fraction": 0.5}
                ]}
            ]}}
        });
        let parsed = parse_usage_output(&output.to_string()).unwrap();
        let windows = parsed["windows"].as_array().unwrap();
        assert_eq!(windows.len(), 3);
        assert_eq!(windows[0]["name"], "Gemini Models");
        assert_eq!(windows[0]["duration_minutes"], 10080);
        assert!((windows[0]["used_percent"].as_f64().unwrap() - 56.75).abs() < 1e-6);
        assert_eq!(windows[0]["resets_at"], "2026-12-13T16:54:59Z");
        assert_eq!(windows[1]["duration_minutes"], 300);
        assert_eq!(windows[2]["name"], "Claude and GPT models");
        assert!(parsed["summary"].is_null());
    }

    #[test]
    fn parses_tab_separated_quota_when_command_data_is_missing() {
        let output = json!({
            "response": "Gemini Models\tWeekly Limit Remaining\t43%\t2026-12-13T16:54:59Z\n\
                         Gemini Models\tFive Hour Limit Remaining\t100%\t2026-12-11T00:06:17Z\n\
                         Claude and GPT models\tWeekly Limit Remaining\t50%\t2026-12-14T23:40:03Z\n\
                         Claude and GPT models\tFive Hour Limit Remaining\t100%\t1970-01-01T00:00:00Z",
            "usage": {"total_tokens": 0}
        });
        let parsed = parse_usage_output(&output.to_string()).unwrap();
        let windows = parsed["windows"].as_array().unwrap();
        assert_eq!(windows.len(), 4);
        assert_eq!(windows[0]["used_percent"], 57.0);
        assert_eq!(windows[1]["used_percent"], 0.0);
        assert_eq!(windows[2]["used_percent"], 50.0);
        assert_eq!(windows[3]["duration_minutes"], 300);
        assert!(parsed["summary"].is_null());
    }

    #[test]
    fn parses_remaining_fraction_buckets_and_wrapped_json() {
        let parsed = parse_usage_output(
            r#"{"buckets":[{"name":"Gemini Pro","window":"5h","remaining_fraction":0.75,"reset_time":"2026-11-27T23:00:00Z"},{"name":"Gemini Flash","window":"weekly","remaining_fraction":0.9,"reset_time":"2026-12-04T00:00:00Z"}]}"#,
        )
        .unwrap();
        assert_eq!(parsed["available"], true);
        let windows = parsed["windows"].as_array().unwrap();
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0]["name"], "Gemini Pro");
        assert_eq!(windows[0]["duration_minutes"], 300);
        assert_eq!(windows[0]["used_percent"], 25.0);
        assert_eq!(windows[0]["resets_at"], "2026-11-27T23:00:00Z");
        assert_eq!(windows[1]["duration_minutes"], 10080);
        assert!((windows[1]["used_percent"].as_f64().unwrap() - 10.0).abs() < 1e-6);

        let wrapped = parse_usage_output(
            r#"{"response":"{\"five_hour\":{\"utilization\":40.0,\"resets_at\":\"2026-11-27T23:00:00Z\"}}"}"#,
        )
        .unwrap();
        assert_eq!(wrapped["windows"][0]["used_percent"], 40.0);
    }
}
