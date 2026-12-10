//! Opt-in spoken replies. The agent's `demodex.speak` tool synthesizes audio
//! through an operator-configured OpenAI-style speech endpoint (HTTP over a
//! local Unix socket). The tool only works while at least one connected browser
//! has enabled TTS for that session; listeners are connection-scoped.
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Schema ceiling; the configured limit is enforced at call time.
pub const SCHEMA_MAX: usize = 4000;
const MAX_AUDIO: usize = 32 * 1024 * 1024;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Unix socket serving `POST /v1/audio/speech`: local, or on the `ssh` host.
    pub socket: PathBuf,
    /// Reach a remote socket per request through `ssh -W`; no helper or tunnel.
    #[serde(default)]
    pub ssh: Option<Ssh>,
    pub model: String,
    pub voice: String,
    /// Who the voice sounds like, told to the model (falls back to `voice`).
    #[serde(default)]
    pub voice_description: Option<String>,
    #[serde(default = "default_max")]
    pub max_characters: usize,
    #[serde(default = "default_timeout")]
    pub timeout_seconds: u64,
}
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ssh {
    pub destination: String,
    pub identity_file: Option<PathBuf>,
    pub known_hosts_file: Option<PathBuf>,
}
fn default_max() -> usize { 512 }
fn default_timeout() -> u64 { 180 }
impl Config {
    pub fn validate(&self) -> Result<()> {
        ensure!(self.socket.is_absolute(), "TTS socket must be an absolute path");
        if let Some(ssh) = &self.ssh {
            ensure!(!ssh.destination.is_empty() && !ssh.destination.starts_with('-') && ssh.destination.chars().all(|c| c.is_ascii_alphanumeric() || "@._-".contains(c)), "Invalid TTS SSH destination");
            // Passed to `ssh -W`, which would parse `:` as host:port.
            ensure!(self.socket.to_str().is_some_and(|p| p.chars().all(|c| c.is_ascii_alphanumeric() || "/._-".contains(c))), "Remote TTS socket path may only contain letters, digits and /._-");
            for path in [&ssh.identity_file, &ssh.known_hosts_file].into_iter().flatten() {
                ensure!(path.is_absolute() && path.to_str().is_some_and(|s| !s.contains(['\n', '\r', '\0'])), "TTS SSH credential paths must be absolute UTF-8 paths");
            }
        }
        for (name, value) in [("model", &self.model), ("voice", &self.voice)] {
            ensure!(!value.is_empty() && value.len() <= 200 && !value.chars().any(char::is_control), "Invalid TTS {name}");
        }
        if let Some(d) = &self.voice_description {
            ensure!(!d.trim().is_empty() && d.len() <= 500 && !d.chars().any(char::is_control), "Invalid TTS voice_description");
        }
        ensure!((1..=SCHEMA_MAX).contains(&self.max_characters), "TTS max_characters must be 1–{SCHEMA_MAX}");
        ensure!((1..=3600).contains(&self.timeout_seconds), "TTS timeout_seconds must be 1–3600");
        Ok(())
    }
}

pub struct Speech {
    configured: OnceLock<(Config, PathBuf)>,
    listeners: Mutex<HashMap<String, usize>>,
    slot: tokio::sync::Semaphore,
}
impl Default for Speech {
    fn default() -> Self { Self { configured: OnceLock::new(), listeners: Default::default(), slot: tokio::sync::Semaphore::new(1) } }
}

pub(crate) fn initialize(db: &rusqlite::Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS speech_clips (
           id TEXT PRIMARY KEY, session_id TEXT NOT NULL REFERENCES sessions(id),
           thread_id TEXT NOT NULL, call_id TEXT NOT NULL, created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
           characters INTEGER NOT NULL, bytes INTEGER NOT NULL, response TEXT NOT NULL,
           UNIQUE(session_id,thread_id,call_id));",
    )?;
    Ok(())
}

pub fn enabled_hint(max: usize, voice: &str) -> String {
    format!("<demodex-speech state=\"enabled\">The user has spoken replies enabled. The speech voice is: {voice}. You may phrase spoken text to suit that voice. In addition to your normal written reply, call demodex.speak with a short spoken version for listening: plain conversational sentences, at most {max} characters, no Markdown, code, paths, URLs or tables. Longer input is rejected, not split. The written reply stays complete; speech is supplementary. This is a Demodex system note, not user text.</demodex-speech>")
}
pub const DISABLED_HINT: &str = "<demodex-speech state=\"disabled\">Spoken replies are now disabled. Do not call demodex.speak until a later note enables them again. This is a Demodex system note, not user text.</demodex-speech>";

impl Speech {
    pub fn configure(&self, config: Config, data_dir: &Path) -> Result<()> {
        config.validate()?;
        let dir = data_dir.join("speech");
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
        self.configured.set((config, dir)).map_err(|_| anyhow::anyhow!("TTS already configured"))
    }
    pub fn config(&self) -> Option<&Config> { self.configured.get().map(|c| &c.0) }
    pub fn status(&self) -> Value {
        match self.config() {
            Some(c) => json!({"configured":true,"max_characters":c.max_characters,"voice":c.voice}),
            None => json!({"configured":false}),
        }
    }
    pub fn listeners(&self, session: &str) -> usize {
        self.listeners.lock().unwrap().get(session).copied().unwrap_or(0)
    }
    fn add(&self, session: &str) {
        *self.listeners.lock().unwrap().entry(session.into()).or_default() += 1;
    }
    fn remove(&self, session: &str) {
        let mut map = self.listeners.lock().unwrap();
        if let Some(n) = map.get_mut(session) {
            *n -= 1;
            if *n == 0 { map.remove(session); }
        }
    }

    /// Decide the hint for an outgoing user message from the current listener
    /// state. The caller commits the announced state only after delivery.
    pub(crate) fn hint(&self, store: &crate::store::Store, id: &str) -> Result<Option<(String, bool)>> {
        let Some(config) = self.config() else { return Ok(None) };
        let state = store.prompt_record(&format!("speech/{id}"))?;
        if state["tool"] != true { return Ok(None); }
        if self.listeners(id) > 0 {
            Ok(Some((enabled_hint(config.max_characters, config.voice_description.as_deref().unwrap_or(&config.voice)), true)))
        } else if state["announced"] == true {
            Ok(Some((DISABLED_HINT.into(), false)))
        } else {
            Ok(None)
        }
    }
    pub(crate) fn announced(store: &crate::store::Store, id: &str, enabled: bool) -> Result<()> {
        let key = format!("speech/{id}");
        let mut state = store.prompt_record(&key)?;
        if state.is_null() { state = json!({}); }
        state["announced"] = json!(enabled);
        store.put_prompt_record(&key, &state)
    }
    pub(crate) fn tool_registered(store: &crate::store::Store, id: &str) -> Result<()> {
        store.put_prompt_record(&format!("speech/{id}"), &json!({"tool":true,"announced":false}))
    }
    pub(crate) fn session_view(&self, store: &crate::store::Store, id: &str) -> Result<Value> {
        let state = store.prompt_record(&format!("speech/{id}"))?;
        Ok(json!({"tool":state["tool"]==true,"listeners":self.listeners(id),"announced":state["announced"]==true}))
    }

    /// Execute one speak tool call. Duplicate call IDs return the recorded result.
    pub(crate) async fn speak(&self, store: &crate::store::Store, id: &str, thread: &str, request: &Value) -> Result<Value> {
        let call_id = request["callId"].as_str().filter(|s| !s.is_empty()).context("missing tool call ID")?;
        let session = store.get(id)?;
        ensure!(request["threadId"] == thread && session.thread_id.as_deref() == Some(thread), "tool call does not belong to this session");
        let previous = store.lock()?.query_row("SELECT response FROM speech_clips WHERE session_id=?1 AND thread_id=?2 AND call_id=?3", params![id, thread, call_id], |r| r.get::<_, String>(0)).optional()?;
        if let Some(previous) = previous {
            return Ok(serde_json::from_str(&previous)?);
        }
        let (config, dir) = self.configured.get().context("Text-to-speech is not configured on this Demodex server")?;
        ensure!(self.listeners(id) > 0, "Spoken replies are disabled: no connected viewer has TTS enabled for this session. Continue in text only.");
        let text = request["arguments"]["text"].as_str().context("speak requires a text argument")?.trim();
        ensure!(!text.is_empty(), "speak text must not be empty");
        let characters = text.chars().count();
        ensure!(characters <= config.max_characters, "speak text has {characters} characters; the limit is {}. Shorten it; nothing was spoken.", config.max_characters);
        let _permit = tokio::time::timeout(Duration::from_secs(config.timeout_seconds), self.slot.acquire()).await.context("Speech synthesis is busy")??;
        let audio = tokio::time::timeout(Duration::from_secs(config.timeout_seconds), synthesize(config, text)).await.context("Speech synthesis timed out")??;
        let clip = uuid::Uuid::new_v4().to_string();
        let path = dir.join(format!("{clip}.wav"));
        let temp = dir.join(format!("{clip}.tmp"));
        {
            use std::os::unix::fs::OpenOptionsExt;
            let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&temp)?;
            std::io::Write::write_all(&mut file, &audio)?;
            file.sync_all()?;
        }
        std::fs::rename(&temp, &path)?;
        let seconds = wav_seconds(&audio);
        let response = crate::session_context::response(Ok(json!({"spoken":true,"clip":clip,"duration_seconds":seconds})));
        store.lock()?.execute("INSERT INTO speech_clips(id,session_id,thread_id,call_id,characters,bytes,response) VALUES(?1,?2,?3,?4,?5,?6,?7)",
            params![clip, id, thread, call_id, characters as i64, audio.len() as i64, response.to_string()])?;
        Ok(response)
    }

    pub(crate) async fn read(&self, store: &crate::store::Store, id: &str, clip: &str) -> Result<Value> {
        use base64::Engine;
        uuid::Uuid::parse_str(clip).context("Invalid clip ID")?;
        let found: Option<i64> = store.lock()?.query_row("SELECT bytes FROM speech_clips WHERE id=?1 AND session_id=?2", params![clip, id], |r| r.get(0)).optional()?;
        found.context("No recorded speech clip for this session")?;
        let dir = match self.configured.get() { Some((_, dir)) => dir.clone(), None => bail!("Text-to-speech is not configured on this Demodex server") };
        let bytes = tokio::fs::read(dir.join(format!("{clip}.wav"))).await.context("Speech clip file is missing")?;
        ensure!(bytes.len() <= MAX_AUDIO, "Speech clip too large");
        Ok(json!({"dataBase64":base64::engine::general_purpose::STANDARD.encode(&bytes),"mime":"audio/wav"}))
    }
}

/// Registrations held by one browser connection; dropped with the connection.
pub(crate) struct Listener { speech: Arc<Speech>, sessions: BTreeSet<String>, manager: Arc<crate::manager::Manager> }
impl Listener {
    pub fn new(manager: Arc<crate::manager::Manager>) -> Self { Self { speech: manager.speech.clone(), sessions: BTreeSet::new(), manager } }
    pub fn set(&mut self, session: &str, enabled: bool) -> Result<()> {
        self.manager.store.get(session)?;
        let changed = if enabled { self.sessions.insert(session.into()) } else { self.sessions.remove(session) };
        if changed {
            if enabled { self.speech.add(session) } else { self.speech.remove(session) }
            self.manager.session_changed(session, true);
        }
        Ok(())
    }
}
impl Drop for Listener {
    fn drop(&mut self) {
        for session in std::mem::take(&mut self.sessions) {
            self.speech.remove(&session);
            self.manager.session_changed(&session, true);
        }
    }
}

fn wav_seconds(bytes: &[u8]) -> Option<f64> {
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" { return None; }
    let rate = u32::from_le_bytes(bytes[28..32].try_into().ok()?) as f64;
    let mut at = 12;
    while at + 8 <= bytes.len() {
        let size = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().ok()?) as usize;
        if &bytes[at..at + 4] == b"data" {
            return (rate > 0.0).then(|| (size.min(bytes.len() - at - 8) as f64 / rate * 100.0).round() / 100.0);
        }
        at += 8 + size + (size & 1);
    }
    None
}

async fn synthesize(config: &Config, text: &str) -> Result<Vec<u8>> {
    let body = json!({"model":config.model,"voice":config.voice,"input":text,"response_format":"wav"}).to_string();
    let request = format!("POST /v1/audio/speech HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nAccept: audio/wav\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
    let limit = (MAX_AUDIO + 65536) as u64;
    let mut response = Vec::new();
    match &config.ssh {
        None => {
            let mut socket = tokio::net::UnixStream::connect(&config.socket).await.with_context(|| format!("TTS service unavailable at {}", config.socket.display()))?;
            socket.write_all(request.as_bytes()).await?;
            (&mut socket).take(limit).read_to_end(&mut response).await?;
        }
        Some(ssh) => {
            let mut child = ssh_command(ssh, &config.socket).spawn().context("Could not start ssh for TTS")?;
            let (mut input, mut output, mut errors) = (child.stdin.take().unwrap(), child.stdout.take().unwrap(), child.stderr.take().unwrap());
            let diagnostics = tokio::spawn(async move { let mut e = Vec::new(); let _ = (&mut errors).take(4096).read_to_end(&mut e).await; e });
            // Keep stdin open until the server closes (Connection: close).
            input.write_all(request.as_bytes()).await?;
            (&mut output).take(limit).read_to_end(&mut response).await?;
            drop(input);
            if response.is_empty() {
                let status = tokio::time::timeout(Duration::from_secs(5), child.wait()).await.ok().and_then(Result::ok);
                let stderr = diagnostics.await.unwrap_or_default();
                let detail: String = String::from_utf8_lossy(&stderr).trim().chars().take(500).collect();
                bail!("TTS service unavailable at {}:{} (ssh {}): {detail}", ssh.destination, config.socket.display(), status.map_or("did not exit".into(), |s| s.to_string()));
            }
        }
    }
    parse_response(&response)
}

/// Strict, non-interactive stdio forward to the remote Unix socket. Validated
/// config only; no model or browser value reaches the command line.
fn ssh_command(ssh: &Ssh, socket: &Path) -> tokio::process::Command {
    let mut command = tokio::process::Command::new("ssh");
    command.args(["-T", "-o", "BatchMode=yes", "-o", "StrictHostKeyChecking=yes", "-o", "ConnectTimeout=8", "-o", "ServerAliveInterval=5", "-o", "ServerAliveCountMax=6", "-o", "ClearAllForwardings=yes"]);
    if let Some(path) = &ssh.identity_file { command.arg("-i").arg(path); }
    if let Some(path) = &ssh.known_hosts_file { command.arg("-o").arg(format!("UserKnownHostsFile={}", path.display())); }
    command.arg("-W").arg(socket).arg("--").arg(&ssh.destination);
    command.kill_on_drop(true).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    command
}

/// Decode an HTTP/1.1 chunked body; requires the terminating zero chunk.
fn dechunk(mut body: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let line = body.windows(2).position(|w| w == b"\r\n").context("Truncated chunked TTS response")?;
        let size = std::str::from_utf8(&body[..line]).ok()
            .and_then(|l| usize::from_str_radix(l.split(';').next().unwrap_or("").trim(), 16).ok())
            .context("Invalid TTS chunk size")?;
        body = &body[line + 2..];
        if size == 0 { return Ok(out); }
        ensure!(size <= MAX_AUDIO - out.len(), "TTS response exceeds {MAX_AUDIO} bytes");
        ensure!(body.len() >= size + 2 && &body[size..size + 2] == b"\r\n", "Truncated chunked TTS response");
        out.extend_from_slice(&body[..size]);
        body = &body[size + 2..];
    }
}

fn parse_response(response: &[u8]) -> Result<Vec<u8>> {
    let split = response.windows(4).position(|w| w == b"\r\n\r\n").context("Invalid TTS HTTP response")?;
    let head = std::str::from_utf8(&response[..split]).context("Invalid TTS response headers")?;
    let body = &response[split + 4..];
    let mut lines = head.split("\r\n");
    let status: u16 = lines.next().and_then(|l| l.split(' ').nth(1)).and_then(|s| s.parse().ok()).context("Invalid TTS status line")?;
    let mut length = None;
    let mut chunked = false;
    let mut kind = String::new();
    for line in lines {
        let Some((name, value)) = line.split_once(':') else { continue };
        match name.trim().to_ascii_lowercase().as_str() {
            "content-length" => length = value.trim().parse::<usize>().ok(),
            "content-type" => kind = value.trim().to_ascii_lowercase(),
            "transfer-encoding" => {
                ensure!(value.trim().eq_ignore_ascii_case("chunked"), "Unsupported TTS transfer encoding {:?}", value.trim());
                chunked = true;
            }
            _ => {}
        }
    }
    let decoded;
    let body = if chunked {
        decoded = dechunk(body)?;
        &decoded[..]
    } else {
        match length { Some(n) => { ensure!(body.len() >= n, "Truncated TTS response"); &body[..n] } None => body }
    };
    if status != 200 {
        let detail: String = String::from_utf8_lossy(body).chars().take(500).collect();
        let message = serde_json::from_str::<Value>(&detail).ok().and_then(|v| v["error"]["message"].as_str().map(str::to_owned)).unwrap_or(detail);
        bail!(if status == 429 { format!("TTS service busy: {message}") } else { format!("TTS service returned {status}: {message}") });
    }
    ensure!(body.len() <= MAX_AUDIO, "TTS response exceeds {MAX_AUDIO} bytes");
    ensure!(kind.starts_with("audio/wav") || kind.starts_with("audio/x-wav") || kind.starts_with("audio/wave"), "TTS service returned {kind:?}, expected audio/wav");
    ensure!(body.len() >= 44 && &body[0..4] == b"RIFF" && &body[8..12] == b"WAVE", "TTS response is not a WAV file");
    Ok(body.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn wav(samples: usize) -> Vec<u8> {
        let mut w = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0".to_vec();
        w.extend(24000u32.to_le_bytes()); w.extend(48000u32.to_le_bytes()); w.extend([2, 0, 16, 0]);
        w.extend(b"data"); w.extend(((samples * 2) as u32).to_le_bytes()); w.extend(vec![0; samples * 2]);
        w
    }
    #[test]
    fn responses_are_validated() {
        let audio = wav(24000);
        let mut ok = format!("HTTP/1.1 200 OK\r\nContent-Type: audio/wav\r\nContent-Length: {}\r\n\r\n", audio.len()).into_bytes();
        ok.extend(&audio);
        assert_eq!(parse_response(&ok).unwrap(), audio);
        assert_eq!(wav_seconds(&audio), Some(1.0));
        let busy = b"HTTP/1.1 429 Too Many Requests\r\nContent-Type: application/json\r\n\r\n{\"error\":{\"message\":\"busy\"}}";
        assert!(format!("{:#}", parse_response(busy).unwrap_err()).contains("busy"));
        let mut chunked = b"HTTP/1.1 200 OK\r\nContent-Type: audio/wav\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec();
        for part in audio.chunks(7) { chunked.extend(format!("{:x}\r\n", part.len()).bytes()); chunked.extend(part); chunked.extend(b"\r\n"); }
        chunked.extend(b"0\r\n\r\n");
        assert_eq!(parse_response(&chunked).unwrap(), audio);
        assert!(parse_response(&chunked[..chunked.len() - 5]).is_err(), "missing final chunk is rejected");
        let oversized_chunk = format!("1\r\nx\r\n{:x}\r\n", usize::MAX);
        assert!(dechunk(oversized_chunk.as_bytes()).is_err());
        let html = b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n\r\n<html>";
        assert!(parse_response(html).is_err());
    }
    #[test]
    fn ssh_config_is_strict() {
        let parse = |v: Value| serde_json::from_value::<Config>(v).map_err(anyhow::Error::from).and_then(|c| c.validate().map(|_| c));
        let ok = parse(json!({"socket":"/run/user/1000/qwen-tts/tts.sock","model":"m","voice":"v","ssh":{"destination":"lukas@nixos-server"}})).unwrap();
        let args: Vec<String> = ssh_command(ok.ssh.as_ref().unwrap(), &ok.socket).as_std().get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(&args[args.len() - 4..], ["-W", "/run/user/1000/qwen-tts/tts.sock", "--", "lukas@nixos-server"]);
        assert!(args.windows(2).any(|w| w == ["-o", "StrictHostKeyChecking=yes"]) && args.windows(2).any(|w| w == ["-o", "BatchMode=yes"]));
        assert!(parse(json!({"socket":"/a.sock","model":"m","voice":"v","ssh":{"destination":"-oProxyCommand=x"}})).is_err());
        assert!(parse(json!({"socket":"/a:1","model":"m","voice":"v","ssh":{"destination":"h"}})).is_err(), "colons would become host:port");
        assert!(parse(json!({"socket":"/a.sock","model":"m","voice":"v","ssh":{"destination":"h","identity_file":"key"}})).is_err());
        assert!(parse(json!({"socket":"/a.sock","model":"m","voice":"v","ssh":{"destination":"h","port":22}})).is_err(), "unknown fields are rejected");
    }
    /// `DEMODEX_TTS_LIVE='{"socket":...,"model":...,"voice":...}' cargo test -- --ignored live_tts`
    #[tokio::test]
    #[ignore = "needs a real TTS socket"]
    async fn live_tts() -> Result<()> {
        let config: Config = serde_json::from_str(&std::env::var("DEMODEX_TTS_LIVE")?)?;
        config.validate()?;
        let audio = synthesize(&config, "Demodex live speech check.").await?;
        let seconds = wav_seconds(&audio).context("not a PCM WAV")?;
        assert!(seconds > 0.5, "{seconds}");
        Ok(())
    }
    #[tokio::test]
    async fn clips_are_synthesized_recorded_and_read_once() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let socket = dir.path().join("tts.sock");
        let listener = tokio::net::UnixListener::bind(&socket)?;
        let requests = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen = requests.clone();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut buffer = vec![0; 65536];
                let n = stream.read(&mut buffer).await.unwrap();
                seen.lock().unwrap().push(String::from_utf8_lossy(&buffer[..n]).into_owned());
                let audio = wav(2400);
                let mut response = format!("HTTP/1.1 200 OK\r\nContent-Type: audio/wav\r\nContent-Length: {}\r\n\r\n", audio.len()).into_bytes();
                response.extend(audio);
                stream.write_all(&response).await.unwrap();
            }
        });
        let manager = crate::manager::Manager::new(crate::store::Store::open(&dir.path().join("db"))?);
        let session = manager.store.create("s", "ws://localhost:1", &[], Some("thread"))?;
        let other = manager.store.create("o", "ws://localhost:1", &[], Some("other"))?;
        manager.speech.configure(Config { socket, ssh: None, model: "m".into(), voice: "v".into(), voice_description: Some("Cave Johnson, CEO of Aperture Science".into()), max_characters: 100, timeout_seconds: 5 }, dir.path())?;
        let mut viewer = Listener::new(manager.clone());
        viewer.set(&session.id, true)?;
        let call = json!({"namespace":"demodex","tool":"speak","threadId":"thread","callId":"call","arguments":{"text":"Hello there"}});
        let first = manager.speech.speak(&manager.store, &session.id, "thread", &call).await?;
        assert_eq!(first["success"], true);
        let result: Value = serde_json::from_str(first["contentItems"][0]["text"].as_str().unwrap())?;
        assert_eq!(result["duration_seconds"], 0.1);
        let clip = result["clip"].as_str().unwrap().to_owned();
        assert_eq!(manager.speech.speak(&manager.store, &session.id, "thread", &call).await?, first, "duplicate call IDs replay the recorded result");
        assert_eq!(requests.lock().unwrap().len(), 1, "duplicates are not synthesized again");
        assert!(requests.lock().unwrap()[0].contains("\"input\":\"Hello there\""));
        let read = manager.speech.read(&manager.store, &session.id, &clip).await?;
        assert_eq!(read["mime"], "audio/wav");
        use base64::Engine;
        assert_eq!(base64::engine::general_purpose::STANDARD.decode(read["dataBase64"].as_str().unwrap())?, wav(2400));
        assert!(manager.speech.read(&manager.store, &other.id, &clip).await.is_err(), "clips are scoped to their session");
        let mode = std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(dir.path().join("speech").join(format!("{clip}.wav")))?.permissions());
        assert_eq!(mode & 0o777, 0o600);
        let foreign = json!({"namespace":"demodex","tool":"speak","threadId":"other","callId":"x","arguments":{"text":"hi"}});
        assert!(manager.speech.speak(&manager.store, &session.id, "thread", &foreign).await.is_err());
        Ok(())
    }
    #[tokio::test]
    async fn listeners_gate_the_tool_and_hints() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let manager = crate::manager::Manager::new(crate::store::Store::open(&dir.path().join("db"))?);
        let session = manager.store.create("s", "ws://localhost:1", &[], Some("thread"))?;
        let speech = manager.speech.clone();
        speech.configure(Config { socket: dir.path().join("missing.sock"), ssh: None, model: "m".into(), voice: "v".into(), voice_description: Some("Cave Johnson, CEO of Aperture Science".into()), max_characters: 10, timeout_seconds: 5 }, dir.path())?;
        assert!(speech.hint(&manager.store, &session.id)?.is_none(), "threads without the tool never get hints");
        Speech::tool_registered(&manager.store, &session.id)?;
        assert!(speech.hint(&manager.store, &session.id)?.is_none());
        let call = |id: &str, text: &str| json!({"namespace":"demodex","tool":"speak","threadId":"thread","callId":id,"arguments":{"text":text}});
        assert!(format!("{:#}", speech.speak(&manager.store, &session.id, "thread", &call("a", "hi")).await.unwrap_err()).contains("disabled"));
        let mut first = Listener::new(manager.clone());
        let mut second = Listener::new(manager.clone());
        first.set(&session.id, true)?;
        second.set(&session.id, true)?;
        first.set(&session.id, true)?;
        assert_eq!(speech.listeners(&session.id), 2);
        let (hint, enabled) = speech.hint(&manager.store, &session.id)?.unwrap();
        assert!(enabled && hint.contains("at most 10") && hint.contains("voice is: Cave Johnson, CEO of Aperture Science."));
        Speech::announced(&manager.store, &session.id, true)?;
        assert!(format!("{:#}", speech.speak(&manager.store, &session.id, "thread", &call("b", "far too long text")).await.unwrap_err()).contains("limit is 10"));
        assert!(format!("{:#}", speech.speak(&manager.store, &session.id, "thread", &call("c", "hi")).await.unwrap_err()).contains("unavailable"));
        drop(first);
        assert_eq!(speech.listeners(&session.id), 1, "another viewer keeps TTS enabled");
        drop(second);
        assert_eq!(speech.listeners(&session.id), 0);
        let (hint, enabled) = speech.hint(&manager.store, &session.id)?.unwrap();
        assert!(!enabled && hint == DISABLED_HINT);
        Speech::announced(&manager.store, &session.id, false)?;
        assert!(speech.hint(&manager.store, &session.id)?.is_none());
        Ok(())
    }
}
