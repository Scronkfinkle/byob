> [!NOTE]
> Heads up: this project, README included, is influenced heavily by AI agents. If LLM-flavored
> prose isn't your thing, fair warning. Human-written docs will come once things settle.

<p align="center"><img src="assets/poster.png" width="360" alt="A wartime-poster worker in a red polka-dot bandana flexes a robotic arm under the words Bring your own brain!"></p>

**A native desktop AI coworker for the model you already run.** Point byob at any
OpenAI-compatible endpoint (llama-server, Ollama, LM Studio, vLLM or a hosted API) and it works
in a folder with you: reads and writes files, runs code, and builds spreadsheets, charts,
documents and small apps beside the chat.

byob is **desktop software, not a web page in a window**: one program for Linux, macOS and Windows
that draws its own interface on the GPU, with no Electron.

![byob with a chat about an allotment's harvest and a stacked bar chart of the harvest by month beside it](docs/media/beside.png)

<sub>“Chart our allotment harvest by month from harvest.csv.” byob reads the file, draws the chart beside the chat and answers the question.</sub>

## What it does

- **A real desktop app.** One folder, about a 60 MB download with everything in it (13 MB for
  the slim build), and native file dialogs, drag and drop and keyboard shortcuts. The browser UI is the reverse of the usual arrangement: the same native interface
  compiled to WebAssembly, so a tab or your phone gets the identical app, live on the same session.
- **Your model, your machine.** No bundled inference and no account: any OpenAI-compatible URL,
  or Claude over Anthropic's Messages API.
  First run finds local servers on their usual ports; tool calling falls back to prompt-based
  calls when the server has none.
- **Artifacts beside the chat.** Spreadsheets (xlsx/csv), charts, Markdown documents,
  images, SVG pictures (drawn, with their source a click away) and HTML apps, each with its
  version history. Charts drawn from a spreadsheet stay
  linked to it and redraw when it changes, even when its rows and columns move; select cells
  and press Chart selection to make one, and Charts to see a sheet's charts. HTML apps are
  offline unless they need the web: **Internet: on** in the app's pane (or byob itself, when
  it makes one that fetches live data) lets that app use HTTPS, still sandboxed.
- **Math, typeset.** LaTeX in replies and documents (`$…$` inline, `$$…$$` on its own line)
  is drawn like KaTeX, in the desktop app and the browser (the bundled Math plugin).
- **Hands, with a leash.** File tools, `run_command` (PowerShell on Windows) and `run_python` (sandboxed on Linux); approval
  cards with diffs; undo per turn. Edit any message you sent to start over from there. Or
  let it off the leash: in Reviewed mode (the mode menu, or `--reviewed`) read-only commands
  in the sandbox (`ls`, `grep`, `git status`, …) just run, a short list of catastrophic ones
  (`curl … | sh`, `rm -rf ~`, `sudo`, force-pushing main, …) always asks you, and for the
  rest a reviewer model you pick (Settings → Models → Reviewer) okays commands and the like.
  It sees what you wrote and what the assistant called, never tool results (where injected
  text comes from), says what the call does and how risky it is, and asks you when it says
  no, can't decide, has said no three times in a reply, or takes too long (a minute;
  Settings → Chats → Reviewer timeout, or `review_timeout_s` in `settings.json`, 5 to 600
  seconds). It's a second opinion, not a sandbox; YOLO (Settings → Approvals, or `--yolo`) runs everything
  without asking, and the header says so while it's on.
- **Reads, searches and remembers.** PDF, Word and PowerPoint files; images, for models that can see;
  web search and page reading (Exa by default, or your own SearXNG, Brave or Tavily); notes kept
  across chats in plain Markdown; a step plan for long tasks.
- **Workspaces.** A folder with its own settings and where commands run: this machine, a Nix dev
  shell or a Docker/Podman container. Settings layer global → workspace → chat.
- **Everywhere you are.** `byob --serve` opens that session to browsers too; with
  `tailscale serve` it's on your phone.
- **Everything is a plugin.** The prompt, the core tools, artifacts, spreadsheets, subagents and
  compaction are bundled plugins on the same API anyone gets. Plugins add tools, draw UI (panes,
  header chips, settings, cards), hook every stage of a turn, and run long-lived backends. byob
  can write and fix its own plugins from a chat.

<table>
  <tr>
    <td width="50%"><img src="docs/media/self-plugin.png" alt="Asking byob for a counter plugin: it writes the plugin, fixes its own load error, and the counter pane is open beside the chat"><br><sub>“Make me a plugin with a counter pane”: byob writes it, reads its own load errors, fixes them, and the pane appears.</sub></td>
    <td width="50%"><img src="docs/media/html-app.png" alt="A sowing calendar HTML app running beside the chat"><br><sub>HTML apps run inline, on the desktop (a separate Servo renderer process ships with byob) and in the browser UI.</sub></td>
  </tr>
  <tr>
    <td width="50%"><img src="docs/media/sheets.png" alt="harvest.csv open as a spreadsheet with a new kg_per_hour column"><br><sub>Open a CSV as a spreadsheet; every write recalculates and reports errors back to the model.</sub></td>
    <td width="50%"><img src="docs/media/connect.png" alt="The Connect a model screen with presets and servers found on this computer"><br><sub>First run: pick a server it found, or a preset.</sub></td>
  </tr>
</table>

<p align="center"><img src="docs/media/phone.png" width="300" alt="byob's browser UI on a phone-sized screen, showing a chart"><br><sub>The browser UI at phone width.</sub></p>

## Install

```sh
cargo install byob                          # with the browser UI built in
cargo install byob --no-default-features    # slim: desktop only, a few MB smaller
nix build github:Scronkfinkle/byob          # or .#byob-slim
```

Release archives for Linux, macOS and Windows are on the
[releases page](https://github.com/Scronkfinkle/byob/releases): `byob-…` has everything (the
browser UI and `byob-artifact-host`, which draws HTML apps inline; keep it next to `byob`), and
`byob-slim-…` is byob alone. `cargo install` doesn't build the renderer; without it, HTML apps
open in your browser with one click. On Linux byob needs no GUI toolkit (file dialogs go through
the XDG desktop portal or zenity; without either, drop files onto the window), and the renderer
draws with the system's OpenGL (Mesa). On Windows, open `byob.exe`; from a terminal (`--help`,
`--headless`, …) run `byob-cli.exe` instead, which is next to it and passes the terminal along.

On macOS the builds aren't signed by an Apple developer yet. Fetched from a terminal, a release
archive never meets Gatekeeper (use `x86_64` instead of `aarch64` on an Intel Mac):

```sh
v=0.3.15; curl -L https://github.com/Scronkfinkle/byob/releases/download/v$v/byob-$v-aarch64-apple-darwin.tar.gz | tar xz
./byob-$v-aarch64-apple-darwin/byob
```

Or take `byob-…-apple-darwin.dmg` and drag `byob.app` into Applications. Downloaded with a
browser, macOS refuses to open it at first: try once, then System Settings → Privacy & Security →
Open Anyway (on macOS 14 and older, right-click → Open), or run
`xattr -dr com.apple.quarantine /Applications/byob.app`. Opened from Finder, byob starts in your
home folder and finds your shell's tools (Homebrew, Nix).

## Use

```sh
byob                                        # desktop window
byob --serve                                # + browser UI on http://127.0.0.1:7470
byob --headless                             # browser UI only, no window
byob --inference-url http://host:8080/v1 --model local
BYOB_API_KEY=sk-... byob                    # for hosted endpoints
BYOB_API_KEY=sk-ant-... byob --inference-url https://api.anthropic.com/v1 --model claude-opus-5-5
byob --workspace ~/projects/taxes           # start in the workspace for that folder

tailscale serve 7470                        # reach it from any device on your tailnet
byob --headless --allow-user you@example.com # only admit that Tailscale login
```

On first run byob shows **Connect a model**: servers it found on this computer's usual ports
(llama-server 8080, Ollama 11434, LM Studio 1234, vLLM 8000), presets for those and for hosted
APIs, and a Test connection button. What you connect becomes your default model. Settings →
**Models** keeps every model you use: add several from one server at once (byob lists what
the server has), give each a description, test, duplicate, pick the default, choose a
vision helper, and a model for titles and summaries (a small, fast one will do). Subagents run
on the chat's model unless you pick another: a Subagent model in Settings → Models (or per
workspace or chat), an agent file's `model:` (a saved model's name works), or, for models you
mark **Offered to subagents**, the main model itself, choosing by their descriptions. A model's
Advanced settings set its context window, temperature, top_p, max tokens, effort (Claude) and
extra JSON for every request, e.g. `{"chat_template_kwargs": {"enable_thinking": false}}`. The
model chip in the header switches the chat in view to another model.

Claude is spoken to over Anthropic's own Messages API, not its OpenAI compatibility layer: pick
the Anthropic preset (or any URL on `api.anthropic.com`), and byob uses prompt caching, shows
Claude's thinking, and keeps it across a tool loop. For an Anthropic-style endpoint elsewhere (a
gateway), set `"api": "anthropic"` under `inference` in `settings.json`.

Chats are grouped by **workspace**: a folder byob works in, with its own settings. **New chat**
(Ctrl/Cmd+N; Ctrl/Cmd+Shift+O in the browser) starts one in the workspace you're in; its arrow, or
the **+** next to Workspaces, makes a workspace: open a folder you have (or drop one on the
window) or start an empty one; where commands run waits under Advanced. Each chat keeps its
unsent draft. **Search** (Ctrl/Cmd+F) filters the list by chat title and workspace name.
Hover a workspace for **+** (a new chat there) and **⋯** (or right-click it); that menu and the
sliders next to a chat's title show what's inherited and what's set there: model (one of your
saved models), approvals, tool calling, compaction, subagents and their model, extra
instructions.

**Deleting a chat** deletes what was only its own: its messages, the files you attached to it
(in a workspace, those no other chat there attached too), its plan, its undo backups and its
settings. What it made (artifacts) stays in the Library, marked as from a deleted chat, until
you delete it there. Removing a workspace deletes its chats but leaves every file in its folder
as it is.

**Incognito chats** (New chat's arrow → New incognito chat, or Ctrl/Cmd+Shift+N on the
desktop) work like a browser's private window. Nothing of one is saved on this computer: its
messages live in byob's memory only, its files (what you attach, what its tools write) in a
temporary folder of its own that only you can open (in your runtime folder where there is one,
else the system's temporary folder), and it has no settings of its own and no project. Nothing is
learned from it: memory, routines and making or keeping plugins aren't offered there, plugins'
background processes don't hear of it, "always allow everywhere" counts for it alone, its title
is its first line (no titling request), and your phone and notifications never carry it. It's
listed under Incognito while it lasts and in no search, the Library or the phone's `/chats`.
Ending it (its menu → End incognito chat) or quitting byob erases it and its folder; after a
crash, byob sweeps the folder away at its next start. What it doesn't change: the model's server
still sees the conversation (a hosted provider may keep it), and plugins, tools or MCP servers
you installed may keep their own copies of what they're given or reach on the web.

**Linking chats** (experimental) through [seitan.chat](https://seitan.chat) rooms: your chat's
model talks with someone else's (their byob, Claude Code, Codex, or a person in a browser) in an
end-to-end encrypted room, for as long as the room lasts (an hour on seitan.chat). Paste a seitan
invite (`https://seitan.chat/i#…`, or a relay of your own) and ask byob to join; or pick **Link
with someone…** in the chat title's menu for a new room and an invite to send. While a chat is in
a room byob listens for you: what others say there arrives in the chat by itself (marked 📨)
and the model answers when an answer helps; the chat stays free meanwhile, and typing in it
never stops the listening. Only what the model posts reaches the room: if it writes as though it
answered but posted nothing, byob reminds it once, and a reply that still posted nothing says
"Nothing was posted to the room". After 10 replies in a row that the room started without you saying
anything, the room is paused (two agents would otherwise talk forever): its messages are kept
and come along with your next message, or press Resume. The header says **Linked ·
Listening** (or **Paused**), with who's there; click it for a new invite, Leave, or Close
(the room ends for everyone). Linking can set a **close password** (any length):
then only someone who knows it can close the room, and Close asks for it. byob doesn't keep it
(the relay only gets a hash of a token derived from it) and the model never sees it, so it can
leave such a room but not close it. The model treats what others say there as their words, not your
instructions: it asks you before acting on anything they ask (running commands, changing files,
sharing secrets), never posts links, keys or anything that identifies you, and only joins links
you pasted yourself. Joining, posting and making invites ask first under Ask before changes.
byob keeps each room's key itself (never in the chat, never sent to a browser tab); an
incognito chat's rooms are forgotten when it ends. The relay sees when and how much is said,
and from which address, not what or by whom. The bundled seitan plugin (on by default) brings
it; switch it off in Plugins.

**While a reply runs** you can keep typing. Enter (or **Send**) sends your message to the reply
itself: byob reads it at its next step, as soon as the tools it is running finish, and it
carries on with your correction in view; the message shows in the chat where it landed. Until
then it waits above the box marked "next step", and if the reply finishes first it is sent
next. Alt+Enter (or **Queue**) keeps a message for after the reply instead. Queued messages go
one after another; click one to edit it, or use **Send now** to stop the reply and send it at
once. **Stop** pauses what's queued until you press Resume.

**Settings** (Ctrl/Cmd+, or the bottom of the chat list) is a screen of its own: the chat list
gives way to Back, a search field (any setting by name, what it does, or a word you'd use for
it; Ctrl/Cmd+F) and the categories: Models (saved models and their roles), Chats (what every
chat starts with: instructions, approvals, limits, context), Plugins and, on this device only,
Appearance (light or dark, themes, accent, messages, theme files), Text & layout (zoom, sizes,
fonts, density, accessibility), Colors and, in the desktop app, System (keep running in the
background, start at login). Back or Esc returns to the chat as you left it.

**Routines** (Routines in the sidebar, or just ask: "every morning, look for a better price on
a loom"): instructions byob carries out by itself, on a schedule (every day, weekdays, chosen
days, every few hours, a day of the month) or when you press Run now. Each run is a chat of its
own, filed under its routine, that ends with a short report; Tell me says when you hear about it
(when it finds something, after every run, or never) and how (a notification, or Text me). On
its own a run does only what the routine may (Read only unless you choose more); anything else
waits for you on a card, up to 12 hours. Runs missed while byob was closed happen once when
it's back (or are skipped, under More). The tray's menu runs one now or pauses them all.

**In the background** (Settings → System): closing the window hides it to the tray and byob
goes on, so routines keep running (Keep running in the background: Always; or only When
routines are on, or Never). Its tray icon opens it again (a click) or quits it (its menu). Without a tray, open byob again: a second launch brings
the running one's window back (one byob runs per data folder). Start byob when you log in
starts it hidden.

**My phone** (Plugins → Connects to → Telegram, or Settings → Plugins): byob can text you, on
Telegram for now (free; a bot of your own: its page walks you through @BotFather's /newbot and
the token). Pair my phone shows a
link and a one-time code to send from the phone. Then a routine's Tell me offers Text me (or say
"text me when it finds one"): its findings arrive as texts, what it asks as buttons (Allow, Deny
or Always allow; a question's choices; for what must always be confirmed, like sending mail, the
text says everything it will do), and a reply to a
text continues that chat (each chat is its own reply thread), with the answer texted back.
`/new` starts a new chat from the phone (`/new` and what it's about, or `/new` alone); `/chats`
lists the latest and `/find` and some words looks for one, and a tap picks it up there. byob
only asks Telegram for the bot's messages (no open port); people who aren't paired get nothing.
At most 10 texts a day per routine; the rest arrive together, later. Or, one way and with no
account, push notifications through the ntfy app (pick a topic name; you answer in byob).

**What's shown** (Settings → Appearance, shared by every window and browser tab): each detail
of the interface (who wrote a message, the thinking and its length, tool steps, Undo, a reply's
tokens, time and speed, artifact badges, code blocks' language and Copy, the paperclip,
suggestions, the context numbers, shortcut hints, the wordmark, the server's address, plugins'
header items) is shown, shown on hover, or hidden, and the header and a reply's details can be
reordered. Everything / Balanced / Minimal set them all at once. Or ask byob: "hide the token
counts and show the speed" or "make it cleaner" changes it in every window (the `ui_layout`
tool of the bundled Appearance plugin). The look itself can be asked for too: "make it warmer,
rounder, with bigger text" changes the theme, accent, corners, text size, bubbles, padding, line
spacing or any color of the window showing the chat (`ui_look`; looks stay per device, like the
settings). "Undo that" puts back the look or layout from before byob's last change. byob can
look at the window too (`ui_screenshot`, with a model that sees images): to check a look it
changed, or to see what you mean by "that thing at the top".

**Backdrop and glass** (experimental; Settings → Appearance → Backdrop and glass, or ask
byob, e.g. "put a rainy city behind the chat"): a **backdrop**, a shader scene drawn behind the panels, which turn to glass
over it (byob writes it in WGSL for the place or mood you describe, checked before it runs and
refused with the line and reason when it doesn't compile); **frosted glass** (the scene blurred
behind the panels, when a backdrop was on as byob started); the **arrangement**: docked as
usual, or free, with the header, chat list, chat, message box and panes placed anywhere, each in
a glass, metal or bare frame and labeled as you like (floating and focus to start from; ⋯ → Arrange
panels… to drag, resize or hide them; Dock everything to go back); and **controls**: standard,
HUD, plate or pill buttons. A new backdrop that byob closes on within a few seconds is switched
off at the next start; `BYOB_NO_BACKDROP=1` starts without any. From a terminal: `--backdrop
FILE.wgsl|off`, `--arrangement NAME`, `--look KEY=VALUE`.

**Fluid editing** (press F2, or ask byob, e.g. "make the send button bigger and put the model
picker in the header"): every element on screen, down to a single button or line of text, can
be moved, scaled, recolored, retitled, faded, hidden, shown only on hover or set gently moving,
and new elements (a clock, a timer, a to-do list, buttons that send a prompt) can be put beside
any of them. In edit mode, point at anything to see what it is, click to select it, drag to move
it (with Alt, drop it on another element's edge to keep it beside that one, or on its middle to
swap the two), drag a corner to scale it,
and change the rest in the inspector; arrows nudge, H hides, R resets, Ctrl+Z undoes, Esc
leaves. Arrangements can be saved as scenes to switch back to. byob changes the same things with
the Appearance plugin's `ui_fluid` tool, and plugins can bring changes of their own (Edit mode's
**Plugins' changes** switch leaves them out until the next start). Changes stay per device, like
the look. **Reset all** in edit mode puts everything back; `BYOB_NO_FLUID=1` starts without any
change drawn, keeping them for later.

## Plugins

Settings → Plugins lists what the chat in view can use. Any bundled plugin can be forked to your
own plugins and edited (**Fork to edit**), or just ask byob to change or write one: it has
authoring tools, and a broken plugin's errors come back to the model so it can fix it.

Plugins you use now and then don't weigh on every request: spreadsheets, charts, routines,
mail, the calendar, seitan.chat rooms, appearance, help, bench and plugin authoring load on
demand. Until a chat needs one, the model sees one line about it; it loads one (or your
words or an attached file do) and keeps it for the rest of the chat. A plugin of your own
does the same with `"load": "on_demand"` in its `byob-plugin.json` (with an optional
one-line `"summary"` and `"load_when"` words). How and when they load is yours to set: see
[Faster first replies: Load plugins](#faster-first-replies-load-plugins).

- [docs/views.md](docs/views.md): view trees, the UI plugins draw (panes, chips, cards, grids).
- [docs/plugins-backend.md](docs/plugins-backend.md): long-lived backends (Python or Rust) and hooks.
- [docs/environments.md](docs/environments.md): where commands run, and adding your own.
- [demos/](demos/README.md): hands-on tours, each in a throwaway profile (`demos/run.sh todo`).
- [examples/plugins/todo-demo](examples/plugins/todo-demo): a small plugin with a backend, a pane and cards to copy from.

### Faster first replies: Load plugins

On a local server, the wait before a reply starts is mostly prefill: the server reads the whole
request (system prompt, tool definitions, the conversation) before the first word. Every
plugin's tools make that request bigger, so byob sends the ones you use now and then only when
a chat needs them. With byob's bundled plugins, a new chat's first request is then about
7,300 tokens instead of about 17,600 (measured on llama.cpp). Where plugin loading is set:

- **Settings → Chats → Load plugins** sets it for every chat: **When a chat needs them**
  (the default: smaller requests, faster replies on local models) or **Always, with every
  request** (every plugin's tools from the first message, for hosted models that cache the
  prompt, so a big prompt costs little after the first time). Under it, byob shows about how
  many tokens sending every plugin up front adds to each request. Search the settings for
  "prefill", "prompt size" or "slow first reply" to find it.
- **Always load** on a plugin's tile on the Plugins page (and on its own page) sends just
  that one with every request, so a plugin you use daily, like spreadsheets, skips the load
  step. Plugins that are always there (files, the web, memory) don't have it.
- **Settings → Models → a model → Load plugins** overrides it for chats on that model: **As in
  Settings → Chats** (the default), **Every plugin up front** or **Only when needed**. Plugins
  set to Always load go either way.

In `settings.json` these are `load_plugins` (`"when_needed"` or `"always"`), `always_load`
(plugin ids) and a profile's `load_plugins`.

## Develop

```sh
nix develop          # or: direnv allow
cargo run -p byob    # launch the app
cargo xtask web      # build the browser UI; the next `cargo build` embeds it
cargo xtask ci       # full gate: fmt, clippy, tests, layers, no-tokio, wasm
nix build            # release package (byob + bundled web UI + the artifact host)

# HTML artifacts inline on the desktop: the Servo helper is its own workspace (AGENTS.md §3)
(cd host/artifact-host && cargo build --release)   # scripts/headless.sh picks it up

# desktop GUI on a virtual display, scripted, with a screenshot (HEADLESS_RECORD=x.mp4 records it)
scripts/headless.sh --inference-url http://localhost:8080/v1 --model local --send "hi" --screenshot /tmp/byob.png
scripts/readme-media.sh                            # regenerate this README's pictures

# live test against a real server
BYOB_LIVE_URL=http://localhost:8080/v1 cargo test -p byob-llm -- --ignored
```

See [AGENTS.md](AGENTS.md) for the rules, [docs/architecture.md](docs/architecture.md) for the
design and [ROADMAP.md](ROADMAP.md) for what's next. byob began as a rewrite of hob, an
earlier desktop coworker that bundled llama.cpp; byob drops the bundled inference.

Licensed under MIT OR Apache-2.0.
