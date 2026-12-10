use ractor::{ActorRef, RpcReplyPort};
use ractor_wormhole::WormholeTransmaterializable;
use serde::{Deserialize, Serialize};

/// Extensible upstream Codex data, kept intact across daemon and client versions.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(transparent)]
pub struct CodexRecord(pub serde_json::Value);

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ModelPromptOverride {
    pub text: String,
    pub reviewed_default: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct PromptSettings {
    pub models: std::collections::BTreeMap<String, ModelPromptOverride>,
    pub append: String,
    pub integration: Option<ModelPromptOverride>,
    pub include_project: bool,
}
impl Default for PromptSettings {
    fn default() -> Self {
        Self { models: Default::default(), append: String::new(), integration: None, include_project: true }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Session {
    pub id: String,
    pub name: String,
    pub endpoint: String,
    pub thread_id: Option<String>,
    pub targets: Vec<Target>,
    pub status: String,
    pub error: Option<String>,
    pub archived: bool,
    #[serde(default)]
    pub starred: bool,
    #[serde(default)]
    pub sort_order: i64,
    /// Latest accepted user send, steer, or queue submission recorded by Demodex.
    #[serde(default)]
    pub last_user_message_at: Option<String>,
    pub sandbox: Option<Sandbox>,
    pub effective_sandbox: Option<serde_json::Value>,
    pub context_usage: serde_json::Value,
    pub presentation: Presentation,
    /// Present for terminal-backed sessions (Antigravity CLI in a VM tmux session).
    /// These have no Codex thread and accept no prompts or model controls.
    #[serde(default)]
    pub terminal: Option<TerminalSession>,
    /// Present for Antigravity ACP sessions (`agy acp` in a VM over stdio).
    /// These are human-driven ACP sessions with no Codex app-server.
    #[serde(default)]
    pub acp: Option<AcpSession>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct AcpSession {
    pub environment_id: String,
    pub cwd: String,
    /// ACP session ID persisted by `agy` in the VM for `session/resume`.
    pub acp_session_id: Option<String>,
    pub model: Option<String>,
    pub mode: Option<String>,
    #[serde(default)]
    pub skip_permissions: bool,
    #[serde(default)]
    pub mcp_servers: Vec<AcpMcpServer>,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, WormholeTransmaterializable)]
#[serde(deny_unknown_fields, default)]
pub struct AcpMcpServer {
    pub name: String,
    /// `"stdio"` (command in the VM) or `"http"` (HTTP MCP endpoint URL).
    pub transport: String,
    /// Executable/command for `"stdio"`, or URL for `"http"`.
    pub target: String,
    pub args: Vec<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct TerminalSession {
    pub environment_id: String,
    pub cwd: String,
    /// `running`, `exited`, `missing` (no tmux session, e.g. after a VM restart),
    /// `stopped` (archived; process ended by Demodex) or `unknown` (VM not running).
    pub state: String,
    pub exit_status: Option<i32>,
    /// Antigravity conversation to resume, when known.
    pub conversation: Option<String>,
    /// `working` or `idle` from agy's persisted run status of that conversation,
    /// while the process runs; absent when unknown.
    #[serde(default)]
    pub activity: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ProjectGit {
    pub target: String,
    pub executor: String,
    pub path: String,
    pub state: String,
    pub checked_at_ms: u64,
    pub status: Option<GitStatus>,
    pub error: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct GitStatus {
    pub root: String,
    pub parent_levels: u32,
    pub branch: String,
    pub oid: String,
    pub ahead: Option<u64>,
    pub behind: Option<u64>,
    pub staged: u64,
    pub unstaged: u64,
    pub untracked: u64,
    pub conflicts: u64,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Presentation {
    pub name: String,
    pub icon: String,
    pub context_reporting: bool,
    pub context: Option<UserVisibleContext>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
// Accept legacy description fields in persisted contexts and older thread tool calls.
pub struct UserVisibleContext {
    pub environment_id: String,
    pub path: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Event {
    pub seq: i64,
    pub at: String,
    pub message: serde_json::Value,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, WormholeTransmaterializable)]
pub struct ConversationPageCursor {
    pub through: i64,
    pub before: u64,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ConversationSnapshot {
    pub items: Vec<serde_json::Value>,
    pub cursor: i64,
    pub event_count: u64,
    pub older: Option<ConversationPageCursor>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Pending {
    pub key: String,
    pub method: String,
    pub params: serde_json::Value,
    pub state: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Environment {
    pub id: String,
    pub name: String,
    pub memory_mib: u32,
    pub cpus: u16,
    pub internet: bool,
    pub status: String,
    pub error: Option<String>,
    /// Applied at the next start; the running VM keeps its boot-time configuration.
    pub config: EnvironmentConfig,
    /// Resolved nixpkgs source for VM packages; absent until packages are first resolved.
    pub pin: Option<NixpkgsPin>,
    /// Shares mounted in the running VM (boot-time plus live-added); absent when
    /// not running. Differences to `config.shares` apply at the next start.
    #[serde(default)]
    pub running_shares: Option<Vec<FolderShare>>,
}

/// Declarative VM additions. Packages are built on the host from the VM's own
/// nixpkgs pin and installed into a Demodex-managed guest profile.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, WormholeTransmaterializable)]
#[serde(default)]
pub struct EnvironmentConfig {
    /// Nixpkgs attribute paths, for example `ripgrep` or `python3Packages.numpy`.
    pub packages: Vec<String>,
    pub allow_unfree: bool,
    /// Flake reference for the VM's nixpkgs; empty means the host's `nixpkgs` registry entry.
    pub nixpkgs: String,
    /// Serve the host's /nix/store read-only as a signed binary cache inside the VM.
    pub host_cache: bool,
    /// Auto-unlocked Secret Service (gnome-keyring) in a lingering user session.
    pub keyring: bool,
    /// virtiofs host folder shares, mounted at boot.
    pub shares: Vec<FolderShare>,
}
impl Default for EnvironmentConfig {
    fn default() -> Self {
        Self { packages: vec![], allow_unfree: false, nixpkgs: String::new(), host_cache: true, keyring: false, shares: vec![] }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, WormholeTransmaterializable)]
pub struct FolderShare {
    pub host: String,
    pub guest: String,
    pub writable: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct NixpkgsPin {
    /// The configured reference, or `nixpkgs` for the host registry default.
    pub reference: String,
    /// Locked URL reported by `nix flake metadata`.
    pub url: String,
    pub nar_hash: String,
    /// Host store path of the source tree.
    pub path: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct SessionDetail {
    pub session: Session,
    pub pending: Vec<Pending>,
    pub queued: serde_json::Value,
    pub queue_error: serde_json::Value,
    pub controls: serde_json::Value,
    pub background: serde_json::Value,
    pub target_selection: Option<Vec<Selection>>,
    pub targets_pending: bool,
}
/// A report captures the originating session and project at filing time.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct BugReport {
    pub id: i64,
    pub created_at: String,
    pub title: String,
    pub description: String,
    pub session_id: String,
    pub thread_id: Option<String>,
    pub session_title: String,
    pub project: Option<UserVisibleContext>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct BugReportPage {
    pub reports: Vec<BugReport>,
    pub next_before: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub enum Response {
    BugReports(BugReportPage),
    Conversation(ConversationSnapshot),
    ConversationSearch { matched: bool, older: Option<ConversationPageCursor> },
    Sessions(Vec<Session>),
    ProjectGit(Vec<ProjectGit>),
    Session(Session),
    Detail(SessionDetail),
    Events(Vec<Event>),
    Environments(Vec<Environment>),
    Environment(Environment),
    /// Codex runtime/catalog/command records remain extensible.
    Record(CodexRecord),
}

// Serialize only the data records through serde; actor references and reply ports
// still use Wormhole's context-aware transport. No JSON strings in the public API.
macro_rules! serde_wire {
    ($ty:ty) => {
        #[async_trait::async_trait]
        impl ractor_wormhole::transmaterialization::ContextTransmaterializable for $ty {
            async fn immaterialize(
                self,
                _: &ractor_wormhole::transmaterialization::TransmaterializationContext,
            ) -> ractor_wormhole::transmaterialization::TransmaterializationResult<Vec<u8>> {
                Ok(serde_json::to_vec(&self)?)
            }
            async fn rematerialize(
                _: &ractor_wormhole::transmaterialization::TransmaterializationContext,
                data: &[u8],
            ) -> ractor_wormhole::transmaterialization::TransmaterializationResult<Self> {
                Ok(serde_json::from_slice(data)?)
            }
        }
    };
}
serde_wire!(CodexRecord);
serde_wire!(PromptSettings);
serde_wire!(Response);

impl Response {
    /// Presentation adapter for dynamic renderers and persisted legacy receipts.
    pub fn into_value(self) -> serde_json::Value {
        match self {
            Self::BugReports(value) => serde_json::json!(value),
            Self::ProjectGit(value) => serde_json::json!(value),
            Self::Sessions(value) => serde_json::json!(value),
            Self::Session(value) => serde_json::json!(value),
            Self::Detail(value) => serde_json::json!(value),
            Self::Conversation(value) => serde_json::json!(value),
            Self::ConversationSearch { matched, older } => serde_json::json!({"matched":matched,"older":older}),
            Self::Events(value) => serde_json::json!(value),
            Self::Environments(value) => serde_json::json!(value),
            Self::Environment(value) => serde_json::json!(value),
            Self::Record(value) => value.0,
        }
    }
    pub fn from_value(
        operation: &Operation,
        value: serde_json::Value,
    ) -> Result<Self, serde_json::Error> {
        Ok(match operation {
            Operation::BugReports { .. } => Self::BugReports(serde_json::from_value(value)?),
            Operation::ProjectGit => Self::ProjectGit(serde_json::from_value(value)?),
            Operation::Sessions => Self::Sessions(serde_json::from_value(value)?),
            Operation::CreateSession { .. }
            | Operation::CreateSessionWithPrompt { .. }
            | Operation::HostSessionWithPrompt { .. }
            | Operation::ExternalSession { .. }
            | Operation::HostSession { .. }
            | Operation::EnvironmentSession { .. }
            | Operation::CreateTerminalSession { .. }
            | Operation::CreateAcpSession { .. } => Self::Session(serde_json::from_value(value)?),
            Operation::Detail { .. } => Self::Detail(serde_json::from_value(value)?),
            Operation::Conversation { .. } => Self::Conversation(serde_json::from_value(value)?),
            Operation::Events { .. } => Self::Events(serde_json::from_value(value)?),
            Operation::Environments => Self::Environments(serde_json::from_value(value)?),
            Operation::CreateEnvironment { .. } | Operation::UpdateEnvironment { .. } => {
                Self::Environment(serde_json::from_value(value)?)
            }
            _ => Self::Record(CodexRecord(value)),
        })
    }
}

#[derive(Debug, WormholeTransmaterializable)]
pub enum Login {
    Authenticate {
        version: u32,
        token: String,
        reply: RpcReplyPort<Result<ActorRef<Api>, String>>,
    },
}

#[derive(Debug, WormholeTransmaterializable)]
pub enum Api {
    /// Ephemeral, connection-owned audio. Never enters durable mutation receipts.
    Voice { command: VoiceCommand, reply: RpcReplyPort<Result<VoiceReply, String>> },
    /// Connection-owned terminal views of terminal sessions; closed with the connection.
    /// Bytes are passed through; the daemon never records or interprets them.
    Terminal { command: TerminalCommand, reply: RpcReplyPort<Result<(), String>> },
    /// Connection-owned spoken-reply listener; released when the connection closes.
    SpeechListener { session: String, enabled: bool, reply: RpcReplyPort<Result<(), String>> },
    Call {
        request_id: String,
        operation: Operation,
        reply: RpcReplyPort<Result<Response, String>>,
    },
    Watch {
        sink: ActorRef<Notice>,
        reply: RpcReplyPort<()>,
    },
}

#[derive(Clone, Debug, PartialEq, WormholeTransmaterializable)]
pub enum Notice {
    /// Full invalidation, including recovery after lost notices.
    Changed,
    /// Periodic account/runtime refresh; no transcript or registry invalidation.
    Runtime,
    /// New session events; state also invalidates its detail and session summaries.
    Session { id: String, state: bool },
}

/// Commands use shared domain types; JSON is confined to extensible Codex records.
/// The transport itself is Wormhole: typed actor calls/reply ports and callbacks.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, WormholeTransmaterializable)]
pub enum Operation {
    BugReports { before: Option<i64> },
    PushSettings { device_id: String },
    RegisterPush { input: PushRegistration },
    RemovePush { device_id: String },
    TestPush { device_id: String },
    Sessions,
    ProjectGit,
    StopBackground {
        id: String,
        generation: String,
        processes: Vec<(String, String)>,
    },
    Detail {
        id: String,
    },
    Events {
        id: String,
        after: i64,
    },
    Runtime,
    RuntimeModels,
    PluginSettings { id: Option<String> },
    SavePluginSettings { id: Option<String>, expected_revision: u64, expected_disabled: Vec<String>, disabled: Vec<String> },
    Conversation { id: String, older: Option<ConversationPageCursor> },
    SearchConversation { id: String, query: String, older: Option<ConversationPageCursor> },
    DefaultPrompt,
    PromptSettings,
    SavePromptSettings { expected_revision: u64, settings: PromptSettings },
    InstructionFiles { target: Option<Selection> },
    SessionPromptSettings { id: String },
    ApplySessionPromptSettings { id: String, include_project: Option<bool> },
    CreateSessionWithPrompt { input: SelectedSession, prompt: String },
    HostSessionWithPrompt { input: HostSession, prompt: String },
    StartRuntime,
    SetRuntimeFeature { name: String, enabled: Option<bool> },
    SetDefaultSandbox { sandbox: Option<Sandbox> },
    /// Per-provider New Session model defaults; preselection only.
    SetDefaultModels { settings: DefaultModels },
    RestartRuntime,
    RestartClaudeRuntime,
    Login,
    ClaudeAccount,
    ClaudeUsage,
    BeginClaudeLogin,
    RefreshClaudeModels,
    CompleteClaudeLogin { login_id: String, code: String },
    DisconnectClaudeAccount,
    SavedThreads {
        cursor: Option<String>,
        search: String,
    },
    CreateSession {
        input: SelectedSession,
    },
    HostSession {
        input: HostSession,
    },
    ExternalSession {
        input: NewSession,
    },
    Connect {
        id: String,
    },
    Takeover {
        id: String,
        expected_daemon: String,
        expected_threads: Vec<String>,
    },
    StarSession { id: String, starred: bool },
    MoveSession { id: String, neighbor: String },
    ReorderSessions { expected: Vec<String>, ids: Vec<String> },
    RenameSession {
        id: String,
        name: String,
    },
    Archive {
        id: String,
        archived: bool,
    },
    Sandbox {
        id: String,
        input: SandboxChoice,
    },
    Models {
        id: String,
    },
    Model {
        id: String,
        input: ModelChoice,
    },
    SetSubagentLimit {
        id: String,
        limit: Option<u32>,
    },
    SetContextWindow {
        id: String,
        window: Option<i64>,
    },
    Goal {
        id: String,
        input: GoalAction,
    },
    Prompt {
        id: String,
        text: String,
    },
    QueuePrompt {
        id: String,
        text: String,
    },
    CancelQueued {
        id: String,
        queued_id: String,
    },
    ResumeQueue {
        id: String,
    },
    MessageFiles { id: String, item: String },
    RefreshMessageFile { id: String, item: String, destination: String },
    BindMessageFileHost { id: String, item: String, destination: String, executor: String, target: String },
    ReadMessageFile { id: String, item: String, destination: String, executor: String },
    /// Original shared file, encoded as base64.
    UploadFile { id: String, name: String, data: String },
    /// Read a previously uploaded image on its captured executor.
    ReadUploadedImage { id: String, path: String },
    /// Read a recorded demodex.speak clip, encoded as base64 WAV.
    ReadSpeechClip { id: String, clip: String },
    UploadImage {
        id: String,
        bytes: Vec<u8>,
    },
    Interrupt {
        id: String,
    },
    Answer {
        id: String,
        key: String,
        result: CodexRecord,
    },
    Environments,
    Targets,
    BrowseDirectories { target: String, path: String },
    RegisterTarget {
        input: RegisterTarget,
    },
    RegisterSshTarget {
        input: SshTarget,
    },
    RegisterSessionSshTarget {
        id: String,
        input: SshTarget,
    },
    CheckSshTarget {
        id: String,
    },
    ReconnectSshTarget {
        id: String,
    },
    ForgetTarget {
        id: String,
    },
    SelectTargets {
        id: String,
        input: SelectTargets,
    },
    ChangeTargets {
        id: String,
        input: SelectTargets,
        mode: TargetChangeMode,
    },
    CreateContainer {
        input: NewContainer,
    },
    StartContainer {
        id: String,
    },
    StopContainer {
        id: String,
    },
    CreateEnvironment {
        input: NewEnvironment,
    },
    StartEnvironment {
        id: String,
    },
    RefreshAntigravityUsage {
        id: String,
    },
    StopEnvironment {
        id: String,
    },
    DetachEnvironmentExecutors {
        id: String,
    },
    DeleteEnvironment {
        id: String,
    },
    /// Create an Antigravity ACP session (`agy acp`) in a running VM.
    CreateAcpSession {
        input: NewAcpSession,
    },
    /// Change the active ACP execution mode (e.g. `default`, `accept-edits`, `plan`).
    SetAcpMode {
        id: String,
        mode: String,
    },
    /// Toggle `--dangerously-skip-permissions` for an idle ACP session (restarts `agy acp` and resumes).
    SetAcpSkipPermissions {
        id: String,
        skip_permissions: bool,
    },
    /// Create a terminal-backed Antigravity CLI session in a running VM.
    CreateTerminalSession {
        input: NewTerminalSession,
    },
    /// Start the terminal session's command again: `agy --resume <conversation>`
    /// when known and `fresh` is false, otherwise a new `agy` conversation.
    RestartTerminalSession {
        id: String,
        fresh: bool,
    },
    /// Replace the VM configuration, applied at its next start. `refresh_pin`
    /// re-resolves the nixpkgs reference even when it is unchanged.
    UpdateEnvironment {
        id: String,
        config: EnvironmentConfig,
        refresh_pin: bool,
    },
    EnvironmentSession {
        id: String,
        input: SessionName,
    },
    Receipt {
        id: String,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, WormholeTransmaterializable)]
#[serde(default)]
#[derive(Default)]
pub struct NewSession {
    pub name: String,
    pub endpoint: String,
    pub targets: Vec<Target>,
    pub thread_id: Option<String>,
    pub sandbox: Option<Sandbox>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, WormholeTransmaterializable)]
#[serde(deny_unknown_fields)]
pub struct RegisterTarget {
    pub name: String,
    pub url: String,
    pub cwd: String,
}

#[derive(
    Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, WormholeTransmaterializable,
)]
pub enum TargetChangeMode {
    NextTurn,
    Interrupt,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, WormholeTransmaterializable)]
#[serde(deny_unknown_fields)]
pub struct SelectTargets {
    pub targets: Vec<Selection>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, WormholeTransmaterializable)]
pub struct SandboxChoice {
    pub sandbox: Option<Sandbox>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, WormholeTransmaterializable)]
#[serde(deny_unknown_fields)]
pub struct SelectedSession {
    pub name: String,
    pub targets: Vec<Selection>,
    pub sandbox: Option<Sandbox>,
    pub include_project: Option<bool>,
    pub model: Option<ModelChoice>,
    pub context_window: Option<i64>,
    pub max_subagents: Option<u32>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, WormholeTransmaterializable)]
pub struct HostSession {
    pub name: String,
    pub thread_id: Option<String>,
    pub sandbox: Option<Sandbox>,
    pub cwd: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, WormholeTransmaterializable)]
#[serde(default)]
#[derive(Default)]
pub struct NewEnvironment {
    pub name: String,
    pub memory_mib: u32,
    pub cpus: u16,
    pub internet: bool,
    pub config: EnvironmentConfig,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, WormholeTransmaterializable)]
pub struct NewTerminalSession {
    pub name: String,
    pub environment_id: String,
    /// Existing absolute directory inside the VM.
    pub cwd: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, WormholeTransmaterializable)]
#[serde(default)]
pub struct NewAcpSession {
    pub name: String,
    pub environment_id: String,
    /// Existing absolute directory inside the VM.
    pub cwd: String,
    pub mode: Option<String>,
    pub skip_permissions: bool,
    pub mcp_servers: Vec<AcpMcpServer>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, WormholeTransmaterializable)]
pub struct SessionName {
    pub name: String,
    pub sandbox: Option<Sandbox>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, WormholeTransmaterializable)]
pub struct Target {
    pub id: String,
    pub url: String,
    pub cwd: String,
}

#[derive(
    Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, WormholeTransmaterializable,
)]
#[serde(rename_all = "kebab-case")]
pub enum Sandbox {
    ReadOnly,
    WorkspaceWrite,
    DangerFullAccess,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, WormholeTransmaterializable)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    pub id: String,
    pub cwd: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, WormholeTransmaterializable)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ModelChoice {
    pub model: String,
    pub effort: String,
    pub service_tier: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq, WormholeTransmaterializable)]
#[serde(rename_all = "lowercase")]
pub enum ModelProvider {
    #[default]
    Codex,
    Claude,
}

/// New Session preselection. The preferred provider's default is chosen unless
/// its reported quota is exhausted while the other provider's is not.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, WormholeTransmaterializable)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct DefaultModels {
    pub codex: Option<ModelChoice>,
    pub claude: Option<ModelChoice>,
    pub preferred: ModelProvider,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, WormholeTransmaterializable)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct GoalAction {
    pub action: String,
    pub objective: Option<String>,
    pub token_budget: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, WormholeTransmaterializable)]
#[serde(deny_unknown_fields)]
pub struct SshTarget {
    pub name: String,
    pub destination: String,
    pub cwd: String,
    pub port: Option<u16>,
    pub identity_file: Option<String>,
    pub known_hosts_file: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, WormholeTransmaterializable)]
#[serde(deny_unknown_fields)]
pub struct NewContainer {
    pub name: String,
    pub engine: String,
    pub image: String,
    pub memory_mib: u32,
    pub cpus: u16,
}

/// One browser installation's encrypted push subscription. Never returned by reads.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, WormholeTransmaterializable)]
pub struct PushRegistration {
    pub device_id: String,
    pub endpoint: String,
    pub p256dh: String,
    pub auth: String,
    pub frontend_url: String,
    pub server_url: String,
    pub hide_preview: bool,
}

/// Parsed destinations are shared by the daemon and browser; only explicit user
/// actions may install an approved web URL into an active attribute.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub enum LinkDestination {
    Web { url: String, host: String, warnings: Vec<String> },
    File { path: String },
    Unsupported { reason: String },
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct MessageLink {
    pub destination: String,
    pub title: String,
    pub kind: LinkDestination,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct FileHost {
    pub target: String,
    pub fingerprint: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct FileCheck {
    pub executor: String,
    #[serde(default)]
    pub executor_name: String,
    #[serde(default)]
    pub host: Option<FileHost>,
    #[serde(default)]
    pub unavailable_reason: Option<String>,
    pub path: String,
    pub state: String,
    pub checked_at_ms: Option<u64>,
    pub metadata: Option<serde_json::Value>,
    pub error: Option<String>,
    #[serde(default)]
    pub available: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct MessageFile {
    pub destination: String,
    pub checks: Vec<FileCheck>,
    pub note: Option<String>,
}

#[derive(Debug, WormholeTransmaterializable)]
pub enum TerminalCommand {
    /// Attach a new view. Output arrives at `sink`; at most 256 KiB stay unacknowledged.
    Open { id: String, session: String, cols: u16, rows: u16, sink: ActorRef<TerminalOutput> },
    Input { id: String, data: Vec<u8> },
    Resize { id: String, cols: u16, rows: u16 },
    /// Total output bytes processed by the view so far.
    Ack { id: String, bytes: u64 },
    Close { id: String },
}
#[derive(Clone, Debug, Serialize, Deserialize, WormholeTransmaterializable)]
pub enum TerminalOutput {
    Data { id: String, data: Vec<u8> },
    /// The view ended; no further output follows for this id.
    Closed { id: String, reason: String },
}

#[derive(Clone, Debug, Serialize, Deserialize, WormholeTransmaterializable)]
pub enum VoiceCommand {
    Start { id: String, language: String, session: String },
    Audio { id: String, sequence: u32, pcm: Vec<i16> },
    Finish { id: String },
    Cancel { id: String },
}
#[derive(Clone, Debug, Serialize, Deserialize, WormholeTransmaterializable)]
pub enum VoiceReply { Ready { model: String }, Ack, Text(String) }
