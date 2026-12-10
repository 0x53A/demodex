//! Terminal-backed sessions: an Antigravity CLI (`agy`) in a tmux session in a
//! Demodex VM, viewed through connection-owned terminal streams.
//!
//! Demodex is only a view: it never writes input on its own, never records or
//! interprets output, and only starts `agy` when the user explicitly creates or
//! restarts a session. Process state comes from tmux, not from screen contents.
use crate::{App, vm_provision::sh};
use anyhow::{Context, Result, bail, ensure};
use demodex_protocol::{TerminalCommand, TerminalOutput};
use ractor::ActorRef;
use std::{collections::HashMap, os::fd::OwnedFd, sync::Arc};
use tokio::{process::Command, sync::mpsc};

/// Endpoint marker for terminal sessions; they have no Codex app-server.
pub(crate) const ENDPOINT: &str = "terminal:";
const MAX_VIEWS: usize = 8;
const WINDOW: u64 = 256 * 1024;
const CHUNK: usize = 16 * 1024;

fn tmux_name(session: &str) -> String {
    format!("demodex-{session}")
}

fn valid_conversation(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
}

/// The pane command. A login shell provides the VM package profile on PATH.
fn agy_command(conversation: Option<&str>) -> String {
    match conversation {
        Some(id) => format!("exec agy --conversation {id}"),
        None => "exec agy".into(),
    }
}

/// Create (or replace) the tmux session and start the command in it. A holding
/// command keeps the pane alive until remain-on-exit is set, so an immediate
/// exit is still observable.
fn start_script(session: &str, cwd: &str, conversation: Option<&str>) -> String {
    let name = sh(&tmux_name(session));
    let target = sh(&format!("={}", tmux_name(session)));
    // Pane and window targets need the window separator after an exact session name.
    let pane = sh(&format!("={}:", tmux_name(session)));
    let cwd = sh(cwd);
    let command = sh(&format!("bash -lc {}", sh(&agy_command(conversation))));
    format!(
        "set -eu\n\
         test -d {cwd} || {{ echo 'working directory does not exist in the VM' >&2; exit 3; }}\n\
         if ! tmux has-session -t {target} 2>/dev/null; then\n\
           tmux new-session -d -s {name} -x 120 -y 40 -c {cwd} 'sleep 2147483647'\n\
         fi\n\
         tmux set-option -s 'terminal-features[90]' 'xterm-256color:hyperlinks:clipboard'\n\
         tmux set-option -s set-clipboard on\n\
         tmux set-option -t {pane} status off\\; set-option -t {pane} mouse on\\; set-option -t {pane} history-limit 20000\\; set-option -w -t {pane} remain-on-exit on\n\
         tmux respawn-pane -k -t {pane} -c {cwd} {command}\n"
    )
}

fn stop_script(session: &str) -> String {
    let target = sh(&format!("={}", tmux_name(session)));
    format!("tmux kill-session -t {target} 2>/dev/null || true")
}

const STATE_SCRIPT: &str = "tmux list-panes -a -F '#{session_name}\t#{pane_dead}\t#{pane_dead_status}' 2>/dev/null || true";

fn terminal_session(app: &App, id: &str) -> Result<(demodex_protocol::Session, demodex_protocol::TerminalSession)> {
    let session = app.manager.store.get(id)?;
    let terminal = session.terminal.clone().context("not a terminal session")?;
    Ok((session, terminal))
}

pub(crate) async fn create(app: &App, input: demodex_protocol::NewTerminalSession) -> Result<demodex_protocol::Session> {
    let name = input.name.trim();
    ensure!(!name.is_empty() && name.chars().count() <= 120, "session name must be 1–120 characters");
    let cwd = input.cwd.trim();
    ensure!(cwd.starts_with('/') && !cwd.contains('\0') && !cwd.contains('\n'), "working directory must be an absolute VM path");
    app.manager.store.environment(&input.environment_id)?;
    let mut guest = app.orchestrator.guest_command(&input.environment_id, false).await?;
    let output = guest
        .arg(format!("test -d {} && command -v agy >/dev/null", sh(cwd)))
        .output()
        .await?;
    ensure!(
        output.status.success(),
        "{} must be an existing VM directory, and antigravity-cli must be in the VM's packages",
        cwd
    );
    let session = app.manager.store.create_terminal_session(name, &input.environment_id, cwd)?;
    app.manager.store.set_terminal_presentation(&session.id, &input.environment_id, cwd)?;
    if let Err(error) = run_guest(app, &input.environment_id, &start_script(&session.id, cwd, None)).await {
        app.manager.store.terminal_state(&session.id, "missing", None)?;
        app.manager.changed();
        return Err(error.context("session created, but agy did not start; use Restart"));
    }
    app.manager.store.terminal_started(&session.id)?;
    app.manager.store.terminal_state(&session.id, "running", None)?;
    app.manager.changed();
    app.manager.store.get(&session.id)
}

pub(crate) async fn restart(app: &App, id: &str, fresh: bool) -> Result<serde_json::Value> {
    let (session, terminal) = terminal_session(app, id)?;
    ensure!(!session.archived, "unarchive the session first");
    let conversation = if fresh { None } else { terminal.conversation.as_deref().filter(|c| valid_conversation(c)) };
    ensure!(fresh || conversation.is_some(), "no Antigravity conversation is known for this session yet; start a new one and use /resume inside agy");
    run_guest(app, &terminal.environment_id, &start_script(id, &terminal.cwd, conversation)).await?;
    if fresh {
        app.manager.store.terminal_started(id)?;
    }
    app.manager.store.terminal_state(id, "running", None)?;
    app.manager.session_changed(id, true);
    Ok(serde_json::json!({"ok": true}))
}

/// Archiving ends the process; files and agy's own history stay in the VM.
pub(crate) async fn stop(app: &App, id: &str) -> Result<()> {
    let (_, terminal) = terminal_session(app, id)?;
    if app.orchestrator.guest_command(&terminal.environment_id, false).await.is_ok() {
        run_guest(app, &terminal.environment_id, &stop_script(id)).await?;
    }
    app.manager.store.terminal_state(id, "stopped", None)?;
    Ok(())
}

async fn run_guest(app: &App, environment: &str, script: &str) -> Result<String> {
    let output = app
        .orchestrator
        .guest_command(environment, false)
        .await?
        .arg(script)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output()
        .await?;
    if !output.status.success() {
        bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Last poll per VM and purpose; polling costs an SSH connection each time.
static POLLED: std::sync::Mutex<Option<HashMap<(String, bool), std::time::Instant>>> = std::sync::Mutex::new(None);

fn due(environment: &str, detection: bool) -> bool {
    let interval = std::time::Duration::from_secs(if detection { 10 } else { 4 });
    let mut polled = POLLED.lock().unwrap_or_else(|e| e.into_inner());
    let polled = polled.get_or_insert_with(HashMap::new);
    let key = (environment.to_string(), detection);
    if polled.get(&key).is_some_and(|at| at.elapsed() < interval) {
        return false;
    }
    polled.insert(key, std::time::Instant::now());
    true
}

/// Refresh process states from tmux for every VM that has terminal sessions.
pub(crate) async fn poll(app: &App) -> Result<()> {
    let sessions: Vec<_> = app
        .manager
        .store
        .list()?
        .into_iter()
        .filter_map(|s| s.terminal.clone().map(|t| (s, t)))
        .filter(|(s, t)| !s.archived && t.state != "stopped")
        .collect();
    let mut environments: HashMap<String, Vec<String>> = HashMap::new();
    for (session, terminal) in &sessions {
        environments.entry(terminal.environment_id.clone()).or_default().push(session.id.clone());
    }
    for (environment, ids) in environments {
        if !due(&environment, false) {
            continue;
        }
        let panes = match app.orchestrator.guest_command(&environment, false).await {
            Ok(mut command) => {
                let output = tokio::time::timeout(
                    std::time::Duration::from_secs(10),
                    command.arg(STATE_SCRIPT).stdin(std::process::Stdio::null()).kill_on_drop(true).output(),
                )
                .await;
                match output {
                    Ok(Ok(output)) if output.status.success() => Some(String::from_utf8_lossy(&output.stdout).into_owned()),
                    _ => None,
                }
            }
            Err(_) => None,
        };
        for id in ids {
            let (state, status) = match &panes {
                None => ("unknown", None),
                Some(panes) => {
                    let name = tmux_name(&id);
                    match panes.lines().map(|l| l.split('\t').collect::<Vec<_>>()).find(|f| f.first() == Some(&name.as_str())) {
                        Some(fields) if fields.get(1) == Some(&"1") => ("exited", fields.get(2).and_then(|s| s.parse().ok())),
                        Some(_) => ("running", None),
                        None => ("missing", None),
                    }
                }
            };
            if app.manager.store.terminal_state(&id, state, status)? {
                app.manager.session_changed(&id, true);
            }
        }
        if panes.is_some()
            && due(&environment, true)
            && let Err(error) = detect_conversations(app, &environment).await
        {
            tracing::debug!(%environment, "Antigravity conversation detection: {error:#}");
        }
    }
    Ok(())
}

const SUMMARIES: &str = ".gemini/antigravity-cli/conversation_summaries.db";

/// Associate sessions with the Antigravity conversation agy persisted for
/// them: the most recently modified conversation for the session's working
/// directory that started after the session last started a new conversation.
/// Reads agy's own summary database (copied, never modified); skips
/// directories shared by several sessions where the match would be ambiguous.
async fn detect_conversations(app: &App, environment: &str) -> Result<()> {
    let sessions: Vec<_> = app
        .manager
        .store
        .terminal_sessions(environment)?
        .into_iter()
        .filter(|(_, terminal, _)| matches!(terminal.state.as_str(), "running" | "exited"))
        .collect();
    if sessions.is_empty() {
        return Ok(());
    }
    let directory = tempfile_dir()?;
    for suffix in ["", "-wal"] {
        let path = directory.path().join(format!("summaries.db{suffix}"));
        let bytes = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            copy_summary(app, environment, suffix, &path),
        )
        .await
        .context("reading the guest summary database timed out")??;
        if suffix.is_empty() && bytes == 0 {
            return Ok(());
        }
    }
    let path = directory.path().join("summaries.db");
    let (rows, statuses): (Vec<SummaryRow>, HashMap<String, (String, bool)>) = tokio::task::spawn_blocking(move || -> Result<_> {
        let db = rusqlite::Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        db.pragma_update(None, "trusted_schema", false)?;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        db.progress_handler(1000, Some(move || std::time::Instant::now() >= deadline))?;
        let mut query = db.prepare(
            "SELECT conversation_id, workspace_uris, CAST(last_modified_time AS TEXT), CAST(last_user_input_time AS TEXT), CAST(status AS TEXT), CAST(not_fully_idle AS INTEGER) FROM conversation_summaries WHERE parent_conversation_id='' ORDER BY last_modified_time DESC LIMIT 200",
        )?;
        let mut rows = Vec::new();
        let mut statuses = HashMap::new();
        for row in query.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, Option<String>>(4)?, r.get::<_, Option<i64>>(5)?))
        })? {
            let (id, uris, modified, input, status, busy) = row?;
            statuses.insert(id.clone(), (status.unwrap_or_default(), busy.unwrap_or(0) != 0));
            rows.push((id, uris, modified, input));
        }
        Ok((rows, statuses))
    })
    .await??;
    for (id, terminal, started) in &sessions {
        if sessions.iter().filter(|(_, other, _)| other.cwd == terminal.cwd).count() > 1 {
            continue;
        }
        let since = started.as_deref().unwrap_or("");
        let conversation = choose_conversation(&rows, &terminal.cwd, since);
        let mut changed = match conversation {
            Some(conversation) => app.manager.store.terminal_conversation(id, conversation)?,
            None => false,
        };
        // Activity only describes a live agy; an exited pane is reported as such.
        let activity = conversation
            .filter(|_| terminal.state == "running")
            .and_then(|c| statuses.get(c))
            .and_then(|(status, busy)| activity(status, *busy));
        changed |= app.manager.store.terminal_activity(id, activity)?;
        if changed {
            app.manager.session_changed(id, true);
        }
    }
    Ok(())
}

async fn copy_summary(app: &App, environment: &str, suffix: &str, path: &std::path::Path) -> Result<u64> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    const MAX_BYTES: u64 = 256 * 1024 * 1024;

    let mut child = app.orchestrator.guest_command(environment, false).await?
        .arg(format!("cat ~/{SUMMARIES}{suffix} 2>/dev/null || true"))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let mut file = tokio::fs::OpenOptions::new()
        .write(true).create_new(true).mode(0o600).open(path).await?;
    let stdout = child.stdout.take().context("summary output unavailable")?;
    let bytes = tokio::io::copy(&mut stdout.take(MAX_BYTES + 1), &mut file).await?;
    ensure!(bytes <= MAX_BYTES, "summary database too large");
    file.flush().await?;
    ensure!(child.wait().await?.success(), "could not read guest summary database");
    Ok(bytes)
}

/// `(id, workspace_uris, last_modified, last_user_input)` from agy's summaries.
type SummaryRow = (String, String, String, String);

/// agy's persisted run status (`CASCADE_RUN_STATUS_*`). Anything other than
/// idle, or a conversation flagged as not fully idle, counts as working.
fn activity(status: &str, not_fully_idle: bool) -> Option<&'static str> {
    if not_fully_idle {
        Some("working")
    } else if status.is_empty() {
        None
    } else if status.ends_with("_IDLE") {
        Some("idle")
    } else {
        Some("working")
    }
}

/// Rows are `(id, workspace_uris, last_modified, last_user_input)`, newest
/// modification first. Prefer the conversation the user last typed into since
/// the session started; agy also creates untouched conversations on startup.
fn choose_conversation<'a>(rows: &'a [(String, String, String, String)], cwd: &str, since: &str) -> Option<&'a str> {
    let since = timestamp(since);
    let candidates: Vec<_> = rows
        .iter()
        .filter(|(id, uris, modified, _)| valid_conversation(id) && workspace_matches(uris, cwd) && timestamp(modified) >= since)
        .collect();
    candidates
        .iter()
        .filter(|(.., input)| timestamp(input) >= since)
        .max_by_key(|(.., input)| timestamp(input))
        .or(candidates.first())
        .map(|(id, ..)| id.as_str())
}

fn tempfile_dir() -> Result<TempDir> {
    let path = std::env::temp_dir().join(format!("demodex-agy-{}", uuid::Uuid::new_v4()));
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().mode(0o700).create(&path)?;
    Ok(TempDir(path))
}
struct TempDir(std::path::PathBuf);
impl TempDir {
    fn path(&self) -> &std::path::Path {
        &self.0
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Normalize `YYYY-MM-DD[T ]HH:MM:SS...` timestamps for comparison.
fn timestamp(value: &str) -> String {
    value.chars().take(19).map(|c| if c == 'T' { ' ' } else { c }).collect()
}

fn workspace_matches(uris: &str, cwd: &str) -> bool {
    let needle = format!("file://{}", cwd.trim_end_matches('/'));
    let name_char = |c: char| c.is_alphanumeric() || matches!(c, '-' | '_' | '.');
    uris.match_indices(needle.as_str()).any(|(at, _)| {
        // The directory itself (optionally with a trailing slash), not a longer
        // name or a subdirectory.
        let rest = &uris[at + needle.len()..];
        let rest = rest.strip_prefix('/').unwrap_or(rest);
        !rest.chars().next().is_some_and(name_char)
    })
}

/// Terminal views owned by one browser connection.
#[derive(Default)]
pub(crate) struct Views {
    views: HashMap<String, mpsc::UnboundedSender<Control>>,
}

enum Control {
    Input(Vec<u8>),
    Resize(u16, u16),
    Ack(u64),
    Close,
}

impl Views {
    pub(crate) async fn command(&mut self, app: &App, command: TerminalCommand) -> Result<()> {
        self.views.retain(|_, tx| !tx.is_closed());
        match command {
            TerminalCommand::Open { id, session, cols, rows, sink } => {
                ensure!(!self.views.contains_key(&id), "terminal view already open");
                ensure!(self.views.len() < MAX_VIEWS, "too many open terminal views");
                let (_, terminal) = terminal_session(app, &session)?;
                let mut command = app.orchestrator.guest_command(&terminal.environment_id, true).await?;
                command.arg(format!("exec tmux attach-session -t {}", sh(&format!("={}", tmux_name(&session)))));
                let (tx, rx) = mpsc::unbounded_channel();
                let view = spawn_view(command, size(cols, rows)).context("start terminal view")?;
                tokio::spawn(run_view(view, id.clone(), sink, rx));
                self.views.insert(id, tx);
            }
            TerminalCommand::Input { id, data } => {
                ensure!(data.len() <= 64 * 1024, "terminal input too large");
                self.send(&id, Control::Input(data))?
            }
            TerminalCommand::Resize { id, cols, rows } => self.send(&id, Control::Resize(cols, rows))?,
            TerminalCommand::Ack { id, bytes } => self.send(&id, Control::Ack(bytes))?,
            TerminalCommand::Close { id } => {
                if let Some(tx) = self.views.remove(&id) {
                    let _ = tx.send(Control::Close);
                }
            }
        }
        Ok(())
    }
    fn send(&self, id: &str, control: Control) -> Result<()> {
        self.views.get(id).context("terminal view is closed")?.send(control).ok().context("terminal view is closed")
    }
}

impl Drop for Views {
    fn drop(&mut self) {
        for tx in self.views.values() {
            let _ = tx.send(Control::Close);
        }
    }
}

fn size(cols: u16, rows: u16) -> rustix::termios::Winsize {
    rustix::termios::Winsize { ws_row: rows.clamp(2, 500), ws_col: cols.clamp(10, 1000), ws_xpixel: 0, ws_ypixel: 0 }
}

struct View {
    child: tokio::process::Child,
    master: Arc<OwnedFd>,
    output: mpsc::Receiver<Vec<u8>>,
}

/// Run the SSH client on a local pseudo-terminal so window size changes reach
/// the remote tmux client as SIGWINCH/window-change requests.
fn spawn_view(mut command: Command, winsize: rustix::termios::Winsize) -> Result<View> {
    use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
    use std::os::unix::fs::OpenOptionsExt;
    let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC)?;
    grantpt(&master)?;
    unlockpt(&master)?;
    let name = ptsname(&master, Vec::new())?;
    let slave = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(rustix::fs::OFlags::NOCTTY.bits() as i32)
        .open(std::ffi::OsStr::new(std::str::from_utf8(name.as_bytes())?))?;
    rustix::termios::tcsetwinsize(&master, winsize)?;
    command
        .env("TERM", "xterm-256color")
        .stdin(slave.try_clone()?)
        .stdout(slave.try_clone()?)
        .stderr(slave)
        .kill_on_drop(true);
    // SAFETY: only async-signal-safe system calls run between fork and exec.
    unsafe {
        command.pre_exec(|| {
            rustix::process::setsid()?;
            // SAFETY: fd 0 is the terminal slave installed as stdin.
            rustix::process::ioctl_tiocsctty(std::os::fd::BorrowedFd::borrow_raw(0))?;
            Ok(())
        });
    }
    let child = command.spawn()?;
    drop(command);
    let master = Arc::new(master);
    let (tx, output) = mpsc::channel(4);
    let reader = master.clone();
    std::thread::spawn(move || {
        let mut buffer = vec![0u8; CHUNK];
        loop {
            match rustix::io::read(&*reader, &mut buffer) {
                Ok(0) => break,
                Ok(n) => {
                    if tx.blocking_send(buffer[..n].to_vec()).is_err() {
                        break;
                    }
                }
                Err(rustix::io::Errno::INTR) => continue,
                // EIO: the client exited and closed the terminal.
                Err(_) => break,
            }
        }
    });
    Ok(View { child, master, output })
}

async fn run_view(mut view: View, id: String, sink: ActorRef<TerminalOutput>, mut control: mpsc::UnboundedReceiver<Control>) {
    let (mut sent, mut acked) = (0u64, 0u64);
    let mut reason = String::from("Terminal view closed");
    let mut output_open = true;
    loop {
        tokio::select! {
            chunk = view.output.recv(), if output_open && sent.saturating_sub(acked) < WINDOW => match chunk {
                Some(data) => {
                    sent += data.len() as u64;
                    if sink.send_message(TerminalOutput::Data { id: id.clone(), data }).is_err() {
                        reason = "Browser disconnected".into();
                        break;
                    }
                }
                None => output_open = false,
            },
            status = view.child.wait() => {
                // Drain what the client printed before exiting, e.g. tmux errors.
                while let Ok(data) = view.output.try_recv() {
                    let _ = sink.send_message(TerminalOutput::Data { id: id.clone(), data });
                }
                reason = match status {
                    Ok(status) if status.success() => "Detached from the terminal session".into(),
                    Ok(_) => "The terminal session is not running".into(),
                    Err(error) => format!("Terminal client failed: {error}"),
                };
                break;
            }
            message = control.recv() => match message {
                Some(Control::Input(data)) => {
                    let master = view.master.clone();
                    let written = tokio::task::spawn_blocking(move || {
                        let mut rest = &data[..];
                        while !rest.is_empty() {
                            match rustix::io::write(&*master, rest) {
                                Ok(n) => rest = &rest[n..],
                                Err(rustix::io::Errno::INTR) => {}
                                Err(error) => return Err(error),
                            }
                        }
                        Ok(())
                    }).await;
                    if !matches!(written, Ok(Ok(()))) {
                        reason = "Terminal input failed".into();
                        break;
                    }
                }
                Some(Control::Resize(cols, rows)) => {
                    let _ = rustix::termios::tcsetwinsize(&*view.master, size(cols, rows));
                }
                Some(Control::Ack(bytes)) => acked = acked.max(bytes.min(sent)),
                Some(Control::Close) | None => break,
            },
        }
    }
    let _ = view.child.start_kill();
    let _ = view.child.wait().await;
    let _ = sink.send_message(TerminalOutput::Closed { id, reason });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripts_quote_inputs_and_restrict_resume_ids() {
        let script = start_script("abc", "/home/worker/it's here", Some("conv-1"));
        assert!(script.contains("-c '/home/worker/it'\\''s here'"));
        assert!(script.contains("agy --conversation conv-1"));
        assert!(script.contains("'=demodex-abc'"));
        assert!(valid_conversation("0f3e-AB_c"));
        assert!(!valid_conversation("x; rm -rf /"));
        assert!(!valid_conversation(""));
    }

    #[test]
    fn conversation_choice_follows_user_input_since_start() {
        // Shapes as written by agy 1.5.x: JSON URI arrays, UTC text timestamps.
        let row = |id: &str, uri: &str, modified: &str, input: &str| {
            (id.to_string(), format!(r#"["file://{uri}"]"#), modified.to_string(), input.to_string())
        };
        let rows = vec![
            row("empty-new", "/w/p", "2026-11-25 14:30:00.1+00:00", "0001-01-01 00:00:00+00:00"),
            row("typed", "/w/p", "2026-11-25 14:24:30.5+00:00", "2026-11-25 14:20:26.9+00:00"),
            row("other-dir", "/w/q", "2026-11-25 14:40:00+00:00", "2026-11-25 14:40:00+00:00"),
            row("old", "/w/p", "2026-11-24 05:38:28+00:00", "2026-11-24 05:30:00+00:00"),
        ];
        assert_eq!(choose_conversation(&rows, "/w/p", "2026-11-25 14:00:00"), Some("typed"));
        assert_eq!(choose_conversation(&rows, "/w/p", "2026-11-25 14:25:00"), Some("empty-new"));
        assert_eq!(choose_conversation(&rows, "/w/p", "2026-11-26 00:00:00"), None);
        assert_eq!(choose_conversation(&rows, "/w/p", ""), Some("typed"));
    }

    #[test]
    fn activity_follows_run_status() {
        assert_eq!(activity("CASCADE_RUN_STATUS_IDLE", false), Some("idle"));
        assert_eq!(activity("CASCADE_RUN_STATUS_IDLE", true), Some("working"));
        assert_eq!(activity("CASCADE_RUN_STATUS_RUNNING", false), Some("working"));
        assert_eq!(activity("", false), None);
    }

    #[test]
    fn workspaces_match_exact_directories() {
        assert!(workspace_matches(r#"["file:///home/worker/share"]"#, "/home/worker/share"));
        assert!(workspace_matches("file:///home/worker/share/", "/home/worker/share"));
        assert!(!workspace_matches(r#"["file:///home/worker/share2"]"#, "/home/worker/share"));
        assert!(!workspace_matches(r#"["file:///x/home/worker/share"]"#, "/home/worker/share"));
        assert!(timestamp("2026-11-24T06:50:37.9Z") > timestamp("2026-11-24 06:50:36"));
    }

    #[tokio::test]
    async fn pty_view_passes_bytes_and_window_size() -> Result<()> {
        let mut command = Command::new("sh");
        command.args(["-c", "stty size; read line; echo got:$line"]);
        let mut view = spawn_view(command, size(91, 33))?;
        let mut text = String::new();
        while !text.contains("33 91") {
            text += &String::from_utf8_lossy(&view.output.recv().await.context("closed")?);
        }
        rustix::io::write(&*view.master, b"hello\r")?;
        while !text.contains("got:hello") {
            text += &String::from_utf8_lossy(&view.output.recv().await.context("closed")?);
        }
        assert!(view.child.wait().await?.success());
        Ok(())
    }
}
