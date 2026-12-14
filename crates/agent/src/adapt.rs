//! Adapting turns to the inference endpoint.
//!
//! The engine probes each endpoint ([`byob_llm::Client::probe`]) on a background thread,
//! caches what it found per URL + model, and turns that into a [`Plan`] for every turn:
//! native or prompt-based tool calling, a token budget for the history, and whether image
//! parts may be sent. A turn that finds out the server rejects native tools reports it back
//! ([`Event::ToolsRejected`]) so later turns go straight to prompt mode; one that finds out
//! it rejects images does too ([`Event::ImagesRejected`]), so later turns send none.

use std::collections::{BTreeMap, BTreeSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::Sender;
use std::thread;

use byob_llm::{Capabilities, ChatMessage, LlmError, ServerKind, ToolSpec, ToolSupport, budget, toolprompt};
use byob_protocol::{EndpointInfo, ToolsMode};
use byob_types::InferenceConfig;

use crate::Input;

/// Replaces image parts for endpoints that say they cannot see.
const NO_VISION_NOTE: &str = "[an image was attached here, but this model cannot see images]";

/// Context assumed for an Anthropic endpoint the probe hasn't measured: the smallest window
/// of the current Claude models.
const ANTHROPIC_CONTEXT_TOKENS: usize = 200_000;

/// How turns call tools: follow the probe (`Auto`), or force one way. Set per level (see
/// `byob_types::config`); `--tool-mode` forces it for a run.
pub use byob_types::config::ToolMode;

/// How `byob` uses `wv-serve v1.5.22+` `p-SAM` engine hooks (`X-Session-Id`,
/// non-blocking `POST /v1/sam/seed` dual-codec seeding, `POST /v1/sam/reset`, and
/// mid-stream `greedy_tool_calls`). Set via `--wv-psam` or `BYOB_WV_PSAM`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum WvPsamMode {
    /// Automatically enable when probing detects `wv-serve` (`>= 1.5.19` for SAM, `>= 1.5.22` for `greedy_tool_calls`).
    #[default]
    Auto,
    /// Force `p-SAM` hooks and `greedy_tool_calls: true` immediately without waiting for probe completion.
    On,
    /// Disable all `p-SAM` hooks (`X-Session-Id`, `/v1/sam/seed`, `/v1/sam/reset`) and send `greedy_tool_calls: false` on `wv-serve` (clean A/B baseline).
    Off,
}

impl WvPsamMode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "on" | "1" | "true" => Some(Self::On),
            "off" | "0" | "false" => Some(Self::Off),
            _ => None,
        }
    }

    pub fn from_env() -> Self {
        std::env::var("BYOB_WV_PSAM").ok().and_then(|v| Self::parse(&v)).unwrap_or_default()
    }
}

/// Endpoint adaptation settings of an engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdaptOptions {
    /// Anything but `Auto` beats every settings level (`--tool-mode`, tests).
    pub tool_mode: ToolMode,
    /// Probe endpoints in the background. Off in this crate's unit tests, whose scripted
    /// fake servers expect an exact sequence of requests.
    pub probe: bool,
    /// `wv-serve` `p-SAM` / mid-stream greedy tool-call policy (`--wv-psam`, `BYOB_WV_PSAM`).
    pub wv_psam: WvPsamMode,
}

impl Default for AdaptOptions {
    fn default() -> Self {
        Self { tool_mode: ToolMode::Auto, probe: !cfg!(test), wv_psam: WvPsamMode::Auto }
    }
}

/// How one turn talks to the model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// Cache key of the endpoint (see [`key`]).
    pub key: String,
    /// Describe tools in the system prompt and parse calls out of the reply text.
    pub prompt_tools: bool,
    /// If the server rejects native `tools`, switch to prompt mode and retry once.
    pub fallback: bool,
    /// Context window to budget against, in tokens.
    pub context: usize,
    /// Tokens kept free for the reply.
    pub reserve: usize,
    pub vision: Option<bool>,
    /// JPEG quality for images going to the model (0: as they are), from the chat's
    /// settings; see [`byob_tools::images::compress_data_url`].
    pub image_quality: u8,
    /// Parallel slots the endpoint reported (llama.cpp `total_slots`, wv-serve `b_max`);
    /// only then do requests name one (see [`crate::slot_leases`]).
    pub slots: Option<u64>,
    /// Session-scoped SAM hooks are supported (`wv-serve >= 1.5.19`).
    pub sam: bool,
    /// Per-request `"greedy_tool_calls"` override for `wv-serve >= 1.5.22` (`None` on non-`wv-serve`).
    pub greedy_tool_calls: Option<bool>,
}

impl Plan {
    /// The messages for one model request: images dropped if the endpoint can't see, the
    /// tool prompt added in prompt mode, and the whole thing fitted to the context.
    pub fn request(&self, messages: &[ChatMessage], specs: &[ToolSpec]) -> Vec<ChatMessage> {
        let strip = self.vision == Some(false) && messages.iter().any(|m| !m.images.is_empty());
        let prompt = if self.prompt_tools { toolprompt::tool_prompt(specs) } else { String::new() };
        // Native tool definitions take room in the prompt too.
        let reserve = self.reserve.saturating_add(if self.prompt_tools { 0 } else { budget::estimate_tools_tokens(specs) });
        if !strip && prompt.is_empty() {
            return budget::fit_history(messages, self.context, reserve);
        }
        let mut msgs: Vec<ChatMessage> = messages.iter().map(|m| if strip { m.without_images(NO_VISION_NOTE) } else { m.clone() }).collect();
        if !prompt.is_empty() {
            match msgs.first_mut().filter(|m| m.role == "system") {
                Some(sys) => {
                    let mut text = sys.content.take().unwrap_or_default();
                    text.push_str("\n\n");
                    text.push_str(&prompt);
                    sys.content = Some(text);
                }
                None => msgs.insert(0, ChatMessage::system(prompt)),
            }
        }
        budget::fit_history(&msgs, self.context, reserve)
    }

    /// Estimated tokens of a request for `messages` before any fitting: the messages plus
    /// the tool definitions (native) or the tool prompt (prompt mode).
    pub fn raw_tokens(&self, messages: &[ChatMessage], specs: &[ToolSpec]) -> usize {
        let tools = match (self.prompt_tools, specs.is_empty()) {
            (_, true) => 0,
            (true, false) => budget::estimate_tokens(&toolprompt::tool_prompt(specs)),
            (false, false) => budget::estimate_tools_tokens(specs),
        };
        budget::estimate_history_tokens(messages).saturating_add(tools)
    }
}

/// Did the server refuse the request because of the `tools` field? (llama-server without
/// `--jinja`, servers without a tool parser, templates that can't render tools.)
pub fn rejects_tools(err: &LlmError) -> bool {
    let LlmError::Http { status, message } = err else { return false };
    let m = message.to_ascii_lowercase();
    // "Failed to parse tool call …" is the model's output going wrong, not the server
    // refusing tools: that request is tried again instead.
    *status >= 400 && ["tool", "jinja", "function"].iter().any(|w| m.contains(w)) && !m.contains("parse")
}

/// Did the server refuse the request because it has images the model can't take? (llama-
/// server without a projector: "image input is not supported … mmproj"; vLLM: "… is not a
/// multimodal model"; OpenAI-style: "image_url is only supported by certain models".)
pub fn rejects_images(err: &LlmError) -> bool {
    let LlmError::Http { status, message } = err else { return false };
    let m = message.to_ascii_lowercase();
    (400..600).contains(status) && ["image", "multimodal", "vision", "mmproj"].iter().any(|w| m.contains(w))
}

/// Could the images in a request be why the server refused it, though it didn't say so? A
/// client error that isn't about the key, the URL, the rate or the context window.
pub fn may_be_the_images(err: &LlmError) -> bool {
    let LlmError::Http { status, .. } = err else { return false };
    (400..500).contains(status) && ![401, 402, 403, 404, 405, 408, 429].contains(status) && !overflows_context(err)
}

/// Did the server refuse the request as too long for the model's context window? (llama-
/// server, vLLM, OpenAI, Anthropic, LM Studio wordings.)
pub fn overflows_context(err: &LlmError) -> bool {
    let m = match err {
        LlmError::Http { status, message } if (400..600).contains(status) => message,
        LlmError::Stream(message) => message,
        _ => return false,
    };
    let m = m.to_ascii_lowercase();
    let any = |words: &[&str]| words.iter().any(|w| m.contains(w));
    any(&[
        "exceeds the available context",
        "context_length_exceeded",
        "maximum context length",
        "prompt is too long",
        "context size has been exceeded",
        "context overflow",
        "context the overflows",
    ]) || (any(&["context length", "context window", "context size"]) && any(&["exceed", "greater than", "too long", "too many", "larger than"]))
}

/// Cache key of an endpoint: base URL and model.
pub fn key(config: &InferenceConfig) -> String {
    format!("{} {}", config.base_url.trim().trim_end_matches('/'), config.model.trim())
}

/// Messages from probe threads and turns.
pub enum Event {
    Probed {
        key: String,
        caps: Box<Capabilities>,
    },
    /// A turn's native tool request was rejected; it switched to prompt mode.
    ToolsRejected {
        key: String,
    },
    /// A turn's request with images was rejected; it went again without them.
    ImagesRejected {
        key: String,
    },
}

/// What the engine knows about the endpoints it has used.
#[derive(Default)]
pub struct Endpoints {
    opts: AdaptOptions,
    cache: BTreeMap<String, Capabilities>,
    probing: BTreeSet<String>,
    /// Endpoints whose server rejected native tools during a turn.
    rejected: BTreeSet<String>,
    /// Endpoints whose server rejected images during a turn: later turns send none (earlier
    /// attachments go to the model again on every turn, so each would fail first).
    blind: BTreeSet<String>,
}

impl Endpoints {
    pub fn new(opts: AdaptOptions) -> Self {
        Self { opts, ..Default::default() }
    }

    /// Probe `client`'s endpoint on a background thread unless it is cached or already being
    /// probed. The result arrives in the engine inbox as [`Event::Probed`].
    pub fn probe(&mut self, client: &byob_llm::Client, inbox: &Sender<Input>) {
        let key = key(client.config());
        if !self.opts.probe || self.probing.contains(&key) || self.cache.get(&key).is_some_and(conclusive) {
            return;
        }
        let (client, inbox, k) = (client.clone(), inbox.clone(), key.clone());
        let spawned = thread::Builder::new().name("byob-probe".into()).spawn(move || {
            let caps = catch_unwind(AssertUnwindSafe(|| client.probe()))
                .unwrap_or_else(|_| Capabilities { notes: vec!["the probe crashed".into()], ..Default::default() });
            // The engine may be gone; nothing to do then.
            let _ = inbox.send(Input::Adapt(Event::Probed { key: k, caps: Box::new(caps) }));
        });
        match spawned {
            Ok(_) => {
                self.probing.insert(key);
            }
            Err(e) => log::warn!("could not start the endpoint probe: {e}"),
        }
    }

    /// Record an event. Always worth re-broadcasting the engine state afterwards.
    pub fn handle(&mut self, event: Event) {
        match event {
            Event::Probed { key, caps } => {
                log::info!("endpoint {key}: {:?}, context {:?}, vision {:?}, tools {:?}", caps.server, caps.context_length, caps.vision, caps.tools);
                for note in &caps.notes {
                    log::debug!("probe {key}: {note}");
                }
                self.probing.remove(&key);
                self.cache.insert(key, *caps);
            }
            Event::ToolsRejected { key } => {
                log::warn!("endpoint {key} rejected native tools; using prompt-based tool calling");
                self.rejected.insert(key);
            }
            Event::ImagesRejected { key } => {
                log::warn!("endpoint {key} rejected images; later requests leave them out");
                self.blind.insert(key);
            }
        }
    }

    pub fn plan(&self, config: &InferenceConfig) -> Plan {
        self.plan_with(config, self.opts.tool_mode)
    }

    /// The plan for `config` with tool calling `mode` (a forced mode in the options wins).
    pub fn plan_with(&self, config: &InferenceConfig, mode: ToolMode) -> Plan {
        let key = key(config);
        let caps = self.cache.get(&key);
        let anthropic = config.api_kind() == byob_types::ApiKind::Anthropic;
        let cli = config.api_kind() == byob_types::ApiKind::Cli;
        // Until the probe says, Claude gets the smallest window of its models, not a local
        // server's guess.
        let unknown = if anthropic {
            ANTHROPIC_CONTEXT_TOKENS
        } else if cli {
            usize::try_from(byob_llm::agents::CONTEXT_TOKENS).unwrap_or(budget::DEFAULT_CONTEXT_TOKENS)
        } else {
            budget::DEFAULT_CONTEXT_TOKENS
        };
        let probed = caps.filter(|c| c.context_length.is_some_and(|n| n > 0)).map_or(unknown, Capabilities::effective_context);
        // A profile's own context window beats the probe.
        let context = config.context.filter(|n| *n > 0).and_then(|n| usize::try_from(n).ok()).unwrap_or(probed);
        let reserve = budget::default_reply_reserve(context);
        let mode = if self.opts.tool_mode == ToolMode::Auto { mode } else { self.opts.tool_mode };
        let (prompt_tools, fallback) = match mode {
            // No agent CLI returns tool calls: byob's tools always go through the prompt.
            _ if cli => (true, false),
            ToolMode::Native => (false, false),
            ToolMode::Prompt => (true, false),
            // Claude calls tools natively; a 400 that mentions tools is about the request,
            // not a server without tool support.
            ToolMode::Auto if anthropic => (false, false),
            ToolMode::Auto if self.rejected.contains(&key) => (true, false),
            ToolMode::Auto => match caps.map(|c| c.tools) {
                Some(ToolSupport::InContent | ToolSupport::Unsupported) => (true, false),
                _ => (false, true),
            },
        };
        let vision = if self.blind.contains(&key) { Some(false) } else { caps.and_then(|c| c.vision) };
        let is_wv_serve = caps.is_some_and(|c| c.server == ServerKind::WvServe);
        let (sam, greedy_tool_calls) = match self.opts.wv_psam {
            WvPsamMode::Off => (false, is_wv_serve.then_some(false)),
            WvPsamMode::On => (true, Some(true)),
            WvPsamMode::Auto => {
                let sam = caps.is_some_and(|c| c.sam);
                let gtc = (sam && caps.is_some_and(|c| c.tool_call_greedy)).then_some(true);
                (sam, gtc)
            }
        };
        Plan { key, prompt_tools, fallback, context, reserve, vision, image_quality: 0, slots: caps.and_then(|c| c.slots), sam, greedy_tool_calls }
    }

    /// How many requests the endpoint runs in parallel, if its probe found out.
    pub fn slots(&self, config: &InferenceConfig) -> Option<u64> {
        self.cache.get(&key(config)).and_then(|c| c.slots)
    }

    #[cfg(test)]
    pub fn info(&self, config: &InferenceConfig) -> EndpointInfo {
        self.info_with(config, self.opts.tool_mode)
    }

    /// What the header shows about the endpoint `config`, for a chat whose settings pick
    /// tool calling `mode`.
    pub fn info_with(&self, config: &InferenceConfig, mode: ToolMode) -> EndpointInfo {
        let plan = self.plan_with(config, mode);
        let caps = self.cache.get(&plan.key);
        let tools = if plan.prompt_tools {
            ToolsMode::Prompt
        } else if !plan.fallback || caps.is_some_and(|c| c.tools == ToolSupport::Native) {
            ToolsMode::Native
        } else {
            ToolsMode::Unknown
        };
        EndpointInfo {
            probing: self.probing.contains(&plan.key),
            server: caps.map(|c| server_name(c.server)).unwrap_or_default().into(),
            context_tokens: config.context.filter(|n| *n > 0).map(u64::from).or_else(|| caps.and_then(|c| c.context_length)),
            tools,
            vision: plan.vision,
            slots: plan.slots,
        }
    }
}

/// A probe that learned something is kept; one that found nothing (server down, wrong URL)
/// is retried the next time the settings are applied.
fn conclusive(c: &Capabilities) -> bool {
    !c.models.is_empty() || c.context_length.is_some() || c.tools != ToolSupport::Unknown || c.server != ServerKind::Unknown
}

pub(crate) fn server_name(k: ServerKind) -> &'static str {
    match k {
        ServerKind::LlamaCpp => "llama.cpp",
        ServerKind::Vllm => "vLLM",
        ServerKind::Ollama => "Ollama",
        ServerKind::LmStudio => "LM Studio",
        ServerKind::OpenAi => "OpenAI",
        ServerKind::Anthropic => "Anthropic",
        ServerKind::WvServe => "wv-serve",
        ServerKind::AgentCli => "Agent CLI",
        ServerKind::Unknown => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> InferenceConfig {
        InferenceConfig { base_url: "http://h/v1/".into(), model: "m".into(), api_key: None, api: None, ..Default::default() }
    }

    fn with(tools: ToolSupport, mode: ToolMode) -> Endpoints {
        let mut e = Endpoints::new(AdaptOptions { tool_mode: mode, probe: false, ..Default::default() });
        let caps = Capabilities { tools, context_length: Some(8192), vision: Some(false), ..Default::default() };
        e.handle(Event::Probed { key: key(&config()), caps: Box::new(caps) });
        e
    }

    #[test]
    fn plan_follows_probe_and_overrides() {
        let p = with(ToolSupport::Native, ToolMode::Auto).plan(&config());
        assert!(!p.prompt_tools && p.fallback && !p.sam && p.greedy_tool_calls.is_none());
        assert_eq!(server_name(ServerKind::WvServe), "wv-serve");
        let mut e = Endpoints::new(AdaptOptions { tool_mode: ToolMode::Auto, probe: false, ..Default::default() });
        let caps = Capabilities { server: ServerKind::WvServe, tools: ToolSupport::Native, sam: true, tool_call_greedy: true, ..Default::default() };
        e.handle(Event::Probed { key: key(&config()), caps: Box::new(caps.clone()) });
        assert!(e.plan(&config()).sam);
        assert_eq!(e.plan(&config()).greedy_tool_calls, Some(true));
        assert_eq!(e.info(&config()).server, "wv-serve");
        let mut off = Endpoints::new(AdaptOptions { tool_mode: ToolMode::Auto, probe: false, wv_psam: WvPsamMode::Off });
        off.handle(Event::Probed { key: key(&config()), caps: Box::new(caps) });
        assert!(!off.plan(&config()).sam);
        assert_eq!(off.plan(&config()).greedy_tool_calls, Some(false));
        let forced_on = Endpoints::new(AdaptOptions { tool_mode: ToolMode::Auto, probe: false, wv_psam: WvPsamMode::On });
        assert!(forced_on.plan(&config()).sam);
        assert_eq!(forced_on.plan(&config()).greedy_tool_calls, Some(true));
        assert_eq!((p.context, p.reserve), (8192, 1024));
        assert!(with(ToolSupport::InContent, ToolMode::Auto).plan(&config()).prompt_tools);
        assert!(with(ToolSupport::Unsupported, ToolMode::Auto).plan(&config()).prompt_tools);
        let unknown = with(ToolSupport::Unknown, ToolMode::Auto);
        assert!(!unknown.plan(&config()).prompt_tools && unknown.plan(&config()).fallback);
        assert_eq!(unknown.info(&config()).tools, ToolsMode::Unknown);
        let forced = with(ToolSupport::Unsupported, ToolMode::Native).plan(&config());
        assert!(!forced.prompt_tools && !forced.fallback);
        assert!(with(ToolSupport::Native, ToolMode::Prompt).plan(&config()).prompt_tools);
        // Nothing probed: default budget, native first with fallback.
        let none = Endpoints::default().plan(&config());
        assert_eq!(none.context, budget::DEFAULT_CONTEXT_TOKENS);
        assert!(none.fallback && !none.prompt_tools);
    }

    #[test]
    fn a_profiles_context_beats_the_probe() {
        let e = with(ToolSupport::Native, ToolMode::Auto);
        let own = InferenceConfig { context: Some(65_536), ..config() };
        let p = e.plan(&own);
        assert_eq!((p.context, p.reserve), (65_536, budget::default_reply_reserve(65_536)));
        assert_eq!(p.key, e.plan(&config()).key, "same endpoint, same probe");
        assert_eq!(e.info(&own).context_tokens, Some(65_536));
        // Unprobed too, and over the Anthropic default.
        let claude = InferenceConfig { base_url: "https://api.anthropic.com/v1".into(), context: Some(1_000_000), ..config() };
        assert_eq!(Endpoints::default().plan(&claude).context, 1_000_000);
        assert_eq!(e.plan(&InferenceConfig { context: Some(0), ..config() }).context, 8192, "zero is unset");
    }

    #[test]
    fn rejection_is_remembered_per_endpoint() {
        let mut e = with(ToolSupport::Unknown, ToolMode::Auto);
        e.handle(Event::ToolsRejected { key: key(&config()) });
        assert!(e.plan(&config()).prompt_tools);
        assert_eq!(e.info(&config()).tools, ToolsMode::Prompt);
        let other = InferenceConfig { model: "other".into(), ..config() };
        assert!(!e.plan(&other).prompt_tools);
    }

    /// Regression: a server of unknown vision that refused images was only left them out of
    /// that turn; with earlier attachments re-sent on every turn, each later turn failed
    /// first (or failed outright). The refusal is remembered per endpoint.
    #[test]
    fn an_image_rejection_is_remembered_per_endpoint() {
        let mut e = Endpoints::default();
        assert_eq!(e.plan(&config()).vision, None);
        e.handle(Event::ImagesRejected { key: key(&config()) });
        assert_eq!(e.plan(&config()).vision, Some(false));
        assert_eq!(e.info(&config()).vision, Some(false));
        assert_eq!(e.plan(&InferenceConfig { model: "other".into(), ..config() }).vision, None);
        let http = |status, message: &str| LlmError::Http { status, message: message.into() };
        assert!(may_be_the_images(&http(400, "Bad Request")));
        assert!(may_be_the_images(&http(413, "payload too large")));
        assert!(!may_be_the_images(&http(401, "Invalid API key")));
        assert!(!may_be_the_images(&http(429, "slow down")));
        assert!(!may_be_the_images(&http(500, "oops")));
        assert!(!may_be_the_images(&http(400, "context length exceeded: too long")));
    }

    #[test]
    fn anthropic_is_native_without_a_prompt_fallback() {
        let claude = InferenceConfig { base_url: "https://api.anthropic.com/v1".into(), model: "claude-opus-5-5".into(), ..config() };
        let p = Endpoints::default().plan(&claude);
        assert!(!p.prompt_tools && !p.fallback);
        assert_eq!(p.context, ANTHROPIC_CONTEXT_TOKENS);
        assert_eq!(Endpoints::default().info(&claude).tools, ToolsMode::Native);
        // A forced prompt mode still wins.
        assert!(Endpoints::new(AdaptOptions { tool_mode: ToolMode::Prompt, probe: false, ..Default::default() }).plan(&claude).prompt_tools);
    }

    #[test]
    fn recognizes_tool_rejections() {
        let http = |status, message: &str| LlmError::Http { status, message: message.into() };
        assert!(rejects_tools(&http(500, "tools param requires --jinja flag")));
        assert!(rejects_tools(&http(400, "This model does not support Tools")));
        assert!(!rejects_tools(&http(400, "context length exceeded")));
        assert!(!rejects_tools(&http(200, "tools")));
        assert!(!rejects_tools(&LlmError::Stream("tool".into())));
    }

    #[test]
    fn recognizes_context_overflows_and_image_refusals() {
        let http = |status, message: &str| LlmError::Http { status, message: message.into() };
        for m in [
            "the request exceeds the available context size, try increasing it",
            "This model's maximum context length is 4096 tokens. However, you requested 5000 tokens",
            "prompt is too long: 210000 tokens > 200000 maximum",
            "Trying to keep the first 5000 tokens when context the overflows. However, the model is loaded with context length of only 4096 tokens, which is not enough. Try to load the model with a larger context length, or provide a shorter input",
        ] {
            assert!(overflows_context(&http(400, m)), "{m}");
        }
        assert!(overflows_context(&LlmError::Stream("Context size has been exceeded.".into())));
        assert!(!overflows_context(&http(400, "Invalid API key")));
        assert!(!overflows_context(&http(400, "tools param requires --jinja flag")));
        assert!(rejects_images(&http(400, "image input is not supported - hint: if this is unexpected, you may need to provide the mmproj")));
        assert!(rejects_images(&http(400, "Qwen/Qwen3-8B is not a multimodal model")));
        assert!(!rejects_images(&http(400, "context length exceeded")));
        assert!(!rejects_images(&LlmError::Stream("image".into())));
    }

    #[test]
    fn request_adds_tool_prompt_and_strips_images() {
        let mut plan = with(ToolSupport::InContent, ToolMode::Auto).plan(&config());
        let spec = ToolSpec { name: "echo".into(), description: "d".into(), parameters: serde_json::json!({"type": "object"}) };
        let msgs = vec![ChatMessage::system("sys"), ChatMessage::user_with_images("see", vec!["data:image/png;base64,AA".into()])];
        let out = plan.request(&msgs, std::slice::from_ref(&spec));
        let sys = out[0].content.as_deref().unwrap();
        assert!(sys.starts_with("sys\n\n# Tools") && sys.contains("\"name\":\"echo\""));
        assert!(out[1].images.is_empty() && out[1].content.as_deref().unwrap().contains("cannot see images"));
        // With vision (or unknown vision), images go through untouched.
        plan.vision = None;
        plan.prompt_tools = false;
        assert_eq!(plan.request(&msgs, &[spec]), msgs);
    }

    #[test]
    fn info_summarizes_probe() {
        let mut e = Endpoints::default();
        let caps =
            Capabilities { server: ServerKind::LlamaCpp, context_length: Some(262_144), vision: Some(true), tools: ToolSupport::Native, ..Default::default() };
        e.handle(Event::Probed { key: key(&config()), caps: Box::new(caps) });
        let info = e.info(&config());
        assert_eq!(info.summary(), "llama.cpp · 262k ctx · native tools · vision");
        assert_eq!(e.plan(&config()).reserve, 16_384);
        assert_eq!(e.slots(&config()), None);
        let caps = Capabilities { slots: Some(4), ..Default::default() };
        e.handle(Event::Probed { key: key(&config()), caps: Box::new(caps) });
        assert_eq!(e.slots(&config()), Some(4));
    }
}
