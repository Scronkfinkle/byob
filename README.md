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
  images and HTML apps, each with its version history. Charts drawn from a spreadsheet stay
  linked to it and redraw when it changes, even when its rows and columns move; select cells
  and press Chart selection to make one, and Charts to see a sheet's charts. HTML apps are
  offline unless they need the web: **Internet: on** in the app's pane (or byob itself, when
  it makes one that fetches live data) lets that app use HTTPS, still sandboxed.
- **Math, typeset.** LaTeX in replies and documents (`$…$` inline, `$$…$$` on its own line)
  is drawn like KaTeX, in the desktop app and the browser (the bundled Math plugin).
- **Hands, with a leash.** File tools, `run_command` (PowerShell on Windows) and `run_python` (sandboxed on Linux); approval
  cards with diffs; undo per turn. Edit any message you sent to start over from there. Or
  let it off the leash: YOLO (Settings → Approvals, or `--yolo`) runs everything without
  asking, and the header says so while it's on.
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
v=0.3.12; curl -L https://github.com/Scronkfinkle/byob/releases/download/v$v/byob-$v-aarch64-apple-darwin.tar.gz | tar xz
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

**Companions** (ask: "make me a companion that watches the garden club mail"): a named helper
that keeps working toward goals you give it while byob runs. You confirm it on a card that says
who it is, what it's for and what it may do on its own (Read only unless you allow more). Each
has a home chat (one long conversation; its messages show its name), a computer of its own (a
project, in a container when Docker or Podman is installed) and its own model. When it works on
its own (Check in now, its check-ins), it works in a new chat filed under it, and anything that
writes files, sends something or spends money waits for you; "Always" there is for that
companion only, never your other chats. Each wake has a time budget (20 minutes by default;
waiting for you doesn't count) and each day a number of wakes (12). Deleting one keeps its files
and its home chat; a new one with the same name starts fresh beside them. What it needs
from you reaches you: a notification (on Linux with Allow and
Deny buttons; a click opens its chat), the tray (Companions: Talk, Check in now, Pause; and "N
waiting for you"), and, if its Reach me includes My phone, a text with Allow, Deny and "Always
for Wren". Its digests arrive the same way, a text with 👍 / 👎 (reply to the thanks to say
why). During its quiet hours (22:00 to 07:00 unless you change them) its notifications and
texts wait and come together when they end; what it asks still reaches you. `byob --check-in
Wren` has the running byob wake it now.

Every companion checks in each morning (its **Check-in**, 8:00 by default: change the time or
turn it off like any routine). Its **watches** are routines of its own ("look at the overnight
test results at 7:00", or one a plugin's trigger starts); ask it for one in its chat and it
makes one, no freer than the companion itself. A watch that finds something doesn't interrupt
you: its report waits for the next check-in, which reads everything its watches found since the
last one and writes one short **digest**. The digest is posted in its home chat (with a link to
the chat it worked in), arrives as a notification and, if it reaches you on My phone, as a
text. Only something a watch marks urgent reaches you at once. A wake that finds nothing stays
quiet. In its quiet hours (22:00 to 7:00 unless you change them) a check-in or watch that falls
due waits for them to end and then runs once; a paused companion skips them.

A companion learns from you. Give its messages a thumbs up or down, with a why if you like
("skip the book sales"); going back and rewriting your message, undoing its changes and denying
a step count too. Once it has five of these (or fewer, a day after it last looked back, or a
day after the first if it never has), outside its quiet hours, it looks back at them on its own
and keeps short notes in its own memory, like "Don't include book sales in digests (from
feedback, Dec 5)"; you hear "Wren learned 2 things". Its later
replies follow them. The notes are plain Markdown in your config folder
(`companions/<id>/memory.md`, never in its project): the Memory pane in its chat shows them
under "What Wren has learned", where you can forget one or add your own. Notes never change what
a companion may do. Looking back uses one of its wakes for the day.

**Rooms**: put several companions in one chat with you (a room has its own chat, named after
it). Write `@Wren` to ask Wren; name a few (`@wren and @ada …`) and they answer one after the
other (up to three); otherwise the room's lead answers. Each sees what the others said as
theirs. A companion can hand a task to another (`hand_off`, in a room or in its own chat): the
other works on it on its own in a chat of its own, so what it may not do alone waits for you as
usual, and its result comes back where the task came from as a message from it. A task is
handed on at most three times, and one chat hands off at most ten tasks an hour. Deleting a room
keeps its chat as an ordinary chat.

The **Companions** page (Companions in the sidebar; the sidebar also lists them, a click opens
one's home chat) has "Waiting for you" on top (each step that waits for your answer, with
Open), a card for each companion (what it's doing or when it checks in next, Talk, Check in
now) and your rooms. **New companion** walks you through its look (a name, an icon, a color, a
shape, initials or an emoji), what it's for (about it and up to 12 goals), and what it may do
alone and how it reaches you (desktop notifications, My phone) and when it checks in; then
Create. A companion's page has Talk, Check in now and Pause, and tabs: **Activity** (what it
did; a line opens its chat), **Goals** (change them; its progress is in its own words),
**Watches** (what it looks at on a schedule; Add watch), **What it has learned** (its notes, in
its memory beside its home chat) and **Settings** (its model, its computer, what it may do
alone and its "Always" tools, how it reaches you, quiet hours, its budget, Delete). In its
chats its messages carry its avatar and name, a digest is a card with Open work, and thumbs up
or down (and "Tell it why") under its messages teach it. A **room** puts several companions in
one chat with you: type @ and the start of a name to pick who answers (Tab completes it);
Edit members in the chat's header changes who's in it.

**In the background** (Settings → System): closing the window hides it to the tray and byob
goes on, so routines and companions keep running (Keep running in the background: Always; or
only When routines are on, which counts a companion that's awake, or Never). Its tray icon opens it again (a click) or quits it (its menu). Without a tray, open byob again: a second launch brings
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
lists the latest and `/find` and some words looks for one, and a tap picks it up there.
`@wren` and a message (or `/to wren` and a message) talks to that companion in its home chat;
a message that isn't a reply goes to your only companion that reaches My phone, or byob asks
which one (or a new chat); `/companions` lists them. A message while that chat is still working
reaches the reply at its next step. byob
only asks Telegram for the bot's messages (no open port); people who aren't paired get nothing.
At most 10 texts a day per routine or companion; the rest arrive together, later (what it asks
of you has its own allowance, so a busy hour of texts never holds up a question). Or, one way and with no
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

- [docs/views.md](docs/views.md): view trees, the UI plugins draw (panes, chips, cards, grids).
- [docs/plugins-backend.md](docs/plugins-backend.md): long-lived backends (Python or Rust) and hooks.
- [docs/environments.md](docs/environments.md): where commands run, and adding your own.
- [demos/](demos/README.md): hands-on tours, each in a throwaway profile (`demos/run.sh todo`).
- [examples/plugins/todo-demo](examples/plugins/todo-demo): a small plugin with a backend, a pane and cards to copy from.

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
