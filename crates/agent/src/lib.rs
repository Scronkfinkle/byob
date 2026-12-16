//! Headless agent engine.
//!
//! The engine runs on its own thread and owns all state. Clients (the desktop window, each
//! browser tab via `byob-server`) attach with [`EngineHandle::connect`] and speak only
//! [`byob_protocol`] messages.
//!
//! Chats live in `byob-store`. Each client looks at one chat at a time (desktop and phone may
//! look at different ones); turns run in the engine regardless of who is watching, one per
//! chat, and entry updates only go to the clients looking at that chat. Streamed text is
//! written to the database in batches (every [`FLUSH_EVERY`]), not per token.
//!
//! It also owns the multi-round tool-calling loop (`turn`), the permission gate
//! ([`permissions`]) and pending approvals: a turn that needs approval blocks until a
//! client answers the approval card, or the turn is stopped.
#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable))]

mod adapt;
#[cfg(test)]
mod adapt_tests;
#[cfg(test)]
mod anthropic_tests;
#[cfg(test)]
mod artifact_view_tests;
pub mod attachments;
mod authoring;
#[cfg(test)]
mod backend_tests;
mod backends;
pub mod bench;
#[cfg(test)]
mod bundled_tests;
pub mod capture;
mod channel;
mod chats;
mod compact;
#[cfg(test)]
mod compact_tests;
mod connect;
#[cfg(test)]
mod connect_tests;
mod context;
mod delegate;
#[cfg(test)]
mod delegate_tests;
pub mod dev_tools;
#[cfg(test)]
mod engine_tests;
mod extensions;
#[cfg(test)]
mod extensions_tests;
pub mod fluid;
mod forget;
pub mod hooks;
#[cfg(test)]
mod hooks_tests;
mod incognito;
pub mod layout;
mod lazy;
mod limits;
mod live_views;
pub mod look;
#[cfg(test)]
mod loop_tests;
mod messaging;
#[cfg(test)]
mod native_backend_tests;
pub mod natives;
pub mod permissions;
mod plan_hook;
mod plugins;
#[cfg(test)]
mod profile_tests;
mod profiles;
#[cfg(test)]
mod prompt_budget_tests;
mod queue;
#[cfg(test)]
mod queue_tests;
pub mod review;
mod review_rules;
#[cfg(test)]
mod review_tests;
mod rewind;
mod room_inbox;
mod room_listen;
#[cfg(test)]
mod room_tests;
mod room_tools;
mod rooms;
mod routine_tools;
pub mod routines;
#[cfg(test)]
mod scenarios;
mod slot_leases;
mod steps;
mod subagents;
#[cfg(test)]
mod test_store;
mod turn;
#[cfg(test)]
mod utility_tests;
#[cfg(test)]
mod view_tests;
mod web;
#[cfg(test)]
mod web_tests;
#[cfg(test)]
mod workspace_tests;
mod workspaces;

use std::collections::{BTreeMap, BTreeSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread;
use std::time::{Duration, Instant};

pub use adapt::{AdaptOptions, ToolMode};
pub use byob_plugins::AgentDef;
use byob_protocol::{
    ApprovalAnswer, Artifact, ArtifactRef, ChatCursor, ChatSummary, ClientMsg, Connection, DelegationState, EngineState, Entry, EntryRole, Link, MediaRef,
    NoticeLevel, PROTOCOL_MAJOR, PROTOCOL_MINOR, ServerMsg, Step, StepStatus, Welcome,
};
use byob_store::{ChatStore, GrantScope, NewMessage, Paths, Role, Settings, StorageKind, Store, StoreError};
use byob_tools::Registry;
pub use byob_tools::artifact;
use byob_types::InferenceConfig;
pub use byob_types::config::Layer;
pub use channel::{PluginChannels, PluginHandler, PluginOut};
pub use compact::CompactOptions;
pub use delegate::SubagentOptions;
pub use extensions::PluginsConfig;
pub use natives::Natives;
pub use permissions::{Policy, Rule};
pub use routines::{Clock, system_clock};

/// How often streamed text is written to the database while a reply runs.
pub const FLUSH_EVERY: Duration = Duration::from_millis(250);
/// Chats in the first page of the list sent to a client when it says hello.
const FIRST_PAGE: usize = 50;

/// Everything the engine starts with.
#[derive(Clone)]
pub struct EngineConfig {
    pub inference: InferenceConfig,
    /// Folder new chats work in. Each chat keeps the folder it was created with.
    pub workspace: PathBuf,
    /// Tools offered to the model.
    pub tools: Registry,
    /// Forces this permission policy on every chat, whatever the approvals settings say
    /// (`--auto-approve`, tests). `None`: each chat's resolved approvals decide.
    pub policy: Option<Policy>,
    /// The global level of the layered settings (settings.json), apart from the endpoint,
    /// which is `inference`. See `byob_types::config`.
    pub defaults: Layer,
    /// API keys of workspaces and chats with their own endpoint (`secrets.json`
    /// `scoped_keys`, by `workspace:<id>` / `chat:<id>`).
    pub scoped_keys: BTreeMap<String, String>,
    /// Where "New workspace" creates fresh folders.
    pub workspaces_root: Option<PathBuf>,
    /// Register `workspace` as a workspace at startup (`--workspace`, or the saved
    /// default), rather than when its first chat is made.
    pub register_workspace: bool,
    /// System prompt for every turn (plugins and skills append to it).
    pub system_prompt: String,
    /// Where the database, settings and secrets live. `None` keeps chats in memory and
    /// saves nothing (tests, throwaway runs) — unless `storage` is a folder with
    /// `chats_folder` set.
    pub paths: Option<Paths>,
    /// Chat storage backend (`settings.json` `storage`, or `--storage`).
    pub storage: StorageKind,
    /// Root of the folder backend (default `<data>/chats-folder`).
    pub chats_folder: Option<PathBuf>,
    /// Name each chat with a short model request after its first reply (otherwise the
    /// first line of the first message stays the title).
    pub auto_title: bool,
    /// Endpoint probing and tool-calling mode.
    pub adapt: AdaptOptions,
    /// When to summarize a conversation that outgrows the context window.
    pub compaction: CompactOptions,
    /// Subagent definitions from the user's config folder and plugins (a chat's workspace
    /// `.byob/agents` and `.claude/agents` are read per turn and come first).
    pub agents: Vec<AgentDef>,
    /// Model roles (`settings.json` `models`): name → endpoint, for agents' `model:`. Roles
    /// assigned to profiles (`roles`) override these.
    pub models: BTreeMap<String, InferenceConfig>,
    /// Saved models by id (`settings.json` `profiles`), see [`byob_types::profile`].
    pub profiles: BTreeMap<String, byob_types::profile::Profile>,
    /// Their keys (`secrets.json` `profile_keys`).
    pub profile_keys: BTreeMap<String, String>,
    /// Role → profile id (`settings.json` `roles`); `main` is the global endpoint
    /// (`inference`), when no flag chose another.
    pub roles: BTreeMap<String, String>,
    pub subagents: SubagentOptions,
    /// An endpoint has worked before, or the user named one (settings.json
    /// `inference.last_good`, `--inference-url`): no welcome screen.
    pub onboarded: bool,
    /// Until onboarded, look for inference servers on this machine's usual ports at startup.
    /// Off in this crate's unit tests.
    pub detect_local: bool,
    /// Workspace environment settings clients can see and change (`byob-exec`).
    pub envs: Option<Arc<dyn byob_tools::EnvControl>>,
    /// Plugins (and the model's authoring tools). `None`: none at all (most unit tests).
    pub plugins: Option<PluginsConfig>,
    /// Engine-side handlers of the plugin channel ([`ClientMsg::Plugin`]), by plugin id.
    pub channels: PluginChannels,
    /// Artifact types (content type, file names, prompt guidance, checks, serving). Shared:
    /// hand the same registry to the artifact tools (`byob_tools::register_builtins_with`).
    pub artifact_types: byob_tools::ArtifactTypes,
    /// What time it is (routines' schedules and approval timeouts); tests move it.
    pub clock: Clock,
    /// How long the reviewer model may take over one call in the Reviewed approvals mode
    /// ([`review::DEFAULT_TIMEOUT`]) before the user is asked instead, unless settings.json
    /// sets one (`review_timeout_s` in [`EngineConfig::defaults`], 5 to 600 seconds). Tests
    /// set shorter ones here.
    pub review_timeout: Duration,
    /// The seitan.chat relay rooms made from a client go to (`None`: `$BYOB_SEITAN_RELAY`,
    /// else seitan.chat; see [`rooms`]). Tests point it at a relay of their own.
    pub seitan_relay: Option<String>,
}

impl EngineConfig {
    /// No tools, default policy, the current directory as workspace, chats in memory.
    pub fn new(inference: InferenceConfig) -> Self {
        let workspace = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        Self {
            inference,
            workspace,
            tools: Registry::default(),
            policy: None,
            defaults: Layer::default(),
            scoped_keys: BTreeMap::new(),
            workspaces_root: None,
            register_workspace: false,
            system_prompt: turn::DEFAULT_SYSTEM_PROMPT.to_owned(),
            paths: None,
            storage: StorageKind::default(),
            chats_folder: None,
            auto_title: true,
            adapt: AdaptOptions::default(),
            compaction: CompactOptions::default(),
            agents: Vec::new(),
            models: BTreeMap::new(),
            profiles: BTreeMap::new(),
            profile_keys: BTreeMap::new(),
            roles: BTreeMap::new(),
            subagents: SubagentOptions::default(),
            onboarded: false,
            detect_local: !cfg!(test),
            envs: None,
            plugins: None,
            channels: PluginChannels::default(),
            artifact_types: byob_tools::ArtifactTypes::builtin(),
            clock: system_clock(),
            review_timeout: review::DEFAULT_TIMEOUT,
            seitan_relay: None,
        }
    }
}

/// Called after the engine queues a message for a client, e.g. to request a UI repaint.
pub type Waker = Arc<dyn Fn() + Send + Sync>;

type ClientId = u64;

enum Input {
    Connect {
        id: ClientId,
        tx: Sender<ServerMsg>,
        wake: Waker,
    },
    Disconnect {
        id: ClientId,
    },
    Client {
        id: ClientId,
        msg: ClientMsg,
    },
    Turn(turn::TurnEvent),
    /// An event of the subagent run shown by step `step` (of the event's entry).
    Child {
        step: u64,
        event: turn::TurnEvent,
    },
    /// The model suggested a title for a chat.
    Titled {
        chat: String,
        title: String,
    },
    Adapt(adapt::Event),
    /// The HTTP server asks where a chat's files are (to serve its artifacts).
    ChatWorkspace {
        chat: String,
        reply: Sender<Option<PathBuf>>,
    },
    /// A manual compaction (`ClientMsg::Compact`) finished.
    Compacted(Box<ManualDone>),
    /// A connection check, test or local server search finished.
    Link(connect::Event),
    /// A workspace environment request finished: the answer for `client`.
    Env {
        client: ClientId,
        env: byob_protocol::WorkspaceEnv,
    },
    /// A worker thread's answer for `client` (folder listings, container checks).
    Reply {
        client: ClientId,
        msg: Box<ServerMsg>,
    },
    /// The `ui_look` tool reads (and with `changes`, changes) the look of the windows showing `chat`.
    Look {
        chat: String,
        changes: Option<byob_protocol::look::LookChanges>,
        reply: Sender<look::Answer>,
    },
    /// The `ui_screenshot` tool asks a window showing `chat` for a screenshot.
    Capture {
        chat: String,
        reply: Sender<capture::Answer>,
    },
    /// The `ui_layout` tool reads (and with `change`, replaces) the layout.
    Layout {
        change: layout::Change,
        reply: Sender<Result<byob_protocol::layout::Layout, String>>,
    },
    /// An authoring tool (or a turn) asks about the chat's plugins.
    Plugins {
        chat: String,
        op: plugins::PluginOp,
        reply: Sender<plugins::PluginReply>,
    },
    /// An MCP server connected (or failed) on a worker thread.
    Connected {
        key: String,
        result: Result<(Arc<dyn byob_plugins::Connector>, Vec<byob_plugins::ConnectorTool>), String>,
    },
    /// A plugin backend answered a view request (see `live_views`).
    ViewReply {
        dir: PathBuf,
        view: String,
        key: String,
        /// The backend's start count when it answered.
        starts: u32,
        result: Result<serde_json::Value, String>,
    },
    /// A routine tool asks the engine (from the turn in `chat`).
    Routine {
        chat: Option<String>,
        op: routines::Op,
        reply: Sender<Result<String, String>>,
    },
    /// The routine run in `chat` called `report`.
    Reported {
        chat: String,
        report: byob_types::routine::Report,
    },
    /// A channel's delivery finished, or a run's `text_me` (see [`messaging`]).
    Channel(messaging::Event),
    /// byob quits: end every incognito chat, then say so.
    EndIncognito {
        reply: Sender<()>,
    },
    /// Chat `chat`'s seitan rooms changed (see [`rooms`]): clients showing it hear.
    RoomsChanged {
        chat: String,
    },
    /// `room_join` asks whether `needle` (a link's secret) is in one of the user's own
    /// messages in `chat`.
    RoomLinkGiven {
        chat: String,
        needle: String,
        reply: Sender<bool>,
    },
    /// The listener of room `alias` of `chat` heard other participants (see `room_listen`).
    RoomMessages {
        chat: String,
        alias: String,
        messages: Vec<byob_seitan::Message>,
    },
    /// Something about a room for whoever shows `chat` (it went away).
    RoomNotice {
        chat: String,
        text: String,
    },
    /// A client's room action finished (`error`: why it didn't work).
    RoomDone {
        client: ClientId,
        error: Option<String>,
    },
    /// The backend of the plugin in `dir` said something, started or exited.
    Backend {
        dir: PathBuf,
        plugin: String,
        /// Which backend of the folder (see `backends::Entry::generation`).
        generation: u64,
        out: byob_plugins::backend::Out,
    },
}

/// The outcome of a manual compaction.
struct ManualDone {
    chat: String,
    /// Last entry covered.
    through: u64,
    focus: Option<String>,
    tokens_before: usize,
    elapsed_ms: u64,
    /// The summary and the estimated tokens after.
    result: Result<(compact::Summary, usize), compact::Failure>,
}

/// Cheap, cloneable handle used to attach clients to a running engine.
#[derive(Clone)]
pub struct EngineHandle {
    inbox: Sender<Input>,
    next_id: Arc<std::sync::atomic::AtomicU64>,
    artifact_types: byob_tools::ArtifactTypes,
}

impl EngineHandle {
    /// Start the engine thread with no tools and chats in memory.
    pub fn spawn(inference: InferenceConfig) -> std::io::Result<Self> {
        Self::spawn_with(EngineConfig::new(inference))
    }

    /// Open the database and start the engine thread. Replies that were still streaming
    /// when byob last stopped are closed with an error first.
    pub fn spawn_with(config: EngineConfig) -> std::io::Result<Self> {
        #[cfg(test)]
        let config = test_store::applied(config);
        let store = open_store(&config).and_then(byob_store::Incognito::new).map_err(std::io::Error::other)?;
        let (inbox, rx) = channel();
        let artifact_types = config.artifact_types.clone();
        let engine = Engine::new(config, store, inbox.clone());
        thread::Builder::new().name("byob-engine".into()).spawn(move || run(engine, rx))?;
        Ok(Self { inbox, next_id: Arc::default(), artifact_types })
    }

    /// The engine's artifact types (the server serves versions by them).
    pub fn artifact_types(&self) -> &byob_tools::ArtifactTypes {
        &self.artifact_types
    }

    /// The workspace folder of `chat`, or `None` if there is no such chat (or the engine
    /// doesn't answer within a few seconds). Used to serve artifacts over HTTP.
    pub fn chat_workspace(&self, chat: &str) -> Option<PathBuf> {
        let (reply, answer) = channel();
        self.inbox.send(Input::ChatWorkspace { chat: chat.to_owned(), reply }).ok()?;
        answer.recv_timeout(Duration::from_secs(5)).ok().flatten()
    }

    /// byob quits: end every incognito chat (their folders go now; the engine's memory goes
    /// with the process). Waits a few seconds at most.
    pub fn end_incognito(&self) {
        let (reply, answer) = channel();
        if self.inbox.send(Input::EndIncognito { reply }).is_ok() {
            let _ = answer.recv_timeout(Duration::from_secs(5));
        }
    }

    /// Attach a new client. `wake` is called whenever a message is queued for it.
    pub fn connect(&self, wake: Waker) -> LocalConnection {
        let id = self.next_id.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (tx, rx) = channel();
        // If the engine thread is gone, the connection simply never receives anything.
        let _ = self.inbox.send(Input::Connect { id, tx, wake });
        LocalConnection { id, inbox: self.inbox.clone(), rx }
    }

    /// Pretend the probe of `config`'s endpoint found `caps` (unit tests don't probe).
    #[cfg(test)]
    pub(crate) fn probed(&self, config: &InferenceConfig, caps: byob_llm::Capabilities) {
        let _ = self.inbox.send(Input::Adapt(adapt::Event::Probed { key: adapt::key(config), caps: Box::new(caps) }));
    }
}

/// The chat store `config` asks for, via [`byob_store::open_backend`].
fn open_store(config: &EngineConfig) -> Result<Box<dyn ChatStore>, StoreError> {
    let store: Box<dyn ChatStore> = match (&config.paths, config.storage, &config.chats_folder) {
        (Some(p), storage, folder) => {
            p.ensure()?;
            let settings = Settings { storage, chats_folder: folder.clone(), ..Settings::default() };
            byob_store::open_backend(&settings, p)?
        }
        (None, StorageKind::Folder, Some(folder)) => Box::new(byob_store::FolderStore::open(folder)?),
        (None, _, _) => Box::new(Store::open_in_memory()?),
    };
    log::info!("chats: {:?} store at {}", store.kind(), store.path().display());
    #[cfg(test)]
    test_store::opened(store.kind());
    let cut = store.finish_interrupted(chats::INTERRUPTED)?;
    if cut > 0 {
        log::warn!("{cut} reply(s) were interrupted when byob last stopped");
    }
    Ok(store)
}

/// An attached client. Detaches on drop.
pub struct LocalConnection {
    id: ClientId,
    inbox: Sender<Input>,
    rx: Receiver<ServerMsg>,
}

impl Connection for LocalConnection {
    fn send(&mut self, msg: ClientMsg) {
        let _ = self.inbox.send(Input::Client { id: self.id, msg });
    }

    fn try_recv(&mut self) -> Option<ServerMsg> {
        self.rx.try_recv().ok()
    }
}

impl Drop for LocalConnection {
    fn drop(&mut self) {
        let _ = self.inbox.send(Input::Disconnect { id: self.id });
    }
}

struct Client {
    tx: Sender<ServerMsg>,
    wake: Waker,
    /// The chat this client looks at; `None` is a new chat that has no messages yet.
    chat: Option<String>,
    /// Said `Hello`: gets broadcasts (before that it has no transcript to apply them to).
    attached: bool,
    /// The caps its `Hello` listed (see `byob_protocol::version`).
    caps: Vec<String>,
    /// The new chat this client is about to start (`chat: None`): its workspace (else the
    /// default one), and the settings and key given to it before its first message.
    new_in: Option<String>,
    /// The new chat belongs to no project: it gets a folder of its own
    /// ([`Engine::unattached_root`]) when its first message creates it.
    new_unattached: bool,
    /// The new chat is incognito: its id and temporary folder, made up front (so files
    /// attached before its first message land there; see [`incognito`]).
    new_incognito: Option<(String, PathBuf)>,
    new_layer: Layer,
    new_key: Option<String>,
    /// Its look as it last reported it, and when (`Engine::look_seq`; see [`look`]).
    look: Option<(u64, byob_protocol::look::LookReport)>,
}

impl Client {
    fn new(tx: Sender<ServerMsg>, wake: Waker) -> Self {
        Self {
            tx,
            wake,
            chat: None,
            attached: false,
            caps: Vec::new(),
            new_in: None,
            new_unattached: false,
            new_incognito: None,
            new_layer: Layer::default(),
            new_key: None,
            look: None,
        }
    }
}

/// An approval card waiting for an answer.
struct Pending {
    entry: u64,
    step: Step,
    reply: Sender<turn::Verdict>,
    /// The card is a subagent's: the `delegate` step it belongs to.
    child: Option<u64>,
    /// When it was asked ([`Engine::now_ms`]): unattended runs give up after a while.
    asked_at: i64,
}

/// A subagent run of a running turn (keyed by its `delegate` step id).
struct ChildRun {
    /// Its id in the store (`None` if it couldn't be recorded).
    run: Option<String>,
    /// Streamed (content, reasoning) not yet written to the store.
    unsaved: (String, String),
    /// Store `seq` of each of its steps, by step id.
    steps: BTreeMap<u64, i64>,
    started: Instant,
    model_calls: u64,
    ended: bool,
}

/// A chat whose transcript is in memory: someone looks at it or a reply runs in it.
struct Live {
    entries: Vec<Entry>,
    workspace: Arc<PathBuf>,
    /// The chat's artifacts (see [`byob_tools::artifact`]).
    artifacts: Vec<Artifact>,
    /// The chat's compactions, oldest first; the next request builds on the last one.
    compactions: Vec<byob_store::Compaction>,
    /// Token use, for the header meter.
    tally: compact::Tally,
    /// What web surfaces (MCP Apps, plugin web views) told the model with
    /// `ui/update-model-context`, by surface: in the chat's next system prompt.
    app_context: BTreeMap<String, String>,
    /// What the model was first sent for user messages, beyond their entries, by entry id
    /// (see [`attachments::Sent`]).
    sent: BTreeMap<u64, attachments::Sent>,
}

/// A running turn, keyed by its reply entry.
struct Running {
    chat: String,
    cancel: Arc<AtomicBool>,
    /// Streamed (content, reasoning) not yet written to the store.
    unsaved: (String, String),
    saved_at: Instant,
    /// Store `seq` of each step, by step id.
    steps: BTreeMap<u64, i64>,
    /// The user's text, if this is the chat's first reply and it should be named after it.
    title_from: Option<String>,
    /// Its subagent runs, by `delegate` step id.
    children: BTreeMap<u64, ChildRun>,
    /// The chat's settings when the turn started: who decides on its calls, and which
    /// endpoint it talks to (for the title and the link status).
    policy: Policy,
    llm: byob_llm::Client,
    /// Its tools, swapped when plugins change (picked up between rounds).
    tools: Arc<turn::ToolSet>,
    /// Which plugin each of its plugin tools belongs to.
    owners: BTreeMap<String, extensions::Owner>,
    /// Tools made for this turn (`delegate`), kept when plugins change its tools.
    turn_tools: Vec<Arc<dyn byob_tools::Tool>>,
    /// The routine whose unattended run this turn is.
    routine: Option<String>,
    /// It was started by a message from a phone: its answer and approvals go back there.
    phone: Option<messaging::FromPhone>,
    /// Set when steering messages wait for it (see [`turn::TurnEvent::Steer`]).
    steer: Arc<AtomicBool>,
}

/// What makes a turn a routine's run (see [`routines`]).
pub(crate) struct RunSetup {
    pub(crate) routine: String,
    /// Said to the model before the message (the transcript shows only the message).
    pub(crate) note: String,
    /// The routine's rules instead of the chat's.
    pub(crate) policy: Policy,
    /// Tools only runs get (`report`).
    pub(crate) tools: Vec<Arc<dyn byob_tools::Tool>>,
}

/// What a chat's last turn built its system prompt from (for the usage and compaction
/// estimates, which run the native prompt contributors again on the engine thread).
#[derive(Clone, Default)]
struct ChatPrompt {
    plugin_sections: String,
    plugin_lines: String,
    delegation: Option<String>,
    hooks: hooks::Hooks,
    /// Its plugins left the compaction hook on.
    compaction: bool,
    /// Its on-demand plugins (see [`lazy`]).
    on_demand: lazy::Catalog,
}

struct Engine {
    config: InferenceConfig,
    llm: Result<byob_llm::Client, String>,
    clients: BTreeMap<ClientId, Client>,
    /// Sender into our own inbox, handed to turn threads.
    inbox: Sender<Input>,
    /// Message ids it issues are only valid while it is open (the folder backend renumbers
    /// them per run): never persist one, use positions or the store's own references.
    store: byob_store::Incognito,
    paths: Option<Paths>,
    /// Where incognito chats keep their folders while they last (private, temporary; this
    /// process's own, swept at the next start after a crash, see [`incognito::Root`]).
    incognito_root: incognito::Root,
    /// Where chats without a project keep their folders (`<data>/chats-files/<chat>`).
    unattached_root: PathBuf,
    default_workspace: PathBuf,
    live: BTreeMap<String, Live>,
    turns: BTreeMap<u64, Running>,
    tools: Registry,
    /// A policy that beats the settings (`--auto-approve`, tests).
    forced_policy: Option<Policy>,
    /// Global level of the layered settings, apart from the endpoint (`config`).
    defaults: Layer,
    /// `--tool-mode` (anything but auto) beats the settings.
    forced: byob_types::config::Forced,
    /// Workspaces and each chat's own settings.
    workspaces: byob_store::Workspaces,
    /// Keys of workspaces and chats with their own endpoint, by `workspace:<id>` / `chat:<id>`.
    scoped_keys: BTreeMap<String, String>,
    /// Chat count and latest activity per workspace folder (refreshed when chats are
    /// made or deleted).
    folder_stats: Vec<byob_store::FolderStats>,
    workspaces_root: Option<PathBuf>,
    /// How endpoints other than the global one did, by [`adapt::key`].
    links: BTreeMap<String, Link>,
    system_prompt: String,
    /// Approval requests by step id.
    pending: BTreeMap<u64, Pending>,
    step_ids: Arc<AtomicU64>,
    /// Undo journals of replies that changed files.
    journals: steps::Journals,
    auto_title: bool,
    /// Chats still titled from their first line (the title we gave them): a model title
    /// may replace it, but never one the user chose.
    provisional: BTreeMap<String, String>,
    /// Probed endpoint capabilities (see [`adapt`]).
    endpoints: adapt::Endpoints,
    artifact_types: byob_tools::ArtifactTypes,
    /// Files being uploaded, and finished uploads that may be attached.
    uploads: attachments::Uploads,
    /// Attached images and tables made ready for the model, sent again with later turns.
    model_files: attachments::ModelFiles,
    compaction: CompactOptions,
    /// Manual compactions running, by chat (the flag stops them).
    compacting: BTreeMap<String, Arc<AtomicBool>>,
    /// Configured subagents (user folder, plugins).
    agents: Vec<AgentDef>,
    /// Model roles by name: `base_models`, then the roles' profiles.
    models: BTreeMap<String, InferenceConfig>,
    /// Model roles from the configuration (`models` of settings.json).
    base_models: BTreeMap<String, InferenceConfig>,
    /// Saved models, their keys, and which role uses which (see [`profiles`]).
    profiles: BTreeMap<String, byob_types::profile::Profile>,
    profile_keys: BTreeMap<String, String>,
    roles: BTreeMap<String, String>,
    /// What the interface shows ([`layout`]).
    layout: byob_protocol::layout::Layout,
    /// Whether closing the desktop window keeps byob running (settings.json `keep_running`).
    keep_running: byob_types::desktop::KeepRunning,
    /// When on-demand plugins go to the model (settings.json `load_plugins`, Settings →
    /// Chats); a chat's saved model may override it ([`Self::plugin_load_for`]).
    plugin_load: byob_types::config::PluginLoad,
    /// On-demand plugins that go with every request anyway (settings.json `always_load`).
    always_load: BTreeSet<String>,
    /// Look reports and requests, numbered; requests waiting for a window's answer ([`look`]).
    look_seq: u64,
    look_waits: BTreeMap<u64, look::Waiting>,
    /// Screenshots asked of windows ([`capture`]), numbered like look requests.
    capture_waits: BTreeMap<u64, capture::Waiting>,
    /// Profiles levels point at that don't exist, warned about once.
    missing_warned: std::sync::Mutex<BTreeSet<String>>,
    /// Profiles with a test running.
    profile_tests: BTreeSet<String>,
    subagents: SubagentOptions,
    /// Inference slots subagents may use, shared by every chat.
    slots: Arc<delegate::Slots>,
    /// Which server slot each running turn and subagent holds (see [`slot_leases`]).
    leases: Arc<slot_leases::SlotTable>,
    /// Per profile with a `max_parallel`: the subagents running on it.
    profile_slots: std::sync::Mutex<BTreeMap<String, Arc<delegate::Slots>>>,
    envs: Option<Arc<dyn byob_tools::EnvControl>>,
    /// Whether the current endpoint answers (see [`connect`]).
    link: Link,
    /// Check endpoints when they are set (off in unit tests with scripted servers).
    checks: bool,
    onboarded: bool,
    /// The base URL saved as working, to save it only once.
    last_good: Option<String>,
    /// Local inference servers found, and whether a search is running.
    detected: Vec<byob_protocol::Detected>,
    detecting: bool,
    /// Clients with a connection test running.
    testing: BTreeSet<ClientId>,
    /// Messages waiting for their chat to be free, by chat (in memory only).
    queues: BTreeMap<String, queue::Queue>,
    /// Last id given to a queued message.
    queue_ids: u64,
    /// Plugins (`None`: turned off).
    ext: Option<extensions::Extensions>,
    /// Plugin settings by plugin id, then key (secret ones included; never sent to clients).
    plugin_values: BTreeMap<String, BTreeMap<String, String>>,
    /// Draft versions: (chat, artifact) → the version the user's edits in a plugin's view
    /// keep replacing (`{"type": "artifact", "draft": true}` from a backend), until the model
    /// writes the artifact or a turn starts in the chat.
    drafts: BTreeMap<(String, String), u32>,
    /// Plugins' live views at render sites, by plugin folder, view and key.
    live_views: live_views::LiveViews,
    /// Engine-side handlers of the plugin channel.
    channels: PluginChannels,
    /// Each chat's prompt parts at its last turn (for usage and compaction estimates).
    chat_prompts: BTreeMap<String, ChatPrompt>,
    /// byob's native hooks in their default places (chats without plugins).
    default_hooks: hooks::Hooks,
    /// Routines, their runs and the scheduler ([`routines`]).
    routines: routines::Routines,
    /// Chats' seitan.chat rooms, shared with the room tools ([`rooms`]).
    rooms: Arc<rooms::Rooms>,
    /// Room messages waiting to be delivered, by chat ([`room_inbox`]).
    room_inbox: BTreeMap<String, Vec<(String, byob_seitan::Message)>>,
    /// Channels: My phone, paired peers, pairing, deliveries ([`messaging`]).
    messaging: messaging::Messaging,
    /// See [`EngineConfig::review_timeout`].
    review_timeout: Duration,
}

fn run(mut engine: Engine, rx: Receiver<Input>) {
    loop {
        let input = match rx.recv_timeout(FLUSH_EVERY) {
            Ok(input) => Some(input),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        // A bug while handling one message must not take down the engine.
        let handled = catch_unwind(AssertUnwindSafe(|| {
            if let Some(input) = input {
                engine.handle(input);
            }
            engine.flush_due();
            engine.routines_tick();
            engine.phone_tick();
        }));
        if handled.is_err() {
            log::error!("engine panicked while handling a message; continuing");
        }
    }
}

impl Engine {
    fn new(config: EngineConfig, store: byob_store::Incognito, inbox: Sender<Input>) -> Self {
        let llm = byob_llm::Client::new(config.inference.clone()).map_err(|e| e.to_string());
        let mut endpoints = adapt::Endpoints::new(config.adapt);
        if let Ok(client) = &llm {
            endpoints.probe(client, &inbox);
        }
        for (name, role) in &config.models {
            match byob_llm::Client::new(role.clone()) {
                Ok(client) => endpoints.probe(&client, &inbox),
                Err(e) => log::warn!("model role {name}: {e}"),
            }
        }
        let slots = Arc::new(delegate::Slots::new(config.subagents.parallel(None)));
        let detect = config.detect_local && !config.onboarded;
        let workspaces = byob_store::Workspaces::open(config.paths.as_ref()).value;
        // The sandbox learns each project's other folders (its file tools and commands may
        // reach them).
        for w in workspaces.list() {
            byob_tools::sandbox::set_linked(&w.folder, &w.folders);
        }
        let forced = byob_types::config::Forced { approvals: None, tool_mode: Some(config.adapt.tool_mode).filter(|m| *m != ToolMode::Auto) };
        let mut tools = config.tools;
        let rooms = rooms::Rooms::open(config.paths.as_ref().map(|p| p.data_dir.as_path()), Some(inbox.clone()), config.seitan_relay.as_deref());
        if let Some(p) = &config.plugins {
            let env = Arc::new(authoring::AuthorEnv {
                inbox: inbox.clone(),
                python: p.python.clone(),
                sandbox: p.sandbox.clone(),
                global_skills: p.global_skills.clone(),
            });
            authoring::register(&mut tools, &env);
            // Offered while the bundled `appearance` plugin (which names it) is on.
            tools.register(layout::UiLayout::new(inbox.clone()));
            tools.register(Arc::new(look::UiLook { inbox: inbox.clone() }));
            tools.register(Arc::new(fluid::UiFluid { inbox: inbox.clone() }));
            tools.register(Arc::new(capture::UiScreenshot { inbox: inbox.clone() }));
            // Offered while the bundled `routines` plugin (which names them) is on.
            tools.register(Arc::new(routine_tools::CreateRoutine { inbox: inbox.clone() }));
            tools.register(Arc::new(routine_tools::UpdateRoutine { inbox: inbox.clone() }));
            tools.register(Arc::new(routine_tools::DeleteRoutine { inbox: inbox.clone() }));
            tools.register(Arc::new(routine_tools::ListRoutines { inbox: inbox.clone() }));
            tools.register(Arc::new(routine_tools::RunRoutine { inbox: inbox.clone() }));
            // Offered while the bundled `seitan` plugin (which names them) is on.
            for t in room_tools::all(&rooms) {
                tools.register(t);
            }
        }
        let plugin_values = Self::load_plugin_values(config.paths.as_ref());
        let layout = Self::load_layout(config.paths.as_ref());
        let routines = routines::Routines::open(config.paths.as_ref(), config.clock);
        let messaging = messaging::Messaging::open(config.paths.as_ref());
        let saved = config.paths.as_ref().map(|p| byob_store::Settings::load(&p.settings()).value).unwrap_or_default();
        let (keep_running, plugin_load, always_load) = (saved.keep_running, saved.load_plugins.unwrap_or_default(), saved.always_load);
        let sink_inbox = inbox.clone();
        let sink: backends::SinkFor = Arc::new(move |dir, plugin, generation| {
            let (inbox, dir, plugin) = (sink_inbox.clone(), dir.to_path_buf(), plugin.to_owned());
            Arc::new(move |out| {
                let _ = inbox.send(Input::Backend { dir: dir.clone(), plugin: plugin.clone(), generation, out });
            })
        });
        let mut engine = Self {
            default_hooks: hooks::Hooks::defaults(&config.plugins.as_ref().map_or_else(natives::Natives::builtin, |p| p.natives.clone().with_kernel()).hooks),
            ext: config.plugins.map(|p| {
                let mut ext = extensions::Extensions::new(p);
                ext.sink = Some(sink);
                ext
            }),
            plugin_values,
            drafts: BTreeMap::new(),
            live_views: live_views::LiveViews::default(),
            channels: config.channels,
            chat_prompts: BTreeMap::new(),
            forced_policy: config.policy,
            defaults: config.defaults,
            forced,
            workspaces,
            scoped_keys: config.scoped_keys,
            folder_stats: Vec::new(),
            workspaces_root: config.workspaces_root,
            links: BTreeMap::new(),
            link: Link::Unknown,
            checks: config.adapt.probe,
            onboarded: config.onboarded,
            last_good: None,
            detected: Vec::new(),
            detecting: false,
            testing: BTreeSet::new(),
            queues: BTreeMap::new(),
            queue_ids: 0,
            endpoints,
            config: config.inference,
            llm,
            clients: BTreeMap::new(),
            inbox,
            store,
            incognito_root: incognito::Root::new(config.paths.as_ref()),
            unattached_root: config.paths.as_ref().map_or_else(|| std::env::temp_dir().join("byob-chats-files"), |p| p.data_dir.join("chats-files")),
            paths: config.paths,
            default_workspace: config.workspace,
            live: BTreeMap::new(),
            turns: BTreeMap::new(),
            tools,
            system_prompt: config.system_prompt,
            artifact_types: config.artifact_types,
            pending: BTreeMap::new(),
            step_ids: Arc::default(),
            journals: steps::Journals::default(),
            uploads: attachments::Uploads::default(),
            model_files: attachments::ModelFiles::default(),
            auto_title: config.auto_title,
            provisional: BTreeMap::new(),
            compaction: config.compaction,
            compacting: BTreeMap::new(),
            agents: config.agents,
            models: config.models.clone(),
            base_models: config.models,
            profiles: config.profiles,
            profile_keys: config.profile_keys,
            roles: config.roles,
            layout,
            keep_running,
            plugin_load,
            always_load,
            look_seq: 0,
            look_waits: BTreeMap::new(),
            capture_waits: BTreeMap::new(),
            missing_warned: std::sync::Mutex::default(),
            profile_tests: BTreeSet::new(),
            subagents: config.subagents,
            slots,
            leases: Arc::default(),
            profile_slots: std::sync::Mutex::default(),
            envs: config.envs,
            routines,
            rooms,
            room_inbox: BTreeMap::new(),
            messaging,
            review_timeout: config.review_timeout,
        };
        engine.rebuild_models();
        engine.check_link();
        engine.migrate_levels();
        // Listen to the rooms chats were in when byob last ran.
        engine.rooms.listen_all();
        engine.probe_profiles();
        if detect {
            engine.detect_endpoints();
        }
        if config.register_workspace {
            let dir = engine.default_workspace.clone();
            if let Err(e) = engine.workspaces.ensure(&dir) {
                log::warn!("registering the workspace {}: {e}", dir.display());
            }
        }
        engine.refresh_folder_stats();
        // Incognito chats a crash left behind: their folders go now (not those of another
        // byob that still runs on this data folder).
        engine.incognito_root.sweep();
        engine
    }

    // ---- chats ------------------------------------------------------------------------

    fn chat_busy(&self, chat: &str) -> bool {
        self.turns.values().any(|t| t.chat == chat) || self.compacting.contains_key(chat)
    }

    fn summary(&self, chat: &str) -> Option<ChatSummary> {
        match self.store.chat(chat) {
            Ok(Some(c)) => Some(self.chat_summary(&c)),
            Ok(None) => None,
            Err(e) => {
                log::error!("reading chat {chat}: {e}");
                None
            }
        }
    }

    fn client_chat(&self, id: ClientId) -> Option<String> {
        self.clients.get(&id).and_then(|c| c.chat.clone())
    }

    /// The chat a client starts on: the most recently active one that isn't archived
    /// (archived chats are out of the way). Looks at a bounded number of pages.
    fn most_recent_chat(&self) -> Option<String> {
        const MAX_PAGES: usize = 20;
        let mut after = None;
        for _ in 0..MAX_PAGES {
            let page = match self.store.list_chats(byob_store::MAX_PAGE, after.as_ref()) {
                Ok(page) => page,
                Err(e) => {
                    log::error!("listing chats: {e}");
                    return None;
                }
            };
            // Nor routines' runs (filed under their routine).
            if let Some(c) = page.chats.iter().find(|c| c.archived_at.is_none() && c.origin.is_none()) {
                return Some(c.id.clone());
            }
            match page.next {
                Some(n) if !page.chats.is_empty() => after = Some(n),
                _ => return None,
            }
        }
        None
    }

    /// The chat's transcript, loading it from the store if needed.
    fn live(&mut self, chat: &str) -> Result<&mut Live, String> {
        if !self.live.contains_key(chat) {
            let row = self.store.chat(chat).map_err(|e| e.to_string())?.ok_or_else(|| "that chat no longer exists".to_owned())?;
            let messages = self.store.messages(chat).map_err(|e| format!("couldn't load the chat: {e}"))?;
            // A damaged compaction list only costs context: the full history is used then.
            let compactions = self.store.compactions(chat).unwrap_or_else(|e| {
                log::error!("reading the compactions of {chat}: {e}");
                Vec::new()
            });
            let runs = self.store.agent_runs(chat).unwrap_or_else(|e| {
                log::error!("reading the subagent runs of {chat}: {e}");
                Vec::new()
            });
            let mut tally = compact::Tally::from_store(&messages, &compactions);
            tally.add_runs(&runs);
            let links = chats::run_links(&messages, &runs);
            let sent: BTreeMap<u64, attachments::Sent> = messages
                .iter()
                .filter(|m| m.role == Role::User)
                .map(|m| (chats::entry_id(m.id), attachments::Sent::from_store(m)))
                .filter(|(_, s)| !s.is_empty())
                .collect();
            let mut entries: Vec<Entry> = messages.into_iter().filter_map(|m| chats::entry(m, &self.step_ids)).collect();
            byob_store::migrate_workspace(&row.workspace);
            chats::attach_runs(&mut entries, links, runs, &self.step_ids);
            let artifacts = artifact::list(&row.workspace, chat);
            chats::restore_step_files(&mut entries, &artifacts);
            self.live.insert(
                chat.to_owned(),
                Live { entries, workspace: Arc::new(row.workspace), artifacts, compactions, tally, app_context: BTreeMap::new(), sent },
            );
        }
        self.live.get_mut(chat).ok_or_else(|| "that chat no longer exists".to_owned())
    }

    /// Forget transcripts nobody looks at and nothing runs in.
    fn gc(&mut self) {
        let keep: BTreeSet<&String> =
            self.clients.values().filter_map(|c| c.chat.as_ref()).chain(self.turns.values().map(|t| &t.chat)).chain(self.compacting.keys()).collect();
        self.live.retain(|k, _| keep.contains(k));
    }

    /// Point client `id` at `chat` and send it the state, the chat and its transcript.
    fn show_chat(&mut self, id: ClientId, chat: Option<String>) {
        self.show_chat_with(id, chat, true);
    }

    fn show_chat_with(&mut self, id: ClientId, chat: Option<String>, send_state: bool) {
        let (entries, artifacts, compactions) = match &chat {
            Some(c) => match self.live(c) {
                Ok(live) => (live.entries.clone(), live.artifacts.clone(), live.compactions.iter().map(chats::compaction).collect()),
                Err(text) => {
                    self.send_to(id, ServerMsg::Notice { level: NoticeLevel::Error, text });
                    return;
                }
            },
            None => (Vec::new(), Vec::new(), Vec::new()),
        };
        let summary = chat.as_deref().and_then(|c| self.summary(c));
        if chat.is_some() {
            self.drop_new_incognito(id);
        }
        if let Some(client) = self.clients.get_mut(&id) {
            client.chat.clone_from(&chat);
        }
        // Its views resolve in the new chat (clients open them again after ChatOpened).
        self.live_views.forget_client(id);
        let workspace = match &summary {
            Some(s) => s.workspace.clone(),
            None => self.new_chat_workspace(id).map(|w| w.id),
        };
        if send_state {
            self.send_to(id, ServerMsg::State(self.client_state(id)));
        }
        self.send_to(id, ServerMsg::ChatOpened { chat: summary, workspace });
        self.send_to(id, ServerMsg::Transcript { entries });
        self.send_to(id, ServerMsg::Compactions { chat: chat.clone(), items: compactions });
        if let Some(usage) = chat.as_deref().and_then(|c| self.usage(c)) {
            self.send_to(id, ServerMsg::Usage(usage));
        }
        self.send_to(id, ServerMsg::Queue(self.queue_view(chat.as_deref())));
        if let Some(c) = &chat {
            self.send_rooms(id, c);
        }
        self.send_extensions(id, true);
        if let Some(c) = &chat {
            self.emit(c, "chat_opened", serde_json::json!({"client": id}));
        }
        // Artifacts come last: clients take it as the end of opening a chat.
        self.send_to(id, ServerMsg::Artifacts { chat, artifacts });
        self.gc();
    }

    fn send_chats(&mut self, id: ClientId, after: Option<ChatCursor>, limit: usize) {
        let limit = limit.clamp(1, byob_store::MAX_PAGE);
        let pinned = if after.is_none() { self.store.pinned_chats() } else { Ok(Vec::new()) };
        let page = self.store.list_chats(limit, after.as_ref().map(chats::store_cursor).as_ref());
        match (pinned, page) {
            (Ok(pinned), Ok(page)) => {
                let pinned = pinned.iter().map(|c| self.chat_summary(c)).collect();
                let mut recent: Vec<ChatSummary> = page.chats.iter().filter(|c| !c.pinned()).map(|c| self.chat_summary(c)).collect();
                // Incognito chats are in no list of the store's: the first page carries them.
                if after.is_none() {
                    recent.extend(self.store.incognito_chats().unwrap_or_default().iter().map(|c| self.chat_summary(c)));
                }
                let next = page.next.as_ref().map(chats::protocol_cursor);
                self.send_to(id, ServerMsg::Chats { pinned, recent, after, next });
            }
            (Err(e), _) | (_, Err(e)) => self.notice(id, format!("couldn't list chats: {e}")),
        }
    }

    /// Create a chat titled after its first message, in the workspace `client` chose for
    /// it, with the settings it gave it beforehand (no client: the phone's, in the default
    /// workspace with the global settings).
    pub(crate) fn create_chat(&mut self, client: Option<ClientId>, first_message: &str) -> Result<String, StoreError> {
        let title = chats::heuristic_title(first_message);
        if let Some((id, folder)) = client.and_then(|c| self.clients.get_mut(&c)).and_then(|c| c.new_incognito.take()) {
            return self.create_incognito_chat(client, &id, &title, &folder);
        }
        let unattached = client.and_then(|c| self.clients.get(&c)).is_some_and(|c| c.new_unattached);
        let mut attempt = 0;
        let chat = loop {
            let id = chats::new_chat_id();
            // A chat without a project works in a folder of its own, named after it.
            let folder = match client {
                _ if unattached => self.unattached_folder(&id)?,
                Some(client) => self.new_chat_folder(client),
                None => self.default_workspace.clone(),
            };
            match self.store.create_chat(&id, &title, &folder) {
                Ok(chat) => break chat,
                // Id collision (clock went backwards): try another.
                Err(e) if attempt < 3 => {
                    log::warn!("creating chat {id}: {e}; retrying");
                    attempt += 1;
                }
                Err(e) => return Err(e),
            }
        };
        self.provisional.insert(chat.id.clone(), title);
        let live = Live {
            entries: Vec::new(),
            workspace: Arc::new(chat.workspace.clone()),
            artifacts: Vec::new(),
            compactions: Vec::new(),
            tally: compact::Tally::default(),
            app_context: BTreeMap::new(),
            sent: BTreeMap::new(),
        };
        self.live.insert(chat.id.clone(), live);
        if let Some(client) = client {
            self.adopt_new_chat_settings(client, &chat.id);
        }
        let new_workspace = !self.is_unattached(&chat.workspace) && self.ensure_workspace(&chat.workspace);
        self.broadcast(ServerMsg::ChatUpdated(self.chat_summary(&chat)));
        self.refresh_folder_stats();
        if new_workspace {
            log::info!("{} is a workspace now", chat.workspace.display());
        }
        self.broadcast_workspaces();
        Ok(chat.id)
    }

    /// [`Self::create_chat`] for an incognito chat: in the store's memory, in its own
    /// temporary folder, with no settings of its own and no project.
    fn create_incognito_chat(&mut self, client: Option<ClientId>, id: &str, title: &str, folder: &std::path::Path) -> Result<String, StoreError> {
        let chat = self.store.create_incognito_chat(id, title, folder)?;
        if let Some(c) = client.and_then(|c| self.clients.get_mut(&c)) {
            c.new_layer = Layer::default();
            c.new_key = None;
        }
        let live = Live {
            entries: Vec::new(),
            workspace: Arc::new(chat.workspace.clone()),
            artifacts: Vec::new(),
            compactions: Vec::new(),
            tally: compact::Tally::default(),
            app_context: BTreeMap::new(),
            sent: BTreeMap::new(),
        };
        self.live.insert(chat.id.clone(), live);
        self.broadcast(ServerMsg::ChatUpdated(self.chat_summary(&chat)));
        Ok(chat.id)
    }

    /// Tell every client about a chat's new title, pin, activity or busy state.
    fn chat_changed(&mut self, chat: &str) {
        if let Some(s) = self.summary(chat) {
            self.broadcast(ServerMsg::ChatUpdated(s));
        }
    }

    fn rename_chat(&mut self, client: ClientId, chat: &str, title: &str) {
        let title = chats::clean_title(title, chats::MAX_TITLE_CHARS);
        if title.is_empty() {
            self.notice(client, "a chat title can't be empty".into());
            return;
        }
        match self.store.rename_chat(chat, &title) {
            Ok(()) => {
                self.provisional.remove(chat);
                self.chat_changed(chat);
            }
            Err(e) => self.notice(client, format!("couldn't rename the chat: {e}")),
        }
    }

    fn delete_chat(&mut self, client: ClientId, chat: &str) {
        if self.chat_busy(chat) {
            self.notice(client, "a reply is running in that chat; stop it first".into());
            return;
        }
        if let Err(e) = self.remove_chat(chat) {
            self.notice(client, e);
            return;
        }
        self.refresh_folder_stats();
        self.broadcast_workspaces();
    }

    /// Delete a chat with what byob keeps for it (undo backups, its settings and key, its
    /// uploads and plan, the phone's record of it) and tell every client. The caller
    /// refreshes the workspace list.
    fn remove_chat(&mut self, chat: &str) -> Result<(), String> {
        self.remove_chat_keeping(chat, false)
    }

    /// Delete chat `chat`. `keep_files`: leave the files it had in its folder (uploads, plan,
    /// undo backups) as they are: removing a project keeps the project's folder untouched.
    fn remove_chat_keeping(&mut self, chat: &str, keep_files: bool) -> Result<(), String> {
        let workspace = self.chat_workspace(chat);
        if self.is_incognito(chat) {
            return self.end_incognito_chat(chat, workspace.as_deref());
        }
        // Read before the messages go: the files it attached, the replies' undo backups.
        let messages = self.store.messages(chat).unwrap_or_else(|e| {
            log::warn!("reading the messages of chat {chat}: {e}");
            Vec::new()
        });
        let uploads = forget::attached_uploads(&messages);
        match self.store.delete_chat(chat) {
            Ok(tasks) => {
                if let Some(paths) = &self.paths {
                    for task in tasks.iter().filter(|t| !t.is_empty() && !t.contains(['/', '\\', '.'])) {
                        let _ = std::fs::remove_dir_all(paths.undo_dir().join(task));
                    }
                }
            }
            Err(e) => return Err(format!("couldn't delete the chat: {e}")),
        }
        // What the chat made stays (an artifact is the thing you keep): it's still in the
        // Library, marked as from a deleted chat, until you delete it yourself. What only it
        // used goes: its uploads (in a project, those no other chat there attached) and plan.
        if let Some(folder) = workspace.as_ref().filter(|_| !keep_files) {
            forget::remove_plan(folder, chat);
            let own = self.is_unattached(folder);
            forget::remove_undo_backups(folder, own, &messages);
            if own {
                forget::remove_upload_folder(folder);
            } else {
                match forget::uploads_in_use(&self.store, folder, chat) {
                    Ok(used) => forget::remove_uploads(folder, &uploads.difference(&used).cloned().collect()),
                    Err(e) => log::warn!("keeping chat {chat}'s uploads: other chats couldn't be read ({e})"),
                }
            }
        }
        self.messaging.forget_chat(chat);
        self.rooms.forget_chat(chat);
        self.live.remove(chat);
        self.queues.remove(chat);
        self.provisional.remove(chat);
        self.chat_prompts.remove(chat);
        if let Some(ext) = self.ext.as_mut() {
            ext.forget_chat(chat);
        }
        if let Err(e) = self.workspaces.forget_chat(chat) {
            log::warn!("forgetting the settings of chat {chat}: {e}");
        }
        self.set_scoped_key(&format!("chat:{chat}"), None);
        self.broadcast(ServerMsg::ChatDeleted { id: chat.to_owned() });
        let viewers: Vec<ClientId> = self.clients.iter().filter(|(_, c)| c.chat.as_deref() == Some(chat)).map(|(id, _)| *id).collect();
        for id in viewers {
            self.show_chat(id, None);
        }
        Ok(())
    }

    /// End incognito chat `chat`: the store forgets it, its folder goes, and so does
    /// everything kept for it in memory.
    fn end_incognito_chat(&mut self, chat: &str, folder: Option<&std::path::Path>) -> Result<(), String> {
        self.store.delete_chat(chat).map_err(|e| format!("couldn't end the incognito chat: {e}"))?;
        self.erase_incognito_files(folder);
        self.rooms.forget_chat(chat);
        self.live.remove(chat);
        self.queues.remove(chat);
        self.provisional.remove(chat);
        self.chat_prompts.remove(chat);
        self.drafts.retain(|(c, _), _| c != chat);
        if let Some(ext) = self.ext.as_mut() {
            ext.forget_chat(chat);
        }
        // Nothing should have been saved for it; should something have been, it goes too.
        if self.workspaces.chat_config(chat).is_some()
            && let Err(e) = self.workspaces.forget_chat(chat)
        {
            log::warn!("forgetting the settings of incognito chat {chat}: {e}");
        }
        self.set_scoped_key(&format!("chat:{chat}"), None);
        self.broadcast(ServerMsg::ChatDeleted { id: chat.to_owned() });
        let viewers: Vec<ClientId> = self.clients.iter().filter(|(_, c)| c.chat.as_deref() == Some(chat)).map(|(id, _)| *id).collect();
        for id in viewers {
            self.show_chat(id, None);
        }
        Ok(())
    }

    fn pin_chat(&mut self, client: ClientId, chat: &str, pinned: bool) {
        match self.store.pin_chat(chat, pinned) {
            Ok(()) => self.chat_changed(chat),
            Err(e) => self.notice(client, format!("couldn't pin the chat: {e}")),
        }
    }

    /// The Library: every chat's artifacts, read from each folder chats work in, newest
    /// change first (capped).
    fn send_library(&mut self, client: ClientId) {
        const MAX_CHATS: usize = 5000;
        const MAX_ITEMS: usize = 500;
        let mut chats: std::collections::HashMap<String, byob_store::Chat> = std::collections::HashMap::new();
        let mut after = None;
        while chats.len() < MAX_CHATS {
            let Ok(page) = self.store.list_chats(200, after.as_ref()) else { break };
            let next = page.next.clone();
            for c in page.chats {
                chats.insert(c.id.clone(), c);
            }
            match next {
                Some(n) => after = Some(n),
                None => break,
            }
        }
        // Every folder an artifact can be in: chats' folders, projects' folders (a deleted
        // chat's things stay there), and the folders of deleted chats without a project.
        let mut folders: std::collections::BTreeSet<std::path::PathBuf> = chats.values().map(|c| c.workspace.clone()).collect();
        folders.extend(self.workspaces.list().iter().map(|w| w.folder.clone()));
        folders.extend(self.unattached_folders());
        let mut items: Vec<byob_protocol::LibraryItem> = Vec::new();
        for folder in &folders {
            // Live files that changed get their new snapshot first.
            artifact::refresh_live(&self.artifact_types, folder);
            for meta in artifact::list_all_meta(folder) {
                let (chat, artifact, live) = (meta.chat, meta.artifact, meta.live);
                let workspace = self.workspaces.by_folder(folder).map(|w| w.id.clone());
                match chats.get(&chat) {
                    // Listed once: in the folder its chat works in.
                    Some(c) if c.workspace == *folder => {
                        items.push(byob_protocol::LibraryItem { chat, chat_title: c.title.clone(), workspace, artifact, chat_gone: false, live });
                    }
                    Some(_) => {}
                    None => items.push(byob_protocol::LibraryItem { chat, chat_title: String::new(), workspace, artifact, chat_gone: true, live }),
                }
            }
        }
        items.sort_by_key(|i| std::cmp::Reverse(i.artifact.latest().map_or(0, |v| v.created_at)));
        items.truncate(MAX_ITEMS);
        self.send_to(client, ServerMsg::Library { items });
    }

    /// A file of any chat's artifact (the Library shows images from every chat). Read off
    /// this thread; capped like the chat's own artifact files.
    fn serve_library_file(&mut self, client: ClientId, chat: String, artifact: String, version: u32) {
        let Some(workspace) = self.artifact_folder(&chat, &artifact) else {
            self.send_to(client, ServerMsg::LibraryFile { chat, id: artifact, version, data: None, error: Some("it no longer exists".into()), picture: None });
            return;
        };
        let types = self.artifact_types.clone();
        let Some(c) = self.clients.get(&client) else { return };
        let (tx, wake) = (c.tx.clone(), Arc::clone(&c.wake));
        let pictures = c.caps.iter().any(|c| c == byob_protocol::version::CAP_PICTURES);
        let spawned = thread::Builder::new().name("byob-library-file".into()).spawn(move || {
            let result = catch_unwind(AssertUnwindSafe(|| attachments::artifact_for_client(&types, &workspace, &chat, &artifact, version, pictures)))
                .unwrap_or_else(|_| Err("internal error while loading".into()));
            let (data, error, picture) = match result {
                Ok((bytes, picture)) => (Some(byob_protocol::media::encode(&bytes)), None, picture),
                Err(e) => (None, Some(e), None),
            };
            if tx.send(ServerMsg::LibraryFile { chat, id: artifact, version, data, error, picture }).is_ok() {
                wake();
            }
        });
        if let Err(e) = spawned {
            log::error!("could not start a library file thread: {e}");
        }
    }

    /// The folders of chats without a project (deleted ones included: their things stay).
    fn unattached_folders(&self) -> Vec<std::path::PathBuf> {
        const MAX: usize = 5000;
        let Ok(entries) = std::fs::read_dir(&self.unattached_root) else { return Vec::new() };
        entries
            .take(MAX)
            .filter_map(Result::ok)
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .filter(|e| e.file_name().to_str().is_some_and(|n| n != "drafts"))
            .map(|e| e.path())
            .collect()
    }

    /// The folder artifact `id` of `chat` is in: its chat's folder, or (the chat deleted)
    /// that chat's own folder or one of the projects'.
    fn artifact_folder(&self, chat: &str, id: &str) -> Option<std::path::PathBuf> {
        if let Some(row) = self.store.chat(chat).ok().flatten() {
            return Some(row.workspace);
        }
        let mut candidates = vec![self.unattached_root.join(chat)];
        candidates.extend(self.workspaces.list().iter().map(|w| w.folder.clone()));
        candidates.into_iter().find(|f| artifact::load_in_chat(f, chat, id).is_ok())
    }

    /// `ClientMsg::AddLiveFile`: keep a file of the chat in view as a live file.
    fn add_live_file(&mut self, client: ClientId, path: &str) {
        let Some(chat) = self.client_chat(client) else {
            self.notice(client, "open the chat the file belongs to first".into());
            return;
        };
        let Some(folder) = self.store.chat(&chat).ok().flatten().map(|r| r.workspace) else { return };
        match artifact::add_live(&self.artifact_types, &folder, &chat, path) {
            Ok(a) => {
                let artifacts = artifact::list(&folder, &chat);
                self.send_to(client, ServerMsg::Artifacts { chat: Some(chat), artifacts });
                let text = format!("\u{201c}{}\u{201d} is in your Library: it follows the file as it changes", a.title);
                self.send_to(client, ServerMsg::Notice { level: NoticeLevel::Info, text });
            }
            Err(e) => self.notice(client, format!("couldn't add it: {e}")),
        }
    }

    /// `ClientMsg::DeleteArtifact`: delete one thing for good, then send the Library again.
    fn delete_artifact(&mut self, client: ClientId, chat: &str, id: &str) {
        let result = self.artifact_folder(chat, id).ok_or_else(|| "it no longer exists".to_owned()).and_then(|f| artifact::remove(&f, chat, id));
        match result {
            Ok(()) => {
                if self.store.chat(chat).ok().flatten().is_some() {
                    self.chat_changed(chat);
                }
                self.send_library(client);
            }
            Err(e) => self.notice(client, format!("couldn't delete it: {e}")),
        }
    }

    /// `ClientMsg::RevealArtifact`: open the file manager at an artifact's folder.
    fn reveal_artifact(&mut self, client: ClientId, chat: &str, id: &str) {
        let Some(dir) = self.artifact_folder(chat, id).and_then(|f| artifact::folder_of(&f, chat, id).ok()) else {
            self.notice(client, "couldn't find it on disk".into());
            return;
        };
        self.reveal_folder(client, dir);
    }

    /// Open the file manager at `dir` (on the machine byob runs on).
    fn reveal_folder(&mut self, client: ClientId, dir: std::path::PathBuf) {
        let _ = std::fs::create_dir_all(&dir);
        let (program, args): (&str, Vec<std::ffi::OsString>) = match std::env::consts::OS {
            "macos" => ("open", vec![dir.into_os_string()]),
            "windows" => ("explorer", vec![dir.into_os_string()]),
            _ => ("xdg-open", vec![dir.into_os_string()]),
        };
        if let Err(e) = byob_types::process::NoWindow::no_window(&mut std::process::Command::new(program)).args(args).spawn() {
            self.notice(client, format!("couldn't open the folder: {e}"));
        }
    }

    fn archive_chat(&mut self, client: ClientId, chat: &str, archived: bool) {
        match self.store.archive_chat(chat, archived) {
            Ok(()) => self.chat_changed(chat),
            Err(e) => self.notice(client, format!("couldn't archive the chat: {e}")),
        }
    }

    fn titled(&mut self, chat: &str, title: &str) {
        // Only replace the first-line title we chose; the user may have renamed it since.
        let current = self.store.chat(chat).ok().flatten().map(|c| c.title);
        if current.is_none() || current != self.provisional.get(chat).cloned() {
            return;
        }
        self.provisional.remove(chat);
        match self.store.rename_chat(chat, title) {
            Ok(()) => self.chat_changed(chat),
            Err(e) => log::warn!("naming chat {chat}: {e}"),
        }
    }

    // ---- clients ----------------------------------------------------------------------

    /// The state as the viewers of `chat` see it.
    fn state(&self, chat: Option<&str>) -> EngineState {
        let effective = chat.map(|c| self.chat_settings(Some(c), None));
        EngineState { incognito: chat.is_some_and(|c| self.is_incognito(c)), ..self.state_with(chat, effective) }
    }

    /// The state as client `id` sees it (its chat, or the new chat it is about to start).
    fn client_state(&self, id: ClientId) -> EngineState {
        let chat = self.client_chat(id);
        let effective = self.chat_settings(chat.as_deref(), Some(id));
        EngineState { incognito: self.client_incognito(id), ..self.state_with(chat.as_deref(), Some(effective)) }
    }

    fn state_with(&self, chat: Option<&str>, effective: Option<workspaces::ChatSettings>) -> EngineState {
        let tool_mode = effective.as_ref().map_or(ToolMode::Auto, |e| e.effective.tool_mode.value);
        let yolo = match &effective {
            Some(e) => self.policy_for(&e.effective).yolo,
            None => self.forced_policy.is_some_and(|p| p.yolo),
        };
        let chat_endpoint = effective.filter(|e| e.inference != self.config).map(|e| {
            let key = adapt::key(&e.inference);
            byob_protocol::ChatEndpoint {
                base_url: e.inference.base_url.clone(),
                model: e.inference.model.clone(),
                from: e.effective.base_url.from.max(e.effective.model.from),
                has_api_key: e.inference.api_key.is_some(),
                link: if key == adapt::key(&self.config) { self.link.clone() } else { self.links.get(&key).cloned().unwrap_or_default() },
                info: Some(self.endpoints.info_with(&e.inference, e.effective.tool_mode.value)),
                profile: e.profile.clone(),
            }
        });
        EngineState {
            version: env!("CARGO_PKG_VERSION").into(),
            inference_base_url: self.config.base_url.clone(),
            inference_model: self.config.model.clone(),
            has_api_key: self.config.api_key.is_some(),
            endpoint: self.llm.as_ref().ok().map(|c| c.endpoint().to_string()),
            busy: chat.is_some_and(|c| self.chat_busy(c)),
            endpoint_info: Some(self.endpoints.info_with(&self.config, tool_mode)),
            link: self.link.clone(),
            onboarded: self.onboarded,
            detected: self.detected.clone(),
            detecting: self.detecting,
            yolo,
            chat_endpoint,
            routines_active: self.routines.any_scheduled(),
            keep_running: Some(self.keep_running),
            routines_paused: Some(self.routines.paused),
            incognito: false,
        }
    }

    /// `ClientMsg::SetKeepRunning`: saved, then every client's state says so.
    fn set_keep_running(&mut self, client: ClientId, value: byob_types::desktop::KeepRunning) {
        if value == self.keep_running {
            return;
        }
        self.keep_running = value;
        if let Some(paths) = &self.paths
            && let Err(e) = byob_store::Settings::update(&paths.settings(), |s| s.keep_running = value)
        {
            self.notice(client, format!("couldn't save Keep running in the background: {e}"));
        }
        self.broadcast_state();
    }

    /// Send every client the state as it sees it (busy is per chat).
    fn broadcast_state(&mut self) {
        let ids: Vec<ClientId> = self.clients.iter().filter(|(_, c)| c.attached).map(|(id, _)| *id).collect();
        for id in ids {
            let state = self.client_state(id);
            self.send_to(id, ServerMsg::State(state));
        }
    }

    fn handle(&mut self, input: Input) {
        match input {
            Input::Connect { id, tx, wake } => {
                self.clients.insert(id, Client::new(tx, wake));
            }
            Input::Disconnect { id } => {
                self.drop_new_incognito(id);
                self.clients.remove(&id);
                self.live_views.forget_client(id);
                self.gc();
                self.uploads.forget(id);
                self.testing.remove(&id);
            }
            Input::Client { id, msg } => self.handle_client(id, msg),
            Input::Turn(event) => self.handle_turn(event),
            Input::Child { step, event } => self.handle_child(step, event),
            Input::Titled { chat, title } => self.titled(&chat, &title),
            Input::Adapt(event) => {
                self.endpoints.handle(event);
                self.slots.set_capacity(self.subagents.parallel(self.endpoints.slots(&self.config)));
                self.broadcast_state();
                self.broadcast_profiles();
                // The window (and so the threshold) may have changed.
                let viewed: BTreeSet<String> = self.clients.values().filter_map(|c| c.chat.clone()).collect();
                for chat in viewed {
                    self.send_usage(&chat);
                }
            }
            Input::ChatWorkspace { chat, reply } => {
                let _ = reply.send(self.chat_workspace(&chat));
            }
            Input::Compacted(done) => self.manual_compacted(*done),
            Input::Link(event) => self.handle_connect(event),
            Input::Env { client, env } => self.send_to(client, ServerMsg::WorkspaceEnv(env)),
            Input::Reply { client, msg } => self.send_to(client, *msg),
            Input::Plugins { chat, op, reply } => self.plugin_op(&chat, op, &reply),
            Input::Layout { change, reply } => self.tool_layout(change, &reply),
            Input::Look { chat, changes, reply } => self.tool_look(&chat, changes, reply),
            Input::Capture { chat, reply } => self.tool_capture(&chat, reply),
            Input::Connected { key, result } => self.server_connected(&key, result),
            Input::Backend { dir, plugin, generation, out } => self.backend_out(&dir, &plugin, generation, out),
            Input::ViewReply { dir, view, key, starts, result } => self.view_reply(&dir, &view, &key, starts, result),
            Input::Routine { chat, op, reply } => {
                let _ = reply.send(self.routine_op(chat.as_deref(), op));
            }
            Input::Reported { chat, report } => self.routine_reported(&chat, report),
            Input::Channel(event) => self.channel_event(event),
            Input::EndIncognito { reply } => {
                self.end_incognito();
                let _ = reply.send(());
            }
            Input::RoomsChanged { chat } => self.broadcast_rooms(&chat),
            Input::RoomLinkGiven { chat, needle, reply } => {
                let _ = reply.send(self.user_gave(&chat, &needle));
            }
            Input::RoomMessages { chat, alias, messages } => self.room_messages(&chat, &alias, messages),
            Input::RoomNotice { chat, text } => {
                self.send_viewers(&chat, ServerMsg::Notice { level: NoticeLevel::Info, text });
                self.broadcast_rooms(&chat);
            }
            Input::RoomDone { client, error } => {
                if let Some(e) = error {
                    self.notice(client, e);
                }
            }
        }
    }

    fn handle_client(&mut self, id: ClientId, msg: ClientMsg) {
        if let Err(e) = msg.check_sizes() {
            self.notice(id, e);
            return;
        }
        match msg {
            ClientMsg::Hello { protocol, minor, client, caps } => {
                // Only the major must match; a different minor still talks (see byob_protocol::version).
                if protocol != PROTOCOL_MAJOR {
                    let text = format!("protocol mismatch: client {protocol}, engine {PROTOCOL_MAJOR}; reload the page");
                    self.send_to(id, ServerMsg::Notice { level: NoticeLevel::Error, text });
                    return;
                }
                log::info!("client {id} attached: {client} (protocol {protocol}.{minor}, engine {PROTOCOL_MAJOR}.{PROTOCOL_MINOR}; caps {caps:?})");
                if let Some(c) = self.clients.get_mut(&id) {
                    c.attached = true;
                    c.caps = caps;
                }
                self.send_to(id, ServerMsg::Welcome(Welcome::current()));
                let mut chat = self.client_chat(id).or_else(|| self.most_recent_chat());
                if let Some(c) = chat.clone()
                    && let Err(e) = self.live(&c)
                {
                    log::error!("opening chat {c}: {e}");
                    chat = None;
                }
                if let Some(c) = self.clients.get_mut(&id) {
                    c.chat.clone_from(&chat);
                }
                // State next: it is the documented answer to Hello (after the Welcome).
                self.send_to(id, ServerMsg::State(self.client_state(id)));
                self.send_to(id, self.workspaces_msg());
                self.send_profiles(id);
                self.send_layout(id);
                self.send_routines(id);
                self.send_phone(id);
                self.send_chats(id, None, FIRST_PAGE);
                self.show_chat_with(id, chat, false);
            }
            ClientMsg::SetInference { base_url, model, api_key } => self.set_inference(id, base_url, model, api_key),
            ClientMsg::TestInference { base_url, model, api_key } => self.test_inference(id, base_url, model, api_key),
            ClientMsg::DetectEndpoints => self.detect_endpoints(),
            ClientMsg::Retry => self.retry(id),
            ClientMsg::Rewind { entry, text } => self.rewind(id, entry, &text),
            ClientMsg::SendMessage { text, attachments } => self.start_turn(id, text, &attachments, false),
            ClientMsg::Steer { text, attachments } => self.start_turn(id, text, &attachments, true),
            ClientMsg::Unqueue { id: item } => self.unqueue(id, item),
            ClientMsg::EditQueued { id: item, text, attachments } => self.edit_queued(id, item, text, &attachments),
            ClientMsg::MoveQueued { id: item, to } => self.move_queued(id, item, to),
            ClientMsg::SendQueuedNow { id: item } => self.send_queued_now(id, item),
            ClientMsg::ResumeQueue => self.resume_queue(id),
            ClientMsg::Cancel => {
                if let Some(chat) = self.client_chat(id) {
                    self.stop_chat(&chat);
                }
            }
            ClientMsg::Approve { step, answer } => self.answer(step, answer),
            msg @ (ClientMsg::PairPhone { .. } | ClientMsg::CancelPairing | ClientMsg::UnpairPhone | ClientMsg::TestPhone) => self.phone_client_msg(id, msg),
            msg @ (ClientMsg::SaveRoutine { .. }
            | ClientMsg::DeleteRoutine { .. }
            | ClientMsg::RunRoutine { .. }
            | ClientMsg::SetRoutineEnabled { .. }
            | ClientMsg::ListRoutineRuns { .. }) => self.routine_client_msg(id, msg),
            ClientMsg::AnswerQuestion { step, text } => self.answer_question(step, &text),
            ClientMsg::Undo { entry } => self.undo(id, entry),
            ClientMsg::ListChats { after, limit } => self.send_chats(id, after, usize::try_from(limit).unwrap_or(FIRST_PAGE)),
            ClientMsg::NewChat { workspace } => self.new_chat(id, workspace),
            ClientMsg::NewUnattachedChat => self.new_unattached_chat(id),
            ClientMsg::NewIncognitoChat => self.new_incognito_chat(id),
            ClientMsg::ChatToProject { chat } => self.chat_to_project(id, &chat),
            ClientMsg::OpenChat { id: chat } => self.show_chat(id, Some(chat)),
            ClientMsg::RenameChat { id: chat, title } => self.rename_chat(id, &chat, &title),
            ClientMsg::DeleteChat { id: chat } => self.delete_chat(id, &chat),
            ClientMsg::PinChat { id: chat, pinned } => self.pin_chat(id, &chat, pinned),
            ClientMsg::ArchiveChat { id: chat, archived } => self.archive_chat(id, &chat, archived),
            ClientMsg::ListLibrary => self.send_library(id),
            ClientMsg::GetPluginLogo { plugin } => self.send_plugin_logo(id, plugin),
            ClientMsg::GetLibraryFile { chat, id: artifact, version } => self.serve_library_file(id, chat, artifact, version),
            ClientMsg::DeleteArtifact { chat, id: artifact } => self.delete_artifact(id, &chat, &artifact),
            ClientMsg::RevealArtifact { chat, id: artifact } => self.reveal_artifact(id, &chat, &artifact),
            ClientMsg::AddLiveFile { path } => self.add_live_file(id, &path),
            ClientMsg::RevealChatFolder { chat } => match self.store.chat(&chat).ok().flatten() {
                Some(row) => self.reveal_folder(id, row.workspace),
                None => self.notice(id, "that chat no longer exists".into()),
            },
            ClientMsg::Upload { upload, name, size, offset, data, done } => {
                let workspace = self.client_workspace(id);
                let chunk = attachments::Chunk { upload, name: &name, size, offset, data: &data, done };
                if let Some(reply) = self.uploads.chunk(&workspace, id, &chunk) {
                    self.send_to(id, reply);
                }
            }
            ClientMsg::GetMedia { path } => self.serve_media(id, path),
            ClientMsg::GetArtifact { id: artifact, version } => self.serve_artifact(id, artifact, version),
            ClientMsg::SetArtifactNetwork { id: artifact, on } => self.set_artifact_network(id, &artifact, on),
            ClientMsg::Compact { focus } => self.compact_chat(id, focus),
            ClientMsg::WorkspaceEnv { action, workspace } => self.workspace_env(id, action, workspace),
            ClientMsg::CreateWorkspace { name, folder, config, folders } => self.create_workspace(id, &name, folder, config, &folders),
            ClientMsg::SetWorkspaceFolders { id: ws, folders } => self.set_workspace_folders(id, &ws, &folders),
            ClientMsg::RenameWorkspace { id: ws, name } => self.rename_workspace(id, &ws, &name),
            ClientMsg::RemoveWorkspace { id: ws, clean } => self.remove_workspace(id, &ws, clean),
            ClientMsg::GetConfig { scope } => self.send_config(id, scope),
            ClientMsg::GetProfiles => {
                let msg = self.profiles_msg();
                self.send_to(id, msg);
            }
            ClientMsg::CreateProfile { profile, api_key, assign, make_main } => self.create_profile(id, profile, api_key, assign, make_main),
            ClientMsg::UpdateProfile { profile, api_key } => self.update_profile(id, profile, api_key),
            ClientMsg::DeleteProfile { id: p } => self.delete_profile(id, &p),
            ClientMsg::DuplicateProfile { id: p } => self.duplicate_profile(id, &p),
            ClientMsg::SetRole { role, profile } => self.set_role(id, &role, profile),
            ClientMsg::TestProfile { id: p } => self.test_profile(id, p),
            ClientMsg::SetLevelProfile { scope, profile } => self.set_level_profile(id, scope, profile),
            ClientMsg::SetLayout { layout } => self.client_set_layout(id, layout),
            ClientMsg::SetKeepRunning { value } => self.set_keep_running(id, value),
            ClientMsg::PauseRoutines { paused } => self.set_routines_paused(id, paused),
            ClientMsg::ReportLook(report) => self.report_look(id, report),
            ClientMsg::Captured { request, image, error } => self.captured(id, request, image, error),
            ClientMsg::SetConfig { scope, layer, api_key } => self.set_config(id, scope, layer, api_key),
            ClientMsg::ListFolders { path } => self.list_folders(id, path),
            ClientMsg::CheckContainers => self.check_containers(id),
            ClientMsg::GetExtensions => self.send_extensions(id, true),
            ClientMsg::SetPluginEnabled { scope, plugin, enabled } => self.set_plugin_enabled(id, scope, &plugin, enabled),
            ClientMsg::SetPluginLoading { mode } => self.set_plugin_loading(id, mode),
            ClientMsg::SetAlwaysLoad { plugin, on } => self.set_always_load(id, &plugin, on),
            ClientMsg::SetPluginSetting { plugin, key, value } => self.set_plugin_setting(id, &plugin, &key, value),
            ClientMsg::KeepPlugin { plugin, scope, new_id } => self.keep_plugin_msg(id, &plugin, scope, new_id),
            ClientMsg::RemovePlugin { plugin, scope } => self.remove_plugin_msg(id, &plugin, scope),
            ClientMsg::ReloadPlugins => self.reload_plugins(id),
            ClientMsg::TrustPlugins { workspace, plugins, trust } => self.trust_plugins(id, &workspace, plugins, trust),
            ClientMsg::Plugin { plugin, msg } => self.plugin_message(id, &plugin, msg),
            ClientMsg::OpenView { view } => self.open_view(id, view),
            ClientMsg::CloseView { view } => self.close_view(id, &view),
            ClientMsg::ViewEvent { view, event } => self.view_event(id, view, event),
            ClientMsg::WebCall { call, owner, method, params, approved } => self.web_call(id, call, owner, &method, params, approved),
            ClientMsg::Room { chat, action } => self.room_action(id, &chat, action),
            ClientMsg::Unknown => self.notice(id, "this engine doesn't know that request (is the client newer than the engine?)".into()),
        }
    }

    /// Stop what runs in `chat` (its turn, or a manual compaction); pending approvals are denied.
    pub(crate) fn stop_chat(&mut self, chat: &str) {
        for t in self.turns.values().filter(|t| t.chat == chat) {
            t.cancel.store(true, Ordering::Relaxed);
        }
        if let Some(flag) = self.compacting.get(chat) {
            flag.store(true, Ordering::Relaxed);
        }
        self.deny_pending(|_, t| t.is_some_and(|t| t.chat == chat), "stopped");
    }

    /// `ClientMsg::WorkspaceEnv`: apply `action` to workspace `workspace` (default: the one
    /// of the chat `client` looks at) and send back its environment, from a worker thread
    /// (stopping a container takes seconds).
    fn workspace_env(&mut self, client: ClientId, action: Option<byob_protocol::EnvAction>, workspace: Option<String>) {
        let (ws, plan) = match workspace {
            Some(id) => match self.workspaces.get(&id) {
                Some(w) => (Arc::new(w.folder.clone()), self.workspace_plan(&id)),
                None => {
                    self.notice(client, "that project no longer exists".into());
                    return;
                }
            },
            None => {
                let ws = self.client_workspace(client);
                let plan = self.workspaces.by_folder(&ws).map(|w| w.id.clone()).map(|id| self.workspace_plan(&id)).unwrap_or_default();
                (ws, plan)
            }
        };
        let Some(envs) = self.envs.clone() else {
            let env = byob_protocol::WorkspaceEnv {
                workspace: ws.display().to_string(),
                message: Some("Workspace environments aren't available in this build.".into()),
                failed: true,
                ..Default::default()
            };
            self.send_to(client, ServerMsg::WorkspaceEnv(env));
            return;
        };
        let inbox = self.inbox.clone();
        let spawned = thread::Builder::new().name("byob-env".into()).spawn(move || {
            let result = catch_unwind(AssertUnwindSafe(|| {
                let done = action.map(|a| envs.apply(&ws, &a));
                let mut env = envs.describe(&ws, &plan);
                match done {
                    Some(Ok(text)) => env.message = Some(text).filter(|t| !t.is_empty()),
                    Some(Err(e)) => {
                        env.message = Some(e);
                        env.failed = true;
                    }
                    None => {}
                }
                env
            }));
            let env =
                result.unwrap_or_else(|_| byob_protocol::WorkspaceEnv { message: Some("that failed unexpectedly".into()), failed: true, ..Default::default() });
            let _ = inbox.send(Input::Env { client, env });
        });
        if let Err(e) = spawned {
            log::error!("workspace environment thread: {e}");
        }
    }

    /// The workspace folder of the chat `client` looks at (for a new chat, the one it will
    /// be created in).
    fn client_workspace(&mut self, client: ClientId) -> Arc<PathBuf> {
        let chat = self.client_chat(client);
        if let Some(ws) = chat.and_then(|c| self.live(&c).ok().map(|l| Arc::clone(&l.workspace))) {
            return ws;
        }
        Arc::new(self.new_chat_folder(client))
    }

    /// Load a chart or image for one client off the engine thread (decoding can take a while).
    fn serve_media(&mut self, id: ClientId, path: String) {
        let referenced = self.client_chat(id).and_then(|c| self.live.get(&c)).is_some_and(|l| attachments::referenced(&l.entries, &path))
            || self.live_views.shows_media(id, &path);
        if !referenced {
            let content = byob_protocol::MediaContent::Error { message: "not part of this conversation".into() };
            self.send_to(id, ServerMsg::Media { path, content });
            return;
        }
        let workspace = self.client_workspace(id);
        let Some(client) = self.clients.get(&id) else { return };
        let (tx, wake) = (client.tx.clone(), Arc::clone(&client.wake));
        let spawned = thread::Builder::new().name("byob-media".into()).spawn(move || {
            let content = catch_unwind(AssertUnwindSafe(|| attachments::load(&workspace, &path)))
                .unwrap_or_else(|_| byob_protocol::MediaContent::Error { message: "internal error while loading".into() });
            if tx.send(ServerMsg::Media { path, content }).is_ok() {
                wake();
            }
        });
        if let Err(e) = spawned {
            log::error!("could not start a media thread: {e}");
        }
    }

    /// Send one artifact version's bytes to a client, read off the engine thread. Only
    /// artifacts of the chat the client looks at.
    fn serve_artifact(&mut self, id: ClientId, artifact: String, version: u32) {
        let chat = self.client_chat(id);
        let known = chat.as_ref().and_then(|c| self.live.get(c)).is_some_and(|l| l.artifacts.iter().any(|a| a.id == artifact));
        let Some(chat) = chat.filter(|_| known) else {
            self.send_to(id, ServerMsg::ArtifactFile { id: artifact, version, data: None, error: Some("not part of this conversation".into()), picture: None });
            return;
        };
        let workspace = self.client_workspace(id);
        let types = self.artifact_types.clone();
        let Some(client) = self.clients.get(&id) else { return };
        let (tx, wake) = (client.tx.clone(), Arc::clone(&client.wake));
        let pictures = client.caps.iter().any(|c| c == byob_protocol::version::CAP_PICTURES);
        let spawned = thread::Builder::new().name("byob-artifact".into()).spawn(move || {
            let result = catch_unwind(AssertUnwindSafe(|| attachments::artifact_for_client(&types, &workspace, &chat, &artifact, version, pictures)))
                .unwrap_or_else(|_| Err("internal error while loading".into()));
            let (data, error, picture) = match result {
                Ok((bytes, picture)) => (Some(byob_protocol::media::encode(&bytes)), None, picture),
                Err(e) => (None, Some(e), None),
            };
            if tx.send(ServerMsg::ArtifactFile { id: artifact, version, data, error, picture }).is_ok() {
                wake();
            }
        });
        if let Err(e) = spawned {
            log::error!("could not start an artifact thread: {e}");
        }
    }

    /// The user let an HTML app use the internet, or stopped it: save it, tell the viewers.
    fn set_artifact_network(&mut self, id: ClientId, artifact: &str, on: bool) {
        let Some(chat) = self.client_chat(id) else {
            self.notice(id, "open the chat the app is in first".into());
            return;
        };
        let workspace = self.client_workspace(id);
        match artifact::set_network(&self.artifact_types, &workspace, &chat, artifact, on) {
            Ok(_) => {
                log::info!("artifact {artifact} in {chat}: internet access {}", if on { "on" } else { "off" });
                let version = artifact::load_in_chat(&workspace, &chat, artifact).ok().and_then(|m| m.artifact.latest().map(|v| v.n)).unwrap_or(0);
                self.artifacts_changed(&chat, &[ArtifactRef { id: artifact.to_owned(), version }]);
            }
            Err(e) => self.notice(id, e),
        }
    }

    /// A step made artifact versions: re-read those artifacts and tell the chat's viewers.
    fn artifacts_changed(&mut self, chat: &str, refs: &[ArtifactRef]) {
        // A write freezes a draft of that artifact (the next user edit is a new version).
        for r in refs {
            self.drafts.remove(&(chat.to_owned(), r.id.clone()));
        }
        let Some(live) = self.live.get_mut(chat) else { return };
        let mut changed = Vec::new();
        for r in refs {
            match artifact::load_in_chat(&live.workspace, chat, &r.id) {
                Ok(meta) => {
                    match live.artifacts.iter_mut().find(|a| a.id == meta.artifact.id) {
                        Some(a) => *a = meta.artifact.clone(),
                        None => live.artifacts.push(meta.artifact.clone()),
                    }
                    changed.push(meta.artifact);
                }
                Err(e) => log::warn!("artifact {}: {e}", r.id),
            }
        }
        for a in changed {
            let event = serde_json::json!({"artifact": a.id, "title": a.title, "content_type": a.content_type(), "version": a.latest().map(|v| v.n)});
            self.send_viewers(chat, ServerMsg::ArtifactUpdated(a));
            self.emit(chat, "artifact_updated", event);
        }
    }

    /// The workspace of `chat`, for serving its artifacts over HTTP.
    fn chat_workspace(&mut self, chat: &str) -> Option<PathBuf> {
        if let Some(live) = self.live.get(chat) {
            return Some(live.workspace.as_ref().clone());
        }
        self.store.chat(chat).ok().flatten().map(|c| c.workspace)
    }

    fn set_inference(&mut self, id: ClientId, base_url: String, model: String, api_key: Option<String>) {
        if let Err(e) = connect::check_lengths(&base_url, &model, api_key.as_deref()) {
            self.notice(id, e);
            return;
        }
        let (base_url, model) = (base_url.trim().to_owned(), model.trim().to_owned());
        let config = InferenceConfig { api_key: self.key_for(&base_url, api_key), api: self.api_for(&base_url), base_url, model, ..Default::default() };
        if let Err(e) = byob_llm::Client::new(config.clone()) {
            self.notice(id, e.to_string());
            return;
        }
        // Saved as the main profile (and its copies in `inference` / `api_key`).
        self.set_inference_profile(id, config);
    }

    /// Point the global endpoint at `config` now (probe it, check it, tell every client).
    pub(crate) fn switch_global(&mut self, config: InferenceConfig) {
        match byob_llm::Client::new(config.clone()) {
            Ok(client) => {
                self.config = config;
                self.endpoints.probe(&client, &self.inbox);
                self.llm = Ok(client);
                self.link = Link::Unknown;
                self.check_link();
                self.broadcast_state();
            }
            Err(e) => log::warn!("the default model {}: {e}", config.base_url),
        }
    }

    // ---- approvals --------------------------------------------------------------------

    /// A client answered an approval card. The first answer wins; late or unknown ids are ignored.
    fn answer(&mut self, step_id: u64, answer: ApprovalAnswer) {
        let Some(Pending { entry, mut step, reply, child, .. }) = self.pending.remove(&step_id) else { return };
        let chat = self.turns.get(&entry).map(|t| t.chat.clone());
        // In a routine's run, "always" is for the routine: its later runs are new chats.
        if let Some(routine) = self.run_of(entry) {
            if step.ask.is_none() && matches!(answer, ApprovalAnswer::Always | ApprovalAnswer::AlwaysEverywhere) {
                self.grant_routine(&routine, &step.tool);
            }
            self.routine_answered(entry);
        }
        let scope = match answer {
            _ if self.run_of(entry).is_some() => None,
            // Questions and must-confirm calls are never granted for good.
            _ if step.ask.is_some() => None,
            ApprovalAnswer::Always => chat.map(GrantScope::Chat),
            // An incognito chat's "everywhere" is for it alone (and goes with it).
            ApprovalAnswer::AlwaysEverywhere if chat.as_deref().is_some_and(|c| self.is_incognito(c)) => chat.map(GrantScope::Chat),
            ApprovalAnswer::AlwaysEverywhere => Some(GrantScope::Global),
            ApprovalAnswer::Allow | ApprovalAnswer::Deny | ApprovalAnswer::Unknown => None,
        };
        if let Some(scope) = scope
            && let Err(e) = self.store.grant(&scope, &step.tool)
        {
            log::error!("saving the grant for {}: {e}", step.tool);
        }
        // An answer this engine doesn't know is a no.
        let verdict = turn::Verdict::Answered(!matches!(answer, ApprovalAnswer::Deny | ApprovalAnswer::Unknown));
        let denied = verdict.denied();
        step.status = if denied.is_none() { StepStatus::Running } else { StepStatus::Denied };
        if let Some(reason) = denied {
            step.detail = reason;
        }
        // The turn thread may be gone (stopped); the step update still settles the card.
        let _ = reply.send(verdict);
        self.settle_step(entry, child, step);
    }

    /// A client answered a question card (a waiting step with `Ask::choice`). Like
    /// [`Self::answer`], the first answer wins; an approval card (no choice) or an empty
    /// answer is ignored.
    fn answer_question(&mut self, step_id: u64, text: &str) {
        let text = text.trim();
        if text.is_empty() || !self.pending.get(&step_id).is_some_and(|p| p.step.ask.as_ref().is_some_and(|a| a.choice.is_some())) {
            return;
        }
        let Some(Pending { entry, mut step, reply, child, .. }) = self.pending.remove(&step_id) else { return };
        self.routine_answered(entry);
        let text = limits::prefix(text, byob_protocol::MAX_ANSWER_CHARS).to_owned();
        if let Some(c) = step.ask.as_mut().and_then(|a| a.choice.as_mut()) {
            c.answer = Some(text.clone());
        }
        step.status = StepStatus::Running;
        let _ = reply.send(turn::Verdict::Replied(text));
        self.settle_step(entry, child, step);
    }

    /// Update a step of entry `entry`, or of its subagent run `child`.
    fn settle_step(&mut self, entry: u64, child: Option<u64>, step: Step) {
        match child {
            Some(parent) => self.update_child_step(entry, parent, step),
            None => self.update_step(entry, step),
        }
    }

    /// Deny the pending approvals of turns matching `which`.
    fn deny_pending(&mut self, which: impl Fn(&Pending, Option<&Running>) -> bool, reason: &str) {
        let ids: Vec<u64> = self.pending.iter().filter(|(_, p)| which(p, self.turns.get(&p.entry))).map(|(id, _)| *id).collect();
        for id in ids {
            let Some(Pending { entry, mut step, reply, child, .. }) = self.pending.remove(&id) else { continue };
            let _ = reply.send(turn::Verdict::Deny(reason.to_owned()));
            step.status = StepStatus::Denied;
            reason.clone_into(&mut step.detail);
            self.settle_step(entry, child, step);
        }
    }

    /// A turn (or one of its subagents, `child`) asks whether a step may run. In the
    /// Reviewed mode a `reviewable` call that would ask, and that has no review yet, goes
    /// to the reviewer first (the turn asks it, then gates again with its verdict).
    fn gate(&mut self, entry: u64, mut step: Step, reply: Sender<turn::Verdict>, child: Option<u64>, reviewable: bool) {
        let Some(run) = self.turns.get(&entry).filter(|t| !t.cancel.load(Ordering::Relaxed)) else {
            let _ = reply.send(turn::Verdict::Deny("stopped".into()));
            return;
        };
        let stored = self.store.is_allowed(&run.chat, &step.tool).unwrap_or_else(|e| {
            log::error!("reading grants: {e}");
            false
        });
        // A run asks where its routine's mode would refuse; only the routine's own grants
        // answer those, not ones made in ordinary chats ("Always, everywhere").
        let granted = match run.routine.as_deref() {
            Some(r) => self.routine_grants(r, &step.tool) || (stored && self.routine_takes_grants(r, step.access)),
            None => stored,
        };
        let always = step.ask.as_ref().map(|a| a.always);
        match permissions::decide_ask(&run.policy, granted, step.access, always) {
            permissions::Gate::Allow => {
                let _ = reply.send(turn::Verdict::Allow);
            }
            permissions::Gate::Deny(reason) => {
                let _ = reply.send(turn::Verdict::Deny(reason));
            }
            permissions::Gate::Ask if reviewable && run.policy.reviewed && step.review.is_none() => {
                let by = self.reviewer(&run.llm);
                let _ = reply.send(turn::Verdict::Review(Box::new(by)));
            }
            permissions::Gate::Ask => {
                step.status = StepStatus::Waiting;
                self.settle_step(entry, child, step.clone());
                let title = step.title.clone();
                let asked_at = self.now_ms();
                let shown = step.clone();
                self.pending.insert(step.id, Pending { entry, step, reply, child, asked_at });
                self.routine_waiting(entry, &title);
                self.phone_waiting(entry, &shown);
            }
        }
    }

    // ---- turns ------------------------------------------------------------------------

    fn reply_mut(&mut self, entry: u64) -> Option<&mut Entry> {
        let chat = &self.turns.get(&entry)?.chat;
        self.live.get_mut(chat)?.entries.iter_mut().rev().find(|e| e.id == entry)
    }

    fn update_step(&mut self, entry: u64, mut step: Step) {
        if step.delegation.is_some() {
            // The turn only reports a delegation's state; its transcript lives here.
            let existing = self.reply_mut(entry).and_then(|e| e.steps.iter().find(|s| s.id == step.id)).and_then(|s| s.delegation.clone());
            if let (Some(old), Some(new)) = (existing, step.delegation.as_deref_mut()) {
                new.content = old.content;
                new.reasoning = old.reasoning;
                new.steps = old.steps;
                new.prompt_tokens = new.prompt_tokens.max(old.prompt_tokens);
                new.completion_tokens = new.completion_tokens.max(old.completion_tokens);
            }
        }
        self.plugin_step(entry, &mut step);
        self.persist_step(entry, &step);
        if step.delegation.is_some() {
            self.track_delegation(entry, &step);
        }
        let Some(chat) = self.turns.get(&entry).map(|t| t.chat.clone()) else { return };
        if step.status.finished() && !step.artifacts.is_empty() {
            self.artifacts_changed(&chat, &step.artifacts);
        }
        if let Some(e) = self.reply_mut(entry) {
            e.upsert_step(step.clone());
        }
        self.send_viewers(&chat, ServerMsg::StepUpdated { entry, step });
    }

    fn persist_step(&mut self, entry: u64, step: &Step) {
        let Some(run) = self.turns.get_mut(&entry) else { return };
        let message = chats::message_id(entry);
        let seq = match run.steps.get(&step.id) {
            Some(seq) => *seq,
            None => match self.store.add_step(message, &chats::new_step(step)) {
                Ok(seq) => {
                    run.steps.insert(step.id, seq);
                    seq
                }
                Err(e) => {
                    log::error!("saving step {}: {e}", step.tool);
                    return;
                }
            },
        };
        if step.status.finished()
            && let Err(e) = self.store.finish_step(message, seq, &chats::step_result(step))
        {
            log::error!("saving step result {}: {e}", step.tool);
        }
    }

    /// Append a message to a chat (store, transcript, viewers), with the files attached to
    /// it and what the model was sent for it beyond that (`sent`). Returns its entry id.
    fn add_message(&mut self, chat: &str, m: NewMessage, attachments: Vec<MediaRef>, sent: attachments::Sent) -> Result<u64, StoreError> {
        let m = NewMessage { attachments: chats::store_attachments(&attachments, &sent.previews), model_content: sent.text.clone(), ..m };
        let id = chats::entry_id(self.store.append_message(chat, &m)?);
        if let Some(live) = self.live.get_mut(chat) {
            // Set either way: an id can come again after messages were deleted.
            if sent.is_empty() {
                live.sent.remove(&id);
            } else {
                live.sent.insert(id, sent);
            }
        }
        let role = if m.role == Role::User { EntryRole::User } else { EntryRole::Assistant };
        let entry = Entry {
            id,
            role,
            content: m.content.clone(),
            reasoning: m.reasoning.clone(),
            done: m.done,
            error: None,
            stats: None,
            steps: Vec::new(),
            undoable: false,
            undone: false,
            attachments,
        };
        if let Some(live) = self.live.get_mut(chat) {
            live.entries.push(entry.clone());
        }
        self.send_viewers(chat, ServerMsg::EntryAdded(entry));
        Ok(id)
    }

    /// `ClientMsg::SendMessage`: start a turn, or queue the message while one runs.
    /// `ClientMsg::Steer` (`steer`): the same, but while a reply runs the message is for it
    /// (see [`queue`]); a command (`/compact`, a plugin's `/name`) waits for the reply to end.
    fn start_turn(&mut self, client: ClientId, text: String, attached: &[String], steer: bool) {
        let text = text.trim().to_owned();
        let busy = self.client_chat(client).filter(|c| self.chat_busy(c));
        if busy.is_none()
            && let Some(focus) = compact::command(&text)
            && self.compaction_on(client)
        {
            self.compact_chat(client, focus);
            return;
        }
        let attached = match self.uploads.claim(attached) {
            Ok(a) => a,
            Err(text) => {
                self.send_to(client, ServerMsg::Notice { level: NoticeLevel::Error, text });
                return;
            }
        };
        if text.is_empty() && attached.is_empty() {
            return;
        }
        let steer = steer && !queue::command_like(&text);
        // The user speaks: rooms in the chat start over counting their replies (and paused ones
        // go on); what they said meanwhile comes along.
        let chat = self.client_chat(client);
        if let Some(c) = &chat {
            self.room_user_spoke(c);
        }
        match busy {
            Some(chat) => self.enqueue(client, &chat, text, attached, steer),
            None => self.begin_turn(client, text, attached),
        }
        if let Some(c) = &chat {
            self.run_rooms(c);
        }
    }

    /// Add the user's message (and a reply entry) to the client's chat, creating the chat if
    /// it is new, and start the turn.
    fn begin_turn(&mut self, client: ClientId, text: String, attached: Vec<MediaRef>) {
        let chat = match self.client_chat(client) {
            Some(chat) => chat,
            None => {
                // Check the endpoint the new chat would use before creating it.
                let settings = self.chat_settings(None, Some(client));
                if let Err(e) = self.llm_for(&settings.inference) {
                    self.notice(client, format!("inference URL is invalid: {e}"));
                    return;
                }
                // Files attached before then wait in the folder the new chat works in until
                // it exists (for a chat without a project, a shared one).
                let staged = self.new_chat_folder(client);
                match self.create_chat(Some(client), &text) {
                    Ok(chat) => {
                        if let Some(folder) = self.live.get(&chat).map(|l| l.workspace.as_ref().clone()).filter(|f| *f != staged) {
                            attachments::move_uploads(&staged, &folder, &attached);
                        }
                        self.show_chat(client, Some(chat.clone()));
                        chat
                    }
                    Err(e) => {
                        self.notice(client, format!("couldn't create the chat: {e}"));
                        return;
                    }
                }
            }
        };
        if self.chat_busy(&chat) {
            self.notice(client, "a reply is still running in this chat; stop it first".into());
            return;
        }
        if let Err(e) = self.begin_turn_in(&chat, text, attached) {
            self.notice(client, e);
        }
    }

    /// Add the user's message (and a reply entry) to `chat`, which isn't busy, and start the
    /// turn. Nothing is added if it can't start.
    pub(crate) fn begin_turn_in(&mut self, chat: &str, text: String, attached: Vec<MediaRef>) -> Result<(), String> {
        self.begin_turn_with(chat, text, attached, None).map(|_| ())
    }

    /// [`Self::begin_turn_in`], as a routine's unattended run with `run`. Returns the reply's
    /// entry id.
    pub(crate) fn begin_turn_with(&mut self, chat: &str, text: String, mut attached: Vec<MediaRef>, run: Option<RunSetup>) -> Result<u64, String> {
        let chat = chat.to_owned();
        // Attachments taken again from the store (retry, rewind) weren't claimed: they keep
        // to the same limit.
        attached.truncate(byob_protocol::media::MAX_ATTACHMENTS);
        // A turn freezes the user's drafts: the model sees them as they are.
        self.drafts.retain(|(c, _), _| *c != chat);
        // The chat's settings: global, then its workspace's, then its own.
        let settings = self.chat_settings(Some(&chat), None);
        let llm = self.llm_for(&settings.inference).map_err(|e| format!("inference URL is invalid: {e}"))?;
        let eff = &settings.effective;
        let mut plan = self.endpoints.plan_with(&settings.inference, eff.tool_mode.value);
        plan.image_quality = eff.image_quality.value;
        let workspace_dir = self.live(&chat).map(|l| Arc::clone(&l.workspace)).ok();
        // Plugins: read again where their files changed, then this turn's tools and prompt.
        let composed = self.compose_for(Some(&chat), None, true);
        // `/name args`: what the model gets instead (the transcript keeps what was typed).
        let model_text = composed.as_ref().and_then(|c| extensions::expand_slash(&text, c)).unwrap_or_else(|| text.clone());
        // Phones never start or hear of an incognito chat's turns.
        let from_phone = if self.is_incognito(&chat) { None } else { self.messaging.next_turn.take() };
        // An incognito chat's rooms are never written down.
        if self.is_incognito(&chat) {
            self.rooms.set_ephemeral(&chat);
        }
        let model_text = match (&run, &from_phone) {
            (Some(r), _) => format!("{}\n\n{model_text}", r.note),
            (None, Some(f)) => format!("{}\n\n{model_text}", self.phone_note(f)),
            (None, None) => model_text,
        };
        let plugin_agents = composed.as_ref().map(|c| c.agents.clone()).unwrap_or_default();
        let plugin_guidance = composed.as_ref().map(|c| c.tool_prompts.clone()).unwrap_or_default();
        // `delegate` is offered while a plugin that names it (bundled `subagents`) is on.
        let delegate_on = composed.as_ref().is_none_or(|c| !c.turn_tools_off.contains(delegate::TOOL));
        let bench_on = composed.as_ref().is_some_and(|c| c.turn_tools_on.contains(bench::TOOL));
        let delegation = workspace_dir
            .as_deref()
            .filter(|_| eff.subagents.value && delegate_on)
            .and_then(|ws| self.delegation_env(&settings, &llm, &plan, ws, &plugin_agents, plugin_guidance))
            .map(Arc::new);
        // Load plugins (Settings → Chats, or the model's own): what goes up front, and the
        // list of what waits.
        let (plugin_lines, on_demand) = match &composed {
            Some(c) => self.loading_applied(c, &settings),
            None => (String::new(), lazy::Catalog::default()),
        };
        let chat_prompt = ChatPrompt {
            plugin_sections: composed.as_ref().map(|c| c.sections.clone()).unwrap_or_default(),
            plugin_lines,
            delegation: delegation.as_ref().map(|env| delegate::prompt_section(&env.agents, &env.offered())),
            hooks: composed.as_ref().map_or_else(|| self.default_hooks.clone(), |c| hooks::Hooks::new(c.hooks.clone())),
            compaction: composed.as_ref().is_none_or(|c| c.hooks.iter().any(|b| b.id == compact::HOOK)),
            on_demand,
        };
        self.chat_prompts.insert(chat.clone(), chat_prompt.clone());
        let compaction = self.compact_options(eff);
        let policy = run.as_ref().map_or_else(|| self.policy_for(eff), |r| r.policy);
        let trust_ask = composed.as_ref().and_then(|c| self.trust_question(c, &policy));
        let mut env_plan = settings.env.clone();
        if let Some(c) = &composed {
            env_plan.providers = Some(c.env_providers.clone());
        }
        let (mut turn_tools, owners) = match composed {
            Some(c) => (c.tools, c.owners),
            None => (self.tools.clone(), BTreeMap::new()),
        };
        let mut extra: Vec<Arc<dyn byob_tools::Tool>> =
            delegation.iter().map(|env| Arc::new(delegate::DelegateTool { env: Arc::clone(env) }) as Arc<dyn byob_tools::Tool>).collect();
        // `bench` measures the chat's own endpoint (an agent CLI isn't a server to measure).
        let bench_on = bench_on && byob_types::cli_agent(&settings.inference.base_url).is_none();
        if bench_on {
            let info = self.endpoints.info_with(&settings.inference, eff.tool_mode.value);
            let endpoint = bench::Endpoint { slots: info.slots, context: info.context_tokens, server: info.server, model: settings.inference.model.clone() };
            extra.push(Arc::new(bench::BenchTool { llm: llm.clone(), endpoint }));
        }
        let routine = run.map(|r| {
            extra.extend(r.tools);
            r.routine
        });
        // `/bench`: the call runs without the model.
        let scripted = bench::command(&text).filter(|_| bench_on).map(|args| byob_llm::ToolCall {
            id: "call_bench".into(),
            name: bench::TOOL.into(),
            arguments: args.to_string(),
        });
        let rooms_prompt = self.rooms.prompt(&chat);
        // On-demand plugins: what the chat loaded before, then what this message calls for
        // (its words, its files; a chat in a room has the room tools).
        let lazy = (!chat_prompt.on_demand.is_empty()).then(|| {
            let catalog = chat_prompt.on_demand.clone();
            let mut ids = self.live.get(&chat).map(|l| catalog.loaded_from(&l.entries, |e| l.sent.get(&e.id).and_then(|s| s.text.clone()))).unwrap_or_default();
            for id in catalog.triggered(&model_text, &attached) {
                catalog.add(&mut ids, &id);
            }
            if let Some(id) = catalog.owner(room_tools::POST).filter(|_| !rooms_prompt.is_empty()).map(str::to_owned) {
                catalog.add(&mut ids, &id);
            }
            lazy::Loaded::new(catalog, ids)
        });
        if let Some(l) = &lazy {
            extra.push(Arc::new(lazy::LoadTools(Arc::clone(l))));
        }
        for t in &extra {
            turn_tools.register(Arc::clone(t));
        }
        let tool_set = turn::ToolSet::new(turn_tools);
        let (mut history, ids, prior, workspace, first, inputs) = {
            let types = self.artifact_types.clone();
            let base = self.system_prompt.clone();
            let live = self.live(&chat)?;
            let mut inputs = workspaces::prompt_inputs(&base, &chat, eff, live, &chat_prompt, &types, rooms_prompt);
            if let Some(l) = &lazy {
                inputs.loaded = l.catalog.instructions(&l.ids());
            }
            let system_prompt = chat_prompt.hooks.native_prompt(&inputs);
            let (history, ids) = compact::history(&live.entries, latest(live), &live.sent, Some(&model_text), &system_prompt);
            let prior = live.entries.last().map_or(0, |e| e.id);
            (history, ids, prior, Arc::clone(&live.workspace), live.entries.is_empty(), inputs)
        };
        // The new message as the model gets it. What of that its entry doesn't hold (the text,
        // where it isn't the one typed; tables' previews) is kept with it, so later requests
        // send it the same.
        // Which images are shown is worked out over the whole history with the new message,
        // so that later turns, rebuilding it, show the same.
        let shown = match self.live.get(&chat) {
            Some(live) => {
                attachments::plan_images(&ids, &live.entries, &attached, &workspace, &mut self.model_files, plan.image_quality, turn::MAX_LIVE_IMAGES)
            }
            None => attachments::ImagePlan::default(),
        };
        let mut previews = BTreeMap::new();
        if let Some(last) = history.last_mut().filter(|_| !attached.is_empty()) {
            *last = attachments::user_message(&workspace, &model_text, &attached, &mut previews, &mut self.model_files, plan.image_quality, shown.new);
        }
        let sent = attachments::Sent { text: (model_text != text).then(|| model_text.clone()), previews };
        // What the chat last told the model of its state (before this message is added).
        let told = self.live.get(&chat).map(|l| context::last_told(&l.entries, latest(l).map_or(0, |(t, _)| t), &l.sent)).unwrap_or_default();
        let added = self.add_message(&chat, NewMessage::user(text.clone()), attached.clone(), sent).and_then(|user| {
            self.add_message(&chat, NewMessage::assistant_streaming(None), Vec::new(), attachments::Sent::default()).map(|reply| (user, reply))
        });
        let (user, reply) = added.map_err(|e| format!("couldn't save the message: {e}"))?;
        // Earlier messages' attachments go along again as first sent (images included, read
        // from the saved files), so the request matches the one before it.
        if let Some(live) = self.live.get(&chat) {
            attachments::resend(&mut history, &ids, &live.entries, &live.sent, &workspace, &mut self.model_files, plan.image_quality, &shown);
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let steer = Arc::new(AtomicBool::new(false));
        // Not for an incognito chat: naming it would send its words to the utility model.
        let title_from = (first && self.auto_title && self.provisional.contains_key(&chat) && !self.is_incognito(&chat)).then(|| text.clone());
        self.turns.insert(
            reply,
            Running {
                chat: chat.clone(),
                cancel: Arc::clone(&cancel),
                unsaved: Default::default(),
                saved_at: Instant::now(),
                steps: BTreeMap::new(),
                title_from,
                children: BTreeMap::new(),
                policy,
                llm: llm.clone(),
                tools: Arc::clone(&tool_set),
                owners,
                turn_tools: extra,
                routine,
                phone: from_phone,
                steer: Arc::clone(&steer),
            },
        );
        self.chat_changed(&chat);
        self.viewer_states(&chat);
        self.emit(&chat, "turn_started", serde_json::json!({"entry": reply}));
        let slot = self.leases.for_chat(&plan, llm.config(), &chat);
        let utility = compaction.auto.then(|| self.utility_role(llm.config())).flatten();
        let setup = turn::Setup {
            llm,
            history,
            entry: reply,
            cancel,
            inbox: self.inbox.clone(),
            tools: tool_set,
            trust_ask,
            workspace,
            chat: chat.clone(),
            step_ids: Arc::clone(&self.step_ids),
            compact: compaction.auto.then(|| turn::AutoCompact { at: compaction.threshold(&plan), keep_turns: compaction.keep_turns, utility }),
            plan,
            ids,
            prior,
            child: None,
            parent_cancel: None,
            max_calls: limits::call_limit(eff.max_tool_calls.value),
            env: Arc::new(env_plan),
            hooks: chat_prompt.hooks.clone(),
            prompt: Some(inputs),
            vision: self.vision_role(),
            slot,
            scripted,
            steer: Some(steer),
            review_parent: None,
            review_denied: None,
            lazy,
            context: Some(turn::TurnContext { told, user }),
        };
        if let Err(e) = turn::spawn(setup) {
            self.handle_turn(turn::TurnEvent::Finished { id: reply, error: Some(format!("could not start turn: {e}")), stats: None });
        }
        Ok(reply)
    }

    fn handle_turn(&mut self, event: turn::TurnEvent) {
        match event {
            turn::TurnEvent::Delta { id, content, reasoning } => {
                let Some(run) = self.turns.get_mut(&id) else { return };
                run.unsaved.0.push_str(&content);
                run.unsaved.1.push_str(&reasoning);
                let chat = run.chat.clone();
                if let Some(entry) = self.reply_mut(id) {
                    entry.append(&content, &reasoning);
                }
                self.send_viewers(&chat, ServerMsg::EntryDelta { id, content, reasoning });
            }
            turn::TurnEvent::Step { id, step } => {
                // A pending card keeps its Waiting status until answered.
                if !self.pending.contains_key(&step.id) {
                    self.update_step(id, step);
                }
            }
            turn::TurnEvent::Gate { id, step, reply, reviewable } => self.gate(id, step, reply, None, reviewable),
            turn::TurnEvent::Spent { id, prompt, completion } => {
                let Some(chat) = self.turns.get(&id).map(|t| t.chat.clone()) else { return };
                if let Some(live) = self.live.get_mut(&chat) {
                    live.tally.helper_call(prompt, completion);
                }
                self.send_usage(&chat);
            }
            turn::TurnEvent::Undo { id, ops, complete } => self.add_undo(id, ops, complete),
            turn::TurnEvent::Finished { id, error, stats } => self.finish_turn(id, error, stats),
            turn::TurnEvent::Usage { id, prompt, completion, context, estimated } => {
                let Some(chat) = self.turns.get(&id).map(|t| t.chat.clone()) else { return };
                if let Some(live) = self.live.get_mut(&chat) {
                    live.tally.call(prompt, completion);
                    live.tally.context = Some((context, estimated));
                }
                self.send_usage(&chat);
            }
            turn::TurnEvent::Retract { id, content, reasoning } => self.retract(id, content, reasoning),
            turn::TurnEvent::Context { id, user, note } => self.keep_context_note(id, user, &note),
            turn::TurnEvent::Steer { id, reply } => {
                let steered = self.deliver_steering(id);
                let _ = reply.send(steered);
            }
            turn::TurnEvent::Compacting { id, on } => {
                let Some(chat) = self.turns.get(&id).map(|t| t.chat.clone()) else { return };
                if let Some(live) = self.live.get_mut(&chat) {
                    live.tally.compacting = on;
                }
                self.send_usage(&chat);
            }
            turn::TurnEvent::Compacted { id, made } => {
                let Some(chat) = self.turns.get(&id).map(|t| t.chat.clone()) else { return };
                let new = byob_store::NewCompaction {
                    through: chats::message_id(made.through),
                    summary: made.summary,
                    tokens_before: made.tokens_before,
                    tokens_after: made.tokens_after,
                    prompt_tokens: made.prompt_tokens,
                    completion_tokens: made.completion_tokens,
                    focus: None,
                    manual: false,
                };
                self.record_compaction(&chat, &new);
            }
            turn::TurnEvent::Notice { id, text } => {
                let Some(chat) = self.turns.get(&id).map(|t| t.chat.clone()) else { return };
                self.send_viewers(&chat, ServerMsg::Notice { level: NoticeLevel::Info, text });
            }
        }
    }

    // ---- compaction and usage -----------------------------------------------------------

    /// Store a compaction, make it the base of later requests, tell the chat's viewers.
    fn record_compaction(&mut self, chat: &str, new: &byob_store::NewCompaction) {
        let stored = match self.store.add_compaction(chat, new) {
            Ok(c) => c,
            Err(e) => {
                // Not fatal: this turn still goes on from the summary; later ones use the full history.
                log::error!("saving a compaction of {chat}: {e}");
                return;
            }
        };
        let msg = ServerMsg::Compacted(chats::compaction(&stored));
        if let Some(live) = self.live.get_mut(chat) {
            live.tally.compactions = live.tally.compactions.saturating_add(1);
            live.tally.context = Some((new.tokens_after, true));
            live.compactions.push(stored);
        }
        self.send_viewers(chat, msg);
        self.send_usage(chat);
    }

    /// `ClientMsg::Compact` / `/compact [focus]`: summarize the chat in view now, on a
    /// background thread. The chat counts as busy until it is done.
    fn compact_chat(&mut self, client: ClientId, focus: Option<String>) {
        let Some(chat) = self.client_chat(client) else {
            self.send_to(client, ServerMsg::Notice { level: NoticeLevel::Info, text: "Nothing to compact yet.".into() });
            return;
        };
        if let Err((level, text)) = self.compact_chat_in(&chat, focus) {
            self.send_to(client, ServerMsg::Notice { level, text });
        }
    }

    /// Start summarizing `chat` (see [`Self::compact_chat`]), or say why not.
    pub(crate) fn compact_chat_in(&mut self, chat: &str, focus: Option<String>) -> Result<(), (NoticeLevel, String)> {
        let chat = chat.to_owned();
        let error = |text: String| Err((NoticeLevel::Error, text));
        if self.chat_busy(&chat) {
            return error("a reply is still running in this chat; stop it first".into());
        }
        let settings = self.chat_settings(Some(&chat), None);
        let llm = match self.llm_for(&settings.inference) {
            Ok(llm) => llm,
            Err(e) => return error(format!("inference URL is invalid: {e}")),
        };
        let plan = self.endpoints.plan_with(&settings.inference, settings.effective.tool_mode.value);
        let utility = self.utility_role(&settings.inference);
        let specs = turn::specs(&self.tools);
        let types = self.artifact_types.clone();
        let chat_prompt = self.chat_prompt(&chat);
        let base = self.system_prompt.clone();
        let rooms_prompt = self.rooms.prompt(&chat);
        let (prompt, through) = match self.live(&chat) {
            Ok(live) => (
                chat_prompt.hooks.native_prompt(&workspaces::prompt_inputs(&base, &chat, &settings.effective, live, &chat_prompt, &types, rooms_prompt)),
                live.entries.last().map_or(0, |e| e.id),
            ),
            Err(e) => return error(e),
        };
        let messages = self.sent_history(&chat, &prompt, settings.effective.image_quality.value).unwrap_or_default();
        let start = compact::content_start(&messages);
        let fresh = messages.iter().skip(start).filter(|m| m.content.as_deref() != Some(compact::SUMMARY_ACK)).count();
        let has_summary = messages.get(start).is_some_and(|m| m.content.as_deref().is_some_and(|c| c.starts_with(compact::SUMMARY_HEADER)));
        if fresh <= usize::from(has_summary) {
            return Err((NoticeLevel::Info, "Nothing new to compact.".into()));
        }
        let tokens_before = plan.raw_tokens(&messages, &specs);
        let cancel = Arc::new(AtomicBool::new(false));
        let (flag, inbox) = (Arc::clone(&cancel), self.inbox.clone());
        let (c, f) = (chat.clone(), focus.clone());
        let spawned = thread::Builder::new().name("byob-compact".into()).spawn(move || {
            let started = Instant::now();
            let covered = messages.get(start..).unwrap_or_default();
            let session = plan.sam.then_some(c.as_str());
            let result = catch_unwind(AssertUnwindSafe(|| compact::summarize_via(utility.as_ref(), &llm, covered, f.as_deref(), &plan, session, &flag)))
                .unwrap_or_else(|_| Err(compact::Failure::Error("internal error while summarizing".into())))
                .map(|summary| {
                    let mut after: Vec<byob_llm::ChatMessage> = messages.get(..start).unwrap_or_default().to_vec();
                    after.extend(compact::summary_messages(&summary.text));
                    let tokens = plan.raw_tokens(&after, &specs);
                    (summary, tokens)
                });
            let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            let _ = inbox.send(Input::Compacted(Box::new(ManualDone { chat: c, through, focus: f, tokens_before, elapsed_ms, result })));
        });
        if let Err(e) = spawned {
            return error(format!("could not start the compaction: {e}"));
        }
        self.compacting.insert(chat.clone(), cancel);
        if let Some(live) = self.live.get_mut(&chat) {
            live.tally.compacting = true;
        }
        self.chat_changed(&chat);
        self.viewer_states(&chat);
        self.send_usage(&chat);
        Ok(())
    }

    fn manual_compacted(&mut self, done: ManualDone) {
        let ManualDone { chat, through, focus, tokens_before, elapsed_ms, result } = done;
        let mut pause = None;
        self.compacting.remove(&chat);
        if let Some(live) = self.live.get_mut(&chat) {
            live.tally.compacting = false;
            live.tally.elapsed_ms = live.tally.elapsed_ms.saturating_add(elapsed_ms);
        }
        match result {
            Ok((summary, tokens_after)) => {
                let (prompt, completion) = summary.usage.map_or((0, 0), |u| (u.prompt_tokens, u.completion_tokens));
                if let Some(live) = self.live.get_mut(&chat) {
                    live.tally.call(prompt, completion);
                }
                if tokens_after >= tokens_before {
                    let text = "The summary came out longer than the conversation it would replace, so nothing changed.".to_owned();
                    self.send_viewers(&chat, ServerMsg::Notice { level: NoticeLevel::Info, text });
                    self.chat_changed(&chat);
                    self.viewer_states(&chat);
                    self.send_usage(&chat);
                    self.queue_turn_ended(&chat, None);
                    self.gc();
                    return;
                }
                let new = byob_store::NewCompaction {
                    through: chats::message_id(through),
                    summary: summary.text,
                    tokens_before: u64::try_from(tokens_before).unwrap_or(u64::MAX),
                    tokens_after: u64::try_from(tokens_after).unwrap_or(u64::MAX),
                    prompt_tokens: prompt,
                    completion_tokens: completion,
                    focus,
                    manual: true,
                };
                self.record_compaction(&chat, &new);
            }
            Err(failure) => {
                let (level, text, why) = match failure {
                    compact::Failure::Stopped => (NoticeLevel::Info, "Compaction stopped.".to_owned(), byob_protocol::QueuePause::Stopped),
                    compact::Failure::Error(e) => (NoticeLevel::Error, format!("couldn't compact the conversation: {e}"), byob_protocol::QueuePause::Failed),
                };
                self.send_viewers(&chat, ServerMsg::Notice { level, text });
                pause = Some(why);
            }
        }
        self.chat_changed(&chat);
        self.viewer_states(&chat);
        self.send_usage(&chat);
        self.queue_turn_ended(&chat, pause);
        self.gc();
    }

    /// Keep the note of the chat's state turn `entry` put before user message `user`, so
    /// later requests send that message as this one did (see [`context`]).
    fn keep_context_note(&mut self, entry: u64, user: u64, note: &str) {
        let Some(chat) = self.turns.get(&entry).map(|r| r.chat.clone()) else { return };
        let Some(live) = self.live.get_mut(&chat) else { return };
        let Some(e) = live.entries.iter().find(|e| e.id == user) else { return };
        let sent = live.sent.entry(user).or_default();
        let text = context::with_note(note, sent.text.as_deref().unwrap_or(&e.content));
        sent.text = Some(text.clone());
        if let Err(e) = self.store.set_model_content(chats::message_id(user), Some(&text)) {
            log::warn!("couldn't keep the context note of message {user}: {e}");
        }
    }

    /// `chat`'s history as the next request sends it (no new message): [`compact::history`]
    /// with earlier messages made again as first sent, their attachments' images included
    /// ([`attachments::resend`]). `None` if the chat isn't loaded.
    fn sent_history(&mut self, chat: &str, prompt: &str, quality: u8) -> Option<Vec<byob_llm::ChatMessage>> {
        let live = self.live.get(chat)?;
        let (mut messages, ids) = compact::history(&live.entries, latest(live), &live.sent, None, prompt);
        let shown = attachments::plan_images(&ids, &live.entries, &[], &live.workspace, &mut self.model_files, quality, turn::MAX_LIVE_IMAGES);
        attachments::resend(&mut messages, &ids, &live.entries, &live.sent, &live.workspace, &mut self.model_files, quality, &shown);
        Some(messages)
    }

    /// The header meter of `chat`, if it is loaded.
    fn usage(&mut self, chat: &str) -> Option<byob_protocol::ChatUsage> {
        let settings = self.chat_settings(Some(chat), None);
        let plan = self.endpoints.plan_with(&settings.inference, settings.effective.tool_mode.value);
        let compaction = self.compact_options(&settings.effective);
        let chat_prompt = self.chat_prompt(chat);
        let compaction = CompactOptions { auto: compaction.auto && chat_prompt.compaction, ..compaction };
        let known = self.live.get(chat)?.tally.context;
        let (context_used, estimated) = match known {
            Some(known) => known,
            None => {
                // What the next request would send, earlier attachments' images included.
                let live = self.live.get(chat)?;
                let prompt = chat_prompt.hooks.native_prompt(&workspaces::prompt_inputs(
                    &self.system_prompt,
                    chat,
                    &settings.effective,
                    live,
                    &chat_prompt,
                    &self.artifact_types,
                    self.rooms.prompt(chat),
                ));
                let live = self.live.get(chat)?;
                // On-demand plugins' tools count once loaded.
                let loaded = chat_prompt.on_demand.loaded_from(&live.entries, |e| live.sent.get(&e.id).and_then(|s| s.text.clone()));
                let specs = chat_prompt.on_demand.specs(turn::specs(&self.tools), &loaded);
                let messages = self.sent_history(chat, &prompt, settings.effective.image_quality.value)?;
                (u64::try_from(plan.raw_tokens(&messages, &specs)).unwrap_or(u64::MAX), true)
            }
        };
        let live = self.live.get(chat)?;
        let t = &live.tally;
        let n = |v: usize| u64::try_from(v).unwrap_or(u64::MAX);
        Some(byob_protocol::ChatUsage {
            chat: chat.to_owned(),
            context_used,
            estimated,
            context_window: n(plan.context),
            compact_at: if compaction.auto { n(compaction.threshold(&plan)) } else { 0 },
            last_prompt_tokens: t.last_prompt,
            last_completion_tokens: t.last_completion,
            prompt_tokens: t.prompt_tokens,
            completion_tokens: t.completion_tokens,
            model_calls: t.model_calls,
            compactions: t.compactions,
            elapsed_ms: t.elapsed_ms,
            compacting: t.compacting,
            agent_prompt_tokens: t.agent_prompt,
            agent_completion_tokens: t.agent_completion,
            agent_calls: t.agent_calls,
        })
    }

    fn send_usage(&mut self, chat: &str) {
        if let Some(u) = self.usage(chat) {
            self.send_viewers(chat, ServerMsg::Usage(u));
        }
    }

    fn finish_turn(&mut self, id: u64, error: Option<String>, stats: Option<byob_protocol::TurnStats>) {
        self.deny_pending(|p, _| p.entry == id, "stopped");
        // A routine's run its time limit stopped ends with its own error, not the user's stop
        // (the model reads it so in later turns, see `compact::history`).
        let error = match self.turns.get(&id) {
            Some(t) if t.routine.is_some() && self.routines.ran_too_long(&t.chat) => Some(routines::RAN_TOO_LONG.to_owned()),
            _ => error,
        };
        // Nothing may stay "running" or "waiting" in a finished entry, subagents' steps included.
        let steps: Vec<Step> = self.reply_mut(id).map(|e| e.steps.clone()).unwrap_or_default();
        for parent in &steps {
            for mut step in parent.delegation.iter().flat_map(|d| d.steps.iter()).filter(|s| !s.status.finished()).cloned() {
                step.status = StepStatus::Failed;
                "interrupted".clone_into(&mut step.detail);
                self.update_child_step(id, parent.id, step);
            }
        }
        for mut step in steps.into_iter().filter(|s| !s.status.finished() || s.delegation.as_ref().is_some_and(|d| !d.state.finished())) {
            if !step.status.finished() {
                step.status = StepStatus::Failed;
                "interrupted".clone_into(&mut step.detail);
            }
            if let Some(d) = step.delegation.as_deref_mut().filter(|d| !d.state.finished()) {
                d.state = DelegationState::Stopped;
                d.error.get_or_insert_with(|| "interrupted".to_owned());
            }
            self.update_step(id, step);
        }
        self.flush(id);
        if let Err(e) = self.store.finish_message(chats::message_id(id), error.as_deref(), stats.as_ref().map(chats::to_stats).as_ref()) {
            log::error!("saving the finished reply: {e}");
        }
        let content = self.reply_mut(id).map(|entry| {
            entry.done = true;
            entry.error.clone_from(&error);
            entry.stats = stats;
            entry.content.clone()
        });
        let Some(run) = self.turns.remove(&id) else { return };
        if let Some(live) = self.live.get_mut(&run.chat) {
            live.tally.compacting = false;
            live.tally.elapsed_ms = live.tally.elapsed_ms.saturating_add(stats.map_or(0, |s| s.elapsed_ms));
        }
        self.send_viewers(&run.chat, ServerMsg::EntryFinished { id, error: error.clone(), stats });
        self.emit(&run.chat, "turn_finished", serde_json::json!({"entry": id, "error": error, "stopped": run.cancel.load(Ordering::Relaxed)}));
        self.chat_changed(&run.chat);
        self.viewer_states(&run.chat);
        self.send_usage(&run.chat);
        self.turn_outcome(run.llm.config(), error.as_deref());
        // A changed link shows in the header of everyone looking at the chat.
        self.viewer_states(&run.chat);
        if let (Some(user), Some(reply), None) = (run.title_from, content, &error) {
            let utility = self.utility_role(run.llm.config()).map(|h| h.llm);
            let sam = self.endpoints.plan(run.llm.config()).sam;
            chats::spawn_titler(utility, run.llm.clone(), run.chat.clone(), user, reply, self.inbox.clone(), sam);
        }
        // On to the next queued message, unless the turn was stopped or failed.
        let pause = if run.cancel.load(Ordering::Relaxed) {
            Some(byob_protocol::QueuePause::Stopped)
        } else {
            error.as_ref().map(|_| byob_protocol::QueuePause::Failed)
        };
        self.queue_turn_ended(&run.chat, pause);
        if let Some(from) = &run.phone {
            let routine = self.store.chat(&run.chat).ok().flatten().and_then(|c| c.origin);
            let answer = self.live.get(&run.chat).and_then(|l| l.entries.iter().rev().find(|e| e.id == id)).map(|e| e.content.clone());
            self.phone_turn_finished(from, &run.chat, routine.as_deref(), answer.as_deref(), error.as_deref(), run.cancel.load(Ordering::Relaxed));
        }
        if let Some(routine) = &run.routine {
            let tokens = stats.map_or(0, |s| s.prompt_tokens.saturating_add(s.completion_tokens));
            self.routine_turn_finished(&run.chat, routine, error.as_deref(), run.cancel.load(Ordering::Relaxed), tokens);
        }
        self.gc();
    }

    /// Cut reply `id` back to its first `content` bytes of text and `reasoning` bytes of
    /// reasoning (what a broken request streamed before it was tried again), saved and shown.
    fn retract(&mut self, id: u64, content: usize, reasoning: usize) {
        self.flush(id);
        let Some(chat) = self.turns.get(&id).map(|t| t.chat.clone()) else { return };
        let Some(entry) = self.reply_mut(id) else { return };
        let cut = |s: &mut String, n: usize| {
            let n = limits::prefix(s, n).len();
            s.truncate(n);
        };
        cut(&mut entry.content, content);
        cut(&mut entry.reasoning, reasoning);
        let (text, thought) = (entry.content.clone(), entry.reasoning.clone());
        if let Err(e) = self.store.update_message(chats::message_id(id), &text, &thought, false) {
            log::error!("saving a reply taken back to before a broken request: {e}");
        }
        // There's no message for part of an entry: the transcript again.
        if let Some(entries) = self.live.get(&chat).map(|l| l.entries.clone()) {
            self.send_viewers(&chat, ServerMsg::Transcript { entries });
        }
    }

    /// Write batched stream text of turns that haven't saved for [`FLUSH_EVERY`].
    fn flush_due(&mut self) {
        let due: Vec<u64> = self.turns.iter().filter(|(_, t)| t.saved_at.elapsed() >= FLUSH_EVERY).map(|(id, _)| *id).collect();
        for id in due {
            self.flush(id);
        }
    }

    fn flush(&mut self, entry: u64) {
        let Some(run) = self.turns.get_mut(&entry) else { return };
        run.saved_at = Instant::now();
        let chat = run.chat.clone();
        for child in run.children.values_mut() {
            let (content, reasoning) = std::mem::take(&mut child.unsaved);
            if let Some(id) = child.run.as_deref().filter(|_| !content.is_empty() || !reasoning.is_empty())
                && let Err(e) = self.store.append_agent_text(&chat, id, &content, &reasoning)
            {
                log::error!("saving a subagent's streamed text: {e}");
            }
        }
        if run.unsaved.0.is_empty() && run.unsaved.1.is_empty() {
            return;
        }
        let (content, reasoning) = std::mem::take(&mut run.unsaved);
        if let Err(e) = self.store.append_message_text(chats::message_id(entry), &content, &reasoning) {
            log::error!("saving streamed text: {e}");
        }
    }

    // ---- delivery ---------------------------------------------------------------------

    fn notice(&mut self, id: ClientId, text: String) {
        self.send_to(id, ServerMsg::Notice { level: NoticeLevel::Error, text });
    }

    fn send_to(&mut self, id: ClientId, msg: ServerMsg) {
        let gone = self.clients.get(&id).is_some_and(|c| deliver(c, msg).is_err());
        if gone {
            self.clients.remove(&id);
        }
    }

    // ---- the plugin channel -------------------------------------------------------------

    /// Client `id` sent plugin `plugin` a message: hand it to the plugin's handler.
    fn plugin_message(&mut self, id: ClientId, plugin: &str, msg: serde_json::Value) {
        let Some(handler) = self.channels.get(plugin) else {
            // not a native one: the plugin's backend, if it has one
            if let Err(e) = self.backend_message(id, plugin, msg) {
                self.notice(id, e);
            }
            return;
        };
        for out in handler.handle(id, msg) {
            match out {
                PluginOut::Reply(msg) => self.send_plugin(Some(id), plugin, msg),
                PluginOut::Broadcast(msg) => self.send_plugin(None, plugin, msg),
            }
        }
    }

    /// Send a plugin message to client `to` (`None`: every attached client) if it takes them.
    pub(crate) fn send_plugin(&mut self, to: Option<ClientId>, plugin: &str, msg: serde_json::Value) {
        if let Err(e) = byob_protocol::version::check_plugin_msg(plugin, &msg) {
            log::warn!("plugin {plugin}: not sent: {e}");
            return;
        }
        let msg = ServerMsg::Plugin { plugin: plugin.to_owned(), msg };
        let takes = |c: &Client| c.attached && c.caps.iter().any(|c| c == byob_protocol::version::CAP_PLUGIN_CHANNEL);
        let ids: Vec<ClientId> = self.clients.iter().filter(|(i, c)| to.is_none_or(|t| t == **i) && takes(c)).map(|(i, _)| *i).collect();
        for i in ids {
            self.send_to(i, msg.clone());
        }
    }

    fn broadcast(&mut self, msg: ServerMsg) {
        self.clients.retain(|_, c| !c.attached || deliver(c, msg.clone()).is_ok());
    }

    /// Send to the clients looking at `chat`.
    fn send_viewers(&mut self, chat: &str, msg: ServerMsg) {
        self.clients.retain(|_, c| c.chat.as_deref() != Some(chat) || deliver(c, msg.clone()).is_ok());
    }

    fn viewer_states(&mut self, chat: &str) {
        let state = self.state(Some(chat));
        self.send_viewers(chat, ServerMsg::State(state));
    }
}

/// The compaction the next request builds on: (last entry covered, summary).
fn latest(live: &Live) -> Option<(u64, &str)> {
    live.compactions.last().map(|c| (chats::entry_id(c.through), c.summary.as_str()))
}

fn deliver(client: &Client, msg: ServerMsg) -> Result<(), ()> {
    client.tx.send(msg).map_err(|_| ())?;
    (client.wake)();
    Ok(())
}

/// Run `work` on its own named thread, off the engine thread; a panic there is logged.
pub(crate) fn spawn_worker(name: &str, work: impl FnOnce() + Send + 'static) {
    let label = name.to_owned();
    let spawned = thread::Builder::new().name(name.into()).spawn(move || {
        if catch_unwind(AssertUnwindSafe(work)).is_err() {
            log::error!("{label} crashed");
        }
    });
    if let Err(e) = spawned {
        log::error!("could not start {name}: {e}");
    }
}
