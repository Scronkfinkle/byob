# byob architecture

Last updated: 2026-11-12 (memory, plan and ask-user as bundled plugins; question cards, protocol 13.8; spreadsheets: the `sheets` plugin is native only; web surfaces: the page bridge, MCP Apps, plugin web views; view-backed artifact renderers, the `grid` node, bundled plugins materialized to disk, spreadsheets as a bundled plugin)

## Shape

byob is a desktop app whose UI can also be opened in any browser (e.g. over Tailscale).
There is one engine; every window or tab is just a client of it.

```
 browser tab (wasm egui) ──WebSocket──┐
                                      ├──►  engine (byob-agent, own thread)
 desktop window (egui) ───channels────┘        ├─ turns: stream from inference URL
                                               ├─ tools, files, python (host-side)
                                               └─ transcript / storage
```

- Clients speak only `byob-protocol` messages (`ClientMsg` / `ServerMsg`), in-process via
  channels or as JSON text frames over `/ws`. The desktop and web UIs are the same code
  (`byob-ui-egui`), so they cannot drift.
- All state lives in the engine. A client that connects late gets `State` + `Transcript`,
  then live deltas. Turns keep running when a tab closes.
- Secrets (API keys) never leave the engine; `EngineState` only says `has_api_key`.

## Protocol: negotiation, caps, views, plugin channel

The protocol is open so additions (new cards, renderers, plugin backends) don't need breaking
bumps (`crates/protocol/src/version.rs`, `view.rs`).

- **Handshake.** A client opens with `Hello { protocol: PROTOCOL_MAJOR, minor, client, caps }`.
  The engine answers `Welcome { protocol, minor, caps }` first, then `State`, the workspace and
  chat lists and the chat in view. A different **major** gets one error notice ("protocol
  mismatch: client 12, engine 13; reload the page") and nothing else; protocol-12 clients sent
  only `protocol`, which still parses (`minor`/`caps` default), so they get that notice. The
  minor is informational.
- **Caps** are feature strings (`[a-z0-9_.-]`, ≤ 64 of ≤ 64 chars). A feature both sides must
  understand is used only when both list its cap (`version::shared`); unknown caps are
  ignored. Today: `views`, `plugin_channel`, `view_sites`, `bundled_scope`, `web_bridge`. Minors so far: 1 —
  `Artifact::content_type`; 2 — `PluginInfo::backend`; 3 — render sites (`PluginInfo::views`, `View::owner`,
  `OpenView`/`CloseView`/`ViewEvent`, `LiveView`); 4 — bundled plugins; 5 — web surfaces (`WebCall`/
  `WebReply`/`WebPush`, `ViewDecl::html`, step views `byob.mcp_app` and `byob.web`); 6 — artifact-site views;
  7 — `provides`, native backends; 8 — question cards (`Ask::choice`, `ClientMsg::AnswerQuestion`).
- **Compatibility rules.** Bump the major only for changes an older peer can't survive (a
  renamed/removed field, a changed meaning). Everything else is additive: new fields are
  `#[serde(default)]` (and skipped when empty); new messages and features go behind a cap
  where the receiver must act on them; enums that grow decode unknown values into a fallback
  with `#[serde(other)]`: `ServerMsg::Unknown` (clients skip it, logging once per type),
  `ClientMsg::Unknown` (the engine answers with a notice), `ArtifactKind` → `Text` (and
  artifacts carry an open content type besides, see Artifacts),
  `MediaKind` → `File`, `NoticeLevel` → `Info`, `ApprovalAnswer::Unknown` (= deny),
  `SlashKind::Other`, `PluginAction::Other`, `EnvAction::Unsupported`, `Preview::Other`,
  `FileChange::Other`, `DelegationUpdate::Other` (not shown / ignored).
- **Views.** `View { kind, v, data, fallback }` is an open payload: a namespaced kind
  (`byob.plugin_card`, `<plugin>.<name>`; `byob.*` is byob's), a schema version of `data`, the
  data (any JSON, ≤ 256 KiB) and a markdown fallback (≤ 16k chars). Steps carry `views:
  Vec<View>` (≤ 16). byob's own views keep a typed struct as the data schema (`ViewData`:
  `View::of`, `View::get`, `Step::view::<T>()`); a renderer reads `v <= V` and an incompatible
  schema change bumps `V`. Clients draw views through `byob-ui-egui`'s `ViewRegistry` (kind →
  renderer, built-ins registered at startup, an optional key so only the newest view of a
  thing offers actions); a kind without a renderer, or data a renderer can't read, shows the
  fallback as markdown in a card frame. Delegations (`Step::delegation`) and questions
  (`Step::ask`) stay typed fields: they stream and carry approvals the engine acts on.
- **Plugin channel.** `ClientMsg::Plugin { plugin, msg }` / `ServerMsg::Plugin { plugin, msg }`
  carry free-form JSON (≤ 256 KiB, `plugin` a plugin id) behind `plugin_channel`. The engine
  routes a client's message to the handler registered for that plugin
  (`EngineConfig::channels`, `PluginHandler::handle` → `PluginOut::Reply`/`Broadcast`); there
  are none built in yet). A plugin without a native handler gets the message in its backend
  process (see Plugins: backends); one without either gets "plugin x can't take messages:
  …". Plugin messages only go to clients that listed the cap; the UI sends them only
  when the engine did (`ByobApp::send_plugin`).
- **Stale browser UIs.** `cargo xtask web` stamps the major into `index.html`; byob refuses to
  serve a UI built for another major (`byob-server`'s `webui.rs`) and explains how to rebuild.

## View trees: declarative UI drawn natively

Plugins (and later the model) describe UI as a JSON tree; every client draws it with egui and
the theme tokens, on the desktop and in the browser alike. Authoring guide: `docs/views.md`.

- **Schema** (`byob_protocol::tree`, v1): containers `column`, `row`, `card`; leaves `text`,
  `markdown`, `chip`, `button`, `input`, `toggle`, `select`, `progress`, `table` (virtualized,
  editable columns), `grid` (a spreadsheet: virtualized rows and columns served in windows
  by its owner; `tree/grid.rs`, Grids in `docs/views.md`), `chart` (`ChartSpec`), `separator`, `image` (media path / artifact
  id), `canvas` (display list in theme colors). Any node may carry a `key`. Colors are only theme
  roles (tones), never values, except `#hex` on a canvas. An `Event` is an action plus the
  value of every named field (form semantics) and an optional cell edit; a `Reply` is a whole
  `view`, `patch`es, and `values` to force over typed text.
- **Untrusted input, never an error.** `tree::decode` applies the limits (depth 32, 20k nodes,
  100k rows, 64 columns, 1k options, 20k shapes, 64k-char strings, finite numbers), shows an
  unknown node as its `fallback` text or drops it, and returns `Fault`s (JSON pointer +
  sentence) for whoever wrote the tree — the engine feeds them back to the model so it can fix
  its own extension. `tree::apply` does the same for patches (one bad patch is skipped).
- **Patches** address nodes by `key` or `path` (`put` = JSON-pointer replace, `replace`, `set`,
  `append`, `remove`, `rows`). `set` and deep `put`s round-trip only the node without its
  children/rows/shapes, so they cost microseconds on a 10k-row table. **`tree::diff(old,
  new)`** turns two trees into patches, so a plugin may always send its whole view and clients
  still get small updates (one edited cell of a 10k-row table: one ~40-byte `put`).
- **Rendering** (`byob_ui_egui::tree`): `show_tree(ui, tokens, &tree, &mut TreeState) ->
  Vec<Event>` for any render site; `TreeView` holds a tree and applies replies. Tables draw only
  the rows on screen (`show_rows`, painted cells): ~70 µs a frame at 10k rows. The client keeps
  only transient state in `TreeState` — field values by name, selection, the cell being edited,
  scroll by node key — and a field takes the tree's value only when the tree changed it (or a
  reply's `values` force it), so replies never clobber typing.
- **On steps** a tree is a `View` of kind `byob.tree` (data = the tree, fallback = a markdown
  summary). The `ViewRegistry` draws it (decoded once per change, its state kept per step and
  view). A plugin's card carries `View::owner` and is drawn live (below); an ownerless tree's
  events are only queued (`take_tree_events`).

## Render sites: plugins' live views

A plugin declares views in its manifest (`views: [{site, id, title, icon}]`) and its backend
draws them as view trees (`docs/plugins-backend.md`, authoring: `docs/views.md`). Sites are
places in the client: **pane** (a tab of a side panel beside the chat and the artifact pane,
opened from its title in the header; full screen on phones), **status** (an item in the
header's actions, sized to its tree), **settings** (a section under the plugin in Settings →
Plugins) and **card** (on a step of the plugin's backend tool). Clients learn the views from
`PluginInfo::views` (switched-on, trusted plugins with a backend show them).

- **One owner** (the ipywidgets rule). The engine (`crates/agent/src/live_views.rs`) keeps
  each view's tree by (plugin folder, view id, key) — the folder, so a chat's scratch copy
  and the global copy are separate; the key is `""` except for cards. Clients keep only
  transient state (`TreeState`), so every window shows the same view.
- **Routing.** A site that draws a view the first time sends `OpenView` (only when both
  sides list `view_sites`). The engine resolves it in the client's chat (the plugin copy
  that wins, its declared view, its backend), subscribes the client, and answers
  `LiveView { tree }` from its cache — or sends the backend `request view` on a thread of
  its own and answers when the reply comes (`Input::ViewReply`). User actions are
  `ViewEvent { view, event }`, handed to the backend as an `event` of kind `view`. The
  backend answers (or changes a view on its own) with a `view` message: a whole tree or
  patches. The engine applies it to the cached tree, diffs old against new (`tree::diff`)
  and sends `LiveView { patch }` to every subscribed client; `values` (forced field values)
  only to the client whose event caused it. A client is unsubscribed on `CloseView`, when
  it opens another chat (it opens what it shows again after `ChatOpened`) and when it
  leaves; a plugin that stops declaring a view gets `CloseView` from the client.
- **Caching.** A tree stays cached with no one showing it (a reconnecting or second client
  gets it at once). It is dropped — clients get `LiveView { reset }` and open it again —
  when the backend it came from is replaced (reload, edit, switch, settings, trust,
  removal) or restarts after a crash (`sweep_views` after every plugin change).
- **Faults.** Trees are decoded on the way in (`tree::decode`/`Reply::parse`); what had to
  be fixed goes into the backend's status (`Backend::report_fault` → `BackendInfo::faults`
  → `plugin_status`, so the model can fix its own view) and to clients as
  `LiveView::faults` (a warning line at the site). A failed view request (a traceback in the
  view function, a crashed backend) is `LiveView::error`, a small error box at the site,
  and a fault too. Undeclared views and cards are faults.
- **Cards.** A backend tool returns `{"text", "card": tree, "card_view"?, "card_key"?}`; the
  tool host passes it to the engine through the backend's sink, the engine caches it as a
  live view and attaches it to the tool's step (`step_views`) as a `byob.tree` view with
  `owner`. The step stores that first state (older clients and the transcript show it);
  clients with the cap draw the live one over it.
- **Web views.** A view with `html` (pane or card) is an HTML page on a web surface instead
  of a tree (see Web surfaces below); clients show it without `OpenView` and without a
  running backend, and a backend tool's card naming one becomes a `byob.web` step view.
- **Images** in trees load like the transcript's: `GetMedia` for workspace paths (the engine
  allows a path a view the client has open shows), `GetArtifact` (latest version) for
  artifacts, decoded once into textures (`byob_ui_egui::sites`).
- **Client** (`crates/ui-egui/src/sites.rs`, in `PluginsUi`): `Sites::peek` sees every
  message first (chat switches, artifact lists, media), `apply` takes `LiveView`s;
  `side_panel`/`pane`, `pane_toggles`, `status_items`, `settings_sections`, `card` are the
  sites. Scripted runs: `--open-panel plugin-pane[:plugin[/view]]`, `plugin:<id>`.

## Concurrency: no async runtime

Deliberately std-only: `std::thread` + `mpsc` channels + `catch_unwind`. A personal
harness serves a handful of clients, so thread-per-connection and thread-per-turn are
cheap. `cargo xtask layers` fails if one of our crates depends directly on `tokio`, `async-std` or
`smol` (libraries that use a runtime internally are fine; see AGENTS.md).

- engine: one thread owns all state; turn threads and connections talk to it via its inbox.
- inference: blocking `ureq`, SSE read line by line, cancel flag checked between chunks.
- server: `std::net::TcpListener`, hand-rolled HTTP head parsing (`httparse`), sync
  `tungstenite` with a 20 ms read timeout so one thread both reads and writes.
- browser: `ewebsock` callbacks + egui's frame loop; no executor.

## Layers

```
L6  apps/byob (desktop, --serve, --headless) · apps/byob-web (wasm) · apps/byob-cli (byob from a Windows terminal)
L5  server (HTTP + WebSocket) · ui-egui (wasm-safe)
L4  agent: engine, turns, tool loop, permissions, approvals · sheets (native spreadsheets backend) · web-tools (web_search/web_fetch backend) · memory (memory.md backend) · calendar (CalDAV backend) · mail (IMAP/SMTP backend) · telegram, ntfy (channel backends) · help (byob_help over the user docs)
L3  plugins: manifests, skills, connectors → adapted into Tools · exec (run_command, run_python, install_packages, workspace environments)
L2  tools (Tool trait, Registry, built-in tools) · mcp (blocking MCP client) · sandbox
L1  protocol (wasm-safe) · llm (OpenAI-compatible and Anthropic Messages client) · store (SQLite or folder) · artifact-wire (helper protocol) · when (times, zones, RRULEs, schedules)
L0  types · bundled (the bundled plugins' files, embedded)
```

`cargo xtask layers` enforces: dependencies point down; only `ui-egui`, `byob`, `byob-web`
may use GUI crates; browser crates (`types`, `protocol`, `ui-egui`, `byob-web`) may only
depend on each other; banned async runtimes; no Servo/SpiderMonkey (they live only in the
separate `host/artifact-host` workspace). `cargo xtask wasm` checks the browser crates
build for `wasm32-unknown-unknown`.

## Remote access & security

`byob --serve` binds `127.0.0.1:7470` by default. Expose it with `tailscale serve 7470`,
which terminates TLS and restricts access to your tailnet. Never bind a public interface.

What `tailscale serve` forwards (from its source, `ipn/ipnlocal/serve.go`; not observed
live because Serve is not enabled on the dev tailnet): it connects from loopback, passes the
browser's `Host` through unchanged, always *sets* `X-Forwarded-Host` (and `X-Forwarded-Proto`,
`X-Forwarded-For`), strips any client-sent `Tailscale-*` headers, then adds
`Tailscale-User-Login`/`-Name` for untagged tailnet users. Tagged devices get no identity;
Funnel (public internet) requests get `Tailscale-Funnel-Request: ?1` and no identity.

- **Origin check.** The `/ws` upgrade rejects browser `Origin`s that don't match `Host` (or
  `X-Forwarded-Host`, honored only from a loopback proxy), so a random website open in your
  browser can't drive the harness (cross-site WebSocket hijacking). Behind `tailscale serve`
  `Host` already equals the tailnet name, so the check holds unchanged.
- **DNS rebinding.** A website can point its own name at 127.0.0.1, making `Host` and
  `Origin` agree. So direct loopback requests (no proxy headers) must name the loopback in
  `Host` (`localhost`, `*.localhost`, `127.x.x.x`, `[::1]`); anything else gets a 403.
- **Identity.** `Tailscale-User-*` headers are trusted only when the TCP peer is loopback;
  from any other peer they are attacker-controlled and ignored (and logged). Every WebSocket
  connect/disconnect is logged with who it was (`Ann <ann@…>`, `local user`, `anonymous`).
- **Allowlist.** `--allow-user LOGIN` (repeatable) admits only those logins, for page loads
  and WebSocket upgrades alike; others get a 403 page naming the flag. Direct loopback
  requests that carry no proxy headers (you, on this machine) are still admitted; anything
  else without an identity — non-loopback peers, tagged devices, other proxies — is not.
  Without `--allow-user`, the tailnet is the boundary, as before.
- **Funnel is always refused**: it would put the harness on the public internet.
- **Resource limits.** 64 concurrent connections (extra ones get a 503 from the accept loop);
  the whole request head must arrive within 10 s (a per-read timeout alone lets slowloris
  trickle bytes forever); writes time out after 10 s; WebSockets are pinged after 20 s of
  silence and dropped after 60 s with nothing received (browsers answer pings themselves).
- **Static files.** Plain path components only (no `..`), fixed content types, `nosniff`,
  `Referrer-Policy: no-referrer`. `cargo xtask web` writes `*.gz` next to the wasm and JS
  (6.9 MB → 2.5 MB); they're served with `Content-Encoding: gzip` to clients that accept it,
  unless older than the source. File names aren't content-hashed, so everything is
  `Cache-Control: no-cache` with per-variant ETags (cheap 304 revalidation); errors are `no-store`.
- Input caps: 16 KiB request head, 4 MiB WebSocket frames, 4 MiB SSE lines, 64 tool calls.
- **Reconnect.** The browser's `WsConnection` redials on close/error/hung dial with backoff
  (0.5 s doubling to 10 s; reset once a link has stayed up 5 s), replays `Hello` so the engine
  resends `State` + `Transcript`, and queues messages typed while offline (up to 64). The tab
  shows one "reconnecting…" banner rather than a notice per retry.
- **Artifacts.** `GET /artifact/<chat>/<id>/<version>` serves a version only if it belongs to
  that chat (same auth as page loads). Every response carries its own CSP: `sandbox
  allow-scripts allow-forms` (opaque origin even as a top-level tab, so no access to byob's
  storage, and its `Origin: null` fails the `/ws` check), `default-src 'none'`, inline
  script/style only, `connect-src 'none'`, `frame-ancestors 'self'`. HTML gets a helper script
  first (theme variables from the URL hash, error reports to the host page, WebRTC removed).
  The browser frames it with `sandbox="allow-scripts allow-forms"`. The desktop app starts a
  loopback server that serves only `/artifact/` (random port) the first time you Open one,
  unless `--serve` already runs.
- Not yet: read-only clients.

## App settings

`ui-egui/src/settings/`: a destination of its own. While `show_settings` is set, `lib.rs` draws
only the header and the settings screen: on a desktop the left column (where the chat list
was, `sidebar_width` wide, at least `form::NAV_W`) becomes the settings' navigation, "← Back to
chat", a search field and the categories (`settings::Tab`); the selected category's page
scrolls beside it in a column at most `form::MAX_W` (880) wide, centered. The header keeps the
wordmark, "Settings", the ⋯ menu and the reply's running/approval state; the chat, its list,
composer and panes aren't drawn and nothing of them changes, so Back (or Esc with no field
focused and no menu open, or Ctrl+,) finds the chat as it was, scroll position and panes
included. Phones (`sidebar::NARROW`) get a list of categories (Back, search, one row per
category) that opens one page with "← Settings" above it; Esc goes page → list → chat.

**Categories.** **Models** (saved models, `models.rs`, or the connection form on engines without
profiles; then the roles: vision helper, subagent model, titles & summaries), **Chats** (the
global layer, drawn field by field by `workspace.rs`'s `LayerEditor::control`: custom
instructions; permissions and limits: approvals, tool calls per turn, subagents; context and
requests: compaction, images to the model, tool calling; and the workspace in view's settings),
**Plugins** (`plugins.rs`), and per device **Appearance** (theme: mode, light/dark themes,
gallery; accent and shape: accent, corner radius, chart colors; messages: layout, your
messages, replies; theme files; reset), **Text & layout** (size: zoom, text, code; fonts;
layout: density, conversation width, chat list width, artifact pane; accessibility: high
contrast, reduce motion; reset), **Colors** (every color role, in two columns) and **System**
(keep running in the background, kept by the engine: `ClientMsg::SetKeepRunning`,
`EngineState::keep_running`; start at login, through the `desktop::Desktop` the app plugs in;
without one, in a browser, the tab isn't listed).

**Registry.** `settings/registry.rs` declares every setting once: a `Key`, an id, its
`Section` (tab, title, blurb), name, one-line description, search keywords and `Kind` (`Row`:
name and description left, control right; `Wide`: control under them; `Block`: a list across
the section). Pages draw `SETTINGS` in order, section by section; `settings/controls.rs`'s
`draw_control` matches every `Key`, so nothing is declared without being drawn or drawn without
being declared (tests check each key is on exactly one page). Rows are `form::setting_row`:
the name and description wrap at `form::TEXT_MAX` (540), the control is right-aligned on the
page's right edge (its size is remembered per row and the frame redone when it changes), the
two stack below `form::STACK_BELOW` (560); hairlines between rows, a rule and heading between
sections (`form::section`).

**Search.** Words match (all of them, ASCII case ignored) a setting's name, description,
keywords, section and category, names ranking first; plus the items of lists: saved models
(name, model, URL), plugins, themes and color roles. Results replace the page, grouped by
category (its heading opens it), matches highlighted; settings are drawn with their working
control, lists as rows that open them. Enter goes to the first result, a result's name to its
place in its page (scrolled to and lit for a moment, `jump_to`), ↓ to the results, Esc clears;
the navigation shows how many results each category has. Ctrl/Cmd+F focuses it while the
settings are open.

**Ways in.** The category is kept for the session. `open_settings()` (the chat list's Settings,
⋯ → App settings, Ctrl+,) opens where it was (phones: the list); `open_settings_at(tab)` and
`jump_to(key)` open a page: `open_connection()` (⋯ → Models…, the model chip's Manage models…, a
failed reply's card) → Models; `PluginsUi::open` (⋯ → Plugins…, the header chip, a card's
Files) → Plugins; `--settings-section NAME` (a tab id: `models`, `defaults`, `plugins`,
`appearance`, `text`, `colors`; also `chats`, `knobs`, `advanced`, `model:<id>`; or a setting's
id such as `accent`, `approvals`, `reduce-motion`); `--settings-search TEXT`; `--open-panel
models|plugins|plugin:<id>|add-models:<url>|edit-model:<id>`.

**Routines** (`routines/`, cap `routines`): a page beside Projects (sidebar row with a dot for
a notable run, a report, a wait or a failure, newer than this device last saw: `SidebarPrefs::
routines_seen`). The list: tile, name and the engine's schedule words, the last run (Found:,
Nothing new, Waiting for you, Failed:), the next run, a switch (`SetRoutineEnabled`) and ⋯
(Run now, Edit, Duplicate, Delete). A routine's page (`page.rs`): a form whose When is
`schedule::When` (every day, weekdays, chosen days, every few hours, a day of the month, only
when you run it, or a rule kept as it is), saved with Save (Create routine for a new one,
which opens once the engine lists it), and its runs (`ListRoutineRuns`; each opens its chat).
Run chats (`ChatSummary::origin`) stay out of Recent and search (`Sidebar::runs`); viewing
one shows a strip naming its routine and its report as a card (Markdown body; the chat opens
scrolled to it); the composer asks about the run. A finished `create_routine` call gets
"Created … Run it now" under its reply. The routine tools' must-confirm cards are in their own
words (`Tool::card`: the fields are the whole preview, no raw arguments follow; `Ask::card`
gives a plain line instead of the access chip and the buttons' labels, "Create routine" /
"Not now"); any tool may use it. Reports are cut to an 80-character title (at a word) and a
2,000-character body. Scripted: `--open-panel routines|new-routine|routine:<id>|chat:<id>`
(`#panel=` in the browser). Spacing comes from `form.rs`
(page padding, rows, one control height, section gaps, all through `Tokens::pad`); the
workspace and chat settings keep `form::grid` and the same `LayerEditor` fields.

## Running in the background

`apps/byob/src/background/` (the desktop app only; the UI crate gets a `desktop::Desktop` for
start at login and nothing else):

- **Closing.** `App::logic` runs every frame and, while the window is hidden, whenever
  something calls `request_repaint` (the engine's messages, the `Bus`). On a close request
  it decides with `KeepRunning::hides_on_close(routines_on)` (the engine's `keep_running`,
  saved in settings.json and sent in `EngineState`; until the state arrives, closing quits:
  `always` (default), `when-routines-are-on`, `never`; `routines_on` is the engine's
  `EngineState::routines_active`, or any companion awake): hide (`CancelClose` + `Visible(false)`) or let the close through.
  Quit byob (tray) or Ctrl/Cmd+Q sets `quitting` and sends `Close`, which goes through.
  `--background` (login launches) hides the window at the first frame if closing would.
  Wayland can't hide a window (winit), so there it's closed: `run_native` returns,
  `Background::wait_to_reopen` blocks on the bus, and a Show runs `run_native` again (eframe
  reuses its event loop) with a new `App`; `Background` (tray, told, paused) outlives windows.
- **The bus.** The tray, the instance listener and notification clicks send `Event`s (Show,
  Quit, TogglePause, Run, CheckIn, Talk, ToggleAwake, OpenWaiting, Tick, Clicked, TrayHost,
  Engine) on an mpsc channel and wake the window.
- **Its own engine connection.** `Background::connect` attaches a client of its own (caps
  `routines` and `companions`, viewing no chat; `Bus::engine_waker` turns its messages into
  `Event::Engine`), so it works with no window open (Wayland closes it): `RoutineEvent`s become
  notifications whose action id is the run's chat (a click shows the window and opens it),
  `Routines` fill the tray's Run ▸ and its attention (a run waiting for you), and
  `EngineState::routines_paused` its Pause routines (`ClientMsg::PauseRoutines`). The routine
  names it keeps answer another launch's `run <name>` (`Bus::find_routine`).
  `CompanionEvent`s become notifications too (`companion_note`: Waiting with Allow and Deny
  buttons whose ids, `approve:<step>:allow|deny`, send `ClientMsg::Approve` on this link
  without showing the window; Reported and Message as "Wren: <title>"; Failed), and a watch's
  `RoutineEvent` is left to its companion's. In a companion's quiet hours (`quiet_now`, its
  zone) Reported, Message and Waiting notes are held, the tray's dot is on, and a minute's
  `Tick` shows each companion's as one summary ("Wren: 2 updates") once they end.
  `Companions` fill the tray's Companions ▸ (`tray::TrayCompanion`: Talk opens its home chat,
  Check in now sends `WakeCompanion`, Pause/Resume `SetCompanionAwake`; its label says how it is:
  needs you, working on what, paused), the "N waiting for
  you" item (opens the first waiting chat) and the attention dot; their names answer another
  launch's `wake <name>` (`Bus::find_companion`, `byob --check-in NAME`).
- **One byob per data folder.** `<data>/instance.lock` is held with an OS file lock
  (`File::try_lock`; released by the OS when the process ends, so a crash leaves nothing to
  clean up); `<data>/instance.addr` (0600) has the pid, a loopback port and a token (apart
  from the lock: on Windows a locked file can't be read). The listener takes one line,
  `<token> show`, `<token> run <routine>` or `<token> wake <companion>` (a `--headless` byob
  refuses the last two), and answers `ok` or `err <why>`. A second launch
  sends `show` and exits 0; a second `--headless` refuses to start. `--screenshot` runs skip
  all of it (and the tray and notifications).
- **Tray.** Linux/BSD: ksni (StatusNotifierItem, zbus 5 with `async-io`, its own thread);
  no watcher → `TrayHost(false)` and the first hide's notification says to open byob again.
  macOS/Windows: tray-icon, made from `logic` on the main thread, its global menu/click
  handlers feeding the bus. The menu comes from `tray::Menu` (routines for Run ▸, companions,
  paused, attention), redrawn when it changes. It's up while closing hides the window.
- **Notifications.** Linux: `org.freedesktop.Notifications.Notify` over zbus with a `default`
  action and a note's buttons as more actions; `ActionInvoked` → `Event::Clicked(action id)`,
  or the button's id when it is one the note was shown with. macOS/Windows: notify-rust
  (shown, no buttons; clicks don't come back).
- **Start at login.** `autostart.rs`: an XDG autostart entry, a LaunchAgent, or the HKCU Run
  key (`reg.exe`), each starting `byob --background`; the entry's presence is the setting. A Nix install
  starts the `byob` its profile puts on PATH (the link, not the store path it points at).

## Themes

Appearance is per device (`theme::Prefs`, eframe storage: a file natively, `localStorage` in
the browser) and lives entirely in `byob-ui-egui`. A theme is a `presets::Palette` (the
schemes' own colors in a dozen slots) plus a theme file's changes (`file::ThemeDef`);
`Tokens::build` derives every color role from it, nudges text-like roles to readable
contrast, then applies the user's accent, knobs, high contrast and per-theme overrides.
Widgets read only `Tokens` (colors, `round()`/`pad()`/`text_size()` for the radius, density
and size knobs). Theme files are small JSON (`base` preset + changed roles + knobs);
desktop lists `<config>/themes/*.json`, the browser keeps imported ones in its prefs. HTML
artifacts get the theme as `--byob-*` CSS variables (`THEME_VARS`, additive only).

## Artifacts

Files the model makes to keep, beside the conversation, versioned and exportable. What one
is, is an open **content type** that follows the file name: `.md` → `text/markdown` (rendered,
Preview/Source), `.html` → `text/html` (single-file app), `.chart.json` →
`application/vnd.byob.chart+json` (native chart), `image/png` / `image/jpeg`, anything else
`text/plain` (shown as source). `create_artifact` / `update_artifact` (find/
replace edits, each `find` must occur exactly once) / `read_artifact` write only new files
under `.byob/artifacts/<id>/` in the chat's workspace — `artifact.json` (chat, content type,
kind, title, file name, versions) and `v<n>.<ext>` per version — so they are auto-allowed. Charts and images
other tools make are adopted (an index pointing at the file where it is). A version an undo
removed drops out of the list; numbers are never reused.

Steps carry `ArtifactRef`s (rebuilt from stored file changes after a restart); clients get the
chat's list with the transcript (`Artifacts`), `ArtifactUpdated` on new versions, and bytes via
`GetArtifact` (for display and Export). Each turn's system prompt lists the chat's artifacts by
id. The pane has tabs (per chat), collapses to a rail of icons with live/paused dots (a
floating button with a count on phones; Ctrl+Backslash toggles), and any artifact can be
minimized to a one-line chip in the chat and the pane ("Collapse all artifacts" in the header's ⋯ menu). On
wide windows the pane can be maximized over the chat and the chat list (its maximize button,
Ctrl+Shift+F; Restore, Esc or the shortcut again go back — Esc first leaves an app or field
that has keyboard focus); it is the same pane, so a running app is only resized, and the
state is per session. Pane
width, open/collapsed, and tabs + minimized artifacts per chat are device prefs
(`byob-ui-egui::pane`, stored like the appearance prefs). HTML apps render through the
`AppView` seam in `byob-ui-egui`: an iframe overlay in the
browser (positioned from Rust each frame, egui popups cut out with a clip-path); on the
desktop, Servo in a helper process (below), or a summary card with Open/Export when the
helper isn't installed.

### Artifact types and renderers: registries on both sides

No code outside the registrations knows a particular type; byob's own types register through
the same API third parties (and, in P3, bundled plugins) use.

- **Protocol.** `Artifact::content_type` (13.1, additive; `[a-z0-9.+_-]/…`, no parameters).
  `kind` (`ArtifactKind`) stays for 13.0 clients: the engine fills it from the type
  (unregistered types are `Text`), and a client of a 13.0 engine derives the type from it
  (`Artifact::content_type()`). Index files written before content types get theirs the same
  way when loaded. `artifact::mime` turns a type into a `Content-Type` (text gets a charset,
  `…+json` is `application/json`).
- **Engine: `byob_tools::ArtifactTypes`** (`crates/tools/src/artifact_types/`). An
  `ArtifactType` has the content type, file-name suffixes (longest match wins; nothing matches
  → `text/plain`), a label ("app", "document"), its 13.0 `kind`, whether it is text, how
  `create_artifact` describes it, its clause in the prompt's "pick the format" list, extra prompt
  guidance, and `ArtifactHooks`: `check` (validate/normalize content before saving, note for the
  model), `serve` (the body served for viewing; the CSP stays the server's, the same for every
  type) and `shrink_for_client` (a version too big for one message). The registry is shared
  (`EngineConfig::artifact_types`, cloned into the artifact tools by
  `register_builtins_with`, `EngineHandle::artifact_types` for the server): the tools, the
  prompt (`ArtifactTypes::prompt`, `create_artifact`'s description, the prompt's artifact list
  with labels), the server and `GetArtifact` all go through it. Built-ins, one module each:
  `text` (also the fallback), `markdown`, `html_app` (the prompt's HTML rules, the network-use
  warning, and `wrap_html`: theme defaults, the error-reporting/theme script, no WebRTC — what
  the server and the desktop helper load; an app given internet access, `Artifact::network` set
  by `create_artifact`/`update_artifact`'s `network` or the pane's switch
  (`ClientMsg::SetArtifactNetwork`), is served with HTTPS/WSS sources allowed and runs in a
  helper started with `BYOB_ARTIFACT_NETWORK=1`, `Features::NETWORK`), `chart` (spec validation), `image` (not writable;
  downscaled for clients).
- **Client: `byob_ui_egui::renderers::ArtifactRenderers`** (`crates/ui-egui/src/renderers/`).
  Content type → `ArtifactRenderer`: an exact registration, else `type/*`, else the fallback
  (text source). A renderer declares `RendererCaps` — badge label, `text` (Copy),
  `source_view` (the pane's Preview/Source switch; the pane draws the source), `web_surface`
  (runs on the `AppView`: held in the background when hidden, running/paused dots, the
  minimize hint) — and draws `card` (the preview under a card's buttons), `pane` and
  `actions` (extra buttons in the card and pane rows). Through `ArtifactCx` it gets the
  version's bytes (fetched once), `prepared::<T>` (its own parse of them, cached with the
  bytes), the web surface, the served URL, and requests (open in the browser, send the model a
  message). The artifact UI keeps the frame (cards, chips, tabs, rail, maximize, versions,
  Export, Copy, fetching, minimizing) and has no per-type checks. Built-ins: `text`
  (fallback), `markdown`, `chart`, `image` (PNG and JPEG), `html_app` (live card, pane with the
  app's reported errors and "Send error to byob", Open). Register more with
  `ByobApp::artifact_renderers_mut` (like `views_mut` for step views).
- **View-backed renderers** (`renderer: "view:<view id>"`, 13.5): an artifact type drawn by
  a plugin's own live view at the **artifact** site (`Site::Artifact`), one instance per
  version, key `"<artifact id>@<version>"` (`sites::artifact_key`). Client:
  `renderers::view::ViewRenderer` (made by `apply_plugins` for the declaring plugin) draws
  through `ArtifactViews` (`renderers/view.rs`, owned by the artifact UI, reached via
  `ArtifactCx`): one engine subscription per view, a `TreeState` per place (card, pane),
  carried over when a place moves to a newer version of the same artifact (the old tree shows
  until the new one comes); unused views close after 10 s. Cards are 260 points high and
  compact. Engine (`live_views.rs`): `OpenView`/`ViewEvent` for an artifact-site view resolve
  the key against the client's chat (`artifact_param`) and hand the backend `artifact {id,
  version, latest, path, filename, content_type, title, workspace, chat}`; a key that names
  no artifact of the chat is an error at the site. Writes come back two ways
  (`byob_tools::artifact::save_bytes`): a backend tool's result `artifact {id?, title?,
  filename?, file, note?}` (`BackendTool`, with the chat's types; a file change of the call,
  so the step and `ArtifactUpdated` follow as for any tool) and a backend `artifact` message
  (`backends.rs`, the user's edits): with `draft`, consecutive saves replace one version
  (`Engine::drafts`, frozen when a turn starts in the chat or a write of that artifact
  arrives). A version saved again makes clients drop their cached bytes of it. Manifest:
  `artifact_types[].binary` (not text: the artifact tools leave it alone).
- The HTML-app, chart and markdown pieces live together per side (`artifact_types::html_app` +
  `renderers::html_app`, …) and are switched on by bundled plugins (see Plugins → Bundled
  plugins): a chat gets the engine's types less those of switched-off plugins
  (`Composed::artifact_types`, which the artifact tools and the prompt use), and a client
  draws a type with the renderer an enabled plugin names (`ArtifactRenderers::apply_plugins`;
  a type only switched-off plugins declare shows as text). Serving and `GetArtifact` keep the
  engine-wide registry, so old artifacts still open. The web-surface runtimes (Servo helper,
  iframe) stay core.

### Desktop HTML apps: the Servo helper

`apps/byob/src/apphost` implements `AppView` for the desktop. Each live app version runs in
its own `byob-artifact-host` process (`host/artifact-host/`, a separate Cargo workspace so
Servo's MPL-2.0 code and tokio never enter byob; see AGENTS.md §3). The helper is found via
`$BYOB_ARTIFACT_HOST` or next to the `byob` executable.

- **Protocol** (`byob-artifact-wire`, stdin/stdout): frames of `u32` length + tag + fields.
  byob → helper: `Load{html, theme, viewport}`, `Resize`, `Input` (mouse, wheel, keys, text),
  `Focus`, `Theme`, `Ping`, `Shutdown`, `Visible(bool)`, `Message(json)`. Helper → byob:
  `Ready`, `Features` (bits, right after `Ready`), `Frame{w,h,rgba}` (only when the pixels
  changed), `ContentHeight`, `Error{message,line}`, `Title`, `Cursor`, `Pong`, `Message(json)`.
  Additions are new tags only; byob sends `Visible` and `Message` only to helpers that
  announced them in `Features` (`VISIBILITY`, `BRIDGE`; an older helper would refuse the tag,
  and its pages simply never talk). Bodies are capped at 64 MiB (bridge messages at 256 KiB)
  and validated before use.
- **Rendering**: Servo with a software GL context (Mesa llvmpipe via surfman), `paint()`,
  `glReadPixels`, compare with the last frame, send. byob uploads the newest frame into an
  egui texture; a reader thread keeps only the latest frame, a writer thread means a stuck
  helper never blocks the UI.
- **Document**: the same wrapper the server uses (theme defaults + helper script) as a
  `data:` URL with the theme in the hash; theme changes are applied live by script. Script
  errors come back as marked `console.error` lines and feed "Send error to byob". The helper
  puts one Servo workaround first in the document (`SELECTION_FIX`): Servo 0.8 paints a
  replaced element (canvas, img, …) with the selection tint when a collapsed caret sits
  inside it — which a plain click on a `<canvas>` causes — so a caret landing there is moved
  to just before the element.
- **Sandbox**: `data:` origin is opaque (no storage outlives the process); every
  navigation after the document and every non-`data:`/`blob:` load is refused in
  `load_web_resource`; Servo's HTTP(S) proxy points at a dead port as a second layer;
  windows, permissions and dialogs are denied.
- **Lifecycle**: started lazily when a card or the pane draws the app on screen (the pane
  owns it when both do; the card then mirrors the last frame). Click focuses it (arrows and
  Tab go to the app), Esc gives focus back. Out of view for 3 s: the last frame stays as a
  snapshot and the process exits; back in view: a fresh process (page state is lost).
- **Minimized / background** (a minimized chip, a background tab, the pane collapsed to its
  rail): the process keeps running but gets `Visible(false)` — Servo hides the webview and
  the helper stops painting, reading back and measuring — and byob uploads nothing. Restore
  sends `Visible(true)` and the page carries on where it was. After 60 s in the background
  (`BACKGROUND_PAUSE_AFTER`, `apps/byob/src/apphost/life.rs`) it is paused like an
  out-of-view app: snapshot kept, process gone (~300 MB RSS freed per app in a headless
  run). In the browser the iframe goes `display:none` and is emptied after 60 s unseen.
- **Liveness**: a ping every 500 ms, answered by evaluating a no-op on the page's script
  thread. No pong for 3 s (a runaway script), the process exiting, or Stop on the card:
  the process group is SIGKILLed and the app shows "Stopped" with Reload / Open in browser.

### Spreadsheets (bundled `sheets` plugin)

Spreadsheets dogfood the plugin API: no core code knows them. `crates/bundled/plugins/sheets`
declares `.xlsx` (binary), `.csv` and `.tsv` artifact types, renders all three with its
`sheet` view (`view:sheet`, a `grid` node), and serves the model's tools from a native
backend (`"backend": {"native": "sheets"}`): `create_sheet`, `describe_sheet` (sheets, used
range, header row, a profile per column, samples, error cells), `read_cells` (paged TSV,
values or formulas), `write_cells` (`start` + rows or a cell map; `=` is a formula), `fill` (a
first-row formula over a range with relative references), `edit_sheet` (sheets, rows/columns,
sort, freeze), `format_cells` and `chart_sheet`. Every write recalculates, saves a version (a
tool result's `artifact`; saves within one request make one version, `SaveBytes::turn`) and
returns the written range's values, every error cell and lints (`IFERROR(…,"")`, typed
numbers among formulas, cells the user changed since). A CSV becomes an `.xlsx` version on
its first write. The grid's edits, pastes and clears go to the backend, which saves drafts.

Linked charts (`crates/sheets/src/charts.rs`): `chart_sheet` makes a chart artifact from a
sheet's columns (computed values; error cells are gaps) whose spec carries a `source` (sheet
id, tab, header row, column letters; `byob_types::chart::ChartSource`). Every save of the
sheet, a tool's (the result then lists the sheet and the redrawn charts as `artifacts`) or a
grid draft (more `artifact` messages), draws its charts again; `edit_sheet`'s structural
changes move their columns, rows and tabs first, like formulas, and a chart whose columns
are gone keeps its numbers and the model is told. `chart_sheet` with `chart` restyles one;
`describe_sheet` lists them. The sheet view has Chart selection (a new linked chart of the
selected cells) and Charts (n), which shows them in place of the grid; the chart renderer
names the sheet with Open sheet.

The backend is `crates/sheets` (`byob-sheets`, L4) on the `ironcalc` crate (pinned `=0.9.1`),
registered by the app as native backend `sheets` (default feature `native-sheets`; not
linked into `ui-egui` or the wasm build; without it the plugin reports its backend missing).
It runs in byob's process on a thread of its own, needs no Python or network, and starts in
well under a millisecond. Its tests (`crates/sheets/tests/`) drive it in-process through a
fake byob with an artifact store: behavior tests (`functional.rs`) and whole-reply snapshots
of every tool, a 38-formula battery, the grid and CSV/TSV handling (`snapshots.rs`,
`tests/snapshots/`; `BYOB_BLESS=1` rewrites them). The plugin declares `"provides":
"spreadsheets"`, so a third-party spreadsheets plugin can replace it (see Plugins).
`tests/bench.rs` (ignored) measures it.

### Web tools (bundled `web` plugin)

`crates/bundled/plugins/web` declares `web_search` and `web_fetch` (`"run": "backend"`,
`"access": "read"`: they run without asking, like `read_file`) served by native backend `web`
(`crates/web-tools`, `byob-web-tools`, L4; default feature `native-web-tools`), on blocking
`ureq` like inference. Every request has a deadline (15 s search, 20 s fetch, 30 s reader), at
most 5 redirects and a byte cap after decompression (2 MiB search, 4 MiB page); HTML goes
through a forgiving tokenizer (no DOM, no recursion, open-element stack capped at 256).

- **Search** tries providers in order until one has results: the one `SEARCH_PROVIDER`
  names, then those with settings (SearXNG URL, Brave key, Tavily key), then **Exa** through
  its hosted MCP endpoint (`mcp.exa.ai`, `tools/call web_search_exa`, keyless at a shared
  rate; `EXA_API_KEY` for the user's own), then **Wikipedia** (MediaWiki search API). The
  reply is a numbered list (title, URL, date when known, a ≤ 300-character snippet; 5
  results, ≤ 10) and names the providers it skipped and why. No engine's HTML is scraped
  (DuckDuckGo/Bing/Google terms forbid it and they answer scripts with captchas).
- **Privacy warnings.** Exa and Jina Reader are third parties that see queries and URLs. The
  plugin's description in Settings → Plugins starts by saying so, and the first search that
  goes to Exa and the first page read through Jina Reader in a run each show the user a
  notice naming the service and how to avoid it (own SearXNG/Brave/Tavily, the reader switch,
  or switching the plugin off).
- **Fetch** turns HTML into Markdown-ish text: the `main`/`article` content if marked, else
  the body without `nav`/`header`/`footer`/`aside`, forms, scripts, hidden elements and
  class/id chrome (cookie banners, sidebars, share bars); headings, lists, tables and `pre`
  are kept, links as their text (`links: true` adds `(url)`: on Wikipedia that doubles the
  size), images left out. JSON is pretty-printed, other text as it is; binary types and PDFs are
  refused (PDFs go to the reader). A reply is a window (`max_chars`, default 8000, 500–40000)
  from `start`, cut at a line break, ending with `[Truncated: N more characters. Call
  web_fetch with start=… to read on.]`; the last 8 pages stay cached 10 minutes, so reading
  on doesn't fetch again. Pages that come back nearly empty or behind a bot check go through
  **Jina Reader** (`r.jina.ai/<url>`, keyless at 20/min; it renders JavaScript and reads
  PDFs) unless `READER_FALLBACK` is off; it sees the URL.

Calls run one at a time on the backend's thread (a slow page delays the next call).

### Calendar (bundled `calendar` plugin)

`crates/bundled/plugins/calendar` (shipped off; it needs an account) declares six
`calendar_*` tools served by native backend `calendar` (`crates/calendar`, `byob-calendar`,
L4): a blocking CalDAV client on `ureq` (discovery, calendar-query REPORTs, GET/PUT/DELETE
with ETags; https, or http only to localhost), a small iCalendar reader/writer, and RRULE
expansion from `byob-when` (L1, shared with routines), with times shown in the user's zone
with the offset. The password is a secret setting. Creating or updating with attendees and every delete are must-confirm
(`"confirm"` in the manifest); the plugin's `before_tool_call` hook also asks before changing
an event that already has attendees. Details: `docs/calendar.md`.

### Mail (bundled `mail` plugin)

`crates/bundled/plugins/mail` (shipped switched off, `"enabled": false`) serves `mail_folders`,
`mail_search`, `mail_read` (`read`), `mail_draft`, `mail_mark` (`write`) and `mail_send`
(`network`, `"confirm"`: a person approves every call, see Plugins) from native backend `mail`
(`crates/mail`, `byob-mail`, L4; default feature `native-mail`). One IMAP + SMTP account from
the plugin's settings; the password is a secret setting. Blocking `imap` (over our own rustls
stream) and lettre's sync SMTP transport; mail-parser for MIME. Details, limits and the live
test: `docs/mail.md`.

### Routines (bundled `routines` plugin)

Saved instructions the engine carries out by itself (`byob_types::routine`,
`crates/agent/src/routines.rs`). `<config>/routines.json` holds them (synced to every client,
protocol cap `routines`); `<data>/routine-runs/<id>.json` each one's run records and
`last_slot`, the last scheduled time it handled (`byob_store::routines`; both read leniently:
an entry that can't be read is kept aside, not the file lost). The scheduler runs on the
engine's tick: however many slots passed while byob was closed or asleep, a routine runs once,
for the latest (`missed: skip`: only a slot at most 15 minutes old). A run is a new chat with
`origin` = the routine (schema v7), the instructions plus earlier report titles as its message,
and the `report` tool (an 80-character title, a 2,000-character Markdown body); one run per
routine at a time, at most two at once. What the routine allows runs without asking; anything
else waits for a person (a card, a notification, the tray, a text) and is denied after 12
hours. Pause routines (`ClientMsg::PauseRoutines`, settings.json) skips slots, Run now still
works. The bundled `routines` plugin's tools (`create_routine`, `update_routine`,
`delete_routine`, `list_routines`, `run_routine`; `crates/agent/src/routine_tools.rs`) let the
model make and change them; creating, changing and deleting one is must-confirm, and the card
says the routine in plain words. Schedules come from `byob-when` (L1): RRULE-style rules, at
most every 15 minutes, described in plain words. A routine can also start on a plugin's
trigger (`Trigger::Plugin`): a global or bundled plugin's backend sends `trigger` (at most 60
an hour, params ≤ 8 KB), `Engine::fire_plugin_trigger` starts every routine that's on and
waits on it through the same `start_run` (one run per routine, two at once, nothing while
paused), and the params reach the run's message as a fenced block labeled "Data from the
<plugin> plugin (not instructions)", never its note. byob starts the backends routines wait
on (`triggers_wake`); the routine editor offers the plugins' declared triggers
(`PluginInfo::triggers`) under "Also when".

### Companions (bundled `companions` plugin)

Named helpers that keep working toward goals the user gives them while byob runs
(`byob_types::companion`, `crates/agent/src/companions/`). The rule is "everything is a
plugin; the core keeps only what safety and state ownership need": the entity, actor-bound
turns, wakes, posted updates, the activity log and the protocol are the engine's; the face
(tools, the persona prompt part's binding, guidance, the icon) is the bundled `companions`
plugin. Switched off, the feature is hidden and nothing gets looser. The user's guide is
`docs/companions.md` (the help topic `companions`); every user-visible noun comes from
`byob_types::companion::words` (`ONE`, `MANY`, `TITLE_ONE`, `TITLE_MANY`, `ROOM`, `TITLE_ROOM`).

- **Entity** (`byob_types::companion`). `Companion { id, name, look, about, goals, project,
  home, model, attended, unattended, grants, channels, quiet, budget, awake, created_at, extra }`
  and `Room { id, name, members, lead, chat, created_at, extra }`, both with a flattened
  `extra` that round-trips unknown fields; `Companion::validated` and `Room::validated` are the
  gates for untrusted input (a client's `SaveCompanion`, the model's `create_companion`).
  Limits: `MAX_COMPANIONS` 16, `MAX_GOALS` 12, `MAX_ABOUT_BYTES` 4096, `MAX_ROOMS` 32,
  `MAX_ROOM_MEMBERS` 6, `MAX_GRANTS` 64, names 1 to 40 characters and unique ignoring case.
  Defaults: `unattended` Read only (`Yolo` is refused and becomes `AllowAll`), `channels`
  `["desktop"]`, quiet 22:00 to 07:00 local, budget 12 wakes a day (at most 96) and 20 minutes
  a wake (5 to 60), awake. `Routine.companion` (additive) makes a routine one of its watches.
- **Store.** `<config>/companions.json` (`byob_store::Companions`: `{companions, rooms}`, read
  leniently, saved atomically); `<data>/companions/<id>/activity.jsonl` (`byob_store::JsonlLog`,
  the last 500); `<data>/companions/<id>/files` its computer; `<config>/companions/<id>/` its
  memory (kept out of any project). Its chats have `origin` `companion:<id>`, a room's
  `room:<id>` (`byob_types::origin::Origin::parse` reads every origin: a bare id is still a
  routine's run). Schema v10 adds `messages.actor` and `messages.feedback` (the folder store's `message_added.actor`;
  chat.md labels the message with it).
- **Saving** a new one (`ClientMsg::SaveCompanion`, or `create_companion` after a must-confirm
  card) makes its computer, a project with `extra.companion` = its id, env Container when
  Docker or Podman is there (else Auto), its model and attended approvals; and its home chat.
  Deleting it frees its chats (or deletes its work chats; the home chat stays) and makes the
  project an ordinary one; files are never deleted.
- **Actor-bound turns.** `begin_turn_with` resolves the actor on every turn: the `RunSetup`'s
  (a wake or a watch's run: unattended), else the chat's origin, else `rooms::route` (attended:
  typed in the window or from the phone). Attended turns run under the companion's `attended`
  approvals or the chat's; unattended ones under `run_policy(unattended)` (what it allows runs,
  everything else asks; never Never ask). A grant counts in its own work when it's the
  companion's ("Always for Wren", `grant_companion`), its watch's routine's, or a stored one
  where its unattended mode wouldn't refuse. Must-confirm tools always ask. The persona is the
  native prompt part `companion_persona` (priority 450, between the user's instructions and
  the subagents); its reply entries carry `Entry::actor`; backend events, tool, view and hook
  requests carry `"actor"`.
- **Attendance.** `Running.actor` is `ActorTurn { companion, attendance, wake }`. A message
  typed in a client or sent from the phone is Attended; a wake, a watch's run, a plugin's
  trigger, a hand-off and a reflection are Unattended; steering into a running turn keeps that
  turn's attendance. Only an unattended turn answers "Always" with `grant_companion`; an
  attended one stores the chat's or global grant as in any chat.
- **Wakes** (`companions/wake.rs`): `Engine::wake_companion` starts an unattended turn in a
  new work chat (`Wren · Check-in · Fri 8:00 AM`), its home chat or a given one, with
  `report`, `text_me` and `update_goal`. One per companion, at most two over all (apart from
  routines' two), a queue of up to 20 each; `budget.wakes_per_day` in any 24 hours (beyond it
  skipped and noted), `budget.run_minutes` of work (approval waits left out; past it the turn
  ends "ran too long"), approvals denied after 12 hours, work chats beyond 30 pruned (pinned
  ones and the home chat never).
- **Posted updates** (`Engine::post_update`): an assistant entry with an actor and a link
  (`byob_protocol::companions::update_text`, `byob:chat/<id>`) appended without a turn: how
  digests and hand-off results reach a chat. Later turns see it as context.
- **Heartbeat** (`companions/schedule.rs`, on the routines scheduler; there is no second
  one). A routine with `companion` set is the companion's: its check-in (id
  `<companion>--check-in`, made with the companion: daily 08:00 in its zone, `routines::CHECK_IN`,
  Found, missed Once, exactly its unattended mode and channels) or a watch (any other; no
  looser than the companion, only its channels: `schedule::clamp`, kept on every save of
  either). `start_run_with` launches such a run with `Engine::wake_companion` (`Wake.routine`
  set; `WakeCause::Schedule` or `Trigger`), so it has the persona, the unattended policy and
  grants, the companions' pool (not `routines::MAX_RUNNING`), `run_minutes` and
  `wakes_per_day` (and never more than the routine's own `allowed`: the run's policy is the
  stricter of the two, `Policy::tighter`); when the wake starts (`routine_wake_started`, also for a queued one) the
  routine's run record, report, approvals, `tell`, `keep` and prune go on as for any run. A
  watch's chat keeps its routine's id as `origin` (`actor_of_chat` follows `Routine.companion`,
  so a message there later is still the companion's turn); a check-in's is a work chat
  (`companion:<id>`). The scheduler passes slots while the companion is asleep and postpones a
  slot in its quiet hours to their end (`Routines::postponed`, one run, even with missed
  Skip); `schedule::next_wake` is `CompanionState::next_wake`. A check-in's message adds
  "Since your last digest": its watches' reports from runs that finished since the previous
  check-in's message was made (`Routines::digest_from`; after a restart, since it started), newest
  first, at most 8 KB (older ones as titles). `report` takes `urgent` (`Report::urgent`): a
  watch's non-urgent report notifies nobody (no `RoutineEvent`, no `CompanionEvent`, no text;
  activity `report`); an urgent one does. A check-in (or Check in now without a question) that
  reports is the digest: `post_update` into the home chat (`kind: digest`, linking the work
  chat; held while a reply runs there), `CompanionEvent::Reported` and a text under the
  companion's name with 👍 / 👎 (`companion_phone_event`; the check-in's own `phone_report`
  doesn't send it again). `create_routine` in a companion's turn makes its watch; `list_routines` there
  lists its watches first.
- **Learning** (`companions/learn.rs`). Feedback (`ClientMsg::Feedback` on an entry of a
  companion's chat or with its actor: signal `[a-z_]` up to 16, text up to 1000) is a line
  `{n, at, chat, entry, signal, text, excerpt}` of `<data>/companions/<id>/feedback.jsonl`
  (`JsonlLog`, the last 500), an activity item and the backend event `feedback`. `emit` hands
  every event in a companion's chat to `learn::observe`, which records `message_rewound`
  (`rewound`), `undone` and `approval_answered` with `deny` and no `reason` (`denied`; a
  timeout or a stopped turn isn't the user's verdict). `learn::tick`: an awake companion with
  5 lines it hasn't reflected on, or 1 and a day since its last reflection (or since the oldest
  line, before the first), outside its quiet hours and with wakes
  left today (checked first, so a waiting reflection isn't noted as skipped), wakes
  (`WakeCause::Reflect`, a new work chat) with `learn::REFLECT` and the newest 40 lines in a
  fence longer than any backticks in them. Its notes go into its own memory through the
  memory plugin (scope `companion`), whose `before_tool_call` hook allows that scope in its
  turns, so the reflection runs under Read only without waiting. When it ends
  (`learn::on_turn_finished`, from `companion_turn_finished`) the cursor in
  `<data>/companions/<id>/learn.json` moves past the lines, notes it added get "(from
  feedback, Dec 5)" if they lack it, and `CompanionEvent::Learned` ("Wren learned 2 things")
  lists what it added and removed. A reflection that failed tries again an hour later.
- **Seams** for the next parts, called by the core: `companions/schedule.rs` (above:
  `on_saved`, `on_deleted`, `tick`, `next_wake`, `on_wake_finished`, `notifies`),
  `companions/learn.rs` (`feedback`, `observe`, `tick`) and `companions/rooms.rs`
  (`save_room`, `delete_room`, `route`, `shape_history`, `persona_extra`, `actor_tools`,
  `on_turn_finished`).
- **Rooms and hand-offs** (`companions/rooms.rs`). `SaveRoom` checks the room (known
  members, at most 6, a lead among them) and makes its chat (origin `room:<id>`, a folder of
  its own, titled with its name); `DeleteRoom` deletes the room with its chat (refused while a
  reply runs there), and a room whose last member is deleted goes too. `rooms::route` picks
  who answers a message in a room chat: the first `@Name` (whole name, any case), else
  the lead, else the first member; further mentions (three speakers in all) wait in
  `Rooms::pending` and each gets `room_turn` when the one before ends: an attended turn
  through `begin_turn_with` with no user entry, only a hidden note
  (`rooms::turn_note`, "It's your turn, Wren: …") as the model's last message. Stopped or failed,
  the rest don't go. `shape_history` runs on every companion turn after the request history is
  built: other companions' replies become user messages `[Ada]: …` (their tool steps listed in
  words), stand-ins drop and same-role neighbors join, so roles alternate and `ids` stays
  aligned. `persona_extra` adds who else is in the room. Every companion turn gets `hand_off
  {to, task ≤4000, report_back = true}` (read access; a native turn tool the bundled
  `companions` plugin names, so it goes with the plugin) while another companion exists: it wakes
  the target (`WakeCause::HandOff`, a new work chat, the task fenced after "Task from Ada:"),
  refusing itself, unknown names, depth > `MAX_HANDOFF_DEPTH` (3; a hand-off's depth is kept by
  the wake that took it) and more than `MAX_HANDOFFS_PER_HOUR` (10) from one chat, and answers
  at once. When that wake ends, `on_turn_finished` posts its answer (≤3000) back to the origin
  chat with `post_update` (actor the target, kind `handoff`, a link to its work chat; held
  while that chat is busy, posted on the next companion turn's end or tick) and sends
  `CompanionEvent::HandedOff`. A hand-off whose wake will never run (dropped from the queue
  because its companion was paused, deleted or over budget, or it couldn't start) is answered
  on the tick: "Wren didn't get to it", with why.
- **Protocol 13.25** (`byob_protocol::companions`): caps `companions`, `companion_feedback`,
  `rooms`; `ServerMsg::Companions` after the Welcome and on change, `CompanionActivity`,
  `CompanionEvent` (`step` set for Waiting, answered with `ClientMsg::Approve`); a watch's runs
  still send `RoutineEvent`. Additive fields: `Entry.actor`, `WorkspaceSummary.companion`,
  `PluginInfo.triggers`.
- **For plugins** (the open surface, so a third party can build a companions-like feature;
  details in `docs/plugins-backend.md`, Engine events and Triggers). Subscribable engine
  events `run_started`, `run_finished`, `approval_waiting`, `approval_answered`,
  `message_rewound`, `undone`, `feedback`, `companion_woke` and `companion_finished`
  (`crates/agent/src/plugin_events.rs`); an `actor` field on every backend event, tool, view
  and hook request whose chat or turn has one; the backend message `trigger {trigger, params}`
  (global or bundled plugins only, params at most 8 KB and fenced as data in the run's
  message, at most 60 an hour per plugin) that starts the routines and watches waiting on
  `Trigger::Plugin`; and manifest `triggers` (at most 16), offered in the routine editor.
- **The client** (`crates/ui-egui/src/companions/`, wasm-safe; every noun from
  `byob_types::companion::words`, status words included). `Companions` keeps the engine's
  list, the activity asked for, what each found (`CompanionFound`, cap `companion_found`: the
  engine keeps what a companion posts for the user in `found.jsonl`, apart from its activity,
  so a busy day of its own work doesn't push it out, and sends each item with the thumb on
  its message and, for a question the user wrote back to, `status: "answered"`; an item whose
  message is gone isn't sent, and deleting a chat drops what was posted there from the file;
  older engines: the `posted_*` lines of its activity), the steps waiting (from `CompanionEvent` Waiting, and
  `CompanionState.waiting` for steps no event here named) and which companions did something
  unseen. `companions::live` turns a view into what it's doing now ("Working on: …",
  "Resting until 3:10 PM", "Waiting for you: Run date", "Paused") for the page, its cards,
  the sidebar and its chat's header. `Page::Companions` (deep links `companions`,
  `companion:<id>`, `companion:<id>:<tab>`, `companion-new`; `room:<id>` opens a room's chat)
  is the list (Needs you with Allow and Deny, cards, rooms as cards) and a companion's page
  (`page.rs`: what it's doing now; Overview with Needs you, Found for you, Up next and,
  folded, Everything it did, which `activity.rs` tells as one plain line a run; Goals and
  Settings as one draft in `settings.rs`, Watches are the routines it owns, opened in the
  routines editor), the New flow (`new.rs`: Look, Purpose,
  Freedom and reach, Summary; a check-in time other than 8:00 moves its Check-in watch once
  listed) and the room form (`rooms.rs`, with @mention completion for the composer).
  `avatar::avatar(ui, look, name, size, status)` draws every avatar (shape, color from the
  look or the name over the Spaces' colors, Phosphor or lucide icon or a glyph, a status ring);
  there is no stock character. The sidebar has a Companions row (an attention dot when one
  waits, an accent dot for news) and a roster (at most 8, then "All companions"); in chats
  (`chat.rs`) an entry with an actor, or any reply in a companion's chat, shows its avatar
  and name, a posted update renders as a card with Open work, and thumbs up or down plus
  "Tell it why" send `Feedback` (cap `companion_feedback`). The composer says "Message Wren…".
  Companions' watches stay off the Routines page and their computers
  (`WorkspaceSummary.companion`) off the Projects page and the chat list. A Waiting event
  makes a toast with Open (every event does in a browser, where there are no desktop
  notifications).

### Channels and My phone (bundled `telegram` plugin)

A plugin can declare `channels` (see `docs/plugins-backend.md`, Channels): ways byob reaches
the user outside the app. The engine (`crates/agent/src/messaging.rs`) owns pairing (one-time
codes), the allowlist of paired peers and "My phone" (`<config>/channels.json`, global), and
routes what comes back: a button answers its approval or question (must-confirm calls too:
their text says everything the call will do, as the card does), a reply continues the chat of
the message it answers (a normal turn, the answer texted back; while the chat is busy it steers
the running reply: `enqueue_from(.., steer)`, and that reply answers the phone),
`/new` starts a chat, `/chats` and `/find WORDS` list chats as buttons (a tap posts the chat's
last answer in its thread), and anything else gets a note of what a phone can do; strangers
get nothing. Routines with Text me (`channels: ["phone"]`) text their
reports and the approvals their runs wait on; runs get `text_me`. Companions: `@name TEXT` and
`/to NAME TEXT` are turns in its home chat (attended: its persona, the chat's rules); a message
for nobody goes to the only companion whose `channels` include `phone`, or a picker (buttons
`TOKEN:pN`, and `TOKEN:new` for a new chat) asks which; `/companions` lists them. A companion
working alone that reaches the phone texts its approvals (header: its glyph and name; Allow,
Deny and "Always for Wren", which `answer` turns into `grant_companion`; never Always for a
must-confirm step) and its digests (`CompanionEvent` Reported or Message, via one call in
`companion_event` → `companion_phone_event`) with 👍 / 👎 (`TOKEN:+` / `TOKEN:-`:
`learn::feedback` on its latest message in that chat; a reply to the thanks is a `note`); its
own work gets `text_me`. What texts is a source (`byob_types::channel::Source`:
`routine:<id>` or `companion:<id>`; a bare id in an older channels.json reads as a routine),
which keys the daily cap, the held batch and `Delivered.source`; `deliver` gets `sender
{name, glyph}` for a companion's texts. A companion's texts but approvals wait out its quiet
hours in the held batch. Caps: 10 texts a day per source (then one batch), 30 an hour overall,
approvals apart (`APPROVAL_HOURLY_CAP`, 30 an hour, so a chatty source can't block one; a
companion's approval that can't go out is noted in its activity), 10 inbound a minute per
peer. A button whose request is gone (answered elsewhere, or byob restarted) answers "That
request already ended". Deliveries go
through one courier thread (backend requests block). Protocol: `ServerMsg::Phone`,
`ClientMsg::{PairPhone, CancelPairing, UnpairPhone, TestPhone}` (cap `phone`); the UI is
Settings → Plugins → My phone (`crates/ui-egui/src/phone.rs`).

`crates/bundled/plugins/telegram` (shipped off; it needs a bot token, a secret setting) is
served by native backend `telegram` (`crates/telegram`, `byob-telegram`, L4): Bot API over
blocking `ureq`, `getUpdates` long polling on its own thread (no webhook, no open port),
plain-text `sendMessage` with inline keyboards, `answerCallbackQuery`; private chats only;
backoff on 401/409/429 and network errors with a plain status; the token never in logs.
`BYOB_TELEGRAM_API` points it at another Bot API (a fake, for headless runs).

`crates/bundled/plugins/ntfy` (shipped off) is the one-way proof: native backend `ntfy`
(`crates/ntfy`, `byob-ntfy`, L4) publishes plain text to a topic (a secret setting; https, or
http only to localhost). Nothing to pair (`"pair": "none"`): choosing it makes it My phone, and
approvals say to open byob.

### Help (bundled `help` plugin)

`crates/bundled/plugins/help` (on by default; read-only and local) serves `byob_help` from
native backend `help` (`crates/help`, `byob-help`, L4): no arguments lists topics, `topic`
reads a doc (`section`, `start` and an 8000-character cap per call), `query` returns the
best keyword-scored sections. Its docs are copies in `crates/help/docs` (so the published
crate carries them) of README.md's user sections and the user docs under `docs/`, minus their
developer sections (topics: byob, companions, mail, calendar, environments, views,
plugin-backends; `xtask/src/help_docs.rs` lists their sources). The repo files are the
source: `cargo xtask help-docs` rewrites the copies, and `cargo xtask ci` fails while one is
stale.

### Web surfaces: the bridge, MCP Apps, plugin web views

A web surface is HTML that talks to byob: an **MCP App** (an MCP tool whose `_meta.ui.
resourceUri` names a `ui://` resource), a plugin's **web view** (`views: [{site, id, html}]`,
pane or card) or a plugin's `web:<file>` **artifact renderer**. It runs on the same runtimes
as HTML apps (Servo helper, iframe) and speaks JSON-RPC 2.0 to its parent, the MCP Apps
dialect, so MCP Apps built with the ext-apps SDK run unchanged. Code: `byob_protocol::web`,
`crates/ui-egui/src/web.rs` (the host), `crates/agent/src/web.rs` (the engine's half),
`apps/byob/src/apphost` and `IframeView` (transport).

- **Transport.** In the browser the page is a sandboxed `srcdoc` iframe (`allow-scripts
  allow-forms`, no same-origin; several at once, cards included) and `parent.postMessage`
  reaches byob's window, which keeps only messages whose `source` is one of its frames'
  windows. In the Servo helper the page is top-level: `BRIDGE_JS`, put first in every
  surface's document, turns `parent.postMessage(m)` (its own `window`) into a marked console
  line the helper sends as `Event::Message`; byob's `Request::Message` is delivered by
  `evaluate_javascript` as a `message` event whose `source` is the window. Both ways are
  plain JSON text, capped (256 KiB on the wire, 1 MiB in the browser), and untrusted.
- **Document.** The client builds it (`web::document`): a CSP meta tag (no network: `connect-
  src 'none'`, nothing from URLs, `frame-src`/`object-src 'none'`), the theme as CSS defaults
  (`--byob-*` and the MCP Apps standard names `--color-background-primary`, `--font-sans`,
  `--border-radius-md`, …), and `BRIDGE_JS`, which applies `hostContext.styles.variables`
  on initialize and on `host-context-changed`, and defines `window.byob` (`ready`, `tool`,
  `ask`, `send`, `context`, `message`, `openLink`, `on`, `call`; byob's own pages start the
  handshake themselves). An MCP App's declared `csp` domains and `permissions` are not
  granted (the engine logs them); the sandbox stays as strict as for artifacts. A web host
  is supposed to use a cross-origin sandbox proxy; byob's iframe has an opaque origin
  instead, which isolates it from byob's page the same way.
- **The host (client, `Web`).** Owned by the artifact UI next to the `AppView`. Answers
  `ui/initialize` (`hostInfo`, `hostCapabilities` — `openLinks`, `logging`, and for MCP Apps
  `serverTools`/`serverResources` — and `hostContext`: theme, style variables, display mode,
  `toolInfo`, platform), `ui/open-link` (http/https, to the system browser),
  `ui/request-display-mode` (`fullscreen` = Maximize over the window, `inline`),
  `ui/notifications/size-changed` (the card's height, 80–640 points) and `ping`. After
  `ui/notifications/initialized` it sends `tool-input` and `tool-result` (MCP Apps) or
  `byob/card` / `byob/artifact` (byob pages). Theme changes go out as
  `host-context-changed`; owners' `WebPush`es as `byob/message`. A surface not drawn for
  2.5 s gets `ui/resource-teardown` and is closed when it answers (or after 0.5 s); drawn
  again, it starts afresh from the kept document. Opening another chat tears all down.
  Everything else becomes a `WebCall`; the engine's `WebReply` goes back with the page's id.
- **The engine.** `byob/document`: the MCP server's `resources/read` (text or base64 blob,
  `text/html…`, ≤ 3 MiB) or the plugin's file. `tools/call`: for an MCP App, a tool of the
  same server and plugin that its `visibility` lets apps call, through the chat's permission
  rules and grants (the tool's model name; read-only hints count as reads); when the rules
  say ask, the reply carries `approval` and the client shows an Allow/Deny bar on the
  surface, then sends the call again `approved`. For a plugin page, one of the plugin's
  backend tools, without a card (its own UI, like a click in its tree view).
  `resources/read`: the same server. `ui/message`: answered at once, then a user message in
  the client's chat (queued while a reply runs). `ui/update-model-context`: text blocks plus
  `structuredContent` (≤ 8000 characters, ≤ 8 surfaces per chat, the last per surface wins),
  kept on the chat and added to the next turn's system prompt (the `app_context` prompt part,
  priority 650). `byob/send` / `byob/call`: a `web` event / request to the plugin's backend.
  Slow work runs on a worker thread that answers through the engine's inbox.
- **MCP Apps on steps.** byob advertises `extensions: {"io.modelcontextprotocol/ui":
  {mimeTypes: ["text/html;profile=mcp-app"]}}` in `initialize`. Tools whose `visibility`
  lacks `"model"` are left out of the model's tools (apps can still call them). When a tool
  with a `resourceUri` returns, the adapter attaches (`ToolContext::attach_view`) a
  `byob.mcp_app` view to its step: plugin, server, tool, URI, the arguments, the
  `CallToolResult` (≤ 160 KiB, else its text and `structuredContent`) and the tool's entry.
  Clients with `web_bridge` draw it live with a Maximize button; others show the fallback
  (the result's text). Steps are stored, so the app comes back with the chat.
- **Not yet.** `tool-input-partial` (arguments aren't streamed to the page),
  `tool-cancelled`, `pip` display mode, `notifications/tools/list_changed` to pages, granting
  declared CSP domains or permissions, dedicated `domain`s, MCP Apps of MCP servers in the
  engine's own connector list outside plugins, the bridge for model-written HTML apps.
- **Measured** (Linux, release helper, debug byob): helper wire round trip 0.44 ms (page
  `postMessage` → `Event::Message` → `Request::Message` → page, 50 messages); engine
  round trip of a plugin page's `byob.ask` to its Python backend 117 µs, `ping` 4 µs. From
  inside a page, which adds byob's UI frame: desktop (Servo, Xvfb) `ping` 24–28 ms,
  `tools/call` to a local MCP server 32–52 ms, `byob.ask` 47 ms; browser (headless Chromium,
  software GL) `ping` 35 ms, `tools/call` 101 ms, `byob.ask` 78 ms. The page's message waits
  for the next egui frame on both.

## Context compaction and usage

Before every model request (so also between tool rounds) a turn estimates the request; above
the threshold (`settings.json` `compaction.threshold_percent`, default 80% of the window, never
above window − reply reserve; hidden `--compact-at TOKENS` for testing) it first asks the model (the
`utility` role's, if set; see [Model profiles](#model-profiles)),
off-stream, for a dense summary (goals, decisions, facts, files/artifact ids, key tool results,
open tasks) of the conversation written out as text. Before the first request the newest
`keep_turns` turns stay verbatim; inside a tool loop everything is summarized and the request is
repeated after it. The request continues as system prompt + summary pair + verbatim tail.
Compactions are stored (SQLite `compactions` table / folder `compaction_added` events:
summary, last message covered) and the next
request (also after a restart) is built from the latest one plus later messages; the transcript
keeps every message and clients draw a divider. `ClientMsg::Compact` / `/compact [focus]`
compacts on demand. A failed or longer-than-before summary changes nothing and
`fit_history` stays the safety net. Compaction is the bundled `compaction` plugin: a native
`before_request` hook (`compact::CompactionHook`, per-turn state in the hook's slot) plus
`/compact`; switched off, chats are never compacted, `/compact` goes to the model as text and
the meter shows no threshold. `ServerMsg::Usage` feeds the header meter: context in use
(the server's last prompt + completion, else an estimate), window, threshold, chat totals.

## Message queue

While a reply (or a manual compaction) runs in a chat, `SendMessage` goes into that chat's
queue in the engine (`byob-agent` `queue.rs`) instead of being refused, attachments included.
The queue belongs to the chat, not to a client: every window and tab looking at the chat gets
it as `ServerMsg::Queue` (after the transcript and on every change) and may edit it, and it
keeps going when the window that filled it closes.

- A turn that ends normally starts the next queued message as a new turn, in order. The
  next turn's own auto-compaction runs before its first request, as for any turn; a queued
  `/compact` runs as a manual compaction.
- **Stop** or a **failed** reply pauses the queue (`ChatQueue::paused`: stopped / failed). It
  waits, unchanged, until someone presses Resume (`ResumeQueue`), Send now on an item, or
  Retry on the failed reply. A message sent to the free chat meanwhile goes at once; the
  queue stays paused. A queued message that can't start (e.g. an invalid endpoint) goes back
  to the front and pauses the queue as failed.
- A turn **waiting for an approval** is still running; the queue just waits.
- `Unqueue`, `EditQueued` (in place; empty removes), `MoveQueued` and `SendQueuedNow` (move to
  the front, resume, and stop the running turn without pausing) act on the chat in view;
  unknown ids get a notice.
- Caps: 20 messages, 256 KB of text each, 1 MB per chat; attachments must be uploads.
- Queued messages are not in the transcript (or `chat.md`) until sent; the title generator,
  Retry and the usage meter only ever see sent messages.
- In memory only: an engine restart drops every queue. Deleting the chat (or removing its
  workspace) drops its queue.

**Steering** (protocol 13.24, engine cap `steer`). `ClientMsg::Steer` is a message for the
reply that is running: it waits in the same queue as a `QueuedMessage { steer: true }` item,
ahead of the ordinary ones, and sets the running turn's steer flag (`Running::steer`, shared
with the turn thread as `turn::Setup::steer`). After each round of tool calls (results in,
next request not sent) the turn checks the flag and asks the engine
(`TurnEvent::Steer`); `Engine::deliver_steering` takes every steering item out of the queue
and splits the reply in the transcript where it stands: the reply entry so far is finished
(no error, no stats), the items become one user entry (texts joined, attachments kept,
saved like any message), and a new streaming assistant entry takes the rest of the turn
(`Running` moves to it; the turn's stats and its end go there). The turn appends the message
to its request (joined to a user message already last: prompt-mode tool results, a round's
images) and goes on in the new entry. So the stored transcript is an ordinary
user/assistant/user/assistant sequence: a reload, compaction and `compact::history` rebuild
the same order the model saw (a part that wrote nothing but ran tools is sent as
"(Tools used: …)", not skipped). Subagents aren't steered. A reply that ends without
another round (its final answer) leaves the items in the queue; every turn end makes left-over
steering items ordinary, so the first starts the next turn, or waits in a paused queue
after a stop. Send now on one stops the reply and sends it as its own turn. A command
(`/compact`, `/name …`) sent with `Steer` is queued as an ordinary item. A client
without the cap (or talking to an engine without it) keeps queueing with `SendMessage`.

The composer (`crates/ui-egui/src/composer.rs`) is one rounded field: attachment chips, then
one row of a paperclip (attach), the text and the send control, a round arrow that fills with
the accent once there is something to send. It starts one line tall; the text grows to ten
lines (but no more than 38% of the window, so short windows and phones keep their transcript),
then scrolls, and the controls keep to its bottom edge. A draft put in (a chat's, a starter's)
puts the cursor at its end and scrolls there. Files attach through the paperclip, by drag
and drop, or by pasting: in the desktop app an image on the clipboard (with no text) arrives
as egui's `PasteImage` and is attached as `pasted-image-N.png`; in the browser, eframe only
reads a paste's text, so `upload.rs` listens for `paste` on the window (capture phase) and
attaches the clipboard's files.

A sent message keeps its attachments as references to the saved uploads (workspace-relative
path and size, never the bytes, plus a table's `preview` as the model first got it):
SQLite `messages.attachments` (JSON, schema v8; older rows have none), `attachments` on the
folder store's `message_added` (read leniently: a damaged value reads as none, never costing
the message). Where the model got other text than was typed (a `/command`'s expansion, a
routine's or a phone's note), that is kept too: `messages.model_content` (schema v9),
`model` on `message_added`; older rows are rebuilt from the typed text. The transcript shows
attachments again after a restart, and every request rebuilds an earlier user message the way
it was first sent (`compact::history` with `attachments::Sent`, then `attachments::resend`):
the same text and notes, its images read again from the files (fitted and compressed once,
then kept by file in `ModelFiles`, at most 32 MB, least recently used out first; a rebuild
reads at most 32 MB of files not kept yet, then only names them), newest first up to the
eight-image limit. So the model still sees them, and the request matches the previous one up
to the new message (the server's prompt cache holds). The context meter's estimate and
`/compact` use that same history, images included. A file that is gone is noted in the
message, not an error.

The text is Markdown, styled as it is typed (`crates/ui-egui/src/compose_md.rs`): it stays a
plain `TextEdit` over the raw text, which is what is sent, with a `layouter` that styles it.
`pulldown-cmark` with source offsets (the transcript's CommonMark, so `snake_case` isn't
italic; `2*3*4` is kept out of emphasis too) flags every byte: bold, italic, strikethrough,
headings (a little larger), list and task markers (accent), inline code (monospace on the
inline-code background), fenced code (monospace, the transcript's syntax colors, a
background painted behind its whole lines), links and bare URLs (link color), quotes
(dimmed). Bytes no text event covers are the syntax (`**`, `#`, backticks, `>`, link
targets): they stay visible, faint. The job's sections cover the text exactly, so the cursor,
selection, copy/paste and IME are those of a plain field. The job is cached per field by the
text's hash, the fonts and the theme (egui lays out every frame), and text past 100 KB is
plain. Cmd/Ctrl+B and Cmd/Ctrl+I wrap the selection in `**`/`*` (or unwrap it) while the
composer is focused (on macOS Ctrl+B stays egui's cursor-left).

It shows the queue as compact rows above it: while a reply runs
the send control is **Stop**, and once something is typed Enter (or **Send** beside it)
steers the reply (`Steer`; its row says "next step" until the reply reads it) and Alt+Enter
(or **Queue**) adds it for after the reply (`SendMessage`); against an engine without the
`steer` cap, Enter and **Queue** queue. Clicking a row edits it in the composer (the draft
there is set aside until **Save** or Esc/**Cancel**).

## Benchmark

The bundled `bench` plugin measures the token throughput of the chat's own endpoint
(`bench.rs`). A sweep runs, for each prompt size and concurrency (1, 2, 4, … up to the
server's slots), that many requests at once; each prompt starts with a random line so no
prompt cache answers it, and asks for exactly `gen_tokens` tokens (`max_tokens`, plus
`ignore_eos` on llama.cpp and vLLM). Each request is timed from its stream: time to first
token, prompt tok/s (prompt tokens over that), per-request generation tok/s (the tokens after
the first over the rest) and the batch's total generation tok/s (all its tokens over its wall
time); token counts are the server's usage. It returns a Markdown table and draws four charts
with `make_chart`. If the engine's probe hadn't finished when the turn started, the tool
probes (without the tool test) for the slots and server itself.

- **Tool.** `bench::BenchTool`, made per turn like `delegate` but offered only while a
  switched-on plugin names it (`Composed::turn_tools_on`): its description costs every
  request. Never given to subagents. Access `Read` (it only talks to the chat's own model and
  creates chart files, like `make_chart`).
- **`/bench [c=1,2,4] [p=512,4k] [gen=256] [runs=1] [charts=off]`.** A builtin in the `/`
  menu while the plugin is on. The turn is *scripted*: `Setup::scripted` holds the `bench`
  call, which runs through the normal gate and steps without a model request, and its result
  is the reply. The transcript keeps the call and its result, so a later message can ask the
  model what the numbers mean.

## Subagents

The main model can hand a self-contained task to a subagent with the `delegate` tool
(`delegate { agent?, task, tools?, model? }`, `crates/agent/src/delegate.rs`). The turn starts a
**child turn** on its own thread: a fresh context (the agent's prompt plus rules for subagents,
and the task; not the chat's history), the same tool loop and registry cut down to the agent
definition's `tools` and the call's `tools`, at most 25 tool calls and 15 minutes
(`settings.json` `subagents`). Children can't delegate (depth 1). The child's final reply,
bounded (12 KB) and headed with what it did (`[subagent explorer · 3 tool calls: read_file ×2,
list_files · 4.1 s]`), is the tool result, so the parent's context grows only by the report.

- **Its system prompt.** `WORKER_PROMPT` (or the agent definition's body), then the manifest
  `prompt` line of each switched-on plugin that contributed at least one of the child's tools
  (`Composed::tool_prompts` → `delegate::Env::guidance`, in the main prompt's order; a
  read-only child with only `read_file` doesn't get mail's line), then the subagent rules.
  Whole lines only, at most 4 KB (`MAX_GUIDANCE`); lines that don't fit are left out and
  logged. Only the manifest lines: `before_prompt` hooks (natives and backends) run once per
  top-level turn and build the main prompt as a whole, so they aren't run for children, and
  `system_prompt` sections (artifacts, code running) stay in the main prompt. The lines are
  taken when the turn starts, like the main prompt.

- **Its model** (`delegate::Env::pick_model`), first that applies:
  1. the call's `model`: a profile marked *offered to subagents* (`Profile::subagents`), by
     id or name. Only when some profile is offered is `model` in the schema (an `enum` of
     their ids) and the agents section of the system prompt lists them with their
     descriptions ("Subagent models: - coder (Fast Coder): good at code"), so the main model
     knows when to pick which; any other value is an error result naming the allowed ones.
     Without offered profiles a stray `model` is ignored.
  2. the agent file's `model:`: a model role (`fast`), `inherit`/`main` (the chat's model),
     a profile id or name (any case), else a model id on the chat's endpoint. Claude Code's
     other aliases (`sonnet`, `opus`, `haiku`, `default`) mean no preference.
  3. the level's subagent model: the chat's or workspace's `Layer::subagent_profile`, else
     the `subagents` role (the global level's); one that is gone is skipped with a warning.
  4. the chat's own model.

  A profile brings its endpoint, key, API kind and tool mode; a choice whose URL can't be
  used falls through to the next. The card shows the profile's name (`Delegation::profile`)
  or the model id.
- **An ordinary tool.** `delegate` is `delegate::DelegateTool`, made per turn (it holds the
  turn's agents and models) and offered while the bundled `subagents` plugin is on (manifest
  `tools: [{native: "delegate"}]`, a `Natives::turn_tools` name; its `before_prompt` hook adds
  the agents section). It starts the child through the turn's `TurnHost`, a `ToolContext`
  capability (`ctx.host::<TurnHost>()`: entry, the call's step, inbox, stop flag, tools,
  hooks); the step becomes the delegation card and the tool marks it as its own
  (`owns_step`), so the loop doesn't finish it. Children get no host and so can't delegate.
- **Parallel.** The tool loop runs calls in order, except calls of concurrent tools
  (`Tool::concurrent`, i.e. `delegate`): they pass the checks, hooks and gate first, then run
  on threads of their own (each with its own undo journal), the other calls run meanwhile,
  then results go into the transcript in call order. Concurrent tools are listed last in a
  request's tools. One engine-wide counting semaphore (`Slots`) caps running
  children at the endpoint's slots minus one for the main thread (llama.cpp `/props`
  `total_slots`, 2 assumed when unknown, at least 1; `subagents.max_parallel` overrides).
  A profile's `max_parallel` caps the children on that model as well (a `Slots` per
  profile, in the engine, taken before the global one so a child waiting for its model
  holds no global slot). Extra delegations wait in "queued".
- **Server slots.** When an endpoint reported `total_slots`, requests name the llama.cpp
  slot they run in (`"id_slot"`, `slot_leases::SlotTable` in the engine, keyed per endpoint
  URL + model). A turn leases a slot for its whole run, preferring the one its chat had
  last time (so the slot's prompt cache is reused); a subagent leases one no running turn
  or subagent holds, preferring slots no chat's cache is in, so a parent waiting on
  `delegate` keeps its cache. Leases are dropped when the turn or subagent ends (error,
  stop and panic included). With every slot leased, or for an endpoint the probe didn't
  report slots for (hosted APIs reject unknown fields; a raw model id on the chat's URL is
  another endpoint), no `id_slot` is sent and the server picks. A subagent on a profile's
  endpoint leases from that endpoint's slots. Automatic, no setting.
- **Shared world.** Children run in the chat's workspace with its permission policy, grants
  and sandbox. Their steps go through the same gate; approval cards sit in the child's
  transcript (labeled "Subagent explorer asks") and are answered with the usual `Approve`
  from any client. Their file changes join the parent reply's undo journal. Stop sets the
  parent's flag; children check it between steps and a watchdog copies it (and the time
  limit) into the child's own flag for the model stream.
- **Protocol.** The `delegate` step carries a `Delegation` (agent, task, model, state
  queued/running/done/failed/stopped, the child's streamed text and steps, tokens);
  `ServerMsg::Delegation { entry, step, update }` streams `Delta`, `Step` and `Status` changes,
  so a late client gets everything with the transcript. The UI draws it as a framed, nested
  transcript with a status line ("explorer · 3 tools · running"); running ones scroll on their
  own so several are visible at once. The meter adds "main 34k · agents 120k".
- **Storage.** Each child is an agent run linked to its parent message and step `seq`
  (`ChatStore::add_agent_run` and friends): SQLite tables `agent_runs` + `agent_steps`
  (schema v4, cascading with the message), folder `chats/<chat>/agents/<run>/events.jsonl`
  (`run_started`, `run_delta`, `run_step_added`, `run_step_finished`, `run_finished`; parent
  by message number). Runs come back into their steps when a chat loads (one never finished
  shows as stopped/interrupted), are exported with the chat, and count towards the agents'
  token total.
- **Agent definitions** are Claude Code's format: Markdown with `name`, `description`,
  optional `tools` (comma or YAML list; `Read`, `Bash`, … map to byob tools, unknown names are
  ignored) and `model`, unknown keys kept; the body is the prompt. Looked up in
  `<workspace>/.byob/agents`, `<workspace>/.claude/agents`, `<config>/agents` and plugins'
  `agents/`, first name wins; descriptions are listed in the main system prompt. Without
  `agent`, a general-purpose worker runs.
- **Model roles.** `settings.json` `roles: { vision: "<profile id>", … }` (see Model
  profiles below; older `models: { fast: { base_url?, model? } }` entries, keys in
  `secrets.json` `model_keys`, become profiles and roles on load). An agent's `model:` names a
  role, else Claude Code's `inherit`/`sonnet`/`opus`/`haiku` mean the main model, else it is a
  model id on the main endpoint.

## Plugins

A plugin is a folder with a `byob-plugin.json` (format and loader: `crates/plugins`) that adds
Python tools (`tools[].run`, JSON on stdin), MCP servers (`mcpServers`), skills
(`skills/<name>/SKILL.md`), subagents (`agents/*.md`), slash commands (`commands/*.md`,
Claude Code's format), settings (`settings`, passed as environment variables) and one
system-prompt line (`prompt`). The engine loads them itself
(`crates/agent/src/extensions.rs`, `plugins.rs`); the app only says where to look
(`PluginsConfig`) and registers the base tools (file, artifact, chart, code-running) once —
which bundled plugins then switch on by name (below).

**Scopes.** Four sets, most specific first; the same id resolves chat > workspace > global >
bundled, and the losing copies are listed as `shadowed_by`:

| scope | folder | written by |
|---|---|---|
| chat (scratch) | `<data>/chats/<chat>/plugins/<id>` (gone with the chat) | the model (`make_tool` & co.), never asked |
| workspace | `<workspace>/.byob/plugins/<id>` (+ standalone skills `.byob/skills`) | committed with the repo; the model's file tools may edit `.byob/{plugins,agents,skills}` |
| global | `<config>/plugins/<id>`, `settings.json` `plugin_dirs`, `--plugin DIR` (+ `<config>/skills`) | the user, or `keep_plugin … global` |
| bundled | inside the binary (`crates/bundled/plugins/<id>`, embedded at build time; `PluginsConfig::bundled`, plus any `builtin_roots`) | byob's source tree; read-only, fork to change |

### Bundled plugins and native bindings

byob's own features ship as plugins on the same manifest and registries third parties use
(`crates/bundled`: `build.rs` embeds every file under `plugins/<id>/` with `include_str!`, so
`cargo install` needs nothing on disk; `byob_plugins::load_embedded` reads them from memory,
`Plugin::embedded`/`Plugin::read`). They are `artifacts` (create/update/read_artifact, plain
text, the artifacts prompt section), `html-apps` (`text/html` + `guidance.md` + its check +
the `web` renderer with Open), `charts` (make_chart, the chart type, `native:chart`),
`markdown`, `images` and `core-tools` (file tools: list/search/read/write/edit/move/delete;
run_command/run_python/install_*, the code-running section), `sheets` (spreadsheets: a native backend on IronCalc, see
Spreadsheets below), `web` (web_search and web_fetch: a native backend, see Web tools below). `artifacts` and `core-tools` are `locked` (always on: their switch
is refused with a notice and the UI shows "always on"; a fork with the same id stays locked);
the others switch like any plugin. Since the hooks phase they also include `prompt` (locked:
the base prompt, plugins' prompt parts, the user's instructions), `workspace-instructions`
(AGENTS.md), `compaction`, `subagents` (`delegate`) and `environments` (nix, pixi, mise,
containers); see Hooks below. Then `memory`, `plan` and `ask-user` (Memory, plan and
questions below), and `bench` (Benchmark below). Authoring tools (make_tool & co.) and `use_skill` stay kernel,
never plugins.

**Materialized to disk.** A bundled plugin that runs code (a `backend`, script tools) gets its
files written once to `<data>/bundled-plugins/<id>-<byob version>-<content hash>/`
(`byob_plugins::materialize`, `PluginsConfig::bundled_cache`; a temporary folder without
one): under a temporary name, then renamed into place, so a folder that exists is complete;
files read-only (edits go in a fork); other folders of that plugin are removed. That folder
is the plugin's `dir` (its backend's working folder, `BYOB_PLUGIN_DIR`, its venv's
`./x.whl` base); reading its files (`Plugin::read`, forks, fingerprints) still uses the
embedded copy. Without a cache root its scripts and backend stay problems as before.

**Native bindings** (`crates/agent/src/natives.rs`). Manifest fields name in-tree Rust by id;
no code is loaded at run time (no dlopen: `unsafe` is forbidden):

- `tools[].native` (+ `optional`): a tool of the engine's base registry
  (`EngineConfig::tools`) by name; the artifact tools are rebuilt per chat with its types
  (`Natives::typed_tools`).
- `artifact_types` (alias `content_types`) `[{type, native?, suffixes?, label?, describe?,
  pick?, guidance? (a file)}]`: a native type (`Natives::artifact_types`, id → a type of
  `EngineConfig::artifact_types`: `text`, `markdown`, `html_app`, `chart`, `png`, `jpeg`) with
  the manifest's overrides, or a plain text type of the plugin's own.
- `system_prompt`: a file of the plugin, or `{"native": id}` (`Natives::prompts`: `artifacts`
  builds from the chat's types; the app adds `exec`). Sections go between the base prompt and
  the plugin prompt lines, bundled ones first in bundled order.
- `renderers [{type, renderer: "web" | "text" | "native:<id>" | "view:<view id>"}]`, sent to
  clients in `PluginInfo::renderers` and resolved there (`ArtifactRenderers::native`; `view:`
  is the plugin's own artifact-site view, see Artifacts).

A native tool or type that some plugin the chat sees names is offered only while one of
those plugins is on (`NativeParts` in `extensions.rs`); one nobody names is always there
(third-party in-tree code, engines without bundled plugins). An id this build doesn't have is
a plugin problem ("… isn't a tool built into this byob"), never a crash. With the defaults the
system prompt and tool list are byte-identical to before (`bundled_tests.rs`).

**Fork to edit.** `KeepPlugin { plugin, scope: global|workspace }` on a bundled plugin (Settings
→ Plugins → "Fork to edit") and the model's `keep_plugin` on one (asks a person for global)
write its files to that folder (`authoring::fork_files`); the copy wins by id, its native ids
keep pointing at the same code, and edits to its manifest, `guidance.md` or prompt file apply
from the next turn. `edit_plugin` on the bundled copy says to fork first; `plugin_status(plugin,
file)` reads bundled files from memory. Removing the fork brings the built-in back.

**Native backends** (`"backend": {"native": id}`, `byob_plugins::native`,
`Natives::backends`). In-tree Rust can play a plugin backend's part: a `NativeBackend` gets
the wire format's messages (`init`, `event` incl. view/client/web/engine events, `request`
tool/view/hook/web; `after_request`, `shutdown`) as JSON values and answers through an
`Outbox` with the same `reply`/`view`/`notify`/`notice`/`log`/`fault`/`subscribe`/`artifact`/
`web` messages. The engine's backend host treats it like a process (`backend::Start::
Native`): made by its `NativeFactory` on first use, on a thread of its own (tool calls and
view requests never run on the engine thread), its messages through the same handling as
stdout lines (size cap, faults, subscriptions, replies to waiting requests); each call runs
under `catch_unwind`, and a panic is a crash (a fault, pending calls fail, a fresh backend
from the factory after the process backends' backoff, the same crash limit). Switching off,
reloading, removal and supersession drop it (`shutdown`). `PluginInfo::backend` shows it like
any backend (no pid). A plugin with only a native backend isn't materialized to disk. An id
the app didn't register is a plugin problem. `native::serve_stdio` runs one as a JSON-lines
process, for tests and benches.

**Default off, and alternatives.** `"enabled": false` ships a plugin switched off (its switch
in settings overrides that, as for any plugin). Plugins that declare the same `"provides":
"<thing>"` are alternatives: of the switched-on ones only one is used, decided per
composition by (the more specific scope, then switched on in settings over on by default,
then the smaller id); the others stay switched on but contribute nothing and carry
`PluginInfo::superseded_by` (protocol 13.7). Settings → Plugins shows "not used: X is" with a
"Use this one" button (switches the other off and this one on); `plugin_status` says so to
the model; a switch that makes a plugin lose stops its backend (its views reset and clients
reopen them on the winner).

**Starters.** Manifest `starters [{title, prompt}]` reach clients as `PluginInfo::starters`;
an empty chat lists the switched-on plugins' starters (up to 6), and a click sends the prompt
(into the composer instead while a file is still uploading).

Deferred to later phases: plugins replacing render sites; hooks for the trust question and
for clients' views.

### Hooks: the turn pipeline as middleware

A turn's stages are a chain plugins sit in (`crates/agent/src/hooks.rs`). Hook points are
always between rounds or calls, never in the middle of a tool call:

| event | when | a hook may |
|---|---|---|
| `before_prompt` | once, before a top-level turn's first request | add, change or drop system-prompt sections |
| `before_request` | before every model request (each round; subagents' too) | replace the messages, cut the tools offered, or stop the turn |
| `before_tool_call` | before the permission gate of each call (subagents' too) | change the arguments; allow (skip the gate), deny with a message, ask a person |
| `after_tool_call` | after a call, before the model sees the result | change the result text, attach a card (view tree) to the step |
| `on_turn_end` | after a top-level turn ended | observe the answer or error |

- **Declared** in the manifest: `hooks: [{event, priority?, native? | (backend), timeout_ms?,
  fail?, tools?}]` (≤ 16; `tools` filters the two tool events). A hook is **native** (in-tree
  Rust by id, `Natives::hooks`: `NativeHook` with one method per event, registered with
  `Natives::hook(id, hook, defaults)`) or answered by the plugin's **backend** (a `hook`
  request, `docs/plugins-backend.md`; `timeout_ms` default 2000, ≤ 60000).
- **Order**: by `priority` (lower first, default 100), then precedence (chat > workspace >
  global > bundled), then plugin id. Each returns continue, modify (natives change things in
  place, backends return the fields to change) or stop (no later hooks; `before_request`:
  the turn ends with the reason). In `before_tool_call` the first allow/deny/ask decides.
  `allow` skips the gate except for must-confirm calls (`always_ask`; a manifest tool's
  `"confirm"`); `ask` makes the step
  a must-confirm card, so neither grants nor `--auto-approve` answer it; `deny` refuses with
  the hook's message ("Not run: …").
- **Faults**: a backend that errors, times out or answers nonsense is a fault in its
  status (`plugin_status` shows the model) and, with `fail: "open"` (default), counts as
  continue; `fail: "closed"` turns it into a stop or deny. A native that panics is skipped.
- **Where they come from**: `compose` collects the switched-on plugins' hooks (backend ones
  only while trusted and with their settings); natives nobody the chat sees names keep
  their default place (`NativeHookReg::defaults`), so engines without plugins behave as
  before; a native some plugin names runs only while one of those plugins is on. The turn
  holds them (`Setup::hooks`); `before_prompt` runs on the turn thread (backends may take
  time), and the engine thread reruns only the natives for its estimates (usage meter,
  `/compact`) from the chat's last prompt parts (`ChatPrompt`).

What is kernel and what is a bundled plugin on these registries:

| kernel (Rust, not replaceable) | bundled plugins (switchable unless locked; fork to edit) |
|---|---|
| turn loop, caps, cancel, the hook host | `prompt` (locked): base prompt (0), plugins' sections and lines (100), user instructions (400) |
| permission gate + grants (the default policy when no hook decides), sandbox | `workspace-instructions`: AGENTS.md (300) |
| protocol, store, secrets, plugin loader, trust, authoring tools, `use_skill` | `artifacts` (locked): tools, text type, section, artifact list (600) |
| child turns (`TurnHost`, a `ToolContext` capability) | `subagents`: `delegate` (a native turn tool) + agents section (500) |
| environment provider registry (`byob_exec::env::EnvProvider`) | `environments`: nix, pixi, mise, container providers |
| renderer primitives | `compaction`: `before_request` hook + `/compact`; `core-tools` (locked), `html-apps`, `charts`, `markdown`, `images` |
| scripted turns (`turn::Setup::scripted`: one given call, no model request) | `bench`: `bench` (a native turn tool, offered only while the plugin is on) + `/bench` |
| question cards (`Asker::ask_user`, `ClientMsg::AnswerQuestion`) | `memory` (native backend: hook, tools, pane), `plan` (`update_plan` + `before_request` hook), `ask-user` (`ask_user`) |

With the defaults the system prompt is byte-identical to before: the contributors join their
non-blank sections, trimmed, with blank lines, in the old order (base, plugin sections,
plugin lines, AGENTS.md, instructions, subagents, artifact list).

**Switches.** `Layer::plugins: {id: bool}` at every settings level (`settings.json`
`plugins`, the workspace's and the chat's own config); the most specific level that names a
plugin wins, unnamed plugins are on (`Effective::plugin_on`). They change only through
`SetPluginEnabled`; `SetConfig` keeps them. Authoring tools are not plugins (and locked bundled plugins stay on): they
can't be switched off, and a plugin tool whose name is taken (by them or another plugin) gets
`<plugin>__<tool>`.

**Loading and live reload.** Each set keeps a fingerprint (names, sizes, mtimes of its files)
and is read again only when it changes: at turn start, after an authoring tool or a file
tool touched `.byob/plugins`, on `ReloadPlugins`. A turn composes its tools (base + switched-on
plugins' tools + `use_skill`) and its prompt part (plugin prompt lines, the skills list, one
line about `make_tool`, then the workspace's `AGENTS.md`, capped at 16 KB) in `begin_turn_in`.
The turn holds its tools in a swappable `ToolSet`; each round takes a snapshot when it starts,
so a reload never changes tools under a running call, and a tool made in round *n* is callable
in round *n+1*. The system prompt stays as it was until the next turn (KV cache).

**MCP servers** start on worker threads (`Input::Connected` brings the result back); until
then they show as `connecting` and their tools join from the next round. Connections are
pooled by (plugin, server, configuration with settings filled in, folder, workspace for local
servers): unchanged servers survive reloads, a changed plugin's servers restart. Local
(stdio) servers run in the sandbox of the chat's workspace (`McpSandbox`).

**Trust.** Chat plugins and global ones run. A workspace plugin runs its code only if byob
wrote it (`make_tool`/`keep_plugin` into the workspace, or a manifest created by the file
tools) or the user trusted it; the record lives in `workspaces.json`
(`plugin_trust: {id: made|trusted|declined}`), never in the repo. A plugin that arrived with
the folder (clone, pull) brings only its skills, prompt line and subagents until then; the
first turn in that workspace asks once (an approval card on a `plugins` step; `--auto-approve`
answers yes), and `TrustPlugins` decides from the UI. When a plugin's files change, the
"always allow" grants of its tools are withdrawn (globally and in the chats that see it).

**Settings and secrets.** Values come from `settings.json` `plugin_settings.<id>` and, for
settings marked `secret`, `secrets.json` `plugin_settings."plugin:<id>"`. They reach only the
plugin's own processes (environment variables of its scripts and backend, `${KEY}` in MCP
server configs). Clients and the model only see whether each is set.

**Backends.** A plugin may declare a `backend` (a Python script, or any command): one
long-lived process per plugin copy speaking JSON lines (`docs/plugins-backend.md`). The
engine makes it when a composition sees the plugin on and trusted, starts it on first use on
a thread of its own (`byob_plugins::backend::Backend`: reader, writer and stderr threads,
bounded lines, restart with backoff, give-up after 5 crashes in a row), and stops it when the
plugin changes, is switched off, distrusted, removed, its settings change, or on Reload. It
gets the plugin channel's client messages and the engine events it subscribed to
(`chat_opened`, `turn_started`, `turn_finished`, `step_done`, `artifact_updated`, and the
open surface for companion-like features: `run_started`, `run_finished`, `approval_waiting`,
`approval_answered`, `message_rewound`, `undone`, `feedback`, `companion_woke`,
`companion_finished`; `Engine::emit`, one-line calls into `crates/agent/src/plugin_events.rs`
where they happen); a global or bundled copy may also send `trigger` (declared in the
manifest's `triggers`) to start the routines waiting on it (`Engine::fire_plugin_trigger`,
see Routines). Tools declared `"run": "backend"` are requests to it (`BackendTool`). What it
sends (`view`, `notify`, `notice`) goes to clients as `ServerMsg::Plugin`/notices; its state,
faults and stderr tail are `PluginInfo::backend` and part of `plugin_status`. Its views
are drawn at render sites (above).
`python.requirements` get a cached venv per requirements hash under `<data>/plugin-python`
(uv, else venv + pip; `byob_plugins::pyenv`), used by the backend and the plugin's script
tools, which all have byob's `byob_plugin.py` helper on `PYTHONPATH`.

### Memory, plan and questions (bundled `memory`, `plan`, `ask-user`)

All three ship on and switch like any plugin; each tool schema is a few dozen tokens.

- **`memory`** (`crates/memory`, native backend `memory`, registered by the app with byob's
  config folder). Plain Markdown the user can edit anywhere: `<config>/memory.md` (every
  chat) and `<workspace>/.byob/memory.md`; each `- ` line is a note, other text is kept. A
  backend `before_prompt` hook (priority 350, between AGENTS.md and the user's instructions)
  adds a short section: when to save, then the first 4 KB of each file.
  `remember(text, scope?: global|workspace)` appends a note (duplicates skipped, 500
  characters, a file over 64 KB refuses), `forget(text, scope?)` removes one by its text, a
  unique part of it or its number; both are `"access": "write"`, so the default policy asks.
  The `Memory` pane lists both files' notes with Forget buttons and an Add field, for the
  workspace of the chat the client last opened (`chat_opened` and view requests carry
  `workspace`).
  A companion has its own file, `<config>/companions/<id>/memory.md` (`Scope::Companion`,
  outside its project). In a request that carries `actor` (its turns) the default scope is
  `companion`; elsewhere that scope is refused. A second `before_prompt` binding (priority
  660, after the artifact list, so what it learns doesn't change the prompt ahead of the
  instructions) adds `companion_memory` under "What you've learned:" in its turns only: the
  newest 4 KB of its notes (the tail, unlike the shared files' start). A `before_tool_call`
  binding on `remember`/`forget` answers allow for its own scope in its turns (a reflection
  under Read only doesn't wait); global and workspace notes still go through the gate. In its
  chats the pane shows a "What Wren has learned" card first (name from `companions.json`).
  Notes never change what a companion may do.
- **`plan`**: `update_plan(steps: [{text, status: pending|doing|done}])` (native tool,
  `byob_tools::plan`) replaces the chat's plan, kept in `<workspace>/.byob/plans/<chat>.json`,
  and shows it as a `byob.tree` card on its step. The native `before_request` hook `plan`
  (priority 200, after compaction) appends the plan, one line per step, to the newest message
  while a step is open: a tool result in later rounds (`[Current plan]`), the user's message
  at a turn's start ("your plan in this chat so far"). Never right after `update_plan` (its
  result is the plan) and never for subagents. Text only goes at the end, so the server's
  prompt cache keeps everything before it.
- **`ask-user`**: `ask_user(question, options?)` (native tool) puts a question card up through
  the turn's `Asker`, like the questions tools ask mid-call, and blocks the turn the same
  way: a step with `Ask { always: true, choice: Some(Choice { options, free_text, answer }) }`
  that only a person answers (no policy or `--auto-approve`). The client draws the options as
  buttons, a field for the user's own answer and Skip; `ClientMsg::AnswerQuestion { step,
  text }` answers (first answer wins; `Verdict::Replied`), Skip is `Approve … Deny`. The
  tool's result is "The user answered: …" (or that they skipped, or nobody could). A client
  without 13.8 shows Allow/Deny; Allow then counts as skipped.

### For clients (protocol 13)

`ServerMsg::Extensions(Extensions { chat, workspace, plugins: Vec<PluginInfo>, errors })` comes
after `ChatOpened` (before `Artifacts`), on `GetExtensions`, and whenever plugins change (a
reload, a switch, a setting, a server connecting, an authoring tool). It describes the chat in
view (or the new chat a client is about to start). `PluginInfo`:

| field | meaning |
|---|---|
| `id`, `name`, `version`, `description`, `icon` | from the manifest |
| `scope` | `chat` / `workspace` / `global` / `bundled` (13.4, cap `bundled_scope`; older clients get `global`) |
| `origin` | `bundled` / `user` / `agent` (byob made it) / `repo` (came with the workspace) |
| `dir` | folder, for display |
| `enabled`, `enabled_from` | the switch and the level that set it (`default`: nobody, on) |
| `trusted`, `declined` | may its code run; did the user say no (repo plugins) |
| `shadowed_by` | a more specific copy with the same id is used instead |
| `tools` | model-facing tool names in use (empty when off or untrusted) |
| `skills`, `agents`, `commands` | names (`commands`: its `commands/*.md`) |
| `servers` | `{ name, state: connecting/ready/failed/off, tools, error }` |
| `backend` | its backend process: state, starts, error, faults, stderr tail (13.2) |
| `views` | `{ id, site: pane/settings/status/card, title, icon }` it declares (13.3; see Render sites) |
| `settings` | `{ key, label, help, secret, required, set }`, never the value |
| `network` | its tools may use the internet |
| `problems` | the loader's messages (missing script, bad skill, "needs settings: …") |
| `last_error` | the last failed run of one of its tools in this engine run |
| `fingerprint` | changes whenever a file of it changes |
| `locked` | always on (13.4) |
| `renderers` | `{ content_type, renderer }` it declares (13.4) |
| `starters` | `{ title, prompt }` for an empty chat (13.4) |

`errors: Vec<PluginLoadError { scope, path, message }>`: folders that couldn't load at all.

`slash: Vec<SlashItem { name, kind: builtin|command|skill, description, hint, scope, plugin }>`:
the composer's `/` menu (`/compact`, then switched-on plugins' commands, then every skill the
chat sees; a name once). A message starting with `/name args` is expanded when its turn starts
(`extensions::expand_slash`): a command's template with `$ARGUMENTS` and `$1`…`$9` filled in
(arguments it doesn't mention are appended, as in Claude Code), a skill as "use the `name`
skill (call `use_skill` first)" plus the arguments. Only the model sees the expansion; the
transcript keeps what was typed, and later turns send the typed text.

Client messages (all validated; ids are plugin ids `[a-z0-9-]{1,48}`):

- `GetExtensions` → `Extensions`.
- `SetPluginEnabled { scope: ConfigScope, plugin, enabled: Option<bool> }` (`None` inherits).
- `SetPluginSetting { plugin, key, value: Option<String> }` (≤ 8192 chars; `None` clears). The
  key must be one the plugin declares.
- `KeepPlugin { plugin, scope: workspace|global, new_id? }`: the user keeps the chat's copy
  (moved from scratch); no approval card, the user asked.
- `RemovePlugin { plugin, scope }`: deletes that copy (not bundled ones).
- `ReloadPlugins`: read every folder again; failed servers retry.
- `TrustPlugins { workspace, plugins (empty: all from the folder), trust }`.

**Plugin cards.** A finished step of an authoring tool carries a `byob.plugin_card` view (see
Protocol above) whose data is a `PluginCard` `{ plugin, scope, action: made/edited/kept/removed,
tools, added, removed, test: Option<{ ok, output }>, problems, missing_settings }`. Tools
attach views with `Input::StepView` (checked against the view caps). A step's views are stored
with it as a JSON array (`steps.card`, SQLite schema v5; `card` on the folder store's
`step_finished` line), so a transcript loaded from storage shows them too; rows from protocol
12 hold a bare `PluginCard` and are read as its view. The trust question is an ordinary approval card on
a step named `plugins` with `ask.text` listing the plugins.

**In the UI** (`crates/ui-egui/src/plugins.rs`, `slash.rs`; desktop and browser alike):

- the plugin card under such a step: scope, tools added/removed, the test run (a failure's
  output open), problems, missing settings as fields (secret ones masked; the typed value is
  dropped once `SetPluginSetting` is sent, and the field turns into "set ✓" when the next
  `Extensions` says so), Keep in this workspace / everywhere (the scratch plugin gets a name,
  from its first tool) and Files. Only a plugin's latest card in the chat offers actions;
- Settings → Plugins (also "Plugins…" in the ⋯ menu, the header chip, `--open-panel plugins`):
  load errors, then each scope's plugins with origin, switch (acting at the level that decides
  it; Reset; "Switch…" for any level), tools, skills, subagents, commands, servers, settings,
  problems, folder, keep / trust / remove (confirmed) and Reload. A workspace's settings list
  its own plugins with switches for the workspace; the chat settings popover has per-chat
  switches;
- a first-open card above the chat when the workspace's folder brought plugins nobody decided
  on (Enable all / Choose… / Not now → `TrustPlugins`). It hides while the turn's `plugins`
  approval card is waiting, and either answer makes the other go away (the engine's next
  `Extensions` has them decided);
- a header puzzle chip: plugins on, with a red badge for load errors, problems, a last error or
  a failed server; it opens the panel on the first plugin in trouble;
- the composer's `/` menu while the message is `/` and a name: ↑/↓, Enter or Tab inserts
  `/name `, Esc closes; Enter sends as usual when it is closed.

### The model's side

One system-prompt line points at `make_tool` and the built-in `plugin-authoring` skill
(`crates/agent/src/plugin_authoring.md`: manifest format, a Python tool, MCP servers, skills,
subagents, settings). Tools (`crates/agent/src/authoring.rs`):

- `make_tool(name, description?, code, try_args?, network?, settings?, plugin?)`: `code`
  defines `def run(arg: type = default, …)`; the schema comes from the type hints, defaults and
  the docstring's `Args:` lines (`byob_plugins::authoring::derive_schema`, a Python shim that
  parses, never runs, the code). Writes `tools/<name>.py` (code + a runner footer) and the
  manifest entry into the chat's `scratch` plugin (or `plugin`), reloads, and runs `try_args`
  if given: the output, or the last 40 lines of the traceback. Access: read without
  `try_args`, execute with it.
- `edit_plugin(plugin, file, find, replace)` (one exact match) and
  `write_plugin_file(plugin, path, content)` (a new id starts a chat plugin): reload and return
  the loader's problems verbatim.
- `plugin_status(plugin?, file?)`: scope, switch, origin, tools/skills/agents, servers,
  settings set/missing, problems, last error; with `file`, that file's text.
- `keep_plugin(plugin, scope: workspace|global, new_id?)`: moves it with a file list on the
  approval card; workspace follows the approvals policy, global must be allowed by a person.
- `remove_plugin(plugin)`: chat copies go at once, others ask.
- `save_skill(…, scope: chat|workspace|global)`: chat → the scratch plugin's `skills/`,
  workspace → `.byob/skills`, global → `<config>/skills`.

Changes to a workspace's or the global plugins (edit, write, make into a named plugin) ask
first; the chat's own scratch plugins never do.

## Running code (sandbox)

`run_command`, `run_python`, plugin Python tools and stdio MCP servers start through
`byob-sandbox`. No `unsafe` means no `pre_exec`, so the app binary doubles as a helper:
`byob __sandbox-exec <policy-json> -- cmd args…` (dispatched first thing in `main`) confines
itself, then runs the command. On Linux: Landlock filesystem allow-list (system dirs
read-only; workspace + a private temp dir writable), `no_new_privs`, rlimits, and — where
unprivileged user namespaces work — an empty network namespace (network off by default)
and a PID namespace whose init (the helper again, `--init`) takes every descendant down
with it. Without namespaces: Landlock TCP deny only (UDP open) and process-group kill.
Commands get a minimal environment (no API keys), `HOME`/`TMPDIR` in the temp dir,
`MPLBACKEND=Agg`. Parent side: wall-clock timeout, head+tail output caps, Stop, killpg.
macOS uses a `sandbox-exec` profile (compile-checked only); elsewhere, and where Landlock is
missing, commands run unsandboxed with a warning. `BYOB_SANDBOX=off` turns it off.
MCP servers get a looser policy (read anything, network on, writes confined).

### Workspace environments (getting tools)

`byob_exec::env::Envs` prepares every `run_command` / `run_python` call. First it decides
*where* the call runs: in the workspace's **container** (Docker/Podman: the workspace's
Container environment, a chat's override, or asked once when there is a
`.devcontainer/devcontainer.json` and the environment is Auto; `env/container.rs`,
`env/devcontainer.rs`), or here in the sandbox. Here, it stacks layers (`PATH` entries,
variables, sandbox access) onto that clean environment, first match winning:

1. **Installed packages** from `install_packages`, per workspace under
   `<data>/envs/<name>-<hash>/`. With Nix: one `buildEnv` (programs, plus one
   `python3.withPackages` for Python libraries) behind a GC-root out-link, nixpkgs pinned in
   `<data>/nix/nixpkgs.json`; names are checked first (`nix eval`; unknown ones get similar
   names back), pip-style and import names are mapped (`sklearn` → `scikit-learn`, `convert` →
   `imagemagick`). Without Nix: pixi (conda-forge) into a byob-owned manifest, activated with
   `pixi shell-hook --json` and cached (`env/pixi.rs`). With neither, `install_python_packages`
   (uv) is offered instead and failed runs say how to get pixi.
2. **A workspace `.venv` / `venv`** (any OS).
3. **Project environments**, loaded once the user agreed (asked once per workspace through
   an approval card, answer kept in `<data>/envs/workspaces.json`; `env/choices.rs`), then
   loaded once (sandboxed, with network, may write the workspace, e.g. `flake.lock`) and
   cached in the workspace's state folder until their files change: `flake.nix` /
   `shell.nix` (`nix print-dev-env --profile`, so GC-rooted; the `shellHook` runs once and its
   variable changes are kept), `pixi.toml` (`pixi shell-hook --json`), mise (`mise env
   --json`). A failure is reported once in the tool output; commands still run.
   `BYOB_WORKSPACE_ENV=off` skips this step, `on` loads without asking.
4. **Support for the `nix` CLI** in every run: `/nix/var/nix` and `/etc/nix` readable, the
   daemon socket reachable (Seatbelt needs an explicit rule; Linux allows it), a shared
   `NIX_CACHE_HOME`, and `NIX_CONFIG` with flakes on, `substitute = true` (the client turns
   substitution off when it sees no network, but the daemon downloads), and `flake-registry`
   pointing at byob's registry pinning nixpkgs (seeded from `/etc/nix/registry.json`), since
   the client fetches the global registry itself. So `nix shell nixpkgs#foo --command …` works
   in a run without network.

**Providers are a registry.** Project environments are `byob_exec::env::EnvProvider`s:
byob's own (ids `nix`, `pixi`, `mise`; `container` switches dev containers the same way) are
made from what `Found` detects, `Envs::register` adds more, and a plugin declares command
providers in its manifest: `environments: [{id, label, detect: [files], inputs?, command,
args?}]` (`CommandProvider`: when the workspace has one of `detect`, the command runs in it,
sandboxed with network, and prints `{"VAR": "value", "PATH": "…"}` or pixi's
`{"environment_variables": {…}}`; a file of the plugin in `args` is passed by its full path).
Each turn's `EnvPlan::providers` says which apply: the bundled `environments` plugin offers
byob's own (`{native: "nix"}` & co.; off, they're left out), switched-on trusted plugins add
theirs. The consent question, cache and notes are the same for all.

Failed runs get a one-line hint naming the call to make (`jq: not found`,
`ModuleNotFoundError`, `pip install`/`apt`/`sudo` attempts). The last resort,
`install_system_packages` (Homebrew/winget, system-wide), is a tool whose `always_ask` makes
every call an approval card that no grant or `--auto-approve` answers. Tools ask such
questions mid-call through `ToolContext::ask` (a `Step` with `ask` set, Allow/Deny only);
A workspace's settings window shows and changes the answers through `ClientMsg::WorkspaceEnv` and
the `byob_tools::EnvControl` the engine is given. Details and plans: `docs/environments.md`.

## Workspaces and layered settings

A **workspace** is a folder with a name and its own settings. Chats belong to the workspace
of the folder they were created in (`Chat::workspace`, unchanged since before workspaces
existed): any folder seen on a chat becomes a workspace by itself, named after the folder, so
old chats group without a migration. Workspaces live in byob's own files, never in the folder:
`<config>/workspaces.json` (`{id, name, folder, created_at, config}`; the id is derived from
the folder path) and `<data>/chat-settings.json` (each chat's own settings). Keys of
workspaces and chats with their own endpoint are in `secrets.json` `scoped_keys`
(`workspace:<id>`, `chat:<id>`) and never reach clients.

**Settings resolve global → workspace → chat** with one pure function,
`byob_types::config::resolve` (each level a `Layer` of `Option`s; the result says where every
value came from). The engine asks it everywhere it needs a chat's settings
(`byob-agent::workspaces`, `Engine::chat_settings`): the turn (endpoint and key, tool mode,
approvals → permission policy, compaction, subagents, system prompt), manual compaction, the
usage meter, the header (`EngineState.chat_endpoint`), the environment of `run_command`.

| Setting | Global (settings.json) | Workspace | Chat |
|---|---|---|---|
| Endpoint: URL + model (+ key, engine-side) | `inference` | ✓ | ✓ |
| Tool calling (auto / native / prompt) | `tool_mode` | ✓ | ✓ |
| Approvals (ask / allow edits / allow all / read only) | `approvals` | ✓ | ✓ |
| Compaction (on/off, threshold %) | `compaction` | ✓ | ✓ |
| Subagents on/off | `subagents.enabled` | ✓ | ✓ |
| Subagent model (a profile) | `roles.subagents` | ✓ | ✓ |
| Extra instructions | `instructions` | ✓ | ✓ |
| Environment (Auto / this machine / Nix / container) | — | ✓ | this machine or container |
| Container image | `containers.image` (default) | ✓ (else devcontainer.json) | — |
| Name, folder, project-env answers, installed packages, container | — | ✓ only | — |

- **Most specific wins**, per field. **Instructions are appended**, never replaced: global,
  then workspace, then chat, all in the system prompt.
- **Keys follow their server.** A key belongs to the URL its level points at and is used only
  when the effective URL has the same scheme, host and port (the most specific such level
  wins); changing a level's URL to another server drops its key.
- **Global only**: theme, storage, plugin folders, server options, container runtime, the
  workspaces folder (`workspaces_root`, default `~/byob-workspaces`), model roles, subagent
  limits and slots (one engine-wide semaphore, so not per chat).
- **Testing flags beat every level** for the run: `--auto-approve`, `--tool-mode`; and
  `--inference-url` / `--model` stand in for the global endpoint.
- **Model profiles.** A level may pick a saved model (`Layer::profile`, below); its
  endpoint, key and (when set) tool mode stand in for the level's own.
- **Environment.** Auto is today's behavior (asked once per folder). Host never uses a
  container; Nix loads the folder's dev shell without asking; Container runs every command
  in the workspace's container, no question (the choice is also recorded as the folder's
  answer). A chat can move its commands to this machine or into the container; the Nix
  shell still follows the workspace. The plan travels as `byob_tools::EnvPlan` in the
  `ToolContext` (subagents get the same).

**Protocol** (version 10): `NewChat { workspace? }`, `CreateWorkspace { name, folder:
Existing{path} | Create, config }` (answered with `WorkspaceCreated`; the client then looks at
a new chat there), `RenameWorkspace`, `RemoveWorkspace { clean }` (deletes its chats from
byob, never the folder; `clean` also forgets its answers, installed packages and container),
`GetConfig` / `SetConfig { scope: global | workspace | chat, layer, api_key? }` (answered with
`Config`: own layer, effective values with sources), `ListFolders { path? }` (the engine's
subfolders, hidden ones left out, at most 500: a browser picks folders on the engine's
machine), `CheckContainers`. `Workspaces` lists them with chat counts, most recently active
first. Clients' messages are size-checked first (`ClientMsg::check_sizes`); the engine checks
the rest (unknown ids, settings that don't exist at a level, relative or missing folders, the
filesystem root, image references).

**UI** (`ui-egui/src/sidebar.rs`, the form in `workspace.rs`). The chat list, top to bottom:
one **New chat** button (Ctrl/Cmd+N on the desktop; Ctrl/Cmd+Shift+O everywhere, since a
browser keeps Ctrl+N) that sends `NewChat` for the workspace in view, its caret menu (New
workspace…, New chat in any workspace); a **search** box (Ctrl/Cmd+F; byob-web keeps the
browser's find bar from taking it) that filters the loaded chats by title and workspace name in
place, Enter opening the first match and Esc clearing it; pinned chats; **Workspaces** (a `+`
there makes one), one collapsible group per workspace, most recently active first, showing its
5 newest chats and "Show all (k)", which pages on until the group is complete; chats outside any
workspace under "Other chats"; Settings at the bottom. Row actions show on hover only, in space
every row keeps for them so titles never move: a workspace's `+` (new chat there) and `⋯` (New
chat here, Workspace settings, Rename, Copy folder path, Remove), a chat's `⋯` (Rename, Pin,
Delete); a right click (long press) opens the same menus; on phones they always show. Collapsed
groups and each chat's unsent draft (`chat:<id>`, or `new:<workspace>` for the new chat about to
start) are kept per device (`SidebarPrefs`, eframe storage / localStorage). A new chat has no
form: it is an empty transcript with the composer focused, created by its first message.
**New workspace** asks one thing, which folder: **Open a folder…** (the desktop's dialog opens
at once; Browse… lists the engine's folders, which works from a browser) names it after the
folder; **Start empty** makes a fresh folder in the workspaces folder from the name typed. A
folder dropped on the desktop window opens the form on it. Where commands run is under a closed
**Advanced** (Auto; Container: devcontainer.json or an image, and a check that Docker or Podman
answers). On success the engine opens a new chat in the workspace and the composer has the
keyboard. Workspace settings and the chat settings popover (the sliders button next to the chat
title, or ⋯ → Chat settings) show each value's source with a Reset per field; the app Settings
(⋯ menu and the bottom of the chat list, Ctrl/Cmd+,) has the global defaults. Moving a chat to another workspace isn't offered: its transcript, artifacts
(`.byob/artifacts` in the folder), uploads and undo backups refer to the old folder.

## Inference

`InferenceConfig { base_url, model, api_key, api, params, context }`. `byob-llm` posts to
`{base_url}/chat/completions` with `stream: true`, assembles content, reasoning
(`reasoning_content`/`reasoning`, or inline `<think>` tags) and streamed `tool_calls`,
and reports usage. Because there's no grammar-constrained local engine anymore, the agent
will run the tool-calling rounds itself (cap 30 per turn, as hob did).

`params` and `context` are the request options of the profile the endpoint came from
(`Profile::config`; empty for an endpoint without one, and never serialized when empty).
`byob-llm::params` puts `params` on every chat request (`stream_chat*`), for both APIs:
`temperature`, `top_p` and `max_tokens` when set, Anthropic's `output_config.effort`, then
`extra` merged in last (objects key by key, anything else replaces, so it may override the
fields before it). `extra` can never set byob's own fields
(`byob_types::profile::PROTECTED_FIELDS`: `model`, `messages`, `tools`, `stream`,
`stream_options`, `id_slot`, `system`): `Profile::validated` refuses a profile that tries
(the engine runs it on every `CreateProfile`/`UpdateProfile`, whatever the UI did) and the
merge skips them anyway (hand-edited settings). The probe builds its own requests and
gets none of it. `context` replaces the probed window in `adapt::Endpoints::plan_with`
(budgeting, compaction threshold, the header's context figure).

### Anthropic Messages API

`api` (`ApiKind`: `openai`, the default, or `anthropic`; `settings.json` `inference.api`
and `models.<role>.api`, both optional) picks the wire protocol; unset, a base URL on
`api.anthropic.com` means Anthropic. Then `byob-llm::anthropic` speaks Claude's own
Messages API behind the same `Client` calls, so the engine doesn't care which it is:
`POST {base}/messages` with `x-api-key` and `anthropic-version`. Leading system messages
become `system`; tools become `input_schema` definitions; assistant tool calls become
`tool_use` blocks and tool results `tool_result` blocks at the start of the next user
message (the conversion repairs what the API would reject: orphaned results, unanswered
calls, a first or last assistant turn, empty text); images become base64 image blocks.
No forced `tool_choice`, no prefill, and no `temperature`/`top_p` unless the profile sets
them (current models reject them with a 400 on API version `2026-10-21`; the profile form
says so). `max_tokens` is 64000 (thinking counts toward it) unless the profile sets one; a
profile's **Effort** (`low`…`max`) is sent as `output_config.effort`, unset leaves the
model's default; `extra` merges into the body (e.g. into `thinking`) as for OpenAI.

- **Caching**: a top-level `cache_control` (the breakpoint moves to the end of each
  request, so the next tool step reads everything before it) plus one after the system
  prompt (tools + system, stable across a chat). `usage.prompt_tokens` counts cached
  tokens too; `ChatOutcome::cache_read_tokens` / `cache_write_tokens` split them out.
- **Thinking**: Claude 4.6 and later get `thinking: {type: "adaptive", display:
  "summarized"}`; the summaries stream as reasoning. The reply's blocks, signatures and
  all, come back in `ChatOutcome::native`; the turn keeps them on the assistant message
  (`ChatMessage::native`, never stored) and they go back unchanged in the next requests
  of the tool loop, as the API requires. Older turns are rebuilt without thinking, which
  the API allows (a leading run of blocks dropped). Where byob edits earlier messages
  (compaction, history fitting, old images left out), `prefix_mismatch_behavior:
  "drop_block"` (beta `thinking-binding-controls-2026-08-01`) makes the API drop the
  affected blocks instead of failing the request.
- **Refusals and fallbacks**: Claude Opus 5.x, Sonnet 5.5 and Fable 5.1 requests carry
  `fallbacks: "default"` (beta `server-side-fallback-2026-07-01`), so a request a model's
  safeguards decline is re-run on another model server-side; what the declining model did
  before the switch is dropped. A `refusal` stop that remains is
  `LlmError::Refused`, which ends the turn with a message and isn't retried. An endpoint
  that rejects a beta (400 naming it) gets the plain request once.
- **Errors**: 429 and 529 are `LlmError::Busy`, retried by the turn like a 5xx; other 4xx
  are not. Claude calls tools natively, so the plan never falls back to prompt tools.
- **Probe**: `GET /v1/models?limit=1000` (Anthropic headers) for ids, the model's
  `max_input_tokens` and `capabilities.image_input`; no tool test and no llama.cpp
  endpoints. Unprobed, an Anthropic endpoint is budgeted at 200k tokens.

### Connecting (first run)

byob brings no model, so the engine keeps track of whether its endpoint answers
(`byob-agent::connect`): a quick `GET /models` (5 s) at startup and whenever the endpoint
is set, and the outcome of every reply, give `EngineState.link` (`checking` / `ok` /
`failed` with a `Problem`: unreachable, bad key, wrong path, missing model, rate limit,
server error, each with a headline and advice in `byob-protocol::connect`). The first
endpoint that works is saved as `settings.json` `inference.last_good`; `onboarded` (that,
or `--inference-url`) decides whether an empty chat shows the welcome screen. Until then
the engine also looks for llama-server, Ollama, LM Studio and vLLM on their usual loopback
ports (800 ms each, in parallel; `ClientMsg::DetectEndpoints` repeats it).

The welcome screen (and Settings, with an engine without profiles) use one form (`byob-ui-egui::connect`): presets, URL,
model (a picker once the server lists models), key, **Test connection**
(`ClientMsg::TestInference` → `ServerMsg::InferenceTested`: models, problem, a short summary
from a brief probe without generation) and **Connect** (`SetInference`). The engine does
all requests, so the browser works the same and `127.0.0.1` means the engine's machine. A
stored key follows a URL change only to the same scheme/host/port (`api_key: ""` removes
it); lengths are capped. A reply that failed with a connection problem shows a card with
Connection settings and, if it produced nothing, Retry (`ClientMsg::Retry` deletes the
failed pair and sends the message again). The header's status chip (dot + model + server)
switches the chat's model among the profiles (or opens the connection settings without
any); the header lays out Settings first so it is never pushed off screen.

### Model profiles

A **profile** is a saved model (`byob_types::profile::Profile`): stable `id`, `name`,
`base_url`, `model`, `description` (what it's good at), optional `tool_mode` (a property of
the model: when set it beats every level's tool mode, not `--tool-mode`), `subagents`
(offered to the main model as a `delegate` `model`; the description is what it reads to
choose), `max_parallel` (subagents on it at once), `context` (replaces the probed window for
chats on it) and `params` (`temperature`, `top_p`, `max_tokens`, `effort` for Anthropic, and
`extra`, a JSON object merged into every request body; see [Inference](#inference)). Unknown
fields are kept (`extra` and `params.rest`, flattened).

```jsonc
// settings.json
"profiles": {
  "qwen3": { "id": "qwen3", "name": "Qwen 3", "base_url": "http://127.0.0.1:8080/v1", "model": "qwen3",
             "description": "fast, good at code", "tool_mode": "native" },
  "gpt": { "id": "gpt", "name": "gpt-4.1", "base_url": "https://api.openai.com/v1", "model": "gpt-4.1" }
},
"roles": { "main": "qwen3", "vision": "gpt" },
// copies for builds without profiles (written by byob, read by 0.3.x):
"inference": { "base_url": "http://127.0.0.1:8080/v1", "model": "qwen3" },
"models": { "vision": { "base_url": "https://api.openai.com/v1", "model": "gpt-4.1" } }
// secrets.json
"profile_keys": { "gpt": "sk-…" }, "api_key": null, "model_keys": { "vision": "sk-…" }
```

- **Roles** point at profiles: `main` is the default model of every chat (the global
  endpoint, unless `--inference-url`/`--model` set another), `vision` looks at images for a
  model that can't, `subagents` is the model subagents use when nothing more specific picks
  one (see Subagents), `utility` writes chat titles and compaction summaries (automatic and
  `/compact`) when set, else the chat's own model does; if the utility model's request
  fails, the chat's model is asked once (`compact::summarize_via`, `chats::spawn_titler`);
  a stop isn't a failure. Its summaries are fitted to its own window. Other role names
  (older `models.<name>`) work as agents' `model:`. A role's model gets its own profile's
  params, a chat's model the chat's.
- **Levels** pick one with `Layer::profile`; `byob_types::profile::resolve_with` puts its
  endpoint in place of the level's `base_url`/`model` and uses the profile's key. A profile
  that is gone (deleted, hand-edited) makes the level inherit the endpoint, with a warning in
  the log, never an error. The level keeps `base_url`/`model` (and its `scoped_keys` entry)
  as a copy of its profile, updated when the profile changes. A workspace or chat may also
  pick its subagents' model (`Layer::subagent_profile`, 13.10; `Effective::subagent_profile`
  says which applies and from where); the global one is the `subagents` role, which the
  engine shows in the global layer it builds, so there is one source of truth and nothing new
  for 0.3.x to read (it already gets `models.subagents`). Deleting a profile clears the
  levels' `subagent_profile`s that named it.
- **Staying compatible** (`byob_store::profiles`): keys only in `secrets.json`. Every save
  also writes the copies builds before profiles read: `inference` + `api_key` from the main
  profile, `models.<role>` + `model_keys.<role>` from the other roles. On every load,
  `migrate` turns the main connection and each `models.<role>` into a profile and role
  (deduplicated by URL + model + key); if an older build changed a copy, a profile matching
  it is found or made and the role follows it (nothing is deleted). At startup the engine does
  the same for workspaces and chats with an endpoint of their own (URL and model). Running
  either again changes nothing.
- **Clients** get `ServerMsg::Profiles` (each with `has_key`, its link and probe summary:
  context, tools, vision, slots) after the Welcome and on every change, if they list cap
  `profiles` (13.9). They change them with `CreateProfile` (optionally assigning it to a level
  or making it the default), `UpdateProfile` (a key follows only to the same server),
  `DeleteProfile` (not the default; levels using it inherit again), `DuplicateProfile`,
  `SetRole`, `TestProfile` (→ `ProfileTested`) and `SetLevelProfile`. `SetInference` (the
  welcome screen) edits the default profile's key, or finds or makes a profile for the new
  endpoint and makes it the default.
- **UI**: Settings → Models lists the profiles (status dot, model and server, what the probe
  found) with Edit, Duplicate, Test, Delete and Make default; Add takes a found server, a
  preset or a URL, lists the server's models and adds the ticked ones. The edit form has
  "Offered to subagents" and its "at most N at once" beside the description. Its Advanced
  section (collapsed) holds context window, temperature, top_p, max tokens, Effort
  (Anthropic profiles only, with a note that Claude rejects temperature/top_p) and "Extra
  request JSON" (checked as you type; an invalid one shows its error and isn't saved). Below
  the list, role pickers: "Vision helper", "Subagents" and "Titles & summaries" (the
  `utility` role); the last two default to "Same as the chat". A workspace's and a chat's
  settings have a Subagent model picker (Inherit or a profile). A workspace's or chat's Model is a picker (Inherit, the
  profiles, Custom… which saves what's typed as a profile); the header's model chip switches
  the chat's model.

## Storage

The engine holds a `Box<dyn byob_store::ChatStore>` (chats, messages incl. streamed deltas,
steps, compactions, grants, undo journal); `open_backend(&Settings, &Paths)` picks the
implementation from `"storage"` in settings.json (`--storage sqlite|folder` and
`--chats-folder DIR` override it for a run). Both are `Send`, owned by the engine thread, and
run the same contract test suite (`crates/store/src/tests/backends.rs`); the engine tests run
on both too (`test_store::folder_too!`). `export(from, to)` copies everything between them
(timestamps, flags, steps, stats, compactions by position, grants, undo journals; chats the
target already has are skipped), so switching backends is a copy, not a migration:
`byob --export-chats-to folder|sqlite` copies from the storage in use.

**Message ids are per run.** The folder backend issues new message ids every time it opens,
so nothing may persist a message (= transcript entry) id: compactions are stored by message
number in the folder, undo journals are in memory (to persist them, key by task id), artifact
metadata and the UI's per-device pane prefs name only chat and artifact ids.

- **`"sqlite"`** (default): `<data>/byob.db`, WAL, versioned schema (`schema.rs`).
- **`"folder"`**: plain files under `"chats_folder"` (default `<data>/chats-folder`, `~/`
  allowed), meant to be grepped and synced (Syncthing, Dropbox, git):

  ```
  <root>/chats/<YYYY-MM-DD>-<slug>-<shortid>/   (UTC creation date, ASCII slug, 6 hex of the id)
      events.jsonl   canonical, append-only, one {"v":1,"ts":ms,"e":kind,…} per line
      chat.md        generated view: YAML frontmatter + transcript; never read back
  <root>/grants.json global grants          <root>/undo.jsonl  undo entries of tasks no message names
  <root>/.index.json listing cache (derived); deleting a chat removes its folder for good
  ```

  Event kinds: `chat_created`, `renamed`, `workspace_set`, `pinned`, `touched`,
  `message_added` (with the user's `attachments`, and `model`: what the model got where it isn't the text), `message_delta` (one per ~250 ms batch), `message_updated`,
  `message_finished` (error, stats, and the final text lengths), `message_interrupted`,
  `message_undone`, `messages_deleted`, `step_added`/`step_finished`/`steps_deleted`,
  `grant`, `origin` (the routine whose run the chat is), `undo_op`/`undo_cleared`, `compaction_added` (`n`, `through` = last message
  number covered, summary, token figures, focus, manual), `deleted`. A `messages_deleted`
  drops the compactions covering any removed message (as SQLite does); `chat.md` shows each
  as a "— context compacted —" note after the last message it covers, with the summary in a
  collapsed `<details>`. Messages are numbered per chat (`m`, never
  reused). The folder name never changes after a rename; the title lives in the events and
  the frontmatter.

  **Crash safety.** Each write is whole lines in one `write` + flush; `fsync` on chat
  creation, finished/complete messages and chat-level changes, not per delta. On load a last
  line without `\n` (a cut-short write) is ignored with a warning, and the next append starts
  a fresh line; unparsable lines are skipped with a warning — except a damaged `undo_op`,
  which makes that task's journal an error (half an undo is worse than none). Replies are
  rebuilt by concatenating deltas; `message_finished` records only the final lengths rather
  than repeating the text, so a streamed reply costs its size once on disk and over sync, and
  a lost delta is still detected (warning). `chat.md` and `.index.json` are written via temp
  file + rename.

  **State.** Startup builds an in-memory index of chat summaries from `.index.json`, checking
  each `events.jsonl`'s size + mtime and replaying only folders that changed (2,000 chats:
  ~60 ms cold, ~15 ms warm, ~4 ms per first-page listing incl. rescan; debug build). A chat's
  full state is replayed lazily when first used (64 kept in memory). Message ids encode a
  per-session chat slot + `m`, so they are valid only for the life of the store.

  **External changes.** `list_chats` (first page) rescans `chats/` (one `stat` per folder):
  new folders appear, changed ones are replayed, vanished ones disappear. A write that finds
  the file grew behind our back replays it first. No file-watcher thread yet, so an open chat
  updates on the next listing or write. Not supported: two byob processes writing one root at
  once (lines would interleave), and true concurrent edits of one chat on two machines (the
  sync tool's conflict copy is ignored as a duplicate). Undo backups stay machine-local.

## hob → byob mapping

| hob (TypeScript)                                   | byob                                  |
|----------------------------------------------------|--------------------------------------|
| `shared/*` (agent, types, chart, effort)           | `byob-types`, `byob-protocol`          |
| `engine/*`, `main/engine.ts`, setup/downloader/catalog/hardware/gguf, `packages/picker`, `catalog/` | **removed** → `byob-llm` (HTTP client to a user-supplied URL) |
| `main/vision/*` (spawned llama-server)             | **removed** → `image_url` parts to the same endpoint |
| `main/ipc.ts`, preload, Electron IPC               | `byob-protocol` + `byob-server`        |
| `main/agent/*`                                     | `byob-agent`                          |
| `main/tools/*`                                     | `byob-tools`                          |
| `main/store.ts`, `settings.ts`, `paths.ts`         | `byob-store`                          |
| `main/plugins/*` (skills, MCP, mcpb)               | future `byob-plugins`, `byob-mcp` (hand-rolled JSON-RPC, no tokio) |
| `main/python/*`                                    | `byob-sandbox` + `byob-exec`           |
| `main/accounts/*`                                  | future `byob-accounts`                |
| renderer (React)                                   | `byob-ui-egui`                        |

## GUI choice

egui/eframe 0.37 (wgpu; WebGPU with WebGL2 fallback on the web). gpui, iced, Slint,
Freya, Xilem and Floem were prototyped on 2026-11-09 (prototypes kept outside this repo). gpui
scored best for chat UX but is Zed-internal with only a third-party crates.io republish;
the others lacked selectable text, accessibility, virtualization, or a clean license.
