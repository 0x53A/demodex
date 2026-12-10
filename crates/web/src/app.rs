#[path = "session_search.rs"]
mod session_search;
#[path = "new_session.rs"]
mod new_session;
#[path = "dialogs.rs"]
mod dialogs;
use dialogs::RequestOrigin;
#[path = "share.rs"]
mod share;

use crate::{
    client::{Client, Wake},
    sync::{Reads, Resource, RESOURCES},
    model::*,
};
use demodex_protocol::{Notice, Operation};
use base64::Engine;
use gloo::{events::EventListener, timers::callback::Timeout};
use serde_json::{Value, json};
use std::rc::Rc;
use wasm_bindgen::JsCast;
use web_sys::{HtmlElement, HtmlInputElement, HtmlSelectElement, HtmlTextAreaElement};
use yew::prelude::*;

fn window() -> web_sys::Window {
    web_sys::window().unwrap()
}
fn default_host() -> String {
    if option_env!("DEMODEX_STANDALONE") == Some("1") {
        String::new()
    } else {
        window().location().origin().unwrap_or_default()
    }
}
fn storage_get(key: &str) -> Option<String> {
    window()
        .session_storage()
        .ok()
        .flatten()?
        .get_item(key)
        .ok()
        .flatten()
}
fn storage_set(key: &str, value: &str) -> bool {
    window()
        .session_storage()
        .ok()
        .flatten()
        .is_some_and(|s| s.set_item(key, value).is_ok())
}
const ENTER_SENDS_KEY: &str = "demodex-enter-sends";
const ENTER_SENDS_STORAGE_ERROR: &str = "Enter sends could not be saved or synced. Browser local storage is unavailable.";
fn read_enter_sends() -> Result<Option<bool>, ()> {
    let storage = window().local_storage().map_err(|_| ())?.ok_or(())?;
    storage.get_item(ENTER_SENDS_KEY).map(|value|value.map(|v|v == "true")).map_err(|_| ())
}
fn write_enter_sends(enabled: bool) -> bool {
    window().local_storage().ok().flatten().is_some_and(|storage|
        storage.set_item(ENTER_SENDS_KEY, if enabled { "true" } else { "false" }).is_ok())
}
fn input(event: InputEvent) -> String {
    let target = event.target().unwrap();
    if let Some(input) = target.dyn_ref::<HtmlInputElement>() {
        input.value()
    } else {
        target.unchecked_into::<HtmlTextAreaElement>().value()
    }
}

pub struct App {
    voice_busy: bool,
    search: session_search::State,
    share: share::State,
    saved: Saved,
    host_input: String,
    token: String,
    hosts: Vec<String>,
    connections: Vec<Connection>,
    connection_name: String,
    connections_page: bool,
    connection_editor: bool,
    editing_connection: Option<String>,
    connection_storage_error: String,
    client: Option<Rc<Client>>,
    generation: u64,
    connected: bool,
    connecting: bool,
    retry: Option<Timeout>,
    _listeners: Vec<EventListener>,
    _cache_clock: gloo::timers::callback::Interval,
    sessions: Vec<Value>,
    project_git: Vec<Value>,
    project_git_error: String,
    runtime: Value,
    claude_usage: Value,
    environments: Vec<Value>,
    targets: Vec<Value>,
    target_selection: Value,
    targets_pending: bool,
    target_notice: String,
    current: Value,
    controls: Value,
    models: Value,
    model_error: String,
    model_serial: u64,
    new_models: Value,
    new_model_error: String,
    background: Value,
    show_background: bool,
    show_controls: bool,
    reorder_mode: bool,
    search_open: bool,
    focus_search: bool,
    search_ref: NodeRef,
    reveal_selected_session: bool,
    show_new_session: bool,
    show_saved_search: bool,
    new_target_setup: String,
    acp_share_draft: Option<(String, String)>,
    staged_ssh: Option<demodex_protocol::SshTarget>,
    dialog_epoch: u64,
    error_epoch: Option<u64>,
    show_server_settings: bool,
    show_diagnostics: bool,
    diagnostics_serial: u64,
    pending: Vec<Value>,
    queued: Vec<Value>,
    queue_error: String,
    events: Vec<Value>,
    event_count: usize,
    history_loaded: bool,
    older: Option<demodex_protocol::ConversationPageCursor>,
    older_loading: bool,
    older_serial: u64,
    older_error: String,
    prepend_scroll: Option<(i32, i32)>,
    transcript: crate::transcript::Transcript,
    conversations: crate::transcript::ConversationCache,
    reads: Reads,
    busy: bool,
    error: String,
    storage_error: String,
    enter_sends_error: String,
    receipt: String,
    saved_threads: Vec<Value>,
    saved_search_serial: u64,
    saved_search_loading: bool,
    cursor: Option<String>,
    login: Value,
    transcript_ref: NodeRef,
    prompt_ref: NodeRef,
    button_cursor: Option<u32>,
    image_ref: NodeRef,
    upload_anchor: Option<(String, String, u32, u32)>,
    upload_queue: std::collections::VecDeque<web_sys::File>,
    follow: bool,
    update_available: bool,
    updating: bool,
    update_error: String,
}

pub enum Msg {
    ToggleSearch,
    SearchQuery(String),
    SearchStart,
    SearchStop,
    SearchPage(u64, u64, String, Result<Value, String>),
    Share(share::ShareMsg),
    HostInput(String),
    Token(String),
    Connect,
    Connections,
    BackToHost,
    NewConnection,
    CloseConnectionEditor,
    History(Navigation),
    ConnectionName(String),
    UseConnection(String, bool),
    ForgetConnection(String),
    Connected(u64, Result<Rc<Client>, String>),
    Wake(u64, bool),
    Retry,
    Refresh,
    LoadOlder,
    OlderRead(u64, u64, String, Result<Value, String>),
    Read(u64, Resource, u64, String, i64, Result<Value, String>),
    Select(String),
    EditSession(String),
    Page(String),
    Controls(bool),
    ReorderMode,
    NewSession(bool),
    AcpShareDraft(Option<(String, String)>),
    NewProjectSession((String, String)),
    SavedSearch(bool),
    NewTargetSetup(String),
    StageSsh,
    RemoveStagedSsh,
    BugReportsSeen((String, i64)),
    BugReportsSeenChanged,
    ServerSettings(bool),
    Background(bool),
    Diagnostics(bool),
    DiagnosticsLoaded(u64, u64, String, Result<Vec<Value>, String>),
    LoadModels,
    ModelsLoaded(u64, u64, String, Result<Value, String>),
    LoadNewModels,
    NewModelsLoaded(u64, Result<Value, String>),
    NewModel(String),
    ControlField(String, String),
    EnterSends(bool),
    /// Spoken replies toggled in this tab for one session.
    Speech(String, bool),
    SpeechFailed(u64, String, bool, String),
    SpeechError(String),
    SyncEnterSends,
    CacheClock,
    Field(String, String),
    TargetDraft(Value),
    Draft(String),
    VoiceText(u64, String, String),
    VoiceBusy(u64, String, bool),
    InsertButton(String, String),
    ChooseAttachment,
    UploadAttachment(web_sys::File),
    UploadFiles(Vec<web_sys::File>),
    NextUpload,
    AttachmentRead(u64, String, String, bool, Result<Vec<u8>, String>),
    AnswerDraft(String, String),
    Send,
    Queue,
    Run(Operation),
    InvalidForm(String),
    Completed(u64, RequestOrigin, Operation, String, Result<Value, String>),
    LoadSaved(bool),
    SavedThreads(u64, u64, Result<Value, String>, bool),
    ChooseThread(Value),
    Answer(Value, Option<String>),
    DismissRequest(String),
    Dismiss,
    Scroll,
    Latest,
    Resize,
    Pwa,
    ApplyUpdate,
}

impl App {
    fn select_conversation(&mut self, id: String) {
        if id != self.saved.selected {
            crate::speech::stop();
            let previous = std::mem::take(&mut self.transcript);
            if self.history_loaded && !self.saved.selected.is_empty() {
                self.conversations.insert(self.saved.selected.clone(), previous, self.event_count, self.older.take());
            }
            let cached = self.conversations.take(&id);
            self.history_loaded = cached.is_some();
            (self.transcript, self.event_count, self.older) = cached.unwrap_or_default();
            self.older_serial += 1;
            self.older_loading = false;
            self.older_error.clear();
            self.prepend_scroll = None;
            self.voice_busy = false;
            self.upload_queue.clear();
            self.saved.selected = id;
        }
        self.current = self.sessions.iter()
            .find(|session| text(session, "id") == self.saved.selected)
            .cloned().unwrap_or(Value::Null);
        if !self.current.is_null() {
            self.saved.fields.insert("session_sandbox".into(), text(&self.current, "sandbox").into());
        }
        self.events.clear();
        self.pending.clear();
        self.queued.clear();
        self.queue_error.clear();
        self.target_selection = Value::Null;
        self.targets_pending = false;
        self.target_notice.clear();
        self.reads.reset(true);
        self.follow = true;
    }

    fn start_reads(&mut self, ctx: &Context<Self>) {
        let Some(client) = self.client.clone().filter(|_| self.connected) else { return; };
        for resource in RESOURCES {
            let selected = self.saved.selected.clone();
            let Some(ticket) = self.reads.start(resource, &selected) else { continue; };
            let after = self.transcript.cursor();
            let operation = match resource {
                Resource::Sessions => Operation::Sessions,
                Resource::ProjectGit => Operation::ProjectGit,
                Resource::Runtime => Operation::Runtime,
                Resource::ClaudeUsage => Operation::ClaudeUsage,
                Resource::Environments => Operation::Environments,
                Resource::Targets => Operation::Targets,
                Resource::Detail => Operation::Detail { id: selected.clone() },
                Resource::Events if !self.history_loaded => Operation::Conversation { id: selected.clone(), older: None },
                Resource::Events => Operation::Events { id: selected.clone(), after },
            };
            let generation = self.generation;
            let client = client.clone();
            ctx.link().send_future(async move {
                Msg::Read(generation, resource, ticket, selected, after,
                    client.read(operation).await.map_err(|e|format!("{e:#}")))
            });
        }
    }

    fn navigation(&self) -> Navigation {
        Navigation {
            host: self.saved.host.clone(),
            selected: self.saved.selected.clone(),
            page: self.saved.page.clone(),
            connections: self.connections_page,
        }
    }
    fn record_navigation(&mut self, replace: bool) {
        let result = (|| {
            let state =
                wasm_bindgen::JsValue::from_str(&serde_json::to_string(&self.navigation()).ok()?);
            let history = window().history().ok()?;
            if replace {
                history.replace_state_with_url(&state, "", None).ok()?;
            } else {
                history.push_state_with_url(&state, "", None).ok()?;
            }
            Some(())
        })();
        if result.is_none() {
            self.error = "Browser navigation could not be updated.".into();
        }
    }
    fn clear_host_view(&mut self) {
        self.reorder_mode = false;
        self.show_diagnostics = false;
        self.show_background = false;
        self.background = Value::Null;
        self.show_controls = false;
        self.controls = Value::Null;
        self.models = Value::Null;
        self.model_error.clear();
        self.conversations = crate::transcript::ConversationCache::default();
        self.saved.selected.clear();
        self.saved.page.clear();
        self.events.clear();
        self.event_count = 0;
        self.history_loaded = false;
        self.older = None;
        self.older_loading = false;
        self.older_serial += 1;
        self.older_error.clear();
        self.prepend_scroll = None;
        self.reads.reset(true);
        self.transcript = crate::transcript::Transcript::default();
        self.current = Value::Null;
        self.sessions.clear();
        self.project_git.clear();
        self.project_git_error.clear();
        self.saved_threads.clear();
        self.pending.clear();
        self.runtime = Value::Null;
        self.claude_usage = Value::Null;
        self.environments.clear();
        self.targets.clear();
        self.target_selection = Value::Null;
        self.receipt.clear();
        self.target_notice.clear();
        self.queued.clear();
        self.queue_error.clear();
        self.targets_pending = false;
        self.cursor = None;
        self.login = Value::Null;
    }

    fn store_hosts(&self) {
        if let Ok(Some(storage)) = window().local_storage() {
            let _ = storage.set_item("demodex-hosts", &serde_json::to_string(&self.hosts).unwrap());
        }
    }

    fn store_connections(&mut self) {
        let ok = window()
            .local_storage()
            .ok()
            .flatten()
            .is_some_and(|storage| {
                serde_json::to_string(&self.connections)
                    .ok()
                    .is_some_and(|value| storage.set_item("demodex-connections", &value).is_ok())
            });
        self.connection_storage_error = if ok {
            String::new()
        } else {
            "Connections could not be saved on this device. They will be lost when you close the app.".into()
        };
    }
    fn persist(&mut self) -> bool {
        let mut saved = self.saved.clone();
        dialogs::discard_saved_dialogs(&mut saved);
        let ok = serde_json::to_string(&saved)
            .ok()
            .is_some_and(|s| storage_set("demodex-rust-view", &s));
        self.storage_error = if ok {
            String::new()
        } else {
            "Drafts could not be saved. Copy them before reloading.".into()
        };
        ok
    }
    /// Per-tab spoken-reply opt-in. Hidden unless the daemon configures TTS.
    fn speech_toggle(&self, ctx: &Context<Self>) -> Html {
        if self.runtime["speech"]["configured"] != true { return Html::default(); }
        let id = self.saved.selected.clone();
        let speech = &self.controls["speech"];
        let on = crate::speech::enabled(&self.saved.host).contains(&id);
        let supported = speech["tool"] == true;
        let listeners = speech["listeners"].as_u64().unwrap_or_default();
        let others = listeners.saturating_sub(on as u64);
        let title = if !supported {
            "This thread was started before spoken replies existed; start a new session to use them".to_owned()
        } else {
            format!("Ask the agent to also speak short replies; auto-plays in this tab only while visible (limit {} characters){}",
                self.runtime["speech"]["max_characters"].as_u64().unwrap_or_default(),
                if others > 0 { format!(" · enabled in {others} other viewer(s)") } else { String::new() })
        };
        html!{<label class="checkbox composer-speech" {title}><input type="checkbox" checked={on} disabled={!supported || !self.connected}
            onchange={ctx.link().callback(move |e: Event| {
                let enabled = e.target_unchecked_into::<HtmlInputElement>().checked();
                // Unlock audio inside the gesture so later replies can auto-play.
                if enabled { crate::speech::unlock(); }
                Msg::Speech(id.clone(), enabled)
            })}/>{"Speak replies"}{if others > 0 && !on {html!{<small class="muted">{" · on elsewhere"}</small>}} else {Html::default()}}</label>}
    }

    fn can_send(&self) -> bool {
        let status = text(&self.current, "status");
        self.connected
            && !self.voice_busy
            && !self.busy
            && !self.current.is_null()
            && self.current["archived"] != true
            && !self.saved.selected.is_empty()
            && !matches!(status, "disconnected" | "connecting")
            // ACP steers an active turn, but waits for permission answers.
            && !(self.current["acp"].is_object()
                && (status == "waiting"
                    || self.pending.iter().any(|p| text(p, "state") == "pending")))
            && !self.saved.draft().trim().is_empty()
    }
    fn token_key(&self) -> String {
        format!("demodex-token:{}", self.saved.host)
    }
    fn close_connection_editor(&mut self) {
        self.connection_editor = false;
        // Until Save and connect is submitted, edits must not replace the
        // credentials used to reconnect the currently selected server.
        if !self.connecting {
            self.editing_connection = None;
            if let Some(connection) = self.connections.iter().find(|c| c.url == self.saved.host) {
                self.host_input = connection.url.clone();
                self.token = connection.token.clone();
                self.connection_name = connection.name.clone();
            }
        }
    }
    fn upload_attachment(&mut self, ctx: &Context<Self>, file: web_sys::File) {
        if self.busy || !self.connected || self.saved.selected.is_empty() {
            self.error = if self.busy {
                "Wait for the current request before attaching a file"
            } else {
                "Open a connected session before attaching a file"
            }
            .into();
            return;
        }
        if file.size() > 32.0 * 1024.0 * 1024.0 {
            self.error = "Files are limited to 32 MiB".into();
            self.upload_queue.clear();
        } else {
            let draft = self.saved.draft();
            let end = draft.encode_utf16().count() as u32;
            let (start, end) = self
                .prompt_ref
                .cast::<HtmlTextAreaElement>()
                .map(|el| {
                    (
                        el.selection_start().ok().flatten().unwrap_or(end),
                        el.selection_end().ok().flatten().unwrap_or(end),
                    )
                })
                .unwrap_or((end, end));
            let id = self.saved.selected.clone();
            self.upload_anchor = Some((id.clone(), draft, start, end));
            self.busy = true;
            self.error.clear();
            let generation = self.generation;
            ctx.link().send_future(async move {
                let name = file.name();
                let image = file.size() > 0.0 && file.size() <= 32.0 * 1024.0 * 1024.0 && matches!(file.type_().as_str(), "image/png" | "image/jpeg" | "image/gif" | "image/webp");
                let result = wasm_bindgen_futures::JsFuture::from(file.array_buffer())
                    .await
                    .map(|buffer| js_sys::Uint8Array::new(&buffer).to_vec())
                    .map_err(|_| "Could not read the file".to_owned());
                Msg::AttachmentRead(generation, id, name, image, result)
            });
        }
    }

    fn request(&mut self, ctx: &Context<Self>, operation: Operation) {
        let origin = RequestOrigin {
            epoch: self.dialog_epoch,
            ssh: if matches!(operation, Operation::CreateSession { .. }) { self.staged_ssh.clone() } else { None },
        };
        self.request_from(ctx, operation, origin);
    }
    fn request_from(&mut self, ctx: &Context<Self>, operation: Operation, origin: RequestOrigin) {
        let Some(client) = self.client.clone().filter(|_| self.connected) else {
            self.error = "Connect to a host first".into();
            return;
        };
        if self.busy {
            return;
        }
        self.busy = true;
        self.error.clear();
        self.error_epoch = None;
        let generation = self.generation;
        let id = uuid::Uuid::new_v4().to_string();
        if operation.is_mutation() {
            self.receipt = id.clone();
            self.saved
                .receipts
                .insert(self.saved.host.clone(), id.clone());
            self.persist();
        }
        ctx.link().send_future(async move {
            let result = client
                .call(operation.clone(), id.clone())
                .await
                .map_err(|e| format!("{e:#}"));
            Msg::Completed(generation, origin, operation, id, result)
        });
    }
    fn pwa(&mut self) {
        let state = js_sys::Reflect::get(&window(), &"demodexPwaState".into()).unwrap_or_default();
        self.update_available = js_sys::Reflect::get(&state, &"available".into())
            .ok()
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        self.updating = js_sys::Reflect::get(&state, &"applying".into())
            .ok()
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        self.update_error = js_sys::Reflect::get(&state, &"error".into())
            .ok()
            .and_then(|v| v.as_string())
            .unwrap_or_default();
    }
    fn field(&self, ctx: &Context<Self>, name: &str, label: &str, placeholder: &str) -> Html {
        let key = name.to_owned();
        use crate::ui::Rule;
        let rule=if name=="thread_id" {Rule::Required}
            else if name=="cwd" {Rule::OptionalPath}
            else if name.ends_with("_cwd") {Rule::Path}
            else if name.ends_with("_port") {Rule::Port}
            else if matches!(name,"target_url") {Rule::ExecutorUrl}
            else if name.ends_with("_destination") || name=="container_image" {Rule::Required}
            else if matches!(name,"new_session_name"|"session_name") {Rule::OptionalName}
            else if name.ends_with("_name") {Rule::Name}
            else {Rule::Text};
        html! {<label>{label.to_owned()}<crate::ui::Input kind={if name=="target_url"{"url"}else{"text"}} value={self.saved.field(name)} aria_label={label.to_owned()} placeholder={placeholder.to_owned()} {rule} oninput={ctx.link().callback(move |e|Msg::Field(key.clone(),input(e)))}/></label>}
    }
    fn sandbox(&self, ctx: &Context<Self>, key: &str, label: &str) -> Html {
        let name = key.to_owned();
        let selected = self.saved.field(key);
        let disabled = key == "session_sandbox"
            && (self.busy
                || !self.connected
                || active(text(&self.current, "status"))
                || self.pending.iter().any(|p| text(p, "state") == "pending"));
        html! {<><label for={key.to_owned()}>{label.to_owned()}</label><select id={key.to_owned()} disabled={disabled} onchange={ctx.link().callback(move |e:Event|Msg::Field(name.clone(),e.target_unchecked_into::<HtmlSelectElement>().value()))}>
            <option value="" selected={selected.is_empty()}>{"Codex default / saved policy"}</option>
            <option value="read-only" selected={selected=="read-only"}>{"Read-only"}</option>
            <option value="workspace-write" selected={selected=="workspace-write"}>{"Workspace-write"}</option>
            <option value="danger-full-access" selected={selected=="danger-full-access"}>{"Danger-full-access"}</option>
        </select></>}
    }
    fn button(&self, ctx: &Context<Self>, label: &str, operation: Operation) -> Html {
        html! {<button type="button" disabled={self.busy||!self.connected} onclick={ctx.link().callback(move |_|Msg::Run(operation.clone()))}>{label.to_owned()}</button>}
    }
    fn checked_button(
        &self,
        ctx: &Context<Self>,
        label: &str,
        operation: Result<Operation, String>,
    ) -> Html {
        html! {<button type="button" disabled={self.busy||!self.connected} onclick={ctx.link().callback(move |_|operation.clone().map_or_else(Msg::InvalidForm,Msg::Run))}>{label.to_owned()}</button>}
    }
}

impl Component for App {
    type Message = Msg;
    type Properties = ();
    fn create(ctx: &Context<Self>) -> Self {
        let mut saved: Saved = storage_get("demodex-rust-view")
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_else(|| {
                Saved::legacy(
                    storage_get("demodex-view")
                        .and_then(|s| serde_json::from_str(&s).ok())
                        .unwrap_or_default(),
                    default_host(),
                )
            });
        let mut enter_sends_error = String::new();
        match read_enter_sends() {
            Ok(Some(enabled)) => saved.enter_sends = enabled,
            Ok(None) => {
                // Preserve an existing tab's preference when upgrading.
                if !write_enter_sends(saved.enter_sends) { enter_sends_error = ENTER_SENDS_STORAGE_ERROR.into(); }
            }
            Err(()) => enter_sends_error = ENTER_SENDS_STORAGE_ERROR.into(),
        }
        let push_route=crate::notifications::route();
        if let Some(route)=&push_route {
            // A push opens a new page; keep draft state for the previous server.
            if saved.host != route.host {
                saved.switch_host(route.host.clone());
            }
            saved.selected = route.selected.clone();
        }
        // Dialogs are closed after reload. Restore conversation drafts/receipts,
        // but discard legacy persisted form drafts for every host.
        dialogs::discard_saved_dialogs(&mut saved);
        // Retain the existing token when migrating a same-origin Svelte installation.
        let hosts = window()
            .local_storage()
            .ok()
            .flatten()
            .and_then(|s| s.get_item("demodex-hosts").ok().flatten())
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        let connections: Vec<Connection> = window()
            .local_storage()
            .ok()
            .flatten()
            .and_then(|s| s.get_item("demodex-connections").ok().flatten())
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        let token = storage_get(&format!("demodex-token:{}", saved.host))
            .or_else(|| {
                if saved.host == window().location().origin().unwrap_or_default() {
                    storage_get("demodex-token")
                } else {
                    None
                }
            })
            .or_else(|| connections.iter().find(|c| c.url == saved.host).map(|c| c.token.clone()))
            .unwrap_or_default();
        let connection_name = connections
            .iter()
            .find(|c| c.url == saved.host)
            .map(|c| c.name.clone())
            .unwrap_or_default();
        let foreground = ctx.link().clone();
        let pwa = ctx.link().clone();
        let navigation = ctx.link().clone();
        let resize = ctx.link().clone();
        let preferences = ctx.link().clone();
        let listeners = vec![
            EventListener::new(&window(), "storage", move |event| {
                if let Some(event) = event.dyn_ref::<web_sys::StorageEvent>()
                    && event.key().as_deref().is_none_or(crate::bug_reports::is_seen_key)
                    && event.storage_area() == window().local_storage().ok().flatten()
                {
                    preferences.send_message(Msg::BugReportsSeenChanged);
                }
                if let Some(event) = event.dyn_ref::<web_sys::StorageEvent>()
                    && event.key().as_deref().is_none_or(|key|key == ENTER_SENDS_KEY)
                    && event.storage_area() == window().local_storage().ok().flatten()
                {
                    // Read the current value rather than an older queued event.
                    preferences.send_message(Msg::SyncEnterSends);
                }
            }),
            EventListener::new(&window(), "resize", move |_| resize.send_message(Msg::Resize)),
            EventListener::new(&window(), "popstate", move |event| {
                if let Some(route) = event
                    .dyn_ref::<web_sys::PopStateEvent>()
                    .and_then(|e| e.state().as_string())
                    .and_then(|s| serde_json::from_str::<Navigation>(&s).ok())
                {
                    navigation.send_message(Msg::History(route));
                }
            }),
            EventListener::new(&window(), "online", move |_| {
                foreground.send_message(Msg::Retry)
            }),
            EventListener::new(&window(), "demodex-update-state", move |_| {
                pwa.send_message(Msg::Pwa)
            }),
        ];
        let cache_clock = ctx.link().clone();
        let mut app = Self {
            search: session_search::State::default(),
            _cache_clock: gloo::timers::callback::Interval::new(60_000, move || cache_clock.send_message(Msg::CacheClock)),
            share: share::State::default(),
            host_input: saved.host.clone(),
            saved,
            token,
            hosts,
            connections,
            connection_name,
            connections_page: true,
            connection_editor: false,
            editing_connection: None,
            connection_storage_error: String::new(),
            client: None,
            generation: 0,
            connected: false,
            connecting: false,
            retry: None,
            _listeners: listeners,
            sessions: vec![],
            project_git: vec![],
            project_git_error: String::new(),
            runtime: Value::Null,
            claude_usage: Value::Null,
            environments: vec![],
            targets: vec![],
            target_selection: Value::Null,
            targets_pending: false,
            target_notice: String::new(),
            current: Value::Null,
            controls: Value::Null,
            models: Value::Null,
            model_error: String::new(),
            model_serial: 0,
            new_models: Value::Null,
            new_model_error: String::new(),
            background: Value::Null,
            show_background: false,
            show_controls: false,
            reorder_mode: false,
            search_open: false,
            focus_search: false,
            search_ref: NodeRef::default(),
            reveal_selected_session: false,
            show_new_session: false,
            show_saved_search: false,
            new_target_setup: String::new(),
            acp_share_draft: None,
            staged_ssh: None,
            dialog_epoch: 0,
            error_epoch: None,
            voice_busy: false,
            show_server_settings: false,
            show_diagnostics: false,
            diagnostics_serial: 0,
            pending: vec![],
            queued: vec![],
            queue_error: String::new(),
            events: vec![],
            event_count: 0,
            history_loaded: false,
            older: None,
            older_loading: false,
            older_serial: 0,
            older_error: String::new(),
            prepend_scroll: None,
            transcript: crate::transcript::Transcript::default(),
            conversations: crate::transcript::ConversationCache::default(),
            reads: Reads::default(),
            busy: false,
            error: String::new(),
            storage_error: String::new(),
            enter_sends_error,
            receipt: String::new(),
            saved_threads: vec![],
            saved_search_serial: 0,
            saved_search_loading: false,
            cursor: None,
            login: Value::Null,
            transcript_ref: NodeRef::default(),
            prompt_ref: NodeRef::default(),
            button_cursor: None,
            image_ref: NodeRef::default(),
            upload_anchor: None,
            upload_queue: Default::default(),
            follow: true,
            update_available: false,
            updating: false,
            update_error: String::new(),
        };
        share::startup(ctx);
        app.pwa();
        let restored = push_route.or_else(|| window()
            .history()
            .ok()
            .and_then(|h| h.state().ok())
            .and_then(|s| s.as_string())
            .and_then(|s| serde_json::from_str::<Navigation>(&s).ok()));
        if let Some(route) = &restored {
            if route.host == app.saved.host {
                app.connections_page = route.connections;
                app.saved.selected = route.selected.clone();
                app.saved.page = route.page.clone();
            }
        }
        // Settings are transient overlays, including for legacy saved page routes.
        app.saved.page.clear();
        app.record_navigation(true);
        if let Some(id) = app.saved.receipts.get(&app.saved.host) {
            app.receipt = id.clone();
            app.error="A previous command may have been accepted. Check its receipt before sending it again.".into();
        }
        if !app.saved.host.is_empty() && restored.as_ref().is_none_or(|route| !route.connections) {
            ctx.link().send_message(Msg::Connect);
        }
        app
    }
    fn update(&mut self, ctx: &Context<Self>, msg: Msg) -> bool {
        let previous_dialogs = self.dialogs();
        let previous_navigation = self.navigation();
        let navigates = matches!(
            &msg,
            Msg::Connections
                | Msg::BackToHost
                | Msg::Select(_)
                | Msg::Page(_)
                | Msg::Connected(_, Ok(_))
        );
        match msg {
            Msg::ToggleSearch => {
                if !self.search.query.is_empty() {
                    self.search_open = true;
                } else {
                    self.search_open = !self.search_open;
                }
                self.focus_search = self.search_open;
            }
            Msg::SearchQuery(query) => {
                self.search.reset(query);
                self.reorder_mode = false;
            }
            Msg::SearchStart => {
                if !self.connected || self.search.loading || self.search.query.trim().is_empty() { return false; }
                self.search.reset(self.search.query.clone());
                self.search.full = true;
                self.search.loading = true;
                self.search.pending = self.sessions.iter().map(|s|text(s,"id").to_owned()).collect();
                self.search.total = self.search.pending.len();
                self.search_next(ctx, None);
            }
            Msg::SearchStop => {
                self.search.serial += 1;
                self.search.loading = false;
                self.search.errors.push("Search stopped; results are incomplete.".into());
            }
            Msg::SearchPage(generation, serial, id, result) => {
                if generation != self.generation || serial != self.search.serial { return false; }
                match result {
                    Ok(value) => {
                        if value["matched"] == true { self.search.matches.insert(id); }
                        else if !value["older"].is_null() {
                            match serde_json::from_value(value["older"].clone()) {
                                Ok(older) => { self.search_next(ctx, Some(older)); return true; }
                                Err(error) => self.search.errors.push(format!("Invalid search cursor: {error}")),
                            }
                        }
                    }
                    Err(error) => {
                        let name = self.sessions.iter().find(|s|text(s,"id")==id).map(crate::overview::title).unwrap_or(&id);
                        self.search.errors.push(format!("{name}: {error}"));
                    }
                }
                self.search.pending.pop();
                self.search_next(ctx, None);
            }
            Msg::Share(msg) => self.share_update(ctx, msg),
            Msg::History(route) => {
                if route.connections || route.host != self.saved.host {
                    crate::speech::stop();
                }
                self.new_target_setup.clear();
                self.show_server_settings = false;
                self.voice_busy = false;
                self.show_new_session = false;
                self.show_diagnostics = false;
                self.show_background = false;
                self.background = Value::Null;
                self.show_controls = false;
                self.controls = Value::Null;
                self.models = Value::Null;
                self.model_error.clear();
                if self.connecting {
                    self.generation += 1;
                self.voice_busy = false;
                    self.search.reset(String::new());
                    self.connecting = false;
                    self.retry = None;
                }
                self.close_connection_editor();
                if route.host != self.saved.host {
                    // A previous host's session IDs must never be sent to the
                    // current daemon. Return to explicit connection selection.
                    self.connections_page = true;
                    self.record_navigation(true);
                } else {
                    self.connections_page = route.connections;
                    self.select_conversation(route.selected);
                    self.saved.page.clear();
                    ctx.link().send_message(Msg::Refresh);
                }
            }
            Msg::SavedSearch(open) => {
                self.show_saved_search = open;
                if open { ctx.link().send_message(Msg::LoadSaved(false)); }
            }
            Msg::NewTargetSetup(kind) => self.new_target_setup = kind,
            Msg::StageSsh => {
                self.staged_ssh = Some(self.new_ssh_payload());
                self.new_target_setup.clear();
            }
            Msg::RemoveStagedSsh => self.staged_ssh = None,
            Msg::NewProjectSession((target, path)) => {
                if target.is_empty() {
                    self.staged_ssh = None;
                    self.saved.fields.insert("new_targets".into(), "[]".into());
                    self.saved.fields.insert("resume_session".into(), "false".into());
                    ctx.link().send_message(Msg::NewSession(true));
                    return true;
                }
                let Some(known) = self.targets.iter().find(|known|text(known,"id") == target) else {
                    self.error = "This executor is no longer registered. Choose a target from New Session.".into();
                    return true;
                };
                self.staged_ssh = None;
                self.saved.fields.insert("resume_session".into(), "false".into());
                if known["kind"] == "ssh" && !known["owner"].is_null() {
                    self.staged_ssh = Some(demodex_protocol::SshTarget {
                        name:text(known,"name").into(), destination:text(known,"destination").into(), cwd:path,
                        port:known["port"].as_u64().map(|p|p as u16),
                        identity_file:known["identity_file"].as_str().map(String::from),
                        known_hosts_file:known["known_hosts_file"].as_str().map(String::from),
                    });
                    self.saved.fields.insert("new_targets".into(), "[]".into());
                } else {
                    self.saved.fields.insert("new_targets".into(), json!([{"id":target,"cwd":path}]).to_string());
                }
                // This picker remains explicit and reviewable before Create.
                if matches!(text(known,"kind"), "ssh"|"container") {
                    self.saved.fields.insert("new_sandbox".into(), "danger-full-access".into());
                }
                ctx.link().send_message(Msg::NewSession(true));
            }
            Msg::NewSession(open) => {
                if !open { self.share.creating = false; }
                self.show_saved_search = false;
                self.new_target_setup.clear();
                let was_open = self.show_new_session;
                self.show_new_session = open;
                if open {
                    // Reopening reevaluates quota-aware defaults; a manual pick
                    // applies to the dialog in which it was made.
                    if self.saved.field("new_model_choice") == "manual" && !was_open {
                        self.saved.fields.remove("new_model_choice");
                    }
                    self.initialize_new_sandbox();
                    self.saved.fields.remove("thread_id");
                    self.show_controls = false;
                    self.show_background = false;
                    self.show_diagnostics = false;
                    ctx.link().send_message(Msg::LoadNewModels);
                    ctx.link().send_message(Msg::Refresh);
                }
            }
            Msg::Connections => {
                crate::speech::stop();
                self.new_target_setup.clear();
                self.show_controls = false;
                self.show_background = false;
                self.show_diagnostics = false;
                self.show_new_session = false;
                self.connections_page = true;
            }
            Msg::BackToHost => {
                self.connections_page = false;
                self.close_connection_editor();
                ctx.link().send_message(Msg::Retry);
            }
            Msg::NewConnection => {
                if self.connecting || self.busy { return false; }
                self.host_input = if self.connections.is_empty() { self.saved.host.clone() } else { String::new() };
                self.token.clear();
                self.connection_name.clear();
                self.editing_connection = None;
                self.connection_editor = true;
            }
            Msg::CloseConnectionEditor => {
                self.close_connection_editor();
                ctx.link().send_message(Msg::Retry);
            }
            Msg::ConnectionName(value) => self.connection_name = value,
            Msg::UseConnection(url, connect) => {
                if self.connecting || self.busy {
                    return false;
                }
                if let Some(connection) = self.connections.iter().find(|c| c.url == url) {
                    self.host_input = connection.url.clone();
                    self.token = connection.token.clone();
                    self.connection_name = connection.name.clone();
                    self.editing_connection = None;
                    if connect {
                        ctx.link().send_message(Msg::Connect);
                    } else {
                        self.editing_connection = Some(url);
                        self.connection_editor = true;
                    }
                }
            }
            Msg::ForgetConnection(url) => {
                if self.connecting || self.busy {
                    return false;
                }
                self.connections.retain(|c| c.url != url);
                self.hosts.retain(|host| host != &url);
                self.store_hosts();
                if let Ok(Some(storage)) = window().session_storage() {
                    let _ = storage.remove_item(&format!("demodex-token:{url}"));
                    if url == window().location().origin().unwrap_or_default() {
                        let _ = storage.remove_item("demodex-token");
                    }
                }
                if url == self.saved.host {
                    self.clear_host_view();
                    self.saved.switch_host(String::new());
                    self.upload_queue.clear();
                    self.upload_anchor = None;
                    self.connections_page = true;
                    crate::speech::stop();
                    self.generation += 1;
                    self.voice_busy = false;
                    self.search.reset(String::new());
                    self.retry = None;
                    self.client = None;
                    self.connected = false;
                    self.reads.reset(false);
                    self.record_navigation(true);
                }
                if url == self.host_input.trim().trim_end_matches('/') {
                    self.host_input.clear();
                    self.token.clear();
                    self.connection_name.clear();
                }
                self.store_connections();
            }
            Msg::HostInput(value) => {
                if self.connecting || self.busy {
                    return false;
                }
                self.host_input = value;
                if self.connection_editor { return true; }
                self.token = storage_get(&format!(
                    "demodex-token:{}",
                    self.host_input.trim_end_matches('/')
                ))
                .unwrap_or_default();
                let connection = self
                    .connections
                    .iter()
                    .find(|c| c.url == self.host_input.trim().trim_end_matches('/'));
                self.connection_name = connection.map(|c| c.name.clone()).unwrap_or_default();
                if let Some(connection) = connection {
                    self.token = connection.token.clone();
                }
            }
            Msg::Token(value) => {
                if self.connecting || self.busy {
                    return false;
                }
                self.token = value;
            }
            Msg::Connect => {
                if self.connecting {
                    return false;
                }
                let host = self.host_input.trim().trim_end_matches('/').to_owned();
                self.upload_queue.clear();
                self.upload_anchor = None;
                if host != self.saved.host {
                    self.clear_host_view();
                }
                crate::speech::stop();
                self.saved.switch_host(host.clone());
                self.generation += 1;
                self.voice_busy = false;
                    self.search.reset(String::new());
                self.client = None;
                self.connected = false;
                self.connecting = true;
                self.reads.reset(false);
                self.older_loading = false;
                self.older_serial += 1;
                self.saved_search_loading = false;
                self.busy = false;
                self.upload_anchor = None;
                self.retry = None;
                let generation = self.generation;
                let token = self.token.clone();
                let link = ctx.link().clone();
                ctx.link().send_future(async move {
                    match Client::connect(&host, token).await {
                        Ok((client, mut rx)) => {
                            wasm_bindgen_futures::spawn_local(async move {
                                while let Some(wake) = rx.recv().await {
                                    let closed = matches!(wake, Wake::Closed);
                                    link.send_message(Msg::Wake(generation, closed));
                                    if closed {
                                        break;
                                    }
                                }
                            });
                            Msg::Connected(generation, Ok(client))
                        }
                        Err(error) => Msg::Connected(generation, Err(format!("{error:#}"))),
                    }
                });
            }
            Msg::Connected(generation, result) => {
                if generation != self.generation {
                    return false;
                }
                self.connecting = false;
                match result {
                    Ok(client) => {
                        self.connections_page = false;
                        self.connection_editor = false;
                        if let Some(old_url) = self.editing_connection.take() {
                            if old_url != self.saved.host {
                                self.connections.retain(|c| c.url != old_url);
                                self.hosts.retain(|host| host != &old_url);
                                self.store_hosts();
                                if let Ok(Some(storage)) = window().session_storage() {
                                    let _ = storage.remove_item(&format!("demodex-token:{old_url}"));
                                    if old_url == window().location().origin().unwrap_or_default() {
                                        let _ = storage.remove_item("demodex-token");
                                    }
                                }
                            }
                        }
                        let connection = Connection {
                            name: self.connection_name.trim().to_owned(),
                            url: self.saved.host.clone(),
                            token: self.token.clone(),
                        };
                        if let Some(existing) = self
                            .connections
                            .iter_mut()
                            .find(|c| c.url == connection.url)
                        {
                            *existing = connection;
                        } else {
                            self.connections.push(connection);
                        }
                        self.store_connections();
                        if self.receipt.is_empty() {
                            self.error.clear();
                        }
                        // Listener registrations belong to the connection; restore
                        // this tab's opt-ins on every new connection.
                        for id in crate::speech::enabled(&self.saved.host) {
                            let (client, link) = (client.clone(), ctx.link().clone());
                            wasm_bindgen_futures::spawn_local(async move {
                                if let Err(error) = crate::speech::listen(client, id.clone(), true).await {
                                    link.send_message(Msg::SpeechFailed(generation, id, true, error));
                                }
                            });
                        }
                        self.client = Some(client);
                        self.connected = true;
                        storage_set(&self.token_key(), &self.token);
                        if !self.hosts.contains(&self.saved.host) {
                            self.hosts.push(self.saved.host.clone());
                            self.store_hosts();
                        }
                        ctx.link().send_message(Msg::Refresh);
                    }
                    Err(error) => {
                        if self.hosts.contains(&self.saved.host)
                            && !error.contains("Access token")
                            && !error.contains("Protocol mismatch")
                        {
                            let link = ctx.link().clone();
                            self.retry =
                                Some(Timeout::new(5000, move || link.send_message(Msg::Retry)));
                        }
                        self.error = error;
                    }
                }
            }
            Msg::Wake(generation, closed) => {
                if generation != self.generation {
                    return false;
                }
                if closed {
                    self.upload_queue.clear();
                    self.upload_anchor = None;
                    crate::speech::stop();
                    if self.error.is_empty() {
                        self.error = "Connection to the host was lost. Reconnecting automatically; commands will not be replayed. Check Tailscale and the browser's local-network permissions if it cannot reconnect.".into();
                    }
                    self.connected = false;
                    self.client = None;
                    self.reads.reset(false);
                    self.busy = false;
                    let link = ctx.link().clone();
                    self.retry = Some(Timeout::new(3000, move || link.send_message(Msg::Retry)));
                } else if let Some(client) = &self.client {
                    for notice in client.take_notices() {
                        self.reads.notice(notice, &self.saved.selected);
                    }
                }
            }
            Msg::Retry => {
                if self.connection_editor || self.saved.host.is_empty() {
                    return false;
                }
                if self.host_input.trim_end_matches('/') != self.saved.host {
                    return false;
                }
                if !self.connected && !self.connecting {
                    ctx.link().send_message(Msg::Connect)
                } else if self.connected {
                    ctx.link().send_message(Msg::Refresh)
                }
            }
            Msg::Refresh => {
                self.reads.notice(Notice::Changed, &self.saved.selected);
            }
            Msg::LoadOlder => {
                if self.older_loading { return false; }
                let Some(older) = self.older.clone() else { return false; };
                let Some(client) = self.client.clone().filter(|_|self.connected) else { return false; };
                self.older_loading = true;
                self.older_error.clear();
                self.older_serial += 1;
                let serial = self.older_serial;
                let generation = self.generation;
                let id = self.saved.selected.clone();
                ctx.link().send_future(async move {
                    let result = client.read(Operation::Conversation { id:id.clone(), older:Some(older) }).await.map_err(|e|format!("{e:#}"));
                    Msg::OlderRead(generation, serial, id, result)
                });
            }
            Msg::OlderRead(generation, serial, id, result) => {
                if generation != self.generation || serial != self.older_serial || id != self.saved.selected { return false; }
                self.older_loading = false;
                match result.and_then(|value|serde_json::from_value::<demodex_protocol::ConversationSnapshot>(value).map_err(|e|e.to_string())) {
                    Ok(page) => {
                        if self.older.as_ref().is_none_or(|older|older.through != page.cursor) {
                            self.older_error = "Conversation page cursor changed; reload this conversation.".into();
                        } else {
                            self.prepend_scroll = self.transcript_ref.cast::<HtmlElement>().map(|el|(el.scroll_top(),el.scroll_height()));
                            self.follow = false;
                            self.transcript.prepend(&page.items);
                            self.older = page.older;
                        }
                    }
                    Err(error) => self.older_error = error,
                }
            }
            Msg::Read(generation, resource, ticket, selected, after, result) => {
                if generation != self.generation || !self.reads.finish(resource, ticket) {
                    return false;
                }
                if resource.session() && selected != self.saved.selected { return false; }
                match result {
                    Ok(value) => match resource {
                        Resource::Sessions => {
                            self.sessions = array(&value);
                            let current = self.sessions.iter()
                                .find(|session| text(session, "id") == self.saved.selected)
                                .cloned().unwrap_or(Value::Null);
                            let previous = text(&self.current, "sandbox");
                            let next = text(&current, "sandbox");
                            if !current.is_null() && (self.current.is_null() || previous != next) {
                                self.saved.fields.insert("session_sandbox".into(), next.into());
                            }
                            // Session metadata has its own fast read. A detail response
                            // may have captured an older status before awaiting Codex.
                            self.current = current;
                        },
                        Resource::ClaudeUsage => {
                            self.claude_usage = value;
                            if self.show_new_session { self.apply_default_model(); }
                        },
                        Resource::Runtime => {
                            self.runtime = value;
                            if self.show_new_session {
                                self.initialize_new_sandbox();
                                self.apply_default_model();
                            }
                            if !self.runtime["account"].is_null() { self.login = Value::Null; }
                        }
                        Resource::ProjectGit => {
                            self.project_git = array(&value);
                            self.project_git_error.clear();
                        },
                        Resource::Environments => self.environments = array(&value),
                        Resource::Targets => self.targets = array(&value),
                        Resource::Detail => {
                            self.target_selection = value["target_selection"].clone();
                            self.targets_pending = value["targets_pending"] == true;
                            if value["controls"]["connected"] == true && self.controls["connected"] != true {
                                ctx.link().send_message(Msg::LoadModels);
                            }
                            self.controls = value["controls"].clone();
                            self.background = value["background"].clone();
                            self.pending = array(&value["pending"]);
                            self.queued = array(&value["queued"]);
                            self.queue_error = text(&value, "queue_error").into();
                        }
                        Resource::Events => {
                            let cursor = self.transcript.cursor();
                            if after != cursor {
                                self.reads.invalidate(Resource::Events);
                            } else if !self.history_loaded {
                                if let Ok(page) = serde_json::from_value::<demodex_protocol::ConversationSnapshot>(value) {
                                    self.transcript = crate::transcript::Transcript::restore(&page.items, page.cursor);
                                    self.event_count = page.event_count as usize;
                                    self.older = page.older;
                                    self.history_loaded = true;
                                    self.reads.invalidate(Resource::Events);
                                } else { self.error = "Invalid conversation response".into(); }
                            } else if let Some(batch) = value.as_array() {
                                let incoming: Vec<_> = batch.iter().filter(|v|v["seq"].as_i64().unwrap_or(0)>cursor).cloned().collect();
                                if crate::transcript::needs_history_reload(self.older.is_some(), &incoming) {
                                    // Old IDs outside the loaded page must not become new
                                    // messages at the tail when a session resumes.
                                    self.history_loaded = false;
                                    self.older = None;
                                    self.older_serial += 1;
                                    self.older_loading = false;
                                    self.older_error.clear();
                                    self.prepend_scroll = None;
                                    self.reads.invalidate(Resource::Events);
                                } else if !incoming.is_empty() {
                                    self.transcript.append(&incoming);
                                    if let Some(client) = &self.client
                                        && crate::speech::enabled(&self.saved.host).contains(&self.saved.selected)
                                    {
                                        crate::speech::autoplay(client, &self.saved.selected, &incoming, ctx.link().callback(Msg::SpeechError));
                                    }
                                    self.event_count += incoming.len();
                                    // Render each page before fetching the next, rather than
                                    // buffering an entire history behind one snapshot.
                                    if batch.len() == 500 { self.reads.invalidate(Resource::Events); }
                                }
                            } else { self.error = "Invalid event response".into(); }
                        }
                    },
                    Err(error) => {
                        self.reads.failed(resource);
                        if resource == Resource::ClaudeUsage {
                            self.claude_usage = json!({"connected":true,"error":"Claude usage unavailable"});
                        } else if resource == Resource::ProjectGit {
                            self.project_git_error = error;
                        } else {
                            self.error = error;
                        }
                    }
                }
            }
            Msg::EditSession(id) => {
                ctx.link().send_message_batch(vec![Msg::Select(id), Msg::Controls(true)]);
            }
            Msg::Select(id) => {
                self.new_target_setup.clear();
                self.show_new_session = false;
                self.show_controls = false;
                self.controls = Value::Null;
                self.background = Value::Null;
                self.models = Value::Null;
                self.model_error.clear();
                self.select_conversation(id);
                self.saved.page.clear();
                ctx.link().send_message(Msg::Refresh);
            }
            Msg::BugReportsSeen((server, latest)) => {
                crate::bug_reports::mark_seen(&server, latest);
            }
            Msg::BugReportsSeenChanged => {}
            Msg::ServerSettings(open) => {
                self.new_target_setup.clear();
                self.show_server_settings = open && self.connected;
                self.show_new_session = false;
                self.show_controls = false;
                self.show_background = false;
                self.show_diagnostics = false;
                if open { ctx.link().send_message(Msg::Refresh); }
            }
            Msg::Page(page) => {
                self.saved.page = page;
                self.select_conversation(String::new());
                ctx.link().send_message(Msg::Refresh);
            }
            Msg::TargetDraft(value) => {
                self.saved.fields.insert(
                    format!("target-draft:{}", self.saved.selected),
                    value.to_string(),
                );
            }
            Msg::Speech(id, enabled) => {
                if !crate::speech::set_enabled(&self.saved.host, &id, enabled) {
                    self.error = "Spoken replies could not be saved: browser session storage is unavailable.".into();
                    return true;
                }
                if !enabled { crate::speech::stop(); }
                if let Some(client) = self.client.clone() {
                    let (link, generation) = (ctx.link().clone(), self.generation);
                    wasm_bindgen_futures::spawn_local(async move {
                        if let Err(error) = crate::speech::listen(client, id.clone(), enabled).await {
                            link.send_message(Msg::SpeechFailed(generation, id, enabled, error));
                        }
                    });
                }
            }
            Msg::SpeechFailed(generation, id, enabled, error) => {
                if generation != self.generation { return false; }
                crate::speech::set_enabled(&self.saved.host, &id, !enabled);
                if enabled && id == self.saved.selected { crate::speech::stop(); }
                self.error = format!("Spoken replies could not be {}: {error}", if enabled {"enabled"} else {"disabled"});
            }
            Msg::SpeechError(error) => self.error = error,
            Msg::EnterSends(enabled) => {
                self.saved.enter_sends = enabled;
                self.enter_sends_error = if write_enter_sends(enabled) { String::new() } else { ENTER_SENDS_STORAGE_ERROR.into() };
            }
            Msg::CacheClock => {
                if self.connected {
                    self.reads.invalidate(Resource::ProjectGit);
                    self.reads.invalidate(Resource::ClaudeUsage);
                }
            },
            Msg::SyncEnterSends => {
                match read_enter_sends() {
                    Ok(value) => {
                        self.saved.enter_sends = value.unwrap_or(false);
                        self.enter_sends_error.clear();
                    }
                    Err(()) => self.enter_sends_error = ENTER_SENDS_STORAGE_ERROR.into(),
                }
            }
            Msg::Field(name, value) => {
                if name == "new_acp_vm" {
                    self.acp_share_draft = None;
                    self.saved.fields.remove("new_acp_cwd");
                }
                if matches!(name.as_str(), "new_effort" | "new_tier") { self.saved.fields.insert("new_model_choice".into(), "manual".into()); }
                if name == "session_view"
                    && (self.saved.field("session_view") == "flat") != (value == "flat")
                {
                    self.reveal_selected_session = !self.saved.selected.is_empty();
                }
                if name == "session_sort" { self.reorder_mode = false; }
                if name == "search" {
                    // A cursor belongs to the submitted query. Editing invalidates
                    // both its results and any response still in flight.
                    self.saved_search_serial += 1;
                    self.saved_search_loading = false;
                    self.saved_threads.clear();
                    self.cursor = None;
                }
                if name == "resume_session" && value == "true" { self.saved.fields.remove("thread_id"); }
                self.saved.fields.insert(name, value);
            }
            Msg::AcpShareDraft(draft) => self.acp_share_draft = draft,
            Msg::Background(open) => {
                self.show_background = open;
                self.show_controls = false;
                self.show_diagnostics = false;
                if open {
                    ctx.link().send_message(Msg::Refresh);
                }
            }
            Msg::Diagnostics(open) => {
                self.show_background = false;
                self.show_diagnostics = open;
                self.diagnostics_serial += 1;
                let serial = self.diagnostics_serial;
                self.show_controls = false;
                if open && let Some(client) = self.client.clone() {
                    self.events.clear();
                    let id = self.saved.selected.clone();
                    let generation = self.generation;
                    let end = self.transcript.cursor();
                    ctx.link().send_future(async move {
                        let result = async {
                            let mut events = Vec::new();
                            loop {
                                let after = events.last().and_then(|v: &Value|v["seq"].as_i64()).unwrap_or(0);
                                let value = client.read(Operation::Events { id: id.clone(), after }).await.map_err(|e|format!("{e:#}"))?;
                                let batch = value.as_array().ok_or("Invalid event response")?;
                                events.extend(batch.iter().filter(|v|v["seq"].as_i64().unwrap_or(0) <= end).cloned());
                                if batch.len() < 500 || batch.last().and_then(|v|v["seq"].as_i64()).is_none_or(|seq| seq >= end || seq <= after) { break; }
                            }
                            Ok(events)
                        }.await;
                        Msg::DiagnosticsLoaded(generation, serial, id, result)
                    });
                }
            }
            Msg::DiagnosticsLoaded(generation, serial, id, result) => {
                if generation != self.generation || serial != self.diagnostics_serial || id != self.saved.selected || !self.show_diagnostics { return false; }
                match result { Ok(events) => self.events = events, Err(error) => self.error = error }
            }
            Msg::ReorderMode => {
                self.reorder_mode = !self.reorder_mode;
                if self.reorder_mode { self.saved.fields.insert("session_sort".into(), "manual".into()); }
            }
            Msg::Controls(open) => {
                self.show_diagnostics = false;
                self.show_background = false;
                self.show_controls = open;
                if open {
                    self.saved.fields.insert("session_sandbox".into(), text(&self.current, "sandbox").into());
                    ctx.link().send_message(Msg::LoadModels);
                }
            }
            Msg::LoadModels => {
                if let Some(client) = self.client.clone().filter(|_| self.connected) {
                    let generation = self.generation;
                    let id = self.saved.selected.clone();
                    self.model_serial += 1;
                    let serial = self.model_serial;
                    ctx.link().send_future(async move {
                        Msg::ModelsLoaded(
                            generation,
                            serial,
                            id.clone(),
                            client
                                .read(Operation::Models { id })
                                .await
                                .map_err(|e| format!("{e:#}")),
                        )
                    });
                } else {
                    self.model_error = "Connect to the server to load available models.".into();
                }
            }
            Msg::ModelsLoaded(generation, serial, id, result) => {
                if generation != self.generation || id != self.saved.selected || serial != self.model_serial {
                    return false;
                }
                match result {
                    Ok(models) => {
                        self.models = models;
                        self.model_error.clear();
                    }
                    Err(error) => {
                        self.models = Value::Null;
                        self.model_error = error;
                    }
                }
            }
            Msg::LoadNewModels => {
                if let Some(client) = self.client.clone().filter(|_| self.connected) {
                    let generation = self.generation;
                    self.new_models = Value::Null;
                    self.new_model_error.clear();
                    ctx.link().send_future(async move {
                        Msg::NewModelsLoaded(
                            generation,
                            client
                                .read(Operation::RuntimeModels)
                                .await
                                .map_err(|e| format!("{e:#}")),
                        )
                    });
                } else {
                    self.new_model_error = "Connect to the server to load available models.".into();
                }
            }
            Msg::NewModelsLoaded(generation, result) => {
                if generation != self.generation {
                    return false;
                }
                match result {
                    Ok(value) => {
                        self.new_models = value;
                        self.new_model_error.clear();
                        self.apply_default_model();
                    }
                    Err(error) => {
                        self.new_models = Value::Null;
                        self.new_model_error = error;
                    }
                }
            }
            Msg::NewModel(model) => {
                self.saved.fields.insert("new_model_choice".into(), "manual".into());
                self.saved.fields.remove("new_model_note");
                self.saved.fields.insert("new_model".into(), model.clone());
                let effort = array(&self.new_models["data"])
                    .iter()
                    .find(|entry| text(entry, "model") == model)
                    .map(|entry| text(entry, "defaultReasoningEffort"))
                    .unwrap_or("")
                    .to_owned();
                self.saved.fields.insert("new_effort".into(), effort);
                self.saved.fields.insert("new_tier".into(), String::new());
            }
            Msg::ControlField(name, value) => {
                let prefix = format!("control:{}:", self.saved.selected);
                if name == "model"
                    && let Some(model) = array(&self.models["data"])
                        .iter()
                        .find(|m| text(m, "model") == value)
                {
                    self.saved.fields.insert(
                        format!("{prefix}effort"),
                        text(model, "defaultReasoningEffort").into(),
                    );
                    let tier = text(model, "defaultServiceTier");
                    self.saved.fields.insert(
                        format!("{prefix}tier"),
                        if tier == "default" {
                            String::new()
                        } else {
                            tier.into()
                        },
                    );
                }
                self.saved.fields.insert(format!("{prefix}{name}"), value);
            }
            Msg::ChooseAttachment => {
                if let Some(input) = self.image_ref.cast::<HtmlInputElement>() {
                    input.click();
                }
            }
            Msg::UploadFiles(files) => {
                if !self.connected || self.saved.selected.is_empty() {
                    self.error = "Open a connected session before attaching files".into();
                    return true;
                }
                self.upload_queue.extend(files);
                if !self.busy { ctx.link().send_message(Msg::NextUpload); }
            }
            Msg::NextUpload => {
                if !self.busy && let Some(file) = self.upload_queue.pop_front() {
                    self.upload_attachment(ctx, file);
                }
            }
            Msg::UploadAttachment(file) => self.upload_attachment(ctx, file),
            Msg::AttachmentRead(generation, id, name, image, result) => {
                if generation != self.generation || !self.connected {
                    return false;
                }
                self.busy = false;
                match result {
                    Ok(bytes) => self.request(ctx, if image { Operation::UploadImage { id, bytes } } else { Operation::UploadFile { id, name, data: base64::engine::general_purpose::STANDARD.encode(bytes) } }),
                    Err(error) => {
                        self.error = error;
                        self.upload_anchor = None;
                        self.upload_queue.clear();
                    }
                }
            }
            Msg::InsertButton(key, text) => {
                if key != self.saved.key() { return false; }
                let draft = self.saved.draft();
                let cursor = self.prompt_ref.cast::<HtmlTextAreaElement>()
                    .and_then(|el| el.selection_start().ok().flatten())
                    .unwrap_or(draft.encode_utf16().count() as u32);
                let (draft, cursor) = crate::rich_messages::insert_button(&draft, cursor, &text);
                self.saved.drafts.insert(key, draft);
                self.button_cursor = Some(cursor);
            }
            Msg::VoiceBusy(generation, key, busy) => {
                if generation == self.generation && key == self.saved.key() { self.voice_busy = busy; }
            }
            Msg::VoiceText(generation, key, text) => {
                if generation == self.generation && key == self.saved.key() {
                    let mut draft = self.saved.draft();
                    if !draft.is_empty() && !draft.ends_with('\n') { draft.push('\n'); }
                    draft.push_str(&crate::voice::tag_transcript(&text));
                    self.saved.drafts.insert(key, draft);
                }
            }
            Msg::Draft(value) => {
                self.saved.drafts.insert(self.saved.key(), value);
            }
            Msg::AnswerDraft(name, value) => {
                self.saved.answers.insert(name, value);
            }
            action @ (Msg::Send | Msg::Queue) => {
                let queue = matches!(action, Msg::Queue);
                let draft = self.saved.draft();
                let command = draft.split_whitespace().next().unwrap_or("");
                if queue && command.starts_with('/') && !command[1..].contains('/') {
                    self.error =
                        "Slash commands cannot be queued. Use Send to open session controls."
                            .into();
                } else if matches!(command, "/ps" | "/stop") && draft.trim() == command {
                    self.saved.drafts.remove(&self.saved.key());
                    ctx.link().send_message(Msg::Background(true));
                } else if matches!(command, "/model" | "/goal" | "/status" | "/help") {
                    if command != "/goal" && draft.trim() != command {
                        self.error = format!(
                            "Use {command} on its own to open session controls. Nothing was sent to Codex."
                        );
                    } else {
                        if command == "/goal" && draft.trim().len() > command.len() {
                            self.saved.fields.insert(
                                format!("control:{}:objective", self.saved.selected),
                                draft.trim()[command.len()..].trim().into(),
                            );
                        }
                        self.saved.drafts.remove(&self.saved.key());
                        ctx.link().send_message(Msg::Controls(true));
                    }
                } else if command.starts_with('/') && !command[1..].contains('/') {
                    self.error="This slash command is not supported here. Use /model, /goal, /status, /ps, /stop, or /help. Nothing was sent to Codex.".into();
                } else if self.can_send() {
                    if queue {
                        if active(text(&self.current, "status")) {
                            self.request(
                                ctx,
                                Operation::QueuePrompt {
                                    id: self.saved.selected.clone(),
                                    text: self.saved.draft(),
                                },
                            );
                        }
                    } else {
                        self.request(
                            ctx,
                            Operation::Prompt {
                                id: self.saved.selected.clone(),
                                text: self.saved.draft(),
                            },
                        );
                    }
                }
            }
            Msg::Run(operation) => {
                let confirmation = match &operation {
                    Operation::DeleteEnvironment { id } => {
                        let name = self.environments.iter().find(|vm| vm["id"] == *id).map(|vm|text(vm,"name")).unwrap_or(id);
                        Some(format!("Permanently delete VM ‘{name}’ and all files on its disk? Conversations are preserved. This cannot be undone."))
                    }
                    Operation::DetachEnvironmentExecutors { .. } => Some("Detach this VM from every session, including saved and pending selections? Connected sessions must be idle and will disconnect. Conversations and other executors are preserved; reconnect explicitly afterward.".into()),
                    _ => None,
                };
                if let Some(message) = confirmation {
                    if !web_sys::window().is_some_and(|window| window.confirm_with_message(&message).unwrap_or(false)) {
                        return false;
                    }
                }
                if matches!(
                    operation,
                    Operation::RegisterSshTarget { .. }
                        | Operation::RegisterSessionSshTarget { .. }
                        | Operation::CreateContainer { .. }
                        | Operation::CheckSshTarget { .. }
                        | Operation::ReconnectSshTarget { .. }
                        | Operation::ForgetTarget { .. }
                ) {
                    self.target_notice.clear();
                }
                self.request(ctx, operation)
            }
            Msg::Completed(generation, origin, operation, id, result) => {
                if generation != self.generation {
                    return false;
                }
                self.busy = false;
                let same_dialog = origin.epoch == self.dialog_epoch;
                let notice = match &operation {
                    Operation::Prompt { id, .. } => Notice::Session { id: id.clone(), state: true },
                    _ => Notice::Changed,
                };
                match result {
                    Ok(value) => {
                        if operation.is_mutation() {
                            self.receipt.clear();
                            self.saved.receipts.remove(&self.saved.host);
                        }
                        match operation {
                            Operation::SetDefaultSandbox { sandbox } => {
                                self.runtime["default_sandbox"] = json!(sandbox);
                            }
                            Operation::RenameSession { id, .. } if same_dialog => {
                                self.saved.fields.remove(&format!("rename:{id}"));
                            }
                            Operation::CreateSession { .. } => {
                                if same_dialog && self.share.creating {
                                    if origin.ssh.is_some() { self.share.created = Some(text(&value, "id").into()); }
                                    else { ctx.link().send_message(Msg::Share(share::ShareMsg::Choose(text(&value,"id").into(),true))); }
                                }
                                if same_dialog {
                                    ctx.link().send_message(Msg::Select(text(&value, "id").into()));
                                }
                                if let Some(input) = origin.ssh {
                                    // Submitted SSH belongs to this operation, not a later form.
                                    self.request_from(ctx, Operation::RegisterSessionSshTarget {
                                        id: text(&value, "id").into(), input,
                                    }, RequestOrigin { epoch: origin.epoch, ssh: None });
                                }
                            }
                            Operation::RegisterSessionSshTarget { ref id, .. } if self.share.created.as_ref()==Some(id) => {
                                ctx.link().send_message(Msg::Share(share::ShareMsg::Choose(id.clone(),true)));
                            }
                            Operation::HostSession { .. }
                            | Operation::ExternalSession { .. }
                            | Operation::CreateTerminalSession { .. }
                            | Operation::CreateAcpSession { .. }
                            | Operation::EnvironmentSession { .. } if same_dialog => {
                                ctx.link()
                                    .send_message(Msg::Select(text(&value, "id").into()));
                                if self.share.creating { ctx.link().send_message(Msg::Share(share::ShareMsg::Choose(text(&value,"id").into(),true))); }
                                for key in ["session_name", "thread_id", "cwd"] {
                                    self.saved.fields.remove(key);
                                }
                            }
                            Operation::CreateEnvironment { .. } if same_dialog => {
                                if self.show_new_session && self.new_target_setup == "vm" {
                                    let mut targets = self.new_session_targets();
                                    targets.push(json!({"id":format!("vm-{}",text(&value,"id")),"cwd":"/workspace"}));
                                    self.saved.fields.insert("new_targets".into(),json!(targets).to_string());
                                    self.new_target_setup.clear();
                                }
                                self.new_target_setup.clear();
                                self.target_notice = "VM created and started. Select it in a session's Execution targets.".into();
                            }
                            Operation::UpdateEnvironment { id, .. } if same_dialog && self.show_new_session => {
                                self.reads.supersede(Resource::Environments);
                                if let Some(vm) = self.environments.iter_mut().find(|vm| vm["id"] == id) {
                                    *vm = value;
                                }
                                if same_dialog && self.acp_share_draft.as_ref().is_some_and(|(vm, _)| vm == &id) {
                                    self.acp_share_draft = None;
                                }
                            }
                            Operation::CreateContainer { .. } if same_dialog => {
                                if self.show_new_session && self.new_target_setup == "container" {
                                    let mut targets = self.new_session_targets();
                                    targets.push(json!({"id":format!("container-{}",text(&value,"id")),"cwd":"/workspace"}));
                                    self.saved.fields.insert("new_targets".into(),json!(targets).to_string());
                                    self.new_target_setup.clear();
                                }
                                self.new_target_setup.clear();
                                self.target_notice = "Container created and started. Select it in a session's Execution targets.".into();
                                self.saved.fields.remove("container_name");
                            }
                            Operation::SelectTargets { id, .. } | Operation::ChangeTargets { id, .. } if same_dialog => {
                                self.saved.fields.remove(&format!("target-draft:{id}"));
                            }
                            Operation::CheckSshTarget { .. } if same_dialog => {
                                self.target_notice = "SSH connection verified.".into();
                            }
                            Operation::ReconnectSshTarget { .. } if same_dialog => {
                                self.target_notice="SSH executor replaced. Reconnect each attached session to use it.".into();
                            }
                            Operation::RegisterSshTarget { .. } if same_dialog => {
                                self.new_target_setup.clear();
                                self.target_notice="Shared SSH executor verified and registered.".into();
                                for key in ["name","destination","port","identity","known_hosts","cwd"] {
                                    self.saved.fields.remove(&format!("shared_ssh_{key}"));
                                }
                            }
                            Operation::RegisterSessionSshTarget { .. } if same_dialog => {
                                if self.new_target_setup == "session-ssh" { self.new_target_setup.clear(); }
                                self.target_notice="SSH target verified and attached. Send a message to apply it before resuming a goal or queue.".into();
                                for key in [
                                    "ssh_name",
                                    "ssh_destination",
                                    "ssh_port",
                                    "ssh_identity",
                                    "ssh_known_hosts",
                                    "ssh_cwd",
                                ] {
                                    self.saved.fields.remove(key);
                                }
                            }
                            Operation::RegisterTarget { .. } if same_dialog => {
                                self.new_target_setup.clear();
                                for key in ["target_name", "target_url", "target_cwd"] {
                                    self.saved.fields.remove(key);
                                }
                            }
                            Operation::Prompt { id, text }
                            | Operation::QueuePrompt { id, text } => {
                                let key = format!("{}:{id}", self.saved.host);
                                if self.saved.drafts.get(&key) == Some(&text) {
                                    self.saved.drafts.remove(&key);
                                }
                            }
                            Operation::UploadImage { ref id, .. } | Operation::UploadFile { ref id, .. } => {
                                let attachment_name = match &operation { Operation::UploadFile { name, .. } => Some(name.as_str()), _ => None };
                                let key = format!("{}:{id}", self.saved.host);
                                let current =
                                    self.saved.drafts.get(&key).cloned().unwrap_or_default();
                                let path = text(&value, "path");
                                let draft = match self.upload_anchor.take() {
                                    Some((session, original, start, end))
                                        if session == *id && original == current =>
                                    {
                                        insert_attachment_path(&current, path, attachment_name, start, end)
                                    }
                                    _ => insert_attachment_path(&current, path, attachment_name, u32::MAX, u32::MAX),
                                };
                                self.saved.drafts.insert(key, draft);
                                ctx.link().send_message(Msg::NextUpload);
                            }
                            Operation::Archive { id, archived: true }
                                if id == self.saved.selected =>
                            {
                                ctx.link().send_message(Msg::Page(String::new()));
                            }
                            Operation::Login => self.login = value,
                            Operation::Model { id, .. } if same_dialog => {
                                for field in ["model", "effort", "tier"] {
                                    self.saved.fields.remove(&format!("control:{id}:{field}"));
                                }
                            }
                            Operation::SetSubagentLimit { id, .. } if same_dialog => {
                                self.saved.fields.remove(&format!("control:{id}:max_subagents"));
                            }
                            Operation::SetContextWindow { id, .. } if same_dialog => {
                                self.saved.fields.remove(&format!("control:{id}:context_window"));
                            }
                            Operation::Goal { id, input } if same_dialog => {
                                // Status actions do not submit the objective/budget draft.
                                // Pausing or resuming must leave those unsaved edits intact.
                                if matches!(input.action.as_str(), "save" | "start") {
                                    for field in ["objective", "budget"] {
                                        self.saved.fields.remove(&format!("control:{id}:{field}"));
                                    }
                                }
                            }
                            Operation::Receipt { .. } => {
                                if value["state"] == "completed" {
                                    self.saved.receipts.remove(&self.saved.host);
                                    self.receipt.clear();
                                }
                                self.error =
                                    serde_json::to_string_pretty(&value).unwrap_or_default()
                            }
                            _ => {}
                        }
                    }
                    Err(error) => {
                        if matches!(operation, Operation::UploadImage { .. } | Operation::UploadFile { .. }) {
                            self.upload_anchor = None;
                            self.upload_queue.clear();
                        }
                        self.error = error;
                        self.error_epoch = Some(origin.epoch);
                        if same_dialog {
                            // Failed SSH attempts are never offered as a retry draft.
                            match operation {
                                Operation::RegisterSessionSshTarget { .. } => self.clear_setup("session-ssh"),
                                Operation::RegisterSshTarget { .. } => self.clear_setup("shared-ssh"),
                                _ => {}
                            }
                        }
                        if operation.is_mutation() {
                            self.receipt = id;
                        }
                    }
                }
                self.reads.notice(notice, &self.saved.selected);
            }
            Msg::LoadSaved(more) => {
                if !self.show_saved_search { return false; }
                if more && (self.saved_search_loading || self.cursor.is_none()) {
                    return false;
                }
                if let Some(client) = self.client.clone() {
                    self.saved_search_serial += 1;
                    self.saved_search_loading = true;
                    let serial = self.saved_search_serial;
                    if !more {
                        self.saved_threads.clear();
                        self.cursor = None;
                    }
                    let cursor = if more { self.cursor.clone() } else { None };
                    let search = self.saved.field("search");
                    let generation = self.generation;
                    ctx.link().send_future(async move {
                        Msg::SavedThreads(
                            generation,
                            serial,
                            client
                                .read(Operation::SavedThreads { cursor, search })
                                .await
                                .map_err(|e| format!("{e:#}")),
                            more,
                        )
                    });
                }
            }
            Msg::SavedThreads(generation, serial, result, more) => {
                if generation != self.generation || serial != self.saved_search_serial || !self.show_saved_search {
                    return false;
                }
                self.saved_search_loading = false;
                match result {
                    Ok(value) => {
                        if !more {
                            self.saved_threads.clear();
                        }
                        self.saved_threads.extend(array(&value["data"]));
                        self.cursor = value["nextCursor"].as_str().map(String::from);
                    }
                    Err(error) => self.error = error,
                }
            }
            Msg::ChooseThread(thread) => {
                self.saved
                    .fields
                    .insert("thread_id".into(), text(&thread, "id").into());
                let name = thread["name"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| text(&thread, "preview"));
                self.saved
                    .fields
                    .insert("session_name".into(), name.chars().take(120).collect());
                self.saved.fields.insert("cwd".into(), text(&thread,"cwd").into());
                self.show_saved_search = false;
            }
            Msg::Answer(pending, decision) => {
                let key = text(&pending, "key").to_owned();
                let method = text(&pending, "method");
                let result = if method == "session/request_permission" {
                    match decision.as_deref() {
                        Some("__cancel__") | None => json!({"outcome": {"outcome": "cancelled"}}),
                        Some(option_id) => json!({"outcome": {"outcome": "selected", "optionId": option_id}}),
                    }
                } else if let Some(decision) = decision {
                    json!({"decision":decision})
                } else if method == "item/tool/requestUserInput" {
                    let mut answers = serde_json::Map::new();
                    for question in array(&pending["params"]["questions"]) {
                        let id = text(&question, "id");
                        let value = self.saved.answer(&key, id);
                        if value.trim().is_empty() {
                            self.error = "Answer each question explicitly before sending".into();
                            return true;
                        }
                        answers.insert(id.into(), json!({"answers":[value]}));
                    }
                    json!({"answers":answers})
                } else {
                    match serde_json::from_str(
                        &self
                            .saved
                            .answers
                            .get(&format!("{}:{key}:raw", self.saved.host))
                            .cloned()
                            .unwrap_or_default(),
                    ) {
                        Ok(v) => v,
                        Err(error) => {
                            self.error = error.to_string();
                            return true;
                        }
                    }
                };
                self.request(
                    ctx,
                    Operation::Answer {
                        id: self.saved.selected.clone(),
                        key,
                        result: demodex_protocol::CodexRecord(result),
                    },
                );
            }
            Msg::InvalidForm(error) => { self.error = error; self.error_epoch = None; },
            Msg::DismissRequest(key) => {
                if self.pending.iter().any(|p| text(p, "key") == key && text(p, "state") == "unavailable") {
                    self.saved.dismiss_request(&key);
                }
            }
            Msg::Dismiss => self.error.clear(),
            Msg::Resize => return self.follow,
            Msg::Latest => {
                self.follow = true;
            }
            Msg::Scroll => {
                if let Some(el) = self.transcript_ref.cast::<HtmlElement>() {
                    let follow = el.scroll_height() - el.client_height() - el.scroll_top() <= 1;
                    if self.follow != follow {
                        self.follow = follow;
                        return true;
                    }
                }
                return false;
            }
            Msg::Pwa => self.pwa(),
            Msg::ApplyUpdate => {
                if !self.busy
                    && self.persist()
                    && let Ok(function) =
                        js_sys::Reflect::get(&window(), &"demodexApplyUpdate".into())
                    && let Some(function) = function.dyn_ref::<js_sys::Function>()
                {
                    let _ = function.call0(&window());
                }
            }
        }
        self.start_reads(ctx);
        if navigates {
            self.show_new_session = false;
            self.new_target_setup.clear();
            self.show_server_settings = false;
            self.show_background = false;
            self.show_controls = false;
            self.show_diagnostics = false;
        }
        if navigates && self.navigation() != previous_navigation {
            self.record_navigation(false);
        }
        self.finish_dialogs(previous_dialogs);
        self.persist();
        true
    }
    fn rendered(&mut self, _ctx: &Context<Self>, _first: bool) {
        if self.focus_search {
            self.focus_search = false;
            if let Some(input) = self.search_ref.cast::<HtmlInputElement>() { let _ = input.focus(); }
        }
        if let Some(cursor) = self.button_cursor.take()
            && let Some(el) = self.prompt_ref.cast::<HtmlTextAreaElement>() {
            let _ = el.focus();
            let _ = el.set_selection_range(cursor, cursor);
        }
        if std::mem::take(&mut self.reveal_selected_session)
            && let Some(document) = window().document()
            && let Ok(Some(sidebar)) = document.query_selector(".layout > aside")
            && let Ok(sidebar) = sidebar.dyn_into::<HtmlElement>()
            && let Ok(Some(selected)) = sidebar.query_selector(".session.chosen")
        {
            // Reveal archived selections too. Only scroll the sidebar, leaving
            // the conversation and keyboard focus where the user left them.
            let mut ancestor = selected.parent_element();
            while let Some(element) = ancestor {
                if element == *sidebar { break; }
                if element.tag_name() == "DETAILS" {
                    let _ = element.set_attribute("open", "");
                }
                ancestor = element.parent_element();
            }
            let viewport = sidebar.get_bounding_client_rect();
            let row = selected.get_bounding_client_rect();
            let top = viewport.top() + f64::from(sidebar.client_top());
            let bottom = top + f64::from(sidebar.client_height());
            // The pinned controls cover the top of the sidebar's scrollport.
            let top = sidebar.query_selector(".session-sidebar-header").ok().flatten()
                .map(|header| top.max(header.get_bounding_client_rect().bottom()))
                .unwrap_or(top);
            let delta = if row.top() < top {
                row.top() - top
            } else if row.bottom() > bottom {
                (row.bottom() - bottom).min(row.top() - top)
            } else {
                0.0
            };
            sidebar.set_scroll_top(sidebar.scroll_top() + delta.round() as i32);
        }
        if let Some((top, height)) = self.prepend_scroll.take()
            && let Some(el) = self.transcript_ref.cast::<HtmlElement>()
        {
            el.set_scroll_top(top + el.scroll_height() - height);
        } else if self.follow
            && let Some(el) = self.transcript_ref.cast::<HtmlElement>()
        {
            el.set_scroll_top(el.scroll_height());
        }
    }
    fn view(&self, ctx: &Context<Self>) -> Html {
        let detail = !self.saved.selected.is_empty();
        html! {<>
                    <header class="app-header">
                        <a href="./" class="brand">{"// DEMODEX"}</a>
                        <div class="connection-actions"><button onclick={ctx.link().callback(|_|Msg::Connections)}>{"Connections"}</button></div>
                        <div class="current-server"><span class={classes!("indicator",(!self.connected).then_some("disconnected"))}>{if self.connected{"connected to"}else if self.connecting{"connecting to"}else{"disconnected from"}}</span><strong title={self.saved.host.clone()}>{self.connections.iter().find(|c|c.url==self.saved.host).map(|c|if c.name.is_empty(){c.url.clone()}else{c.name.clone()}).unwrap_or_else(||if self.saved.host.is_empty(){"No server".into()}else{self.saved.host.clone()})}</strong></div>
                        <div class="usage-overview">
                        {crate::usage::weekly(&self.runtime,self.connected)}
                        {crate::usage::claude(&self.claude_usage,self.connected)}
                        {crate::usage::antigravity(&self.runtime, &self.environments, self.connected, self.busy,
                            ctx.link().callback(|id| Msg::Run(Operation::RefreshAntigravityUsage { id })))}
                        {if self.connected{html!{<button class="server-settings-toggle" onclick={ctx.link().callback(|_|Msg::ServerSettings(true))} aria-label="Server settings" title={if crate::bug_reports::has_new(&self.runtime["bug_reports"]) {"New bug reports"} else {"Server settings"}}>{"Server settings"}{if crate::bug_reports::has_new(&self.runtime["bug_reports"]) {html!{<span class="bug-report-dot" role="status" aria-label="New bug reports" title="New bug reports">{"●"}</span>}} else {Html::default()}}</button>}}else{Html::default()}}
                        </div>
                    </header>
                    {if self.connections_page {html!{<crate::modal::Modal title="Connections" compact=true onclose={ctx.link().callback(|_|Msg::BackToHost)}>
                        <crate::ui::Group class="connections" title="Saved servers">
                            <p class="muted">{"Saved on this device, including access tokens. Select a connection to connect."}</p>
                            {for self.connections.iter().map(|connection|{
                                let url = connection.url.clone(); let edit = url.clone(); let remove = url.clone();
                                html!{<div class="connection" key={connection.url.clone()}>
                                    <button class="connection-open" title={connection.url.clone()} disabled={self.connecting||self.busy} onclick={ctx.link().callback(move |_|Msg::UseConnection(url.clone(),true))}>
                                        <strong>{if connection.name.is_empty(){connection.url.clone()}else{connection.name.clone()}}</strong>
                                        <small>{connection.url.clone()}</small>
                                    </button>
                                    <button disabled={self.connecting||self.busy} title={format!("Edit {}",connection.url)} onclick={ctx.link().callback(move |_|Msg::UseConnection(edit.clone(),false))}>{"Edit"}</button>
                                    <button disabled={self.connecting||self.busy} title={format!("Delete {}",connection.url)} onclick={ctx.link().callback(move |_|Msg::ForgetConnection(remove.clone()))}>{"Delete"}</button>
                                </div>}
                            })}
                            <crate::ui::AddButton disabled={self.connecting||self.busy} onclick={ctx.link().callback(|_|Msg::NewConnection)}>{"+ connection"}</crate::ui::AddButton>
                        </crate::ui::Group>
                        {if !self.connection_editor{self.modal_error(ctx)}else{Html::default()}}
                    </crate::modal::Modal>}}else{Html::default()}}
                    {if self.connections_page && self.connection_editor {html!{<crate::modal::Modal title={if self.editing_connection.is_some(){"Edit connection"}else{"Add connection"}} compact=true onclose={ctx.link().callback(|_|Msg::CloseConnectionEditor)}>
                        <crate::ui::Form class="connection-form" onsubmit={ctx.link().callback(|e:SubmitEvent|{e.prevent_default();Msg::Connect})} actions={html!{<button type="submit" class="primary" disabled={self.connecting||self.busy}>{if self.connecting{"Connecting…"}else{"Save and connect"}}</button>}}>
                            <crate::ui::Group title="Server"><label>{"Connection name (optional)"}<input disabled={self.connecting||self.busy} value={self.connection_name.clone()} oninput={ctx.link().callback(|e|Msg::ConnectionName(input(e)))}/></label>
                            <label>{"Host URL"}<crate::ui::Input required=true kind="url" disabled={self.connecting||self.busy} value={self.host_input.clone()} oninput={ctx.link().callback(|e|Msg::HostInput(input(e)))} aria_label="Host URL" rule={crate::ui::Rule::HostUrl}/></label>
                            </crate::ui::Group><crate::ui::Group title="Authentication"><label>{"Access token (optional with Tailscale)"}<input disabled={self.connecting||self.busy} type="password" value={self.token.clone()} oninput={ctx.link().callback(|e|Msg::Token(input(e)))}/></label>
                            <p class="muted">{"Leave blank to use your Tailscale identity. Connections are saved after a successful connection."}</p>
                            </crate::ui::Group>
                        </crate::ui::Form>
                        {self.modal_error(ctx)}
                    </crate::modal::Modal>}}else{Html::default()}}
                    {if self.show_server_settings {html!{<crate::modal::Modal title="Server settings" compact=true onclose={ctx.link().callback(|_|Msg::ServerSettings(false))}>
                        <p>{if self.runtime["voice"]["configured"] == true {"Voice input: configured · recordings retained on this server, including cancelled audio"} else {"Voice input: not configured"}}</p>
                        {self.environment_view(ctx)}
                        {self.modal_error(ctx)}
                    </crate::modal::Modal>}}else{Html::default()}}
                    {self.share_view(ctx)}
                    {self.new_session_view(ctx)}
                    {self.target_setup_view(ctx)}
                    {if !self.connection_storage_error.is_empty(){html!{<div class="app-notice" role="alert">{self.connection_storage_error.clone()}</div>}}else{Html::default()}}
                    {if self.update_available{html!{<div class="app-notice" role="status"><span>{"New frontend version available"}</span><button disabled={self.busy||self.updating} onclick={ctx.link().callback(|_|Msg::ApplyUpdate)}>{if self.updating{"Updating…"}else{"Update now"}}</button></div>}}else{Html::default()}}
                    {if !self.storage_error.is_empty()||!self.update_error.is_empty()||!self.enter_sends_error.is_empty(){html!{<div class="app-notice" role="status">{format!("{} {} {}",self.storage_error,self.update_error,self.enter_sends_error)}</div>}}else{Html::default()}}
                    {if !self.error.is_empty() && !self.show_controls && !self.show_diagnostics && !self.show_background && !self.connections_page && !self.show_new_session && !self.show_server_settings{html!{<div class="error global-error" role="alert"><pre>{self.error.clone()}</pre><button onclick={ctx.link().callback(|_|Msg::Dismiss)}>{"Dismiss"}</button>{if !self.connected{html!{<button disabled={self.connecting} onclick={ctx.link().callback(|_|Msg::Connect)}>{if self.connecting{"Connecting…"}else{"Retry connection"}}</button>}}else{Html::default()}}{if !self.receipt.is_empty(){self.button(ctx,"Check command receipt",Operation::Receipt{id:self.receipt.clone()})}else{Html::default()}}</div>}}else{Html::default()}}
                    {if !self.connected&&!self.sessions.is_empty(){html!{<div class="app-notice" role="status">{"Connection lost — showing the last known session state. Reconnecting does not replay commands."}</div>}}else{Html::default()}}
                    <div class={classes!("layout",detail.then_some("detail"))}>
                        <aside>
                            <div class="session-sidebar-header">
                            <div class="section-title"><h2>{"Sessions"}</h2><div class="session-view-switch" role="group" aria-label="Session layout">
                                <button type="button" aria-pressed={(self.saved.field("session_view")!="flat").to_string()} onclick={ctx.link().callback(|_|Msg::Field("session_view".into(),"tree".into()))}>{"Tree"}</button>
                                <button type="button" aria-pressed={(self.saved.field("session_view")=="flat").to_string()} onclick={ctx.link().callback(|_|Msg::Field("session_view".into(),"flat".into()))}>{"List"}</button>
                            </div>
                            <crate::ui::IconButton label="Search sessions" expanded={Some((self.search_open || !self.search.query.is_empty()).to_string())} onclick={ctx.link().callback(|_|Msg::ToggleSearch)}>
                                <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><circle cx="10" cy="10" r="6"/><path d="m15 15 6 6"/></svg>
                            </crate::ui::IconButton>
                            {if self.reorder_mode {html!{
                                <button type="button" class="session-reorder-done" aria-label="Done reordering" onclick={ctx.link().callback(|_|Msg::ReorderMode)}>{"Done"}</button>
                            }} else {html!{
                                <div class="session-sort-control" title={format!("Sort: {}",match self.saved.field("session_sort").as_str(){"name"=>"Name","manual"=>"Manual",_=>"Last user message"})}>
                                    <span aria-hidden="true">{"↕"}</span>
                                    <select aria-label="Sort sessions" onchange={ctx.link().callback(|e:Event|{let value=e.target_unchecked_into::<HtmlSelectElement>().value(); if value=="reorder"{Msg::ReorderMode}else{Msg::Field("session_sort".into(),value)}})}>
                                        <option value="last_user_message" selected={crate::overview::Sort::from_saved(&self.saved.field("session_sort"))==crate::overview::Sort::LastUserMessage}>{"Last user message"}</option>
                                        <option value="name" selected={self.saved.field("session_sort")=="name"}>{"Name"}</option>
                                        <option value="manual" selected={self.saved.field("session_sort")=="manual"}>{"Manual"}</option>
                                        <option value="reorder" disabled={!self.search.query.trim().is_empty()}>{"Reorder…"}</option>
                                    </select>
                                </div>
                            }}}
                            </div>
                            {if self.search_open || !self.search.query.is_empty() {html!{
                                <div class="session-search"><input ref={self.search_ref.clone()} type="search" aria-label="Search sessions" placeholder="Title or working folder" maxlength="256" value={self.search.query.clone()} oninput={ctx.link().callback(|e|Msg::SearchQuery(input(e)))} onkeydown={ctx.link().batch_callback(|e:KeyboardEvent|if e.key()=="Escape"{Some(Msg::ToggleSearch)}else{None})}/></div>
                            }}else{Html::default()}}
                            <button class="new-session-nav primary" disabled={!self.connected} onclick={ctx.link().callback(|_|Msg::NewSession(true))}>{"+ New Session"}</button>
                            </div>
                            {if !self.project_git_error.is_empty() {html!{<div class="error" role="alert">{format!("Git refresh failed; displayed results may be out of date: {}",self.project_git_error)}</div>}}else{Html::default()}}
                            {if self.sessions.iter().any(|s|s["archived"]!=true && self.search.includes(s)) || self.search.query.trim().is_empty() {crate::overview::view(&self.sessions.iter().filter(|s|s["archived"]!=true && self.search.includes(s)).map(|s|{let mut s=s.clone();s["goal"]=if self.connected{self.runtime["background_terminals"][text(&s,"id")]["goal"].clone()}else{Value::Null};s["active_subagents"]=if self.connected{self.runtime["background_terminals"][text(&s,"id")]["active_subagents"].clone()}else{Value::Null};s["background_count"]=if self.connected{self.runtime["background_terminals"][text(&s,"id")]["count"].clone()}else{Value::Null};s}).collect::<Vec<_>>(),&self.targets,&self.saved.selected,ctx.link().callback(Msg::Select),ctx.link().callback(Msg::EditSession),ctx.link().callback(Msg::Run),self.busy||!self.connected,self.reorder_mode,self.saved.field("session_view")=="flat",crate::overview::Sort::from_saved(&self.saved.field("session_sort")),&self.project_git,self.connected,ctx.link().callback(Msg::NewProjectSession))}else{html!{<p class="muted">{"No matching active sessions."}</p>}}}
                            {if self.sessions.iter().any(|s|s["archived"]==true && self.search.includes(s)){html!{<details class="archived-sessions" open={!self.search.query.trim().is_empty()}><summary>{format!("Archived sessions ({})",self.sessions.iter().filter(|s|s["archived"]==true && self.search.includes(s)).count())}</summary>{crate::overview::view(&self.sessions.iter().filter(|s|s["archived"]==true && self.search.includes(s)).map(|s|{let mut s=s.clone();s["background_count"]=Value::Null;s}).collect::<Vec<_>>(),&self.targets,&self.saved.selected,ctx.link().callback(Msg::Select),ctx.link().callback(Msg::EditSession),ctx.link().callback(Msg::Run),self.busy||!self.connected,self.reorder_mode,self.saved.field("session_view")=="flat",crate::overview::Sort::from_saved(&self.saved.field("session_sort")),&self.project_git,self.connected,ctx.link().callback(Msg::NewProjectSession))}</details>}}else{Html::default()}}
                            {self.search_footer(ctx)}
                        </aside>
                        <main class={(!self.saved.selected.is_empty()).then_some("chat-main")}>
                            {if !self.saved.selected.is_empty(){self.chat_view(ctx)}else{html!{<section class="empty"><span class="eyebrow">{"SERVER OVERVIEW"}</span><h1>{"Your agents, by project."}</h1><p>{"Select an agent in the folder tree to open its conversation. Only folders with sessions appear."}</p><p class="muted">{"Each agent keeps its icon and generated name. Status shows who is working, waiting for you, or disconnected."}</p><button disabled={!self.connected} onclick={ctx.link().callback(|_|Msg::NewSession(true))}>{"New Session"}</button></section>}}}
                        </main>
                    </div>
                </>}
    }
}

impl App {
    fn terminal_session_view(&self, ctx: &Context<Self>, close: Html) -> Html {
        let id = self.saved.selected.clone();
        let terminal = &self.current["terminal"];
        let state = text(terminal, "state");
        let vm = self.environments.iter().find(|vm| text(vm, "id") == text(terminal, "environment_id"));
        let vm_running = vm.is_some_and(|vm| text(vm, "status") == "running");
        let archived = self.current["archived"] == true;
        let label = match state {
            "running" => match text(terminal, "activity") {
                "working" => "agy working".to_string(),
                "idle" => "agy idle".to_string(),
                _ => "agy running".to_string(),
            },
            "exited" => format!("agy exited{}", terminal["exit_status"].as_i64().map(|c| format!(" (status {c})")).unwrap_or_default()),
            "missing" => "not running (no tmux session)".into(),
            "stopped" => "stopped (archived)".into(),
            _ => "state unknown".into(),
        };
        let restartable = vm_running && !archived && matches!(state, "exited" | "missing");
        let conversation = terminal["conversation"].as_str().filter(|c| !c.is_empty());
        html! {<>
            <div class="session-heading"><button class="back" onclick={ctx.link().callback(|_|Msg::Page(String::new()))}>{"← Sessions"}</button>
                <div class="session-heading-text"><h1>{crate::overview::title(&self.current)}</h1><span class="agent-name">{"Antigravity CLI"}</span>
                    <code class="thread-reference" title="VM working directory">{format!("{} · {}", vm.map(|vm| text(vm, "name")).unwrap_or("missing VM"), text(terminal, "cwd"))}</code></div>
                {close}</div>
            <div class={classes!("terminal-status", (state=="running" && text(terminal,"activity")=="working").then_some("active"))} role="status">
                <span>{label}</span>
                {if !vm_running { html!{<>{" · VM "}{vm.map(|vm| text(vm, "status")).unwrap_or("missing")}{if let Some(vm)=vm {self.button(ctx,"Start VM",Operation::StartEnvironment{id:text(vm,"id").into()})}else{Html::default()}}</>} } else { Html::default() }}
                {if restartable && conversation.is_some() { self.button(ctx, "Resume", Operation::RestartTerminalSession { id: id.clone(), fresh: false }) } else { Html::default() }}
                {if restartable { self.button(ctx, "New conversation", Operation::RestartTerminalSession { id: id.clone(), fresh: true }) } else { Html::default() }}
                {if restartable && conversation.is_none() { html!{<small class="muted">{"Previous conversation unknown; start agy and use /resume."}</small>} } else { Html::default() }}
                <details class="terminal-session-settings"><summary>{"Session"}</summary>{self.rename_session_view(ctx)}
                    <p class="muted">{"Archiving ends the agy process. Its files and conversation history stay in the VM."}</p></details>
            </div>
            {if vm_running && !archived && matches!(state, "running" | "exited" | "unknown") {
                if let Some(client) = self.client.clone().filter(|_| self.connected) {
                    html!{<crate::terminal::Terminal key={format!("terminal:{id}:{}", self.generation)} client={client} session={id.clone()}/>}
                } else { html!{<p class="muted">{"Reconnect to the server to view the terminal."}</p>} }
            } else { Html::default() }}
        </>}
    }
    fn background_panel(&self, ctx: &Context<Self>) -> Html {
        if !self.show_background {
            return Html::default();
        }
        let rows = array(&self.background["data"]);
        let generation = text(&self.background, "generation").to_owned();
        let stop = |processes| Operation::StopBackground {
            id: self.saved.selected.clone(),
            generation: generation.clone(),
            processes,
        };
        html! {<crate::modal::Modal title="Background terminals" compact=true onclose={ctx.link().callback(|_|Msg::Background(false))}>
            <button disabled={self.reads.busy()||!self.connected} onclick={ctx.link().callback(|_|Msg::Refresh)}>{"Refresh"}</button>
            {if let Some(error)=self.background["error"].as_str(){html!{<p class="error">{format!("Background terminals unavailable: {error}")}</p>}}else if self.background["data"].is_array(){html!{<>
                {if rows.is_empty(){html!{<p>{"No background terminals running."}</p>}}else{html!{<>
                    {for rows.iter().map(|row|html!{<crate::ui::Group class="background-terminal">
                        <div class="background-command"><pre>{text(row,"command")}</pre><code>{text(row,"cwd")}</code><small class="muted">{"Running · Machine unknown"}</small></div>
                        {self.button(ctx,"Stop terminal",stop(vec![(text(row,"processId").into(),text(row,"itemId").into())]))}
                    </crate::ui::Group>})}
                    {self.button(ctx,&format!("Stop all {} listed terminals",rows.len()),stop(rows.iter().map(|row|(text(row,"processId").into(),text(row,"itemId").into())).collect()))}
                    <details class="background-diagnostics"><summary>{"Diagnostics"}</summary>{for rows.iter().map(|row|html!{<p>{format!("{} · Process {} · Item {}",text(row,"command"),text(row,"processId"),text(row,"itemId"))}</p>})}</details>
                </>}}}
            </>}}else{html!{<p>{"Loading background terminals…"}</p>}}}
            {self.modal_error(ctx)}
        </crate::modal::Modal>}
    }

    fn modal_error(&self, ctx: &Context<Self>) -> Html {
        if self.error.is_empty() || self.error_epoch.is_some_and(|epoch| epoch != self.dialog_epoch) {
            return Html::default();
        }
        html! {<div class="error" role="alert"><pre>{&self.error}</pre><button onclick={ctx.link().callback(|_|Msg::Dismiss)}>{"Dismiss"}</button>{if !self.receipt.is_empty(){self.button(ctx,"Check command receipt",Operation::Receipt{id:self.receipt.clone()})}else{Html::default()}}</div>}
    }
    fn composer_model_picker(&self, ctx: &Context<Self>, working: bool) -> Html {
        let is_acp = self.current["acp"].is_object();
        let effective = &self.controls["settings"]["effective"];
        let field = |name: &str, fallback: &str| self.saved.fields
            .get(&format!("control:{}:{name}", self.saved.selected)).cloned()
            .unwrap_or_else(|| fallback.into());
        let selected = field("model", text(effective,"model"));
        let effort = field("effort", text(effective,"effort"));
        let tier = field("tier", text(effective,"serviceTier"));
        let models = array(&self.models["data"]);
        let disabled = self.busy || !self.connected || self.controls["connected"] != true
            || self.current["archived"] == true || working || models.is_empty();
        let normalize_tier = |value: &str| if value == "default" { String::new() } else { value.to_owned() };
        let pending = selected != text(effective,"model")
            || (!is_acp && (effort != text(effective,"effort")
                || normalize_tier(&tier) != normalize_tier(text(effective,"serviceTier"))));
        let operation = Operation::Model { id:self.saved.selected.clone(), input:demodex_protocol::ModelChoice {
            model:selected.clone(), effort:effort.clone(), service_tier:if tier.is_empty() || tier=="default" {None}else{Some(tier)},
        }};
        html! {<div class="composer-model-picker">
            <label>{"Model"}<select key={selected.clone()} aria-label="Composer model" disabled={disabled}
                title={if working {"Wait until idle to change the model"}else{"Choose a model, then apply it"}}
                onchange={ctx.link().callback(|e:Event|Msg::ControlField("model".into(),e.target_unchecked_into::<web_sys::HtmlSelectElement>().value()))}>
                {if selected.is_empty(){html!{<option value="" selected=true disabled=true>{"Model unavailable"}</option>}}else{Html::default()}}
                {if !selected.is_empty() && !models.iter().any(|m|text(m,"model")==selected){html!{<option value={selected.clone()} selected=true>{selected.clone()}</option>}}else{Html::default()}}
                {for models.iter().map(|m|html!{<option value={text(m,"model").to_owned()} selected={text(m,"model")==selected}>{text(m,"displayName")}</option>})}
            </select></label>
            {if pending {html!{<button type="button" disabled={disabled||selected.is_empty()||(!is_acp && effort.is_empty())} onclick={ctx.link().callback(move |_|Msg::Run(operation.clone()))}>{"Apply model"}</button>}}else{Html::default()}}
            {if !self.model_error.is_empty(){html!{<button type="button" title={self.model_error.clone()} disabled={self.busy||!self.connected} onclick={ctx.link().callback(|_|Msg::LoadModels)}>{"Retry models"}</button>}}else{Html::default()}}
        </div>}
    }

    fn controls_view(&self, ctx: &Context<Self>, working: bool) -> Html {
        let prefix = format!("control:{}:", self.saved.selected);
        let fields = self
            .saved
            .fields
            .iter()
            .filter_map(|(k, v)| {
                k.strip_prefix(&prefix)
                    .map(|key| (key.to_owned(), v.clone()))
            })
            .collect::<std::collections::BTreeMap<_, _>>();
        html! {<><crate::controls::SessionControls id={self.saved.selected.clone()} state={self.controls.clone()} models={self.models.clone()} model_error={self.model_error.clone()} fields={fields} disabled={self.busy||!self.connected||self.controls["connected"]!=true||self.current["archived"]==true} working={working} targets_pending={self.targets_pending} onfield={ctx.link().callback(|(name,value)|Msg::ControlField(name,value))} onrun={ctx.link().callback(Msg::Run)} onrefresh={ctx.link().callback(|_|Msg::LoadModels)}/>
            {if let Some(client)=self.client.clone(){html!{<crate::plugin_settings::PluginSettings key={format!("session-plugins:{}:{}:{}",self.saved.host,self.generation,self.saved.selected)} client={client} session={Some(self.saved.selected.clone())} disabled={self.busy||working||!self.connected||self.controls["connected"]!=true||self.current["archived"]==true}/>}}else{Html::default()}}
        </>}
    }
    fn chat_view(&self, ctx: &Context<Self>) -> Html {
        let enter_sends = self.saved.enter_sends;
        let close = html! {
            <crate::ui::IconButton class="session-close" label="Close session view"
                title="Close session view" onclick={ctx.link().callback(|_|Msg::Page(String::new()))}>{"×"}</crate::ui::IconButton>
        };
        if self.current.is_null() {
            return html! {<><div class="session-heading"><span>{"Loading session…"}</span>{close}</div></>};
        }
        if self.current["terminal"].is_object() {
            return self.terminal_session_view(ctx, close);
        }
        let is_acp = self.current["acp"].is_object();
        let acp = &self.current["acp"];
        let id = self.saved.selected.clone();
        let status = text(&self.current, "status");
        let reconnect = status == "disconnected" && self.current["archived"] != true;
        let stored_error = text(&self.current, "error");
        let writer_conflict = !is_acp && reconnect && demodex_protocol::active_writer_conflict(stored_error, text(&self.current, "thread_id"));
        let takeover = &self.controls["takeover"];
        let error = if matches!(stored_error, "host runtime is restarting; reconnect to resume" | "Host runtime disconnected; reconnect to resume") {
            if self.runtime["running"] == true { "Host runtime restarted. Reconnect to resume." } else { "Host runtime is unavailable. Start it in Server settings, then reconnect." }
        } else if stored_error.is_empty() && reconnect { "Session disconnected." } else { stored_error };
        let working = active(status);
        let waiting =
            status == "waiting" || self.pending.iter().any(|p| text(p, "state") == "pending");
        let acp_vm_name = is_acp.then(|| {
            self.environments
                .iter()
                .find(|vm| text(vm, "id") == text(acp, "environment_id"))
                .map(|vm| text(vm, "name"))
                .unwrap_or("missing VM")
        });
        html! {<>
            <div class="session-heading"><button class="back" onclick={ctx.link().callback(|_|Msg::Page(String::new()))}>{"← Sessions"}</button><div class="session-heading-text"><h1>{crate::overview::title(&self.current)}</h1><span class="agent-name">{if is_acp { "Antigravity (ACP)".to_owned() } else { crate::overview::identity(&self.current) }}</span>{if is_acp {html!{<code class="thread-reference" title="VM working directory">{format!("{} · {}", acp_vm_name.unwrap_or("VM"), text(acp, "cwd"))}</code>}} else if !text(&self.current,"thread_id").is_empty(){html!{<code class="thread-reference" title="Codex thread UUID">{text(&self.current,"thread_id")}</code>}}else{Html::default()}}</div><span class={classes!("status",crate::overview::status_class(status))}>{status}</span>{close}</div>
            {if !error.is_empty(){html!{<div class="error session-error" role="status"><span>{error}</span>{if reconnect{self.button(ctx,"Reconnect",Operation::Connect{id:id.clone()})}else{Html::default()}}</div>}}else{Html::default()}}
            {if writer_conflict {html!{<section class="app-notice" aria-label="Codex takeover">
                <p>{"Another Codex server is keeping this thread open. Closing its terminal may leave it running."}</p>
                {if let Some(daemon) = takeover["daemon"].as_str() {
                    let threads: Vec<String> = array(&takeover["threads"]).iter().filter_map(|v|v.as_str().map(str::to_owned)).collect();
                    html!{<>
                        <p>{format!("Takeover stops the shared Codex CLI server and interrupts all {} loaded sessions. Any sessions opened on that server before shutdown will also stop. Running work and goals will stop; remote commands may continue. It then resumes this thread in Demodex without sending a message. Saved conversations are kept.",threads.len())}</p>
                        <details><summary>{"Sessions affected"}</summary><ul>{for threads.iter().map(|thread|html!{<li><code>{thread}</code></li>})}</ul></details>
                        {self.button(ctx,"Take over — stop Codex CLI server",Operation::Takeover{id:id.clone(),expected_daemon:daemon.into(),expected_threads:threads})}
                    </>}
                } else {html!{<p>{if takeover.is_null() {"Checking whether the CLI server can be stopped…"} else {text(takeover,"error")}}</p>}}}
            </section>}}else{Html::default()}}
            {crate::usage::cache_indicator(&self.current,true)}
            <div class="transcript-frame"><div class="transcript" ref={self.transcript_ref.clone()} onscroll={ctx.link().callback(|_|Msg::Scroll)} role="region" aria-label="Chat transcript" tabindex="0">
                {if self.older.is_some() {html!{<div class="older-messages"><button disabled={self.older_loading || !self.connected} onclick={ctx.link().callback(|_|Msg::LoadOlder)}>{if self.older_loading {"Loading older messages…"} else {"Show older messages"}}</button></div>}}else{Html::default()}}
                {if !self.older_error.is_empty() {html!{<p role="alert">{&self.older_error}</p>}}else{Html::default()}}
                {if !self.history_loaded {html!{<p class="muted" role="status">{"Loading conversation…"}</p>}}else{Html::default()}}
                <ContextProvider<crate::links::LinkContext> context={crate::links::LinkContext { client:self.client.clone(), session:id.clone(), targets:self.current["targets"].clone(), connected:self.connected }}>
                <ContextProvider<crate::rich_messages::ButtonContext> context={crate::rich_messages::ButtonContext(ctx.link().callback({let key=self.saved.key(); move |text|Msg::InsertButton(key.clone(),text)}))}>
                <crate::conversation::Conversation key={self.saved.key()} chunks={self.transcript.groups.clone()} {working} {waiting} connected={self.connected}/>
                </ContextProvider<crate::rich_messages::ButtonContext>>
                </ContextProvider<crate::links::LinkContext>>
            <div class="session-inbox" role="region" aria-label="Requests and queued messages">
                {if self.targets_pending {html!{<p class="muted" role="status">{if working {"Target changes saved for the next new turn. This turn keeps its current targets; Send still steers it. Image uploads are paused until it finishes."} else {"Target changes saved. Your next message starts a turn with the new selection."}}</p>}}else{Html::default()}}
                {for self.pending.iter().map(|pending|self.approval(ctx,pending))}
                {if !self.queued.is_empty() {html!{<section class="message-queue" aria-label="Queued messages"><h2>{format!("Queued messages ({})",self.queued.len())}</h2>
                    {for self.queued.iter().map(|message|html!{<div class="queued-message"><pre>{array(&message["input"]).iter().filter(|part|!crate::transcript::is_speech_note(part)).map(|part|text(part,"text")).collect::<Vec<_>>().join("\n")}</pre>{{let operation=Operation::CancelQueued{id:id.clone(),queued_id:text(message,"id").into()};html!{<button type="button" aria-label="Cancel queued message" disabled={self.busy||!self.connected} onclick={ctx.link().callback(move |_|Msg::Run(operation.clone()))}>{"Cancel"}</button>}}}</div>})}
                    {if self.targets_pending {html!{<p class="muted">{"Send a message to apply the selected execution targets before resuming this queue."}</p>}}else if !working && !waiting {self.button(ctx,"Resume queue",Operation::ResumeQueue{id:id.clone()})}else{Html::default()}}
                </section>}}else{Html::default()}}
                {if !self.queue_error.is_empty(){html!{<p class="muted">{format!("Message queue unavailable: {}",self.queue_error)}</p>}}else{Html::default()}}
            </div>
            </div>
                {if !self.follow{html!{<button class="jump-latest" onclick={ctx.link().callback(|_|Msg::Latest)}>{"Jump to latest"}</button>}}else{Html::default()}}
            </div>
            <form class="composer" ondragover={Callback::from(|e:web_sys::DragEvent|{ if e.data_transfer().map(|d|d.types().includes(&"Files".into(),0)).unwrap_or(false){e.prevent_default();} })} ondrop={ctx.link().batch_callback(|e:web_sys::DragEvent|{
                let files=e.data_transfer().and_then(|d|d.files()); let Some(files)=files else {return None}; if files.length()==0 {return None}
                e.prevent_default(); Some(Msg::UploadFiles((0..files.length()).filter_map(|i|files.get(i)).collect()))
            })} onsubmit={ctx.link().callback(|e:SubmitEvent|{e.prevent_default();Msg::Send})}><ContextProvider<crate::links::LinkContext> context={crate::links::LinkContext { client:self.client.clone(), session:id.clone(), targets:self.current["targets"].clone(), connected:self.connected }}><crate::images::DraftImages source={self.saved.draft()}/></ContextProvider<crate::links::LinkContext>><label class="sr-only" for="prompt">{"Message"}</label><textarea id="prompt" ref={self.prompt_ref.clone()} value={self.saved.draft()} placeholder="Give the agent a task…" aria-describedby="composer-shortcut" enterkeyhint={if enter_sends {"send"} else {"enter"}} onkeydown={ctx.link().batch_callback(move |e:web_sys::KeyboardEvent| {
                if e.key()=="Enter" && e.shift_key() != enter_sends && !e.ctrl_key() && !e.alt_key() && !e.meta_key() && !e.is_composing() && e.key_code()!=229 {
                    e.prevent_default();
                    if !e.repeat() { return Some(Msg::Send); }
                }
                None
            })} oninput={ctx.link().callback(|e|Msg::Draft(input(e)))} onpaste={ctx.link().batch_callback(|e:Event| {
                let e = e.unchecked_into::<web_sys::ClipboardEvent>();
                let file = e.clipboard_data().and_then(|data|data.files()).and_then(|files|files.get(0));
                if file.is_some() { e.prevent_default(); }
                file.map(Msg::UploadAttachment)
            })}/><input type="file" multiple=true hidden=true ref={self.image_ref.clone()} aria-label="Upload file" onchange={ctx.link().batch_callback(|e:Event| {
                let input=e.target_unchecked_into::<HtmlInputElement>();
                let files:Vec<web_sys::File>=input.files().map(|f|(0..f.length()).filter_map(|i|f.get(i)).collect()).unwrap_or_default(); input.set_value(""); if files.is_empty(){None}else{Some(Msg::UploadFiles(files))}
            })}/><div class="composer-submit">{if !is_acp {html!{<button type="button" class="attachment-button" aria-label="Attach file" title={if self.busy && self.upload_anchor.is_some(){"Uploading…"}else{"Attach file (up to 32 MiB)"}} disabled={self.busy||!self.connected||(self.targets_pending&&working)} onclick={ctx.link().callback(|_|Msg::ChooseAttachment)}>
                <svg viewBox="0 0 24 24" width="20" height="20" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m21 11-8.5 8.5a6 6 0 0 1-8.5-8.5l9-9a4 4 0 0 1 5.7 5.7l-9 9a2 2 0 0 1-2.8-2.8L15 6"/></svg>
                {if self.busy && self.upload_anchor.is_some(){html!{<span class="sr-only" role="status">{"Uploading…"}</span>}}else{Html::default()}}
            </button>}}else{Html::default()}}                {if self.connected && self.runtime["voice"]["configured"] == true {self.client.as_ref().map(|client| {
                    let generation = self.generation; let key = self.saved.key(); let busy_key = key.clone(); let component_key = format!("{}:{}", generation, key);
                    html!{<crate::voice::Voice key={component_key} client={client.clone()} session={id.clone()}
                        ontext={ctx.link().callback(move |text| Msg::VoiceText(generation, key.clone(), text))}
                        onbusy={ctx.link().callback(move |busy| Msg::VoiceBusy(generation, busy_key.clone(), busy))}/>}
                }).unwrap_or_default()} else {Html::default()}}
<button class="primary" title={if is_acp {"Send to Antigravity; during work, it is inserted after the current step"} else {"Send now; during work, steer the current turn"}} disabled={!self.can_send()}>{"Send"}</button></div><div class="composer-actions"><label class="checkbox composer-enter-sends"><input type="checkbox" checked={enter_sends} onchange={ctx.link().callback(|e:Event|Msg::EnterSends(e.target_unchecked_into::<HtmlInputElement>().checked()))}/>{"Enter sends"}</label>{if !is_acp {self.speech_toggle(ctx)}else{Html::default()}}{if !is_acp {html!{<button type="button" title="Start a separate turn after the current turn finishes" disabled={!self.can_send()||!(working||waiting)} onclick={ctx.link().callback(|_|Msg::Queue)}>{"Queue for later"}</button>}}else{Html::default()}}{if working||waiting{self.button(ctx,"Interrupt",Operation::Interrupt{id:id.clone()})}else{html!{<button type="button" disabled=true>{"Interrupt"}</button>}}}
                {self.composer_model_picker(ctx,working||waiting)}
                <button type="button" class="controls-toggle" onclick={ctx.link().callback(|_|Msg::Controls(true))}>{"Session controls"}</button>
                {if !is_acp && self.controls["goal"].is_object(){html!{<button type="button" class="goal-indicator" title={text(&self.controls["goal"],"objective").to_owned()} onclick={ctx.link().callback(|_|Msg::Controls(true))}>{format!("Goal · {}{}",text(&self.controls["goal"],"status"),if self.connected{""}else{" · stale"})}</button>}}else{Html::default()}}
                {if !is_acp {html!{<button type="button" class="background-toggle" onclick={ctx.link().callback(|_|Msg::Background(true))}>{self.background["data"].as_array().map(|rows|format!("Background terminals ({})",rows.len())).unwrap_or_else(||"Background terminals · unknown".into())}</button>}}else{Html::default()}}
                {if !is_acp {crate::usage::context(&self.current,false)}else{Html::default()}}
                </div><p id="composer-shortcut" class="composer-shortcut">{if enter_sends {"Enter: send · Shift+Enter: newline"} else {"Enter: newline · Shift+Enter: send"}}</p></form>
            {self.background_panel(ctx)}
            {if self.show_controls {html!{<crate::modal::Modal title="Session controls" compact=true onclose={ctx.link().callback(|_|Msg::Controls(false))}>
                <div class="compact-controls">
                {self.rename_session_view(ctx)}
                {if is_acp { self.acp_controls_view(ctx, working || waiting) } else { html!{<>
                {self.controls_view(ctx,working||waiting)}
                {if let Some(client)=self.client.clone(){let targets=array(&self.target_selection);if targets.is_empty(){html!{<crate::prompt_settings::InstructionPreview client={client} target={None::<demodex_protocol::Selection>}/>}}else{html!{<>{for targets.iter().map(|t|html!{<div role="group" aria-label={format!("Instructions · {}",text(t,"cwd"))}><p class="muted">{text(t,"cwd")}</p><crate::prompt_settings::InstructionPreview client={client.clone()} target={serde_json::from_value::<demodex_protocol::Selection>(t.clone()).ok()}/></div>})}</>}}}else{Html::default()}}
                <crate::ui::Group class="control-section" label="Execution settings" title="Execution">
                {self.target_picker(ctx,working||waiting)}
                <section class="session-settings"><h3>{"Sandbox permissions"}</h3>
                    <section class="runtime-panel"><p>{"Active sandbox: "}<strong>{sandbox_name(text(&self.current["effective_sandbox"],"type"))}</strong></p>{self.sandbox(ctx,"session_sandbox","Session sandbox")}
                    {if self.saved.field("session_sandbox") != text(&self.current,"sandbox") {html!{<p class="sandbox-pending" role="status">{"Selection not applied. Active sandbox remains as shown above."}</p>}}else{Html::default()}}
                    {if self.saved.field("session_sandbox").is_empty(){html!{<p class="muted">{"No override preserves the current policy on a connected session; it does not enable full access."}</p>}}else{Html::default()}}
                    <crate::ui::Actions>{if !working && !waiting && self.current["archived"]!=true{self.checked_button(ctx,"Apply sandbox",sandbox_choice(&self.saved.field("session_sandbox")).map(|sandbox|Operation::Sandbox{id:id.clone(),input:demodex_protocol::SandboxChoice{sandbox}}))}else{html!{<p class="muted control-warning" role="status">{if self.current["archived"]==true{"Restore the session before changing sandbox settings."}else{"Session active — wait until idle to change sandbox settings."}}</p>}}}</crate::ui::Actions></section>
                </section>

                </crate::ui::Group>
                <crate::ui::Group class="control-section" label="Session context" title="Context and identity">
                    {crate::usage::context(&self.current,true)}
                    {crate::overview::context_view(&self.current,&self.targets)}
                    <button onclick={ctx.link().callback(|_|Msg::Diagnostics(true))}>{format!("Protocol events ({})",self.event_count)}</button>
                </crate::ui::Group>
                </>}}}
                <crate::ui::Group class="session-archive control-section" label="Archive session" title="Session history">
                    {if self.current["archived"]==true{html!{<><p class="muted">{"Archived on this server. Restore this session to resume work."}</p>{self.button(ctx,"Restore session",Operation::Archive{id:id.clone(),archived:false})}</>}}else{html!{<><p class="muted">{"Archive a stopped session without deleting its history."}</p>{if matches!(status,"idle"|"connected"|"disconnected") && !working && !waiting && self.queued.is_empty() && self.controls["goal"]["status"]!="active" {self.button(ctx,"Archive session",Operation::Archive{id:id.clone(),archived:true})}else{html!{<><button disabled=true>{"Archive session"}</button><p class="muted control-warning" role="status">{"Stop the current turn, pause any active goal, and remove queued messages before archiving."}</p></>}}}</>}}}
                </crate::ui::Group>

                {self.modal_error(ctx)}
                </div>
            </crate::modal::Modal>}}else{Html::default()}}
            {if self.show_diagnostics {html!{<crate::modal::Modal title="Protocol events" onclose={ctx.link().callback(|_|Msg::Diagnostics(false))}>
                <pre>{serde_json::to_string_pretty(&self.events).unwrap_or_default()}</pre>
                {self.modal_error(ctx)}
            </crate::modal::Modal>}}else{Html::default()}}
        </>}
    }
    fn acp_controls_view(&self, ctx: &Context<Self>, working: bool) -> Html {
        let id = self.saved.selected.clone();
        let acp = &self.current["acp"];
        let connected = self.controls["connected"] == true;
        let disabled = self.busy || !self.connected || !connected || self.current["archived"] == true;
        let modes = array(&self.controls["acp"]["modes"]["available"]);
        let current_mode = text(&self.controls["acp"]["modes"], "current");
        let current_mode = if current_mode.is_empty() { text(acp, "mode") } else { current_mode };
        let selected_mode = self
            .saved
            .fields
            .get(&format!("control:{id}:acp_mode"))
            .cloned()
            .unwrap_or_else(|| current_mode.to_owned());
        let mode_op = Operation::SetAcpMode {
            id: id.clone(),
            mode: selected_mode.clone(),
        };
        let skip_permissions = acp["skip_permissions"] == true;
        let toggle_skip_op = Operation::SetAcpSkipPermissions {
            id: id.clone(),
            skip_permissions: !skip_permissions,
        };
        let skip_disabled = self.busy || !self.connected || self.current["archived"] == true || working;
        let mcp_servers = array(&acp["mcp_servers"]);
        html! {<>
            <crate::ui::Group class="control-section" title="Antigravity ACP">
                <p>{"Working directory: "}<code>{text(acp, "cwd")}</code></p>
                {if !text(acp, "acp_session_id").is_empty() {
                    html!{<p>{"ACP session: "}<code>{text(acp, "acp_session_id")}</code></p>}
                } else { Html::default() }}
                {self.composer_model_picker(ctx, working)}
                <div class="acp-mode-picker">
                    <label>{"Execution mode"}<select disabled={disabled} value={selected_mode.clone()}
                        onchange={ctx.link().callback(|e:Event|Msg::ControlField("acp_mode".into(),e.target_unchecked_into::<HtmlSelectElement>().value()))}>
                        {if modes.is_empty() {
                            html!{<>
                                <option value="default" selected={selected_mode=="default"||selected_mode.is_empty()}>{"default"}</option>
                                <option value="accept-edits" selected={selected_mode=="accept-edits"}>{"accept-edits"}</option>
                                <option value="plan" selected={selected_mode=="plan"}>{"plan"}</option>
                            </>}
                        } else {
                            html!{<>{for modes.iter().map(|m| html!{<option value={text(m,"id").to_owned()} selected={text(m,"id")==selected_mode}>{text(m,"name")}</option>})}</>}
                        }}
                    </select></label>
                    {if !selected_mode.is_empty() && selected_mode != current_mode {
                        html!{<button type="button" disabled={disabled} onclick={ctx.link().callback(move |_|Msg::Run(mode_op.clone()))}>{"Apply mode"}</button>}
                    } else { Html::default() }}
                </div>
                <div class="acp-permissions-toggle">
                    <p>{"Permissions: "}<strong>{if skip_permissions { "Auto-approve (--dangerously-skip-permissions)" } else { "Ask for approval" }}</strong></p>
                    <button type="button" disabled={skip_disabled} onclick={ctx.link().callback(move |_|Msg::Run(toggle_skip_op.clone()))}>
                        {if skip_permissions { "Require approval" } else { "Enable auto-approve in VM" }}
                    </button>
                    <p class="muted">{"Changing this while idle restarts agy acp and resumes the conversation."}</p>
                </div>
                {if !mcp_servers.is_empty() { html!{
                    <div><h4>{"Attached MCP servers"}</h4><ul>
                        {for mcp_servers.iter().map(|s| html!{<li><strong>{text(s,"name")}</strong>{" · "}<code>{format!("{}: {}", text(s,"transport"), text(s,"target"))}</code></li>})}
                    </ul></div>
                } } else { html!{<p class="muted">{"No extra MCP servers attached (using Antigravity's native VM tools and config)."}</p>} }}
                <button type="button" onclick={ctx.link().callback(|_|Msg::Diagnostics(true))}>{format!("Protocol events ({})",self.event_count)}</button>
            </crate::ui::Group>
        </>}
    }

    fn approval(&self, ctx: &Context<Self>, pending: &Value) -> Html {
        let disabled = self.busy || !self.connected || text(pending, "state") != "pending";
        let key = text(pending, "key");
        let method = text(pending, "method");
        let unavailable = text(pending, "state") == "unavailable";
        if unavailable && self.saved.request_dismissed(key) {
            return Html::default();
        }
        html! {<section key={key.to_owned()} class="approval" aria-label={crate::approval::title(method)}>
            <div class="approval-heading"><h2>{crate::approval::title(method)}</h2><span class="approval-status" role="status">{crate::approval::status(text(pending,"state"),self.connected)}</span></div>
            {if unavailable{let key=key.to_owned();html!{<><p>{"The connection owning this request ended. No answer was selected automatically; this request cannot be answered on a new connection."}</p><button type="button" title="Hide this unavailable request in this browser tab without sending a response" onclick={ctx.link().callback(move |_|Msg::DismissRequest(key.clone()))}>{"Dismiss"}</button></>}}else{Html::default()}}
            {if method == "session/request_permission" {
                let options = array(&pending["params"]["options"]);
                let cancel_pending = pending.clone();
                html!{<>{crate::approval::summary(method,&pending["params"])}
                    <div class="approval-actions">
                        {for options.iter().map(|opt| {
                            let option_id = text(opt, "optionId").to_owned();
                            let label = {
                                let name = text(opt, "name");
                                if name.is_empty() { option_id.clone() } else { name.to_owned() }
                            };
                            let p = pending.clone();
                            html!{<button type="button" disabled={disabled} onclick={ctx.link().callback(move |_|Msg::Answer(p.clone(), Some(option_id.clone())))}>{label}</button>}
                        })}
                        <button type="button" class="approval-cancel" disabled={disabled} onclick={ctx.link().callback(move |_|Msg::Answer(cancel_pending.clone(), Some("__cancel__".into())))}>{"Cancel"}</button>
                    </div>
                    {crate::approval::details(method,&pending["params"])}
                </>}
            } else if matches!(method,"item/commandExecution/requestApproval"|"item/fileChange/requestApproval") {
                html!{<>{crate::approval::summary(method,&pending["params"])}
                    <div class="approval-actions">{for [("Approve once","accept","Allow this request"),("Decline","decline","Reject this request"),("Cancel turn","cancel","Stop the current turn")].into_iter().map(|(label,decision,hint)|{let p=pending.clone();html!{<button type="button" class={if decision=="cancel"{"approval-cancel"}else{""}} title={hint} disabled={disabled} onclick={ctx.link().callback(move |_|Msg::Answer(p.clone(),Some(decision.into())))}>{label}</button>}})}</div>
                    {crate::approval::details(method,&pending["params"])}
                </>}
            }else{
                let p=pending.clone();html!{<form onsubmit={ctx.link().callback(move |e:SubmitEvent|{e.prevent_default();Msg::Answer(p.clone(),None)})}>
                    {if method=="item/tool/requestUserInput"{html!{<>{for array(&pending["params"]["questions"]).iter().map(|q|{let name=format!("{}:{key}:{}",self.saved.host,text(q,"id"));let value=self.saved.answer(key,text(q,"id"));html!{<label>{text(q,"question")}<span class="muted">{array(&q["options"]).iter().map(|o|format!("{}: {}",text(o,"label"),text(o,"description"))).collect::<Vec<_>>().join("\n")}</span><textarea required=true disabled={disabled} value={value} oninput={ctx.link().callback(move |e|Msg::AnswerDraft(name.clone(),input(e)))}/></label>}})}</>}}else{let name=format!("{}:{key}:raw",self.saved.host);html!{<><p class="muted">{"This request needs a custom response. Review its details and enter an explicit JSON answer."}</p>{crate::approval::details(method,&pending["params"])}<label>{"Protocol response (JSON)"}<textarea required=true disabled={disabled} value={self.saved.answers.get(&name).cloned().unwrap_or_default()} oninput={ctx.link().callback(move |e|Msg::AnswerDraft(name.clone(),input(e)))}/></label></>}}}
                    <button disabled={disabled}>{if method=="item/tool/requestUserInput"{"Send answer"}else{"Send explicit response"}}</button>
                </form>}
            }}
        </section>}
    }
    fn targets_locked(&self) -> bool {
        !self.connected
            || self
                .pending
                .iter()
                .any(|p| matches!(text(p, "state"), "pending" | "responding" | "delivered"))
            || !matches!(
                text(&self.current, "status"),
                "idle" | "connected" | "working" | "active" | "running"
            )
            || self.current["archived"] == true
            || !self.queued.is_empty()
            || self.controls["goal"]["status"] == "active"
            || self.busy
    }
    fn target_picker(&self, ctx: &Context<Self>, active: bool) -> Html {
        let draft_key = format!("target-draft:{}", self.saved.selected);
        let selected = self
            .saved
            .fields
            .get(&draft_key)
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .unwrap_or_else(|| self.target_selection.clone());
        let chosen = array(&selected);
        let mut entries: Vec<Value> = self.targets.iter()
            .filter(|target|target["owner"].is_null()||text(target,"owner")==self.saved.selected)
            .cloned().collect();
        // Keep saved selections removable even when their registry entry is gone.
        for selected in &chosen {
            if !entries.iter().any(|target|target["id"]==selected["id"]) {
                entries.push(json!({"id":selected["id"],"name":"Unavailable target","kind":"unknown","available":false}));
            }
        }
        let locked = self.targets_locked();
        let selection = demodex_protocol::SelectTargets {
            targets: chosen
                .iter()
                .map(|target| demodex_protocol::Selection {
                    id: text(target, "id").into(),
                    cwd: text(target, "cwd").into(),
                })
                .collect(),
        };
        let operation = if active {
            Operation::ChangeTargets {
                id: self.saved.selected.clone(),
                input: selection.clone(),
                mode: demodex_protocol::TargetChangeMode::NextTurn,
            }
        } else {
            Operation::SelectTargets {
                id: self.saved.selected.clone(),
                input: selection.clone(),
            }
        };
        let interrupt = Operation::ChangeTargets {
            id: self.saved.selected.clone(),
            input: selection,
            mode: demodex_protocol::TargetChangeMode::Interrupt,
        };
        let mut blockers = Vec::new();
        if self.current["archived"] == true { blockers.push("Restore this session to change targets."); }
        else if !self.connected || text(&self.current,"status") == "disconnected" { blockers.push("Connect this session to change targets."); }
        if self.controls["goal"]["status"] == "active" { blockers.push("Pause the active goal."); }
        if !self.queued.is_empty() { blockers.push("Clear queued messages."); }
        if self.pending.iter().any(|p| matches!(text(p,"state"),"pending"|"responding"|"delivered")) { blockers.push("Resolve pending decisions."); }
        let requires_full_access = chosen.iter().any(|target| matches!(text(target,"id").split('-').next(),Some("ssh"|"container"))) && self.current["sandbox"] != "danger-full-access";
        html! {<section class="target-picker"><h3>{"Executors and working directories"}</h3>
            {if requires_full_access{html!{<p class="muted control-warning" role="status">{"SSH and containers require danger-full-access."}</p>}}else{Html::default()}}
            {if self.targets_pending{html!{<p role="status">{if active {"Executors and directories saved for the next new turn. Current turn access is unchanged."} else {"Executors and directories saved. Send a message to apply them before resuming a goal or queue."}}</p>}}else{Html::default()}}
            {if active && self.targets_pending {html!{<div class="effective-targets"><strong>{"Current turn executors"}</strong><ul>{for array(&self.current["targets"]).iter().map(|target|html!{<li>{crate::overview::environment_label(text(target,"id"),&self.targets)}{" · "}<code>{text(target,"cwd")}</code></li>})}</ul></div>}}else{Html::default()}}
            <crate::ui::Form onsubmit={ctx.link().callback(move |event:SubmitEvent|{
                let interrupting=event.submitter().is_some_and(|button|button.get_attribute("data-target-mode").as_deref()==Some("interrupt"));
                Msg::Run(if interrupting{interrupt.clone()}else{operation.clone()})
            })} actions={html!{<><button type="submit" disabled={locked}>{if active{"Save for next turn"}else{"Save executors and directories"}}</button>
                {if active{html!{<button type="submit" data-target-mode="interrupt" disabled={locked}>{"Interrupt and save"}</button>}}else{Html::default()}}</>}}>
                {for entries.iter().map(|target|{
                    let id=text(target,"id").to_owned();
                    let name=text(target,"name");
                    let index=chosen.iter().position(|s|s["id"]==id);
                    let enabled=index.is_some();
                    let mut toggled=chosen.clone();
                    if enabled {toggled.retain(|s|s["id"]!=id);} else {toggled.push(json!({"id":id,"cwd":target["cwd"]}));}
                    html!{<crate::ui::Group key={id.clone()} class="executor-entry" label={format!("Executor {name}")}>
                        <fieldset disabled={locked}>
                        <div class="executor-heading">
                            <label class="checkbox"><input type="checkbox" checked={enabled} disabled={!enabled && target["available"]!=true} onchange={ctx.link().callback(move |_|Msg::TargetDraft(json!(toggled)))}/>{format!("{} · {}{}",name,text(target,"kind"),if target["available"]==true{""}else{" · unavailable"})}</label>
                            {if let Some(index)=index {if index==0 {html!{<span class="executor-primary">{"Primary"}</span>}} else {let mut primary=chosen.clone();let entry=primary.remove(index);primary.insert(0,entry);html!{<button type="button" onclick={ctx.link().callback(move |_|Msg::TargetDraft(json!(primary)))}>{"Make primary"}</button>}}}else{Html::default()}}
                        </div>
                        {if let Some(index)=index {
                            let selected=&chosen[index];
                            let current=chosen.clone();
                            html!{<div class="target-directory"><crate::ui::FieldAction><label>{"Working directory"}<crate::ui::Input aria_label={format!("{}{} working directory",name,if index==0{" (primary)"}else{""})} value={text(selected,"cwd").to_owned()} oninput={ctx.link().callback(move |e:InputEvent|{let mut next=current.clone();next[index]["cwd"]=json!(input(e));Msg::TargetDraft(json!(next))})} rule={crate::ui::Rule::Path}/></label>
                            <crate::directory_picker::DirectoryPicker key={format!("{}:{}",self.generation,id)} client={self.connected.then(||self.client.clone()).flatten()} target={id.clone()} path={text(selected,"cwd").to_owned()} onchoose={ctx.link().callback({let targets=chosen.clone();let id=id.clone();move |path:String|{let mut next=targets.clone();if let Some(target)=next.iter_mut().find(|t|t["id"]==id){target["cwd"]=json!(path);}Msg::TargetDraft(json!(next))}})}/></crate::ui::FieldAction></div>}
                        }else{Html::default()}}
                        </fieldset>
                        {if text(target,"owner")==self.saved.selected {html!{<details class="executor-connection"><summary>{format!("SSH connection · {}",text(target,"destination"))}</summary><div class="executor-connection-actions">
                            {self.button(ctx,"Check SSH connection",Operation::CheckSshTarget{id:id.clone()})}
                            {self.button(ctx,"Replace SSH executor",Operation::ReconnectSshTarget{id:id.clone()})}
                            {if array(&target["users"]).is_empty(){self.button(ctx,"Forget executor",Operation::ForgetTarget{id:id.clone()})}else{Html::default()}}
                        </div></details>}}else{Html::default()}}
                    </crate::ui::Group>}
                })}
            </crate::ui::Form>
            <crate::ui::AddButton onclick={ctx.link().callback(|_|Msg::NewTargetSetup("session-ssh".into()))}>{"+ Add SSH executor to this session"}</crate::ui::AddButton>
            {if !blockers.is_empty(){html!{<p class="muted control-warning" role="status">{blockers.join(" ")}</p>}}else{Html::default()}}
        </section>}
    }

    fn session_ssh_form(&self, ctx: &Context<Self>, locked: bool) -> Html {
        let payload = demodex_protocol::SshTarget {
            name: self.saved.field("ssh_name"),
            destination: self.saved.field("ssh_destination"),
            cwd: self.saved.field("ssh_cwd"),
            port: nonempty(self.saved.field("ssh_port")).map(|p| p.parse::<u16>().unwrap_or(0)),
            identity_file: nonempty(self.saved.field("ssh_identity")),
            known_hosts_file: nonempty(self.saved.field("ssh_known_hosts")),
        };
        let id = self.saved.selected.clone();
        html! {<>
            <crate::ui::Form class="setup" onsubmit={ctx.link().callback(move |e:SubmitEvent|{e.prevent_default();Msg::Run(Operation::RegisterSessionSshTarget{id:id.clone(),input:payload.clone()})})} actions={html!{<button class="primary" disabled={locked||self.current["sandbox"]!="danger-full-access"}>{"Check and add SSH executor"}</button>}}>
                <fieldset disabled={locked}>
                    <crate::ui::Group title="Executor">{self.field(ctx,"ssh_name","SSH executor name","Build machine")}{self.field(ctx,"ssh_destination","SSH destination","user@host or SSH config alias")}</crate::ui::Group><crate::ui::Group title="SSH connection">{self.field(ctx,"ssh_port","SSH port (optional)","22")}{self.field(ctx,"ssh_identity","Identity file on this server (optional)","/home/user/.ssh/id_ed25519")}{self.field(ctx,"ssh_known_hosts","Known hosts file on this server (optional)","/home/user/.ssh/known_hosts")}{self.field(ctx,"ssh_cwd","Remote working directory","/workspace")}</crate::ui::Group>
                    {if self.current["sandbox"]!="danger-full-access"{html!{<p class="muted control-warning" role="status">{"Select danger-full-access before adding SSH."}</p>}}else{Html::default()}}

                </fieldset>
            </crate::ui::Form>
        </>}
    }

    fn shared_ssh_form(&self, ctx: &Context<Self>) -> Html {
        let payload = demodex_protocol::SshTarget {
            name: self.saved.field("shared_ssh_name"),
            destination: self.saved.field("shared_ssh_destination"),
            cwd: self.saved.field("shared_ssh_cwd"),
            port: nonempty(self.saved.field("shared_ssh_port")).map(|p| p.parse::<u16>().unwrap_or(0)),
            identity_file: nonempty(self.saved.field("shared_ssh_identity")),
            known_hosts_file: nonempty(self.saved.field("shared_ssh_known_hosts")),
        };
        html! {<>
            <crate::ui::Form class="setup" onsubmit={ctx.link().callback(move |e:SubmitEvent|{e.prevent_default();Msg::Run(Operation::RegisterSshTarget{input:payload.clone()})})} actions={html!{<button class="primary" disabled={self.busy||!self.connected}>{"Check and add SSH executor"}</button>}}>
                <fieldset disabled={self.busy||!self.connected}>
                    <crate::ui::Group title="Executor">{self.field(ctx,"shared_ssh_name","SSH executor name","Build machine")}{self.field(ctx,"shared_ssh_destination","SSH destination","user@host or SSH config alias")}</crate::ui::Group><crate::ui::Group title="SSH connection">{self.field(ctx,"shared_ssh_port","SSH port (optional)","22")}{self.field(ctx,"shared_ssh_identity","Identity file on this server (optional)","/home/user/.ssh/id_ed25519")}{self.field(ctx,"shared_ssh_known_hosts","Known hosts file on this server (optional)","/home/user/.ssh/known_hosts")}{self.field(ctx,"shared_ssh_cwd","Remote working directory","/workspace")}</crate::ui::Group>


                </fieldset>
            </crate::ui::Form>
        </>}
    }

    fn target_registry(&self, ctx: &Context<Self>) -> Html {
        html! {<section class="target-registry"><h3>{"Global executors"}</h3>{if !self.target_notice.is_empty(){html!{<p role="status">{self.target_notice.clone()}</p>}}else{Html::default()}}
            {for self.targets.iter().filter(|target|target["owner"].is_null()&&target["kind"]!="container").map(|target|{
                let users=array(&target["users"]);
                html!{<article class="environment-card"><h3>{text(target,"name")}</h3><p>{format!("{} · {}",text(target,"kind"),if matches!(text(target,"kind"),"external"|"ssh"){"registered · checked on attach"}else if target["available"]==true{"available"}else{"stopped / unavailable"})}</p><code>{text(target,"cwd")}</code>
                    {if text(target,"kind")=="ssh"{html!{<><p>{format!("SSH: {}",text(target,"destination"))}</p>{self.button(ctx,"Check SSH connection",Operation::CheckSshTarget{id:text(target,"id").into()})}{self.button(ctx,"Replace SSH executor",Operation::ReconnectSshTarget{id:text(target,"id").into()})}<p class="muted">{"Replacing this connection disconnects every session using it. Pause those sessions first, then reconnect them afterward."}</p></>}}else{Html::default()}}
                    <p>{if users.is_empty(){"No attached sessions".into()}else{format!("Used by: {}",users.iter().map(|id|self.sessions.iter().find(|s|s["id"]==*id).map(crate::overview::identity).unwrap_or_else(||id.as_str().unwrap_or("").into())).collect::<Vec<_>>().join(", "))}}</p>
                    {if matches!(text(target,"kind"),"external"|"ssh") && users.is_empty(){self.button(ctx,"Forget executor",Operation::ForgetTarget{id:text(target,"id").into()})}else{Html::default()}}
                </article>}
            })}
            <crate::ui::AddButton onclick={ctx.link().callback(|_|Msg::NewTargetSetup("shared-ssh".into()))}>{"+ Add SSH executor"}</crate::ui::AddButton>
            <crate::ui::AddButton onclick={ctx.link().callback(|_|Msg::NewTargetSetup("external".into()))}>{"+ Register external executor"}</crate::ui::AddButton>
        </section>}
    }

    fn external_target_form(&self, ctx: &Context<Self>) -> Html {
        let payload = demodex_protocol::RegisterTarget {
            name: self.saved.field("target_name"),
            url: self.saved.field("target_url"),
            cwd: self.saved.field("target_cwd"),
        };
        html!{<crate::ui::Form class="setup" onsubmit={ctx.link().callback(move |e:SubmitEvent|{e.prevent_default();Msg::Run(Operation::RegisterTarget{input:payload.clone()})})} actions={html!{<button class="primary" disabled={self.busy||!self.connected}>{"Register executor"}</button>}}>
                <crate::ui::Group title="Executor">{self.field(ctx,"target_name","Executor name","Build machine")}{self.field(ctx,"target_url","Executor WebSocket URL","ws://127.0.0.1:4501")}{self.field(ctx,"target_cwd","Default working directory","/workspace")}</crate::ui::Group>

            </crate::ui::Form>}
    }

    pub(super) fn create_container_form(&self, ctx: &Context<Self>) -> Html {
        let container = demodex_protocol::NewContainer {
            name: self.saved.field("container_name"),
            engine: match self.saved.field("container_engine").as_str() { "podman" => "podman", _ => "docker" }.into(),
            image: self.saved.field("container_image"),
            memory_mib: self.saved.field("container_memory").parse().unwrap_or(4096),
            cpus: self.saved.field("container_cpus").parse().unwrap_or(2),
        };
        html! {
                    <crate::ui::Form class="setup" onsubmit={ctx.link().callback(move |e:SubmitEvent|{e.prevent_default();Msg::Run(Operation::CreateContainer{input:container.clone()})})} actions={html!{<button class="primary" disabled={self.busy||!self.connected}>{"Create and start container"}</button>}}>
                        <crate::ui::Group title="Container">{self.field(ctx,"container_name","Container name","Work container")}
                        <label for="container_engine">{"Container engine"}</label><select id="container_engine" onchange={ctx.link().callback(|e:Event|Msg::Field("container_engine".into(),e.target_unchecked_into::<HtmlSelectElement>().value()))}>
                            <option value="docker" selected={self.saved.field("container_engine")!="podman"}>{"Docker"}</option>
                            <option value="podman" selected={self.saved.field("container_engine")=="podman"}>{"Podman"}</option>
                        </select>
                        {self.field(ctx,"container_image","Local container image","ubuntu:24.04")}
                        </crate::ui::Group><crate::ui::Group title="Resources"><div class="resource-fields"><label>{"Container memory (MiB)"}<crate::ui::Input kind="number" min="256" max="65536" value={self.saved.field("container_memory")} placeholder="4096" oninput={ctx.link().callback(|e:InputEvent|Msg::Field("container_memory".into(),input(e)))} aria_label="Container memory (MiB)" rule={crate::ui::Rule::Text}/></label>
                        <label>{"Container CPUs"}<crate::ui::Input kind="number" min="1" max="32" value={self.saved.field("container_cpus")} placeholder="2" oninput={ctx.link().callback(|e:InputEvent|Msg::Field("container_cpus".into(),input(e)))} aria_label="Container CPUs" rule={crate::ui::Rule::Text}/></label></div>

                        </crate::ui::Group>
                    </crate::ui::Form>
        }
    }

    fn environment_view(&self, ctx: &Context<Self>) -> Html {
        html! {<div class="server-settings">
            <crate::ui::Group class="runtime-panel account-status" title="Codex account">{if self.runtime["running"].as_bool()==Some(true){if !self.runtime["account"].is_null(){html!{<p>{format!("Signed in {} · {} profile",text(&self.runtime["account"],"email"),text(&self.runtime,"profile"))}</p>}}else{self.button(ctx,"Sign in with ChatGPT",Operation::Login)}}else{self.button(ctx,"Start Codex runtime",Operation::StartRuntime)}}
                {if !self.login.is_null(){html!{<><a href={text(&self.login,"verificationUrl").to_owned()} target="_blank" rel="noopener noreferrer">{"Continue sign-in in your browser"}</a><p>{"Device code: "}<strong>{text(&self.login,"userCode")}</strong></p></>}}else{Html::default()}}
                {if let Some(error)=self.runtime["error"].as_str(){html!{<p class="muted">{error}</p>}}else{Html::default()}}
            </crate::ui::Group>
            {if let Some(client)=self.client.clone(){html!{<crate::claude_account::ClaudeAccount key={format!("claude:{}",self.generation)} client={client}/>}}else{Html::default()}}
            {if let Some(client)=self.client.clone(){html!{<crate::bug_reports::BugReports key={format!("reports:{}:{}",self.saved.host,self.generation)} client={client} server_id={self.runtime["bug_reports"]["server_id"].as_str().unwrap_or("").to_owned()} onseen={ctx.link().callback(Msg::BugReportsSeen)}/>}}else{Html::default()}}
            {if let Some(client)=self.client.clone(){html!{<crate::notifications::Notifications key={format!("{}:{}",self.saved.host,self.generation)} client={client} host={self.saved.host.clone()}/>}}else{Html::default()}}
            {if let Some(client)=self.client.clone(){html!{<crate::prompt_settings::PromptSettings key={format!("prompts:{}:{}",self.saved.host,self.generation)} client={client}/>}}else{Html::default()}}
            {if let Some(client)=self.client.clone(){html!{<crate::plugin_settings::PluginSettings key={format!("plugins:{}:{}",self.saved.host,self.generation)} client={client}/>}}else{Html::default()}}
            <crate::ui::Group title="New session defaults">
                <label for="default_sandbox">{"Default sandbox"}</label>
                <select id="default_sandbox" disabled={self.busy||!self.connected||self.runtime.is_null()} onchange={ctx.link().callback(|e:Event| {
                    sandbox_choice(&e.target_unchecked_into::<HtmlSelectElement>().value())
                        .map(|sandbox|Operation::SetDefaultSandbox{sandbox})
                        .map_or_else(Msg::InvalidForm,Msg::Run)
                })}>
                    <option value="" selected={self.runtime["default_sandbox"].is_null()}>{"Codex default / saved policy"}</option>
                    <option value="read-only" selected={self.runtime["default_sandbox"]=="read-only"}>{"Read-only"}</option>
                    <option value="workspace-write" selected={self.runtime["default_sandbox"]=="workspace-write"}>{"Workspace-write"}</option>
                    <option value="danger-full-access" selected={self.runtime["default_sandbox"]=="danger-full-access"}>{"Danger-full-access"}</option>
                </select>
                <p class="muted">{"Saves immediately for this server. Preselects the sandbox in New Session; you can override it before creating. Existing and resumed sessions keep their policies."}</p>
                {if let Some(client)=self.client.clone(){html!{<crate::default_models::DefaultModelsEditor key={format!("default-models:{}:{}",self.saved.host,self.generation)} client={client} saved={self.runtime["default_models"].clone()} disabled={self.busy||!self.connected||self.runtime.is_null()} onrun={ctx.link().callback(Msg::Run)}/>}}else{Html::default()}}
            </crate::ui::Group>
            <crate::runtime_features::RuntimeFeatures runtime={self.runtime.clone()} disabled={self.busy||!self.connected} onrun={ctx.link().callback(Msg::Run)}/>
            <crate::ui::Group class="settings-targets" title="Executors">
            {self.target_registry(ctx)}
            <div class="target-management-grid">
            <section class="container-management"><h3>{"Containers"}</h3>
                {for self.targets.iter().filter(|target|target["kind"]=="container").map(|target|{
                    let id=text(target,"id").strip_prefix("container-").unwrap_or_default().to_owned();
                    html!{<section class="environment-card"><h3>{text(target,"name")}</h3><p>{format!("{} · {} · {}",text(target,"engine"),text(target,"image"),text(target,"status"))}</p>
                        <div class="environment-actions">{if target["status"]=="running"{self.button(ctx,"Stop · keep workspace",Operation::StopContainer{id})}else{self.button(ctx,"Start container",Operation::StartContainer{id})}}</div>
                        {if let Some(error)=target["error"].as_str(){html!{<p class="error">{error}</p>}}else{Html::default()}}
                    </section>}
                })}
                <crate::ui::AddButton onclick={ctx.link().callback(|_|Msg::NewTargetSetup("container".into()))}>{"+ Create container"}</crate::ui::AddButton>
            </section>
            <section class="vm-management"><h3>{"Virtual machines"}</h3>
                {for self.environments.iter().map(|env| {
                    let id=text(env,"id").to_owned();
                    let status=text(env,"status");
                    let target=self.targets.iter().find(|target|text(target,"id")==format!("vm-{id}"));
                    let users=target.and_then(|target|target["users"].as_array());
                    let attached=users.map(Vec::len);
                    let delete=Operation::DeleteEnvironment{id:id.clone()};
                    let detach=Operation::DetachEnvironmentExecutors{id:id.clone()};
                    html!{<section class="environment-card"><h3>{text(env,"name")}</h3><p>{status}</p>
                        <p>{attached.map(|count|format!("{count} attached session(s)")).unwrap_or_else(||"Checking attached executors…".into())}</p>
                        <div class="environment-actions">
                            {if status=="running" || status=="starting" || status=="error" {self.button(ctx,"Stop · keep disk",Operation::StopEnvironment{id:id.clone()})}else{self.button(ctx,"Start",Operation::StartEnvironment{id:id.clone()})}}
                            <button type="button" disabled={self.busy || !self.connected || !attached.is_some_and(|n|n>0)} onclick={ctx.link().callback(move |_|Msg::Run(detach.clone()))}>{"Detach executors"}</button>
                            <button type="button" class="danger" disabled={self.busy || !self.connected || status!="stopped" || attached!=Some(0)} onclick={ctx.link().callback(move |_|Msg::Run(delete.clone()))}>{"Delete VM"}</button>
                        </div>
                        <crate::vm_config::Card key={format!("vm-config:{id}")} environment={env.clone()} disabled={self.busy||!self.connected} onrun={ctx.link().callback(Msg::Run)}/>
                        <p class="muted">{"To delete: stop the VM and detach its executors. Deletion permanently removes its disk; conversations are kept."}</p>
                        {if let Some(error)=env["error"].as_str(){html!{<p class="error">{error}</p>}}else{Html::default()}}
                    </section>}
                })}
                <crate::ui::AddButton onclick={ctx.link().callback(|_|Msg::NewTargetSetup("vm".into()))}>{"+ Create VM"}</crate::ui::AddButton>
            </section>
            </div></crate::ui::Group>
        </div>}
    }
}
fn nonempty(value: String) -> Option<String> {
    let value = value.trim().to_owned();
    if value.is_empty() { None } else { Some(value) }
}

fn sandbox_choice(value: &str) -> Result<Option<demodex_protocol::Sandbox>, String> {
    use demodex_protocol::Sandbox;
    match value {
        "" => Ok(None),
        "read-only" => Ok(Some(Sandbox::ReadOnly)),
        "workspace-write" => Ok(Some(Sandbox::WorkspaceWrite)),
        "danger-full-access" => Ok(Some(Sandbox::DangerFullAccess)),
        _ => Err("Select a valid sandbox policy before submitting.".into()),
    }
}

#[cfg(test)]
mod form_tests {
    #[test]
    fn malformed_saved_sandbox_never_becomes_default_access() {
        assert_eq!(super::sandbox_choice(""), Ok(None));
        assert_eq!(
            super::sandbox_choice("read-only"),
            Ok(Some(demodex_protocol::Sandbox::ReadOnly))
        );
        assert!(super::sandbox_choice("corrupted-setting").is_err());
    }
}
