use anyhow::{Result, ensure};
use clap::{Parser, Subcommand};
use demodex_stt::{Audio, Reply, Request, VERSION, read, write};
use std::{path::PathBuf, sync::{Arc, Mutex}, time::{Duration, Instant}, os::unix::fs::PermissionsExt};
use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::{UnixListener, UnixStream}, sync::Semaphore};
use transcribe_cpp::{Backend, CancelToken, Model, ModelOptions, RunOptions};
#[derive(Parser)]
struct Cli { #[command(subcommand)] command: Command }
#[derive(Subcommand)]
enum Command {
    Serve {
        #[arg(long)] socket: PathBuf,
        #[arg(long)] model: PathBuf,
        /// Require this backend; never silently fall back to CPU.
        #[arg(long, default_value = "cpu")] backend: String,
        /// Unload the model after this many idle seconds, freeing (GPU) memory; 0 keeps it resident.
        #[arg(long, default_value_t = 900)] idle_unload_secs: u64,
    },
    /// SSH stdio bridge: no shell parsing of audio and no TCP listener.
    Connect { #[arg(long)] socket: PathBuf },
}
struct CancelOnDrop(CancelToken);
impl Drop for CancelOnDrop { fn drop(&mut self) { self.0.cancel(); } }
/// Loads the model on demand and drops it after an idle period. Loading and
/// unloading block, so call these only from blocking threads.
struct Models { path: PathBuf, backend: Backend, idle: Option<Duration>, state: Mutex<(Option<Arc<Model>>, Instant)> }
impl Models {
    fn get(&self) -> Result<Arc<Model>> {
        let mut state = self.state.lock().unwrap();
        state.1 = Instant::now();
        if let Some(model) = &state.0 { return Ok(model.clone()); }
        let start = Instant::now();
        let model = Arc::new(Model::load_with(&self.path, &ModelOptions { backend: self.backend, ..Default::default() })?);
        ensure!(model.arch().contains("cohere"), "This service currently supports Cohere models");
        eprintln!("STT model loaded in {:.1}s: {} on {:?}", start.elapsed().as_secs_f64(), model.arch(), model.backend());
        state.0 = Some(model.clone());
        Ok(model)
    }
    fn touch(&self) { self.state.lock().unwrap().1 = Instant::now(); }
    /// Callers hold the inference slot, so no session uses the model meanwhile.
    fn unload_if_idle(&self) {
        let mut state = self.state.lock().unwrap();
        if self.idle.is_some_and(|idle| state.0.is_some() && state.1.elapsed() >= idle) {
            state.0 = None;
            eprintln!("STT model unloaded after idle timeout");
        }
    }
}
#[tokio::main]
async fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Connect { socket } => {
            let stream = UnixStream::connect(socket).await?;
            let (mut rx, mut tx) = stream.into_split();
            // EOF on SSH stdin cancels the socket, even while inference is running.
            let mut stdin = tokio::io::stdin();
            let mut stdout = tokio::io::stdout();
            tokio::select! {
                r = tokio::io::copy(&mut stdin, &mut tx) => { r?; },
                r = tokio::io::copy(&mut rx, &mut stdout) => { r?; },
            }
            Ok(())
        }
        Command::Serve { socket, model, backend, idle_unload_secs } => {
            let backend = match backend.as_str() {
                "cpu" => Backend::Cpu,
                "vulkan" => Backend::Vulkan,
                "rocm" => Backend::Rocm,
                _ => anyhow::bail!("Backend must be cpu, vulkan or rocm"),
            };
            let idle = (idle_unload_secs > 0).then(|| Duration::from_secs(idle_unload_secs));
            let models = Arc::new(Models { path: model, backend, idle, state: Mutex::new((None, Instant::now())) });
            // Load once at startup so configuration errors fail fast; the idle timer unloads it later.
            let descriptor = {
                let models = models.clone();
                tokio::task::spawn_blocking(move || models.get().map(|m| format!("{} ({:?})", m.arch(), m.backend()))).await??
            };
            // systemd owns the private RuntimeDirectory. Refuse to replace files/sockets.
            let listener = UnixListener::bind(&socket)?;
            std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;
            eprintln!("STT ready: {descriptor}; idle unload: {idle:?}");
            let slots = Arc::new(Semaphore::new(1));
            if let Some(idle) = idle {
                let (models, slots) = (models.clone(), slots.clone());
                tokio::spawn(async move {
                    let mut tick = tokio::time::interval((idle / 4).clamp(Duration::from_secs(1), Duration::from_secs(60)));
                    loop {
                        tick.tick().await;
                        // Skip while a recording or inference holds the slot.
                        let Ok(permit) = slots.clone().try_acquire_owned() else { continue };
                        let models = models.clone();
                        let _ = tokio::task::spawn_blocking(move || { let _permit = permit; models.unload_if_idle() }).await;
                    }
                });
            }
            loop {
                let (mut stream, _) = listener.accept().await?;
                let Ok(permit) = slots.clone().try_acquire_owned() else {
                    let _ = tokio::time::timeout(Duration::from_secs(1), write(&mut stream, &Reply::Error("STT busy; try again shortly".into()))).await;
                    continue;
                };
                let (models, descriptor) = (models.clone(), descriptor.clone());
                tokio::spawn(async move {
                    let result = tokio::time::timeout(Duration::from_secs(360), serve(&mut stream, models, descriptor, permit)).await;
                    if let Err(error) = result.unwrap_or_else(|_| Err(anyhow::anyhow!("STT request timed out"))) {
                        // Errors contain no audio or transcript.
                        let _ = tokio::time::timeout(Duration::from_secs(2), write(&mut stream, &Reply::Error(error.to_string()))).await;
                    }
                    let _ = stream.shutdown().await;
                });
            }
        }
    }
}
async fn serve(stream: &mut UnixStream, models: Arc<Models>, descriptor: String, permit: tokio::sync::OwnedSemaphorePermit) -> Result<()> {
    let start = tokio::time::timeout(Duration::from_secs(10), read(stream)).await??;
    let Request::Start { version, language } = start else { anyhow::bail!("Expected Start") };
    ensure!(version == VERSION, "STT protocol mismatch");
    ensure!(demodex_stt::language_valid(&language), "Unsupported language");
    // Reload an idle-unloaded model while the user is still recording.
    let loader = { let models = models.clone(); tokio::task::spawn_blocking(move || models.get()) };
    write(stream, &Reply::Ready { model: descriptor }).await?;
    let mut audio = Audio::default();
    loop {
        match tokio::time::timeout(Duration::from_secs(15), read(stream)).await?? {
            Request::Audio { sequence, pcm } => {
                audio.push(sequence, &pcm)?;
                write(stream, &Reply::Ack).await?;
            }
            Request::Finish => break,
            _ => anyhow::bail!("Unexpected Start"),
        }
    }
    ensure!(audio.pcm.len() >= 1600, "Recording is too short");
    // Do not ask the model to invent text for digital silence.
    if audio.pcm.iter().all(|v| v.abs() < 0.0001) {
        write(stream, &Reply::Text(String::new())).await?;
        return Ok(());
    }
    let model = loader.await??;
    let cancel = CancelOnDrop(CancelToken::new());
    let token = cancel.0.clone();
    let task = tokio::task::spawn_blocking(move || -> Result<String> {
        // Keep the slot until native inference actually stops, including cancellation.
        let _permit = permit;
        let mut session = model.session()?;
        session.set_cancel_token(&token);
        let result = session.run(&audio.pcm, &RunOptions { language: Some(language), ..Default::default() })?;
        ensure!(!session.was_truncated(), "Transcription was truncated; use a shorter recording");
        drop(session);
        models.touch();
        Ok(result.text.trim().to_owned())
    });
    let mut extra = [0u8; 1];
    let text = tokio::select! {
        result = task => result??,
        _ = stream.read(&mut extra) => anyhow::bail!("Recording disconnected or cancelled"),
    };
    ensure!(text.len() <= 32_768, "Transcript exceeds limit");
    write(stream, &Reply::Text(text)).await
}
