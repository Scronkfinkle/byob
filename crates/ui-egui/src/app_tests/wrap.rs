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

/// The chat at `width` points (zoom and the display's scaling only change how many points
/// wide the window is) with `knobs`: a photo you attached and a screenshot in a reply
/// (images wider than the chat), long paragraphs in and after them. What doesn't fit: a
/// message ending further right than the first, or past the chat's edge, or a paragraph
/// past it.
fn overflow(width: f32, knobs: theme::Knobs) -> Vec<String> {
    let shot = crate::capture::encode(&egui::ColorImage::filled([1600, 1000], egui::Color32::GRAY)).unwrap();
    let fake = Fake::default();
    let mut app = crowded_with(fake.clone());
    let mut prefs = app.prefs().clone();
    prefs.knobs = knobs;
    app.set_prefs(prefs);
    let mut reply = entry(2, byob_protocol::EntryRole::Assistant, &format!("Here it is.\n\n{LONG}"));
    reply.steps = vec![screenshot_step()];
    let mut yours = entry(1, byob_protocol::EntryRole::User, LONG);
    yours.attachments = vec![byob_protocol::MediaRef::new("photo.png", 1)];
    let entries = vec![yours, reply, entry(3, byob_protocol::EntryRole::User, LONG), entry(4, byob_protocol::EntryRole::Assistant, LONG)];
    fake.inbox.lock().unwrap().push(ServerMsg::Transcript { entries });
    let ctx = egui::Context::default();
    let mut shapes = Vec::new();
    for i in 0..8 {
        if i == 1 {
            fluid::with(&ctx, fluid::Fluid::wake);
        }
        if i == 2 {
            // Asked for by now: the engine answers.
            for path in [".byob/shot.png", "photo.png"] {
                let content = byob_protocol::MediaContent::Image { mime: "image/png".into(), data: shot.clone() };
                fake.inbox.lock().unwrap().push(ServerMsg::Media { path: path.into(), content });
            }
        }
        // Tall enough that the whole chat is drawn.
        let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(width, 2400.0))), ..Default::default() };
        let mut out = ctx.run_ui(input, |ui| app.ui(ui));
        out.textures_delta.clear();
        shapes = out.shapes;
    }
    let at = format!("{width} wide, {:?} bubbles, {:?}, {:?}", knobs.user_bubble, knobs.align, knobs.density);
    let all = texts(&shapes);
    assert!(["shot.png", "photo.png"].iter().all(|name| all.iter().any(|t| t.0 == *name)), "{at}: the images are shown");
    let els = fluid::with(&ctx, |f| f.elements.clone()).unwrap_or_default();
    let screen = ctx.content_rect();
    let edge = els.iter().find(|e| e.path == "chat").map_or(screen.max.x, |e| e.rect.max.x.min(screen.max.x));
    let messages: Vec<_> =
        els.iter().filter(|e| e.path.starts_with("chat/") && e.is_region() && (e.path.contains("you.") || e.path.contains("byob."))).collect();
    assert_eq!(messages.len(), 4, "{at}: the messages are listed: {:?}", els.iter().map(|e| &e.path).collect::<Vec<_>>());
    let mut bad = Vec::new();
    // Every message ends where the first one does (yours are on the right in chat style),
    // inside the chat.
    let first = messages[0].rect.max.x;
    for m in &messages {
        if (m.rect.max.x - first).abs() > 0.5 || m.rect.max.x > edge + 0.5 {
            bad.push(format!("{at}: {} reaches {:.1} ({} ends at {first:.1}, the chat at {edge:.1})", m.path, m.rect.max.x, messages[0].path));
        }
    }
    let paragraphs: Vec<&(String, Rect, Rect)> = all.iter().filter(|(text, _, _)| text.starts_with("Paragraph begins")).collect();
    assert_eq!(paragraphs.len(), 4, "{at}: the messages are drawn");
    for (_, r, clip) in paragraphs {
        if r.max.x > clip.max.x.min(edge) + 0.5 {
            bad.push(format!("{at}: a paragraph reaches {:.1}, past the chat's edge at {:.1}", r.max.x, clip.max.x.min(edge)));
        }
    }
    bad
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
