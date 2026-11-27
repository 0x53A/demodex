//! Spoken replies: per-tab opt-in, `demodex.speak` items and clip playback.
//! The opt-in lives in sessionStorage, so another tab or device viewing the
//! same session never auto-plays; it can still play recorded clips manually.
use crate::client::Client;
use crate::model::text;
use demodex_protocol::Operation;
use serde_json::Value;
use std::{cell::RefCell, collections::BTreeSet, rc::Rc};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::{spawn_local, JsFuture};
use yew::prelude::*;

#[wasm_bindgen(module = "/src/speech.js")]
extern "C" {
    #[wasm_bindgen(js_name = unlockAudio)] fn unlock_audio();
    #[wasm_bindgen(js_name = playClip)] fn play_clip(url: &str, interrupt: bool, clip: &str) -> js_sys::Promise;
    #[wasm_bindgen(js_name = toggleClip)] fn toggle_clip(clip: &str) -> bool;
    #[wasm_bindgen(js_name = seekClip)] fn seek_clip(clip: &str, seconds: f64);
    #[wasm_bindgen(js_name = onPlayerState)] fn on_player_state(callback: &Closure<dyn Fn(String, bool, f64, f64)>) -> u32;
    #[wasm_bindgen(js_name = offPlayerState)] fn off_player_state(id: u32);
    #[wasm_bindgen(js_name = stopClips)] fn stop_clips();
    #[wasm_bindgen(js_name = pageVisible)] fn page_visible() -> bool;
}

/// Only clips completed this recently auto-play; catch-up batches after the
/// page was suspended must not replay stale speech.
const AUTOPLAY_WINDOW_MS: f64 = 120_000.0;

thread_local! {
    static PLAYBACK_GENERATION: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static AUTOPLAYED: RefCell<BTreeSet<String>> = RefCell::default();
}

fn key(host: &str) -> String { format!("demodex-speech:{host}") }
fn storage() -> Option<web_sys::Storage> { web_sys::window()?.session_storage().ok().flatten() }

/// Sessions with spoken replies enabled in this tab for `host`.
pub fn enabled(host: &str) -> BTreeSet<String> {
    storage().and_then(|s| s.get_item(&key(host)).ok().flatten())
        .and_then(|raw| serde_json::from_str(&raw).ok()).unwrap_or_default()
}
pub fn set_enabled(host: &str, session: &str, on: bool) -> bool {
    let mut sessions = enabled(host);
    if on { sessions.insert(session.into()); } else { sessions.remove(session); }
    storage().is_some_and(|s| s.set_item(&key(host), &serde_json::to_string(&sessions).unwrap()).is_ok())
}

/// Call synchronously inside a user gesture.
pub fn unlock() { unlock_audio(); }
pub fn stop() {
    PLAYBACK_GENERATION.with(|generation| generation.set(generation.get().wrapping_add(1)));
    stop_clips();
}

/// Register or release this connection as a listener for one session.
pub async fn listen(client: Rc<Client>, session: String, enabled: bool) -> Result<(), String> {
    client.speech_listener(session, enabled).await.map_err(|e| format!("{e:#}"))
}

/// Recorded clip ID from a completed speak tool result.
pub fn clip(item: &Value) -> Option<String> {
    if item["success"] != true { return None; }
    let result: Value = serde_json::from_str(item["contentItems"][0]["text"].as_str()?).ok()?;
    result["clip"].as_str().map(str::to_owned)
}

pub fn play(client: Rc<Client>, session: String, clip: String, interrupt: bool) -> impl Future<Output = Result<(), String>> {
    let generation = PLAYBACK_GENERATION.with(|current| current.get());
    async move {
        let clip_id = clip.clone();
        let result = client.read(Operation::ReadSpeechClip { id: session, clip }).await;
        if PLAYBACK_GENERATION.with(|current| current.get() != generation) || (!interrupt && !page_visible()) {
            return Err("Stopped".into());
        }
        let value = result.map_err(|e| format!("{e:#}"))?;
        if text(&value, "mime") != "audio/wav" { return Err("Unexpected speech clip format".into()); }
        let url = format!("data:audio/wav;base64,{}", text(&value, "dataBase64"));
        JsFuture::from(play_clip(&url, interrupt, &clip_id)).await.map(|_| ())
            .map_err(|e| e.as_string().unwrap_or_else(|| "Playback failed".into()))
    }
}

/// Auto-play clips that just completed live in the foreground session.
/// The caller checks that this tab enabled spoken replies for `session`.
pub fn autoplay(client: &Rc<Client>, session: &str, events: &[Value], onerror: Callback<String>) {
    if !page_visible() { return; }
    let now = js_sys::Date::now();
    for event in events {
        let message = &event["message"];
        if message["method"] != "item/completed" { continue; }
        let item = &message["params"]["item"];
        if !demodex_protocol::transcript::is_speech(item) { continue; }
        let Some(clip) = clip(item) else { continue };
        // dynamicToolCall items carry no completion time; the event emission time does.
        let completed = item["completedAtMs"].as_f64()
            .or_else(|| message["params"]["completedAtMs"].as_f64())
            .or_else(|| message["emittedAtMs"].as_f64());
        if !completed.is_some_and(|at| (now - at).abs() <= AUTOPLAY_WINDOW_MS) { continue; }
        if !AUTOPLAYED.with(|seen| seen.borrow_mut().insert(clip.clone())) { continue; }
        let (client, session, onerror) = (client.clone(), session.to_owned(), onerror.clone());
        let playback = play(client, session, clip, false);
        spawn_local(async move {
            if let Err(error) = playback.await {
                if error != "Superseded" && error != "Stopped" {
                    onerror.emit(if error == "NotAllowedError" { "The browser blocked automatic playback. Press Play on the spoken reply.".into() } else { format!("Spoken reply playback failed: {error}") });
                }
            }
        });
    }
}

#[derive(Properties, PartialEq)]
pub struct ItemProps { pub item: Rc<Value> }

/// Playback state of the shared player while it holds this widget's clip.
#[derive(Clone, Copy, Default, PartialEq)]
struct Playback { loaded: bool, playing: bool, time: f64, duration: f64 }

fn clock(seconds: f64) -> String {
    let total = if seconds.is_finite() && seconds > 0.0 { seconds.floor() as u64 } else { 0 };
    format!("{}:{:02}", total / 60, total % 60)
}

/// Highlighted speak call: its text, outcome and a compact audio player.
#[function_component(SpeechItem)]
pub fn speech_item(props: &ItemProps) -> Html {
    let context = use_context::<crate::links::LinkContext>().unwrap_or_default();
    let state = use_state(String::new);
    let loading = use_state(|| false);
    let playback = use_state(Playback::default);
    let item = props.item.as_ref();
    let spoken = item["arguments"]["text"].as_str().unwrap_or_default();
    let clip = clip(item);
    let recorded = item["contentItems"][0]["text"].as_str()
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .and_then(|result| result["duration_seconds"].as_f64()).unwrap_or(0.0);
    {
        let (playback, loading) = (playback.clone(), loading.clone());
        use_effect_with(clip.clone(), move |clip| {
            let mine = clip.clone().unwrap_or_default();
            let callback = Closure::<dyn Fn(String, bool, f64, f64)>::new(move |active: String, playing: bool, time: f64, duration: f64| {
                let next = if !mine.is_empty() && active == mine { Playback { loaded: true, playing, time, duration } } else { Playback::default() };
                if next.playing { loading.set(false); }
                playback.set(next);
            });
            let id = clip.is_some().then(|| on_player_state(&callback));
            move || { if let Some(id) = id { off_player_state(id); } drop(callback); }
        });
    }
    let failure = (item["success"] == false).then(|| item["contentItems"][0]["text"].as_str().unwrap_or("Speech failed").to_owned());
    let ontoggle = {
        let (state, loading, client, session, clip) = (state.clone(), loading.clone(), context.client.clone(), context.session.clone(), clip.clone());
        Callback::from(move |_| {
            let Some(clip) = clip.clone() else { return };
            if toggle_clip(&clip) { return; }
            let Some(client) = client.clone() else { return };
            unlock();
            state.set(String::new());
            loading.set(true);
            let (state, loading, session) = (state.clone(), loading.clone(), session.clone());
            let playback = play(client, session, clip, true);
            spawn_local(async move {
                let result = playback.await;
                loading.set(false);
                match result {
                    Ok(()) => state.set(String::new()),
                    Err(error) if error == "Superseded" || error == "Stopped" => state.set(String::new()),
                    Err(error) => state.set(format!("Playback failed: {error}")),
                }
            });
        })
    };
    let onseek = {
        let clip = clip.clone();
        Callback::from(move |event: InputEvent| {
            let (Some(clip), Some(input)) = (clip.as_ref(), event.target_dyn_into::<web_sys::HtmlInputElement>()) else { return };
            seek_clip(clip, input.value_as_number());
        })
    };
    let p = *playback;
    let total = if p.loaded && p.duration > 0.0 { p.duration } else { recorded };
    let time = if p.loaded { p.time } else { 0.0 };
    let percent = if total > 0.0 { (time / total * 100.0).clamp(0.0, 100.0) } else { 0.0 };
    let (glyph, label) = if *loading { ("…", "Loading spoken reply") }
        else if p.playing { ("❚❚", "Pause spoken reply") } else { ("▶", "Play spoken reply") };
    let unavailable = !p.loaded && (context.client.is_none() || !context.connected);
    html! {<div class="speech-item">
        <blockquote class="speech-text">{spoken}</blockquote>
        {if clip.is_some() {html!{
            <div class={classes!("speech-player", p.playing.then_some("playing"))}>
                <button type="button" class="speech-toggle" aria-label={label} title={label} onclick={ontoggle} disabled={unavailable || *loading}>{glyph}</button>
                <input type="range" class="speech-seek" aria-label="Spoken reply position" min="0" max={format!("{total:.3}")} step="0.01"
                    value={format!("{time:.3}")} disabled={!p.loaded} oninput={onseek}
                    style={format!("--speech-progress:{percent:.2}%")}/>
                <span class="speech-time" aria-live="off">{format!("{} / {}", clock(time), clock(total))}</span>
            </div>
        }} else if text(item,"status") == "inProgress" {html!{<div class="speech-actions"><small class="muted">{"Synthesizing…"}</small></div>}}
        else {Html::default()}}
        {if !state.is_empty() {html!{<small class="muted" role="status">{(*state).clone()}</small>}} else {Html::default()}}
        {failure.map(|f| html!{<p class="error">{f}</p>}).unwrap_or_default()}
    </div>}
}
