<!-- Generated from docs/companions.md by `cargo xtask help-docs`. Edit docs/companions.md, not this copy. -->
# Companions

A companion is a named helper that lives in byob and keeps working toward goals you give it
while byob runs, in the window or in the tray. You make one in a minute ("Wren: keeps an eye on
the garden club mail and my reading list, checks in every morning"), give it a look, a few goals
and what it may do on its own, and it checks in each morning, watches what you asked it to,
and tells you what matters in one short digest. Between your messages it works on an agenda
of its own, and tells you only what's worth it. Anything it wants to change, send or spend
outside its own computer while you aren't watching waits for you.

## What a companion is

Each companion has:

- **A look.** An icon from byob's set, a color (or a calm one picked from its name), a shape (circle,
  squircle, hexagon or blob) and, if you like, initials or an emoji (up to 2 characters). There
  is no stock character: every avatar is drawn from these.
- **A purpose.** A line under its name says what it's for in your words ("Keeps an eye on the
  garden club mail"; without one, byob makes it from the rest). "About" says who it is, what
  it's for and how it talks (up to 4 KB), and up to 12 goals in short sentences. The companion
  keeps each goal's progress in its own words.
- **A home chat.** One long conversation with it. Its messages carry its avatar and name.
- **A computer of its own** and its own model (see below).
- **A heartbeat**: a morning check-in and any watches you or it set up.
- **An agenda of its own**: work it sets itself between your messages (see Its own work).
- **What it may do alone**, and how it reaches you (desktop notifications, My phone).
- **Its own memory** of what it has learned from your feedback.

You can have up to 16 companions. Names are up to 40 characters and must differ from each
other (case doesn't count).

## Making one

- **On the page.** Companions in the sidebar, then **New companion**. Pick its look (a live
  avatar shows it), what it's for (a line, more about it, goals), what it may do alone (Read only unless you
  choose more) and how it reaches you, and its check-in time; a summary shows it all before you
  press **Create**. Then byob offers **Check in now**.
- **In any chat.** Ask: "make me a companion that watches the garden club mail". The model
  calls `create_companion` (with a short line of what it's for), and a card says in plain words
  who it is, what it's for and what it may do on its own. Nothing is made until you press Create on it. Changing a companion
  (`update_companion`) and deleting one (`delete_companion`) are confirmed the same way.

Making one creates its computer and its home chat.

**Deleting** a companion keeps its files (its project becomes an ordinary one) and its home
chat (as an ordinary chat); you choose whether its work chats stay too. Tick **Also delete its
notes, history and files** and nothing of it stays: its notes, activity and feedback, its
computer and every chat of it go for good. If it was working, its run stops first and the rest
goes as soon as it has (even if byob quits meanwhile: it finishes when it starts again). Only a
chat of yours in its computer keeps that project and its files, as an ordinary project. A new companion with the same name starts
fresh: it doesn't inherit the old one's notes, feedback or files.

## Its home chat and its computer

Open its **home chat** from the Companions roster in the sidebar (a click on its avatar), from
**Talk** on its card or page, or from the tray (Companions, then Talk). Talk to it as in any
chat: the box says "Message Wren…". Typing while it works steers the reply it's on, as in any
chat (Enter steers; Alt+Enter queues).

Its **computer** is a project of its own, a folder in byob's data folder
(`companions/<id>/files`). Its commands run in that project's own container when Docker or
Podman is installed, and sandboxed on this computer when not (see the environments topic).
Its computer is filed under it: it isn't on the Projects page or in the chat list. The
companion's page (Settings) shows which computer it uses and its **model** (one of your saved
models, or its project's model).

Its own work (check-ins, watches, Check in now) happens in **work chats** filed under it, never
in Recent. byob keeps its last 30 work chats (pinned ones are kept as well); its home chat is
never removed, and if you delete it, it gets a new, empty one.

## Check-ins, watches and digests

- **Check-in.** Every companion checks in each morning at **8:00** (in its time zone). It's
  on by default; change the time or turn it off on its **Watches** tab, like any routine.
  **Check in now** (on its page, the tray, or `byob --check-in NAME`) wakes it at once.
- **Watches** are routines of its own: "look at the overnight test results at 7:00", or one a
  plugin's trigger starts. Ask for one in its chat and it makes one (never with more freedom
  than the companion itself), or press **Add watch** on its Watches tab. A companion's watches
  stay off the Routines page.
- **Digests.** A watch that finds something doesn't interrupt you: its report waits for the
  next check-in, which reads everything its watches found since the last digest and writes one
  short digest. The digest is posted in its home chat as a card from the companion (with
  **Open work**, the chat it worked in), arrives as a desktop notification and, if its Reach me
  includes My phone, as a text. Only something a watch marks urgent reaches you at once.
- **A wake that finds nothing stays quiet.**

Each wake starts in a new work chat titled like "Wren · Check-in · Fri 8:00 AM". The digest
also sums up what came of its own work since the last one.

## Its own work

Between check-ins a companion doesn't just wait. While byob runs, it is awake and it isn't in
its quiet hours, whenever it has nothing else going it starts its next piece of work of its own
("Working on: Compare shed kit prices"), in a work chat under it.

- **Its agenda.** It keeps a list of work it set itself, each item with why (the goal, the
  note it learned or the chat of yours it serves), its status and what it found so far. With
  nothing open it plans: it looks at its goals, what it has learned and (see below) your recent
  chats, and adds up to 3 items worth doing, or none. Then it works on the open item it has
  worked on least. An item still open after 6 runs is set aside. The agenda keeps at most 24
  items (8 open at once); the oldest finished ones go first. A planning run only plans: it
  may read the files in its computer and fill its agenda (up to 8 steps), and it is shown what
  it did lately so it doesn't add the same work again; each item then gets runs of its own. An
  item is "doing" only while a run works on it; when the run ends unfinished (stopped, failed,
  or there was more to do) it waits again, with what it found and how that run ended, and the
  next run carries on from there. On its page, **Up next** shows
  the agenda, with why each item is there and what it found so far: **Done** or **Not
  interested** (it drops the item) on any open one, and **Open again** on one done lately.
- **Learn from my chats** (in Settings; on by default, and it stays on this computer). To
  find work worth doing, a planning run may read the titles and first lines of your recent
  ordinary chats (up to 12 from the last 30 days): never deleted ones, never other companions'
  work. Deleting a chat makes it forget it: the items that came of it go, with the work chats
  about them. Switched off, it reads none and drops what came of your chats.
- **Real work, in its own computer.** It searches and reads the web, writes and runs code and
  hands bigger jobs to `delegate`. A run on an item has at most 40 tool calls and a limit on
  what they give back; byob tells it when it runs low, so it saves its work (a file in its
  computer, its findings) before the run ends. In this work, writing files in its own computer needs no
  approval, whatever it may do alone: that computer is its sandbox. Running commands there
  needs none either when they can't reach past it: in its container, or on this computer
  when byob's sandbox confines them (Linux and macOS); elsewhere they wait for you.
  Installing software needs none only in its container. Anything outside it (your own files,
  sending a message or an email, spending money) waits for you as **What it may do alone**
  says.
- **Low noise.** It tells you something only when it's worth it: a finding, a warning in time
  to act, or a question only you can answer (once a run, whether it goes out or is held back:
  no rewording its way past). A second look first checks
  each one against the date and time, your goals, what it learned from your feedback and
  everything it posted for you lately (digests, findings, questions),
  and holds back what assumes things you never told it, what you wouldn't care about, routine
  status updates and repeats. What passes is posted in its home chat and reaches you as its
  Reach me says, even if its run is stopped afterwards, and is listed under **Found for you**
  on its page; the rest stays quiet (Everything it did, on its page). Your thumbs up and down
  on what it posts, in its chat or under Found for you, steer this.
- **Pace** (in Settings): **Always working**, **A few times a day** or **Only check-ins and
  watches**. The default follows its model: Always working when the model runs on this
  computer or your local network (it costs nothing per use), resting 2 minutes between runs;
  A few times a day (every 3 hours) when it is a hosted API or a `cli://` agent, which bill
  you. On a paid model its own work has a **day's budget** of its own: **6 runs** and
  **300K tokens** by default (up to 200 runs and 50M tokens), shown on its page and set in
  Settings; at either limit it stops for the day. What it hands to `delegate` counts too.
  Check-ins and watches don't use it.
- **You come first.** A message of yours (anywhere in byob) stops its own work at once (the
  item stays open; it picks it up later), and none starts until a minute and a half after
  your last. Check-ins, watches and hand-offs come before it too. A run that fails rests
  longer each time. **Pause** stops it.

## Quiet hours and budgets

- **Quiet hours** (22:00 to 07:00 by default; change them in Settings). It does no work of
  its own then. Its desktop
  notifications and texts wait and arrive together when they end ("Wren: 2 updates"); the
  tray's dot says something is waiting meanwhile. Approvals still reach your phone, and the
  card in its chat and "Waiting for you" still show them. A check-in or watch that falls due
  in quiet hours runs once when they end.
- **Budget** (in Settings). Each wake may work for **20 minutes** by default (5 to 60; time
  spent waiting for you doesn't count); past it, byob stops it ("ran too long"). Each companion
  wakes at most **12 times a day** by default (up to 96); beyond that a wake is skipped and
  noted in Everything it did. Reflecting on feedback uses one of them.
- **Pause** (in the ⋯ menu on its page, or in the tray) stops what it's doing on its own now,
  and its check-ins, watches and own work until you **Resume** it; you can still talk to it.
  While paused it offers no Check in now.
- At most two companions work on their own at once (apart from your routines, so neither holds
  the other up); one waiting for you doesn't count. One companion does one thing at a time, and
  the rest wait their turn.

## What it may do alone

When you talk to it, it follows your chat's approvals (or the ones you set for it in
Settings), like any chat.

When it works on its own (a check-in, a watch, a plugin's trigger, a task handed to it, Check
in now), it may **only read** unless you allowed more under **What it may do alone**: Read
only (the default), Read with anything else waiting for you, Read and change files on its
computer, or Work freely; never "Never ask". Anything else waits for you. Whatever it may do,
a step that sends a message or an email, sends invitations or spends money always asks
first.

### How approvals reach you

A waiting step reaches you everywhere at once, and the first answer wins:

- the **approval card** in its work chat;
- a **desktop notification**, "Wren is waiting for you" with the step (on Linux with **Allow**
  and **Deny** buttons, answered without opening the window; elsewhere a click opens the chat);
- **Waiting for you** on the Companions page, and in the tray ("N waiting for you"); in a
  browser tab, a toast with Open;
- **My phone**, if its Reach me includes it: a text with **Allow**, **Deny** and **Always for
  Wren**.

**Always for Wren** (on the phone, and on the card while it works alone) lets that one tool run
without asking in Wren's own work from then on. It is for that companion only, never your
other chats, and never for a step that must always be confirmed. Its Settings list these
"Always" tools; remove one there.

**An approval nobody answers is denied after 12 hours**, and the companion carries on without it.

## Texting it from My phone

With My phone set up (see the byob topic, My phone):

- `@wren what did the club decide about the shed?` or `/to wren ...` talks to Wren in its home
  chat, as an ordinary turn of yours: its persona, your chat's approvals, the answer on the
  phone.
- **A reply** to anything it texted continues that chat.
- A message that isn't a reply and names nobody goes to your only companion that reaches My
  phone; with several, byob asks which (or a new chat) with buttons.
- `/companions` lists them as buttons.
- A message to a chat that is still working **steers** the reply it's on.
- Its texts carry its glyph and name. It sends at most 10 a day (the rest arrive together,
  later); approvals have an allowance of their own, so a chatty companion never holds up a
  question.

## Feedback and what it has learned

Give its messages and digests a **thumbs up or down** under them, with **Tell it why** if you
like ("skip the book sales"); on the phone a digest has 👍 / 👎, and a reply to the thanks says
why. A thumb and its why are one piece of feedback (the latest thumb on a message counts), and
the thumb stays on the message in every window. Rewriting your message in its chat, undoing
its changes and denying a step count as feedback too.

Once it has five new pieces of feedback (or fewer, a day after it last looked back, or a day
after the first one if it never has), outside its quiet hours, it looks back on its own and
keeps short notes in its own memory, like "Don't include book sales in digests (from feedback,
Dec 5)". You hear "Wren learned 2 things", with what it added and removed, and its later
replies follow them.

**What Wren has learned** (the tab on its page opens it: the Memory pane in its home chat)
shows the notes: **Forget** one or **Add** your own. They are plain Markdown in byob's config
folder (`companions/<id>/memory.md`, never in its project), so you can edit them in any editor
too. **Notes never change what a companion may do**: only you change that, in its Settings.

## Rooms and hand-offs

A **room** puts several companions (up to 6) in one chat with you. Make one on the Companions
page; **Members…** in the room chat's title menu (or in the ⋯ menu on its card) changes who's
in it and which one leads (Make lead). The room's header shows its members' faces and who
answers; its footer has no folder, model or approvals, because each member answers with its
own.

- Write `@Wren` to ask Wren (type @ and the start of a name; Tab completes it). Name a few
  (`@wren and @ada ...`) and they answer one after the other, up to three; otherwise the room's
  lead answers. Each sees what the others said.
- Any companion can **hand off** a task to another (`hand_off`, in a room or in its own chat).
  In a room, only to the room's other members. The other works on it alone in a work chat of
  its own, under the stricter of the two companions' rules (what either may not do alone waits
  for you, and its card offers no "Always"; its own "Always" tools don't count there), and its
  result comes back where the task came from as a message from it. A task is handed on at
  most 3 times, one chat hands off at most 10 tasks an hour, and a companion never hands a
  task to itself. If the other never gets to it (paused, deleted, out of wakes), you hear
  "Wren didn't get to it", and why.

Deleting a room deletes it for good, with its chat (not while a reply runs there). A room
whose last member is deleted goes too.

Inside any turn, a companion has everything byob already has: web, mail, calendar, HTML apps
and coding subagents (`delegate`).

## The Companions page

**Companions** in the sidebar (a dot when one waits for you or did something you haven't
seen) opens the page. Under it, each companion says how it is at a glance: needs you (a step
to allow, or a question it asked that you haven't answered in its chat), working, resting,
quiet or paused.

- **Needs you** on top: each step that waits for your answer, with **Allow**, **Deny** and
  Open. A question it asked you waits for you too (its status says so) until you write back
  in its chat or press **Not now**, for up to three days.
- A card for each companion: what it's doing now ("Working on: …", "Resting until 3:10 PM",
  "Waiting for you: …", "Asks you: …", "Paused") and what's next, and one action: **Talk**,
  **Review** when it needs you, **Resume** when paused. A click anywhere else opens its page.
  Then your rooms, a card each with its members' faces and who answers first.
- A companion's page leads with what it's for in a line, then what it's doing now (**Watch it
  work** opens the chat it works in), with **Talk**, **Check in now** and a ⋯ menu (Pause or
  Resume, Settings, Delete). Its **Overview** tab has:
  - **Needs you**: what it waits on, answered right there, and questions it asked you
    (**Answer** in its chat, or **Not now**); a question you've written back to in its chat
    leaves on its own;
  - **Found for you**: what it posted for you, newest first, with thumbs up and down (a thumb
    you gave in the chat shows here too) and Open in chat. Deleting the chat takes what it
    posted there off this list;
  - **Up next**: its agenda (see Its own work): why each item matters in plain words, the goal
    it serves and the chat of yours it came from (a link);
  - **Everything it did**, folded: one line a run in plain words ("Looked at its watch
    Clock check: nothing new"); a line opens its chat.

  Beside it: **Goals**, **Watches**, **What it has learned** and **Settings** (model,
  computer, what it may do alone and its "Always" tools, its own work, Reach me, quiet hours,
  budget, Delete).

A companion's chat shows what it's doing next to its name, and its title menu opens its page.

The tray menu has **Companions** (each with how it is: needs you, working on …, paused; and
Talk, Check in now, Pause or Resume) and "N waiting for you" (steps to allow and questions
it asked).

On a phone the page fills the screen, and its tabs (Overview, Goals, Watches, Learned,
Settings) stay on one line.

## From the command line

`byob --check-in NAME` asks the byob that's running to have the companion NAME check in now
(a byob started with `--headless` refuses: use Check in now on its Companions page). With no
byob running it says so.

## Limits

- **Always-on means while byob runs**: in the window, or in the tray after you close it (Keep
  running in the background: Always, the default; or When routines are on, which counts an
  awake companion). `byob --background` (Start byob when you log in) starts it hidden at login.
  Nothing runs while byob is quit.
- **Nothing leaves your machine** except to your model server and the services your own
  requests reach (web, mail, calendar, My phone). There is no telemetry.
- **No voice calls**, and no telephony: the composer's voice input isn't connected yet.
- **One phone**: companions share My phone and sign their texts with their name.
- Waiting wakes and approvals live in memory: quitting byob stops what's running and says so.
- At most 16 companions, 12 goals each, 32 rooms of up to 6.
- Whether a model is free is byob's guess from its address (this computer, private network
  addresses, `.local` and single-word host names count as free). A paid API behind such an
  address works back to back: choose A few times a day for it.

## Turning it off

Companions are the bundled **companions** plugin (Settings → Plugins). Switched off, the
page, the tools and the persona are hidden; a companion's work keeps its safety rules either
way.
