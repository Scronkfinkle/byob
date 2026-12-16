//! Messages wrap inside the window: nothing in the transcript is laid out wider than the
//! chat, which would push every message after it past the right edge, cut off mid-word
//! (issue #6).

use egui::{Pos2, Rect, Shape, Vec2};

use super::*;

/// A paragraph that wraps in any chat, found again by its first words.
const LONG: &str = "Paragraph begins here and goes on for a good while so that it has to wrap several times over in any chat column, with words like wrapping, column, window and edge, until the full link stays inside the window.";

fn entry(id: u64, role: byob_protocol::EntryRole, content: &str) -> byob_protocol::Entry {
    byob_protocol::Entry {
        id,
        role,
        content: content.into(),
        reasoning: String::new(),
        done: true,
        error: None,
        stats: None,
        steps: vec![],
        undoable: false,
        undone: false,
        attachments: vec![],
    }
}

/// A finished tool call that took a screenshot (as `ui_screenshot` does), shown in the reply.
fn screenshot_step() -> byob_protocol::Step {
    byob_protocol::Step {
        id: 10,
        tool: "ui_screenshot".into(),
        title: "Took a screenshot".into(),
        access: byob_protocol::ToolAccess::Read,
        status: StepStatus::Done,
        detail: String::new(),
        changes: vec![],
        at: 0,
        preview: None,
        media: vec![byob_protocol::MediaRef::new(".byob/shot.png", 1)],
        artifacts: vec![],
        delegation: None,
        ask: None,
        views: vec![],
        review: None,
    }
}

/// Every piece of text painted: what, where, and what it's clipped to.
fn texts(shapes: &[egui::epaint::ClippedShape]) -> Vec<(String, Rect, Rect)> {
    fn walk(shape: &Shape, clip: Rect, out: &mut Vec<(String, Rect, Rect)>) {
        match shape {
            Shape::Text(t) => out.push((t.galley.text().to_owned(), t.visual_bounding_rect(), clip)),
            Shape::Vec(v) => v.iter().for_each(|s| walk(s, clip, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    for cs in shapes {
        walk(&cs.shape, cs.clip_rect, &mut out);
    }
    out
}

/// A transcript to lay out: its entries, what the engine answers when asked for media,
/// texts to click once drawn (a step to open, "Thought"), and texts that must show.
#[derive(Default)]
struct Chat {
    entries: Vec<byob_protocol::Entry>,
    media: Vec<(String, byob_protocol::MediaContent)>,
    /// Texts to click, this far right of where they start (left of it: an arrow).
    clicks: Vec<(&'static str, f32)>,
    shown: Vec<&'static str>,
    /// More the engine says with the transcript, and once asked (with the media).
    before: Vec<ServerMsg>,
    after: Vec<ServerMsg>,
}

/// Lays `chat` out at `width` points (zoom and the display's scaling only change how many
/// points wide the window is) with `knobs`. What doesn't fit: a message ending further
/// right than the first, or past the chat's edge, or a paragraph ([`LONG`]) past it.
fn chat_overflow(width: f32, knobs: theme::Knobs, chat: &Chat) -> Vec<String> {
    let fake = Fake::default();
    let mut app = crowded_with(fake.clone());
    let mut prefs = app.prefs().clone();
    prefs.knobs = knobs;
    app.set_prefs(prefs);
    fake.inbox.lock().unwrap().push(ServerMsg::Transcript { entries: chat.entries.clone() });
    fake.inbox.lock().unwrap().extend(chat.before.iter().cloned());
    let ctx = egui::Context::default();
    ctx.global_style_mut(|s| s.animation_time = 0.0);
    let mut shapes = Vec::new();
    let mut clicks = chat.clicks.iter();
    let mut release: Option<Pos2> = None;
    let at = format!("{width} wide, {:?} bubbles, {:?}, {:?}", knobs.user_bubble, knobs.align, knobs.density);
    for i in 0..8 + 2 * chat.clicks.len() {
        if i == 1 {
            fluid::with(&ctx, fluid::Fluid::wake);
        }
        if i == 2 {
            // Asked for by now: the engine answers.
            for (path, content) in &chat.media {
                fake.inbox.lock().unwrap().push(ServerMsg::Media { path: path.clone(), content: content.clone() });
            }
            fake.inbox.lock().unwrap().extend(chat.after.iter().cloned());
        }
        let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
        let mut events = Vec::new();
        if let Some(pos) = release.take() {
            events.push(button(pos, false));
        } else if i >= 4
            && let Some(what) = clicks.next()
        {
            let pos = texts(&shapes).into_iter().find(|t| t.0.starts_with(what.0)).map(|t| t.1.left_center() + Vec2::new(what.1, 0.0));
            let pos = pos.unwrap_or_else(|| panic!("{at}: {} is drawn, to click", what.0));
            events.extend([egui::Event::PointerMoved(pos), button(pos, true)]);
            release = Some(pos);
        }
        // Tall enough that the whole chat is drawn.
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(width, 6000.0))),
            events,
            time: Some(f64::from(u32::try_from(i).unwrap()) * 0.1),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| app.ui(ui));
        out.textures_delta.clear();
        shapes = out.shapes;
    }
    let all = texts(&shapes);
    let els = fluid::with(&ctx, |f| f.elements.clone()).unwrap_or_default();
    let screen = ctx.content_rect();
    let edge = els.iter().find(|e| e.path == "chat").map_or(screen.max.x, |e| e.rect.max.x.min(screen.max.x));
    let mut bad = Vec::new();
    // What must show is drawn (text laid out past the edge isn't), and whole.
    for name in &chat.shown {
        match all.iter().find(|t| t.0.starts_with(name)) {
            None => bad.push(format!("{at}: {name:?} isn't shown")),
            Some((_, r, _)) if r.max.x > edge + 0.5 => bad.push(format!("{at}: {name:?} reaches {:.1}, past the chat's edge at {edge:.1}", r.max.x)),
            Some(_) => {}
        }
    }
    let messages: Vec<_> =
        els.iter().filter(|e| e.path.starts_with("chat/") && e.is_region() && (e.path.contains("you.") || e.path.contains("byob."))).collect();
    assert_eq!(messages.len(), chat.entries.len(), "{at}: the messages are listed: {:?}", els.iter().map(|e| &e.path).collect::<Vec<_>>());
    // Every message ends where the first one does (yours are on the right in chat style),
    // inside the chat.
    let first = messages[0].rect.max.x;
    for m in &messages {
        if (m.rect.max.x - first).abs() > 0.5 || m.rect.max.x > edge + 0.5 {
            bad.push(format!("{at}: {} reaches {:.1} ({} ends at {first:.1}, the chat at {edge:.1})", m.path, m.rect.max.x, messages[0].path));
        }
    }
    let paragraphs: Vec<&(String, Rect, Rect)> = all.iter().filter(|(text, _, _)| text.starts_with("Paragraph begins")).collect();
    let expected = chat.entries.iter().filter(|e| e.content.contains("Paragraph begins")).count();
    assert_eq!(paragraphs.len(), expected, "{at}: the messages are drawn");
    for (_, r, clip) in paragraphs {
        if r.max.x > clip.max.x.min(edge) + 0.5 {
            bad.push(format!("{at}: a paragraph reaches {:.1}, past the chat's edge at {:.1}", r.max.x, clip.max.x.min(edge)));
        }
    }
    bad
}

/// The chat with a photo you attached and a screenshot in a reply (images wider than the
/// chat), long paragraphs in and after them.
fn overflow(width: f32, knobs: theme::Knobs) -> Vec<String> {
    let shot = crate::capture::encode(&egui::ColorImage::filled([1600, 1000], egui::Color32::GRAY)).unwrap();
    let mut reply = entry(2, byob_protocol::EntryRole::Assistant, &format!("Here it is.\n\n{LONG}"));
    reply.steps = vec![screenshot_step()];
    let mut yours = entry(1, byob_protocol::EntryRole::User, LONG);
    yours.attachments = vec![byob_protocol::MediaRef::new("photo.png", 1)];
    let entries = vec![yours, reply, entry(3, byob_protocol::EntryRole::User, LONG), entry(4, byob_protocol::EntryRole::Assistant, LONG)];
    let media = [".byob/shot.png", "photo.png"]
        .into_iter()
        .map(|p| (p.to_owned(), byob_protocol::MediaContent::Image { mime: "image/png".into(), data: shot.clone() }))
        .collect();
    chat_overflow(width, knobs, &Chat { entries, media, clicks: vec![], shown: vec!["shot.png", "photo.png"], ..Chat::default() })
}

/// `content` in a reply (which may carry `steps`), then a paragraph of yours and a reply
/// that must still wrap inside the chat.
fn with_reply(content: &str, steps: Vec<byob_protocol::Step>) -> Vec<byob_protocol::Entry> {
    let mut reply = entry(1, byob_protocol::EntryRole::Assistant, content);
    reply.steps = steps;
    vec![reply, entry(2, byob_protocol::EntryRole::User, LONG), entry(3, byob_protocol::EntryRole::Assistant, LONG)]
}

/// A finished tool step titled `title`.
fn step(id: u64, title: &str) -> byob_protocol::Step {
    byob_protocol::Step { id, title: title.into(), tool: "run".into(), media: vec![], ..screenshot_step() }
}

/// Widths from the narrowest phone byob supports up to a wide window.
fn widths() -> impl Iterator<Item = f32> {
    [260.0, 300.0, 390.0, 700.0, 1100.0].into_iter()
}

fn check(chat: &Chat) {
    let mut bad = Vec::new();
    for width in widths() {
        bad.extend(chat_overflow(width, theme::Knobs::default(), chat));
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// A chart in a reply on a phone: it shrinks to the chat (it had a 220-point minimum, wider
/// than a phone's bubble).
#[test]
fn charts_fit_a_phone_chat() {
    let spec = byob_types::chart::validate(
        &serde_json::json!({"type": "bar", "title": "Sales", "x": "m", "series": ["v"], "data": [{"m": "a", "v": 1}, {"m": "b", "v": 2}]}),
    )
    .unwrap();
    let mut s = step(10, "Made a chart");
    s.media = vec![byob_protocol::MediaRef::new("sales.chart.json", 1)];
    check(&Chat {
        entries: with_reply("Here it is.", vec![s]),
        media: vec![("sales.chart.json".into(), byob_protocol::MediaContent::Chart { spec })],
        clicks: vec![("Show data", 5.0)],
        shown: vec!["Sales"],
        ..Chat::default()
    });
}

/// Something with no spaces to wrap at, longer than any chat is wide.
fn unbroken() -> String {
    format!("/home/someone/projects/{}report.csv", "a-folder-with-a-very-long-name/".repeat(12))
}

/// An opened tool step with a long path in its file changes (they sat in one row that
/// didn't wrap) and in its details.
#[test]
fn opened_steps_with_long_paths_fit() {
    let mut s = step(10, "Saved the report");
    s.changes = vec![byob_protocol::FileChange::Created { path: unbroken() }, byob_protocol::FileChange::Moved { from: unbroken(), to: unbroken() }];
    s.detail = unbroken();
    check(&Chat {
        entries: with_reply("Done.", vec![s]),
        clicks: vec![("Saved the report", -30.0)],
        shown: vec!["+ created", "Keep in Library"],
        ..Chat::default()
    });
}

/// Replies in Markdown with long words, links, inline code, code blocks and tables: they
/// wrap, or scroll in their own box.
#[test]
fn markdown_fits() {
    let long = unbroken();
    let row = |c: &str| format!("| {} |", [c; 9].join(" | "));
    let content = format!(
        "# {long}\n\nA word: {long} and a link https://example.com{long} and [a named one](https://example.com{long}) and `{long}`.\n\n\
         ```\nlet x = \"{long}\";\n```\n\n{}\n{}\n{}\n\n- {long}\n  - {long}\n\n> {long}\n\n$$\\frac{{1}}{{2}} + {}$$\n\n{LONG}",
        row("Heading"),
        row("---"),
        row("a cell with a few words in it"),
        "x + ".repeat(80) + "x",
    );
    check(&Chat { entries: with_reply(&content, vec![]), ..Chat::default() });
}

/// A tool asking for approval with a long command, path and arguments; a question.
#[test]
fn approval_cards_fit() {
    let long = unbroken();
    let mut s = step(10, &format!("Run {long}"));
    s.status = StepStatus::Waiting;
    s.tool = format!("tool_{}", "x".repeat(60));
    s.preview =
        Some(byob_protocol::Preview::Args { fields: vec![("path".into(), long.clone()), (long.clone(), "value".into())], code: Some(long.clone()), more: 0 });
    s.ask = Some(Box::new(byob_protocol::Ask { text: long.clone(), warning: Some(long.clone()), ..Default::default() }));
    let mut moved = step(11, &format!("Move {long}"));
    moved.status = StepStatus::Waiting;
    moved.preview = Some(byob_protocol::Preview::Write {
        path: long.clone(),
        bytes: 10,
        replaces: false,
        lines: vec![byob_protocol::DiffLine { kind: byob_protocol::LineKind::Added, text: long.clone() }],
        more: 0,
    });
    check(&Chat { entries: with_reply("", vec![s, moved]), shown: vec!["Run /home", "Move /home", "tool_x", "Allow"], ..Chat::default() });
}

/// A plugin's view on a step: a table with more columns than fit, a wide canvas, a row of
/// chips and buttons, a long text.
#[test]
fn plugin_views_fit() {
    let long = unbroken();
    let columns: Vec<_> = (0..8).map(|i| serde_json::json!({"key": format!("c{i}"), "label": format!("Column {i}"), "width": 160})).collect();
    let tree = serde_json::json!({"type": "column", "children": [
        {"type": "text", "text": long},
        {"type": "table", "name": "t", "columns": columns, "rows": [["a", "b", "c", "d", "e", "f", "g", "h"]], "height": 100},
        {"type": "table", "name": "auto", "columns": [{"key": "a"}, {"key": "b"}, {"key": "c"}, {"key": "d"}, {"key": "e"}, {"key": "f"}], "rows": [[1, 2, 3, 4, 5, 6]]},
        {"type": "row", "children": [{"type": "chip", "text": long}, {"type": "button", "label": long, "action": "go"}]},
        {"type": "canvas", "width": 2000, "height": 100, "shapes": []},
        {"type": "progress", "value": 0.5, "label": long},
        {"type": "input", "name": "q", "value": ""},
        {"type": "grid", "name": "g", "rows": 5, "cols": 40},
        {"type": "row", "children": [{"type": "card", "title": long, "children": []}, {"type": "column", "children": [{"type": "text", "text": long}]}]},
    ]});
    let (node, _) = byob_protocol::tree::decode_str(&tree.to_string());
    let mut s = step(10, "Showed a table");
    let web = byob_protocol::web::WebCard {
        plugin: format!("a-plugin-{}", "with-a-long-name-".repeat(4)),
        view: "board".into(),
        key: String::new(),
        data: serde_json::Value::Null,
        text: String::new(),
    };
    s.views = vec![node.to_view(), byob_protocol::View::of(&web)];
    check(&Chat { entries: with_reply("Here.", vec![s]), shown: vec!["Column 0", "/home/someone", "Maximize"], ..Chat::default() });
}

/// A reply's opened thoughts and an error, both with a long path.
#[test]
fn thoughts_and_errors_fit() {
    let mut reply = with_reply("Here.", vec![]);
    reply[0].reasoning = format!("Looking at {}.", unbroken());
    reply[0].error = Some(format!("Couldn't read {}", unbroken()));
    check(&Chat { entries: reply, clicks: vec![("Thought", 5.0)], shown: vec!["Looking at"], ..Chat::default() });
}

/// Files you attached with long names: their chips fit the chat.
#[test]
fn attached_files_fit() {
    let name = format!("{}.zip", "a-file-with-a-long-name-".repeat(8));
    let mut yours = entry(1, byob_protocol::EntryRole::User, "Here.");
    yours.attachments = vec![byob_protocol::MediaRef::new(name.clone(), 10), byob_protocol::MediaRef::new("short.txt", 10)];
    let mut reply = entry(2, byob_protocol::EntryRole::Assistant, "Thanks.");
    reply.steps = vec![byob_protocol::Step { media: vec![byob_protocol::MediaRef::new(name, 10)], ..step(10, "Zipped it") }];
    let entries = vec![yours, reply, entry(3, byob_protocol::EntryRole::User, LONG), entry(4, byob_protocol::EntryRole::Assistant, LONG)];
    check(&Chat { entries, shown: vec!["short.txt"], ..Chat::default() });
}

/// A question with long options and a free answer, and a subagent with a long name and
/// task, opened.
#[test]
fn questions_and_subagents_fit() {
    let long = unbroken();
    let mut q = step(10, "A question");
    q.status = StepStatus::Waiting;
    q.ask = Some(Box::new(byob_protocol::Ask {
        text: format!("Which one, {long}?"),
        choice: Some(byob_protocol::Choice { options: vec![long.clone(), "No".into()], free_text: true, ..Default::default() }),
        ..Default::default()
    }));
    let mut d = step(11, "Delegated");
    d.delegation = Some(Box::new(byob_protocol::Delegation {
        agent: format!("researcher-{}", "x".repeat(80)),
        task: long.clone(),
        model: long.clone(),
        content: format!("Found {long}"),
        state: byob_protocol::DelegationState::Running,
        ..Default::default()
    }));
    check(&Chat { entries: with_reply("", vec![q, d]), shown: vec!["Which one", "Skip", "Found /home"], ..Chat::default() });
}

/// A document artifact's card in a reply on a phone, with a long title, version note and
/// preview lines and three versions: the card, its buttons and the messages after it stay
/// inside the chat (issue #9).
#[test]
fn artifact_cards_fit_a_phone_chat() {
    use byob_protocol::{Artifact, ArtifactKind, ArtifactRef, ArtifactVersion};
    let title = "byob issue: images dropped on replay from the chat history, with a title much longer than a phone is wide";
    let versions = (1..=3)
        .map(|n| ArtifactVersion {
            n,
            path: format!(".byob/artifacts/issue/v{n}"),
            created_at: 0,
            note: format!("Revision {n}: {LONG}"),
            size: 3,
            turn: String::new(),
        })
        .collect();
    let artifact = Artifact {
        id: "issue".into(),
        kind: ArtifactKind::Text,
        content_type: ArtifactKind::Text.content_type("byob-issue-image-replay.md").into(),
        title: title.into(),
        filename: "byob-issue-image-replay.md".into(),
        versions,
        network: false,
    };
    let doc = format!(
        "# {title}\n\n**Type:** bug (behavior gap) · **Area:** chat storage / history {}\n\n{}\n\nEnvironment and more lines after it.",
        unbroken(),
        unbroken()
    );
    let mut s = step(10, &format!("Made {title}"));
    s.artifacts = vec![ArtifactRef { id: "issue".into(), version: 3 }];
    s.media = vec![byob_protocol::MediaRef::new("byob-issue-image-replay.md", 10)];
    check(&Chat {
        entries: with_reply("Drafted.", vec![s]),
        before: vec![ServerMsg::Artifacts { chat: None, artifacts: vec![artifact] }],
        after: vec![ServerMsg::ArtifactFile {
            id: "issue".into(),
            version: 3,
            data: Some(byob_protocol::media::encode(doc.as_bytes())),
            error: None,
            picture: None,
        }],
        shown: vec!["Show", "Export", "3 versions", "**Type:"],
        ..Chat::default()
    });
}

/// Images wider than the chat (a screenshot in a reply, a photo you attached) at every
/// width from a phone up: the messages after them wrap inside the chat, not past its right
/// edge. An image filled the chat and its frame added its margins on top, so everything
/// after it was laid out wider than the window and cut off mid-word (zooming out hid it:
/// the image then fit).
#[test]
fn messages_after_an_image_still_wrap_inside_the_chat() {
    let mut bad = Vec::new();
    for width in (260..=1400).step_by(20) {
        #[allow(clippy::cast_precision_loss)] // small
        bad.extend(overflow(width as f32, theme::Knobs::default()));
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// Every bubble style and alignment, at every density: a bubble is as wide as the chat,
/// never wider.
#[test]
fn bubbles_of_every_style_fit_the_chat() {
    use theme::{Align, BubbleStyle, Density};
    let mut bad = Vec::new();
    for style in [BubbleStyle::Filled, BubbleStyle::Outlined, BubbleStyle::Minimal] {
        for align in [Align::Stacked, Align::Chat] {
            for density in Density::ALL {
                let knobs = theme::Knobs { user_bubble: style, assistant_bubble: style, align, density, ..theme::Knobs::default() };
                for width in [390.0, 700.0, 1100.0] {
                    bad.extend(overflow(width, knobs));
                }
            }
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}
