//! Charts and images inline in the conversation. Entries and steps carry [`MediaRef`]s; the
//! content is fetched once per path with `GetMedia`, decoded here (PNG/JPEG via `image`,
//! also in the browser; the engine sends SVGs drawn as PNG) and kept as a texture.

use std::collections::HashMap;
use std::io::Cursor;

use byob_protocol::media::{self, ChartSpec};
use byob_protocol::{ClientMsg, Entry, MediaContent, MediaKind, MediaRef};
use egui::{Sense, Stroke, vec2};

use crate::theme::Tokens;

/// Tallest an inline image is drawn.
const MAX_IMAGE_HEIGHT: f32 = 420.0;
/// Decoder limits for images from the engine.
const MAX_DECODE_SIDE: u32 = 8192;
const MAX_DECODE_ALLOC: u64 = 256 * 1024 * 1024;

enum Item {
    /// Asked the engine; waiting for the answer.
    Requested,
    /// Answer received, not yet turned into a texture.
    Received(MediaContent),
    Chart(Box<ChartSpec>),
    Image(egui::TextureHandle),
    Failed(String),
}

/// Media content by `path` and `size` (a file a later call rewrites shows its new content).
#[derive(Default)]
pub struct Cache {
    items: HashMap<(String, u64), Item>,
    wanted: Vec<String>,
}

impl Cache {
    /// Apply a `ServerMsg::Media`.
    pub fn received(&mut self, path: &str, content: &MediaContent) {
        for ((p, _), item) in &mut self.items {
            if p == path && matches!(item, Item::Requested) {
                *item = Item::Received(content.clone());
            }
        }
    }

    /// Some media is still on its way (for scripted screenshots).
    pub fn loading(&self) -> bool {
        self.items.values().any(|i| matches!(i, Item::Requested | Item::Received(_)))
    }

    /// `GetMedia` requests to send.
    pub fn take_requests(&mut self) -> Vec<ClientMsg> {
        let mut paths = std::mem::take(&mut self.wanted);
        paths.dedup();
        paths.into_iter().map(|path| ClientMsg::GetMedia { path }).collect()
    }

    /// Draw the user's attachments and the media of every step of `entry` (except steps
    /// that made artifacts: their cards show them).
    pub fn show_entry(&mut self, ui: &mut egui::Ui, t: &Tokens, entry: &Entry) {
        let step_media = entry.steps.iter().filter(|s| s.artifacts.is_empty()).flat_map(|s| s.media.iter());
        let refs: Vec<&MediaRef> = entry.attachments.iter().chain(step_media).collect();
        if refs.is_empty() {
            return;
        }
        let (files, shown): (Vec<&MediaRef>, Vec<&MediaRef>) = refs.into_iter().partition(|r| r.kind == MediaKind::File);
        if !files.is_empty() {
            ui.horizontal_wrapped(|ui| {
                let full = ui.available_width();
                for r in files {
                    // A frame doesn't move to the next row on its own: one that doesn't fit
                    // went on past the chat's edge (issue #6).
                    let left = ui.available_size_before_wrap().x;
                    if left < full - 0.5 && chip_width(ui, t, r) > left {
                        ui.end_row();
                    }
                    chip(ui, t, r);
                }
            });
        }
        for r in shown {
            self.show(ui, t, r);
        }
    }

    /// Draw one chart or image, requesting it first if needed.
    pub fn show(&mut self, ui: &mut egui::Ui, t: &Tokens, r: &MediaRef) {
        let key = (r.path.clone(), r.size);
        let item = self.items.entry(key.clone()).or_insert_with(|| {
            self.wanted.push(r.path.clone());
            Item::Requested
        });
        if let Item::Received(content) = item {
            *item = convert(ui.ctx(), &r.path, content);
        }
        match item {
            Item::Requested | Item::Received(_) => {
                ui.horizontal(|ui| {
                    crate::theme::spinner(ui, t, None);
                    ui.label(egui::RichText::new(format!("Loading {}…", r.name())).small().color(t.text_dim));
                });
            }
            Item::Chart(spec) => crate::chart::show(ui, t, spec, egui::Id::unique(("chart", &key))),
            Item::Image(tex) => image(ui, t, tex, r),
            Item::Failed(e) => {
                ui.label(egui::RichText::new(format!("Couldn't show {}: {e}", r.name())).small().color(t.text_dim));
            }
        }
    }
}

fn convert(ctx: &egui::Context, path: &str, content: &MediaContent) -> Item {
    match content {
        MediaContent::Chart { spec } => Item::Chart(Box::new(spec.clone())),
        MediaContent::Error { message } => Item::Failed(message.clone()),
        MediaContent::Image { data, .. } => match media::decode(data).and_then(|b| decode_image(&b)) {
            Ok(img) => Item::Image(ctx.load_texture(path, img, egui::TextureOptions::LINEAR)),
            Err(e) => Item::Failed(e),
        },
    }
}

/// PNG/JPEG bytes → pixels, refusing images too large to hold.
pub fn decode_image(bytes: &[u8]) -> Result<egui::ColorImage, String> {
    let mut reader = image::ImageReader::new(Cursor::new(bytes)).with_guessed_format().map_err(|e| format!("unreadable image: {e}"))?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_DECODE_SIDE);
    limits.max_image_height = Some(MAX_DECODE_SIDE);
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    reader.limits(limits);
    let img = reader.decode().map_err(|e| format!("unreadable image: {e}"))?.to_rgba8();
    let size = [usize::try_from(img.width()).unwrap_or(0), usize::try_from(img.height()).unwrap_or(0)];
    Ok(egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw()))
}

/// A small preview of PNG/JPEG bytes, at most `max_side` pixels on its longer side (same
/// decoder limits as [`decode_image`]).
pub fn thumbnail(bytes: &[u8], max_side: u32) -> Result<egui::ColorImage, String> {
    let full = decode_image(bytes)?;
    let [w, h] = full.size;
    let (w, h) = (u32::try_from(w).unwrap_or(0), u32::try_from(h).unwrap_or(0));
    if w == 0 || h == 0 {
        return Err("empty image".into());
    }
    let scale = (f64::from(max_side) / f64::from(w.max(h))).min(1.0);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // both ≤ max_side, ≥ 1
    let (tw, th) = (((f64::from(w) * scale).round() as u32).max(1), ((f64::from(h) * scale).round() as u32).max(1));
    let rgba: Vec<u8> = full.pixels.iter().flat_map(|c| c.to_srgba_unmultiplied()).collect();
    let img = image::RgbaImage::from_raw(w, h, rgba).ok_or("unreadable image")?;
    let small = image::imageops::thumbnail(&img, tw, th);
    let size = [usize::try_from(small.width()).unwrap_or(0), usize::try_from(small.height()).unwrap_or(0)];
    Ok(egui::ColorImage::from_rgba_unmultiplied(size, small.as_raw()))
}

fn image(ui: &mut egui::Ui, t: &Tokens, tex: &egui::TextureHandle, r: &MediaRef) {
    let natural = tex.size_vec2();
    if natural.x <= 0.0 || natural.y <= 0.0 {
        return;
    }
    let frame = egui::Frame::new().stroke(Stroke::new(1.0, t.border)).corner_radius(t.round(8.0)).inner_margin(4.0);
    // As wide as the room inside the frame at most: an image as wide as the chat plus the
    // frame around it widened the chat, so the messages after it ran past the window's edge.
    let room = (ui.available_width() - frame.total_margin().sum().x).max(1.0);
    let scale = (room / natural.x).min(MAX_IMAGE_HEIGHT / natural.y).min(1.0);
    let size = natural * scale;
    // An SVG (drawn by the engine) often leaves its background transparent: white under it,
    // so dark lines don't vanish on a dark theme.
    let svg = r.path.to_ascii_lowercase().ends_with(".svg");
    frame.show(ui, |ui| {
        let behind = svg.then(|| ui.painter().add(egui::Shape::Noop));
        let shown = ui.add(egui::Image::from_texture(egui::load::SizedTexture::new(tex.id(), size)).corner_radius(t.round(6.0))).on_hover_text(&r.path);
        if let Some(slot) = behind {
            ui.painter().set(slot, egui::Shape::rect_filled(shown.rect, t.round(6.0), egui::Color32::WHITE));
        }
        ui.label(egui::RichText::new(r.name()).small().color(t.text_dim));
    });
}

/// How wide `text` is in small type.
fn small_width(ui: &egui::Ui, t: &Tokens, text: &str) -> f32 {
    ui.painter().layout_no_wrap(text.to_owned(), egui::TextStyle::Small.resolve(ui.style()), t.text).size().x
}

/// How wide [`chip`] draws `r` with room for all of it.
fn chip_width(ui: &egui::Ui, t: &Tokens, r: &MediaRef) -> f32 {
    let gap = ui.spacing().item_spacing.x;
    let size = if r.size > 0 { gap + small_width(ui, t, &media::size_label(r.size)) } else { 0.0 };
    2.0 * t.pad(8.0) + 2.0 + 10.0 + gap + small_width(ui, t, r.name()) + size
}

/// A small file chip: name and size.
pub fn chip(ui: &mut egui::Ui, t: &Tokens, r: &MediaRef) {
    egui::Frame::new().fill(t.button_bg).stroke(Stroke::new(1.0, t.border)).corner_radius(t.round(6.0)).inner_margin(vec2(t.pad(8.0), t.pad(4.0))).show(
        ui,
        |ui| {
            ui.horizontal(|ui| {
                let (rect, _) = ui.allocate_exact_size(vec2(10.0, 12.0), Sense::hover());
                ui.painter().rect_stroke(rect, 2.0, Stroke::new(1.0, t.text_dim), egui::StrokeKind::Inside);
                let size = (r.size > 0).then(|| media::size_label(r.size));
                // A long name is cut short (whole on hover): it widened the chat (issue #6).
                let size_w = size.as_ref().map_or(0.0, |s| small_width(ui, t, s) + ui.spacing().item_spacing.x);
                let room = (ui.available_width() - size_w).max(24.0);
                ui.scope(|ui| {
                    ui.set_max_width(room);
                    ui.add(egui::Label::new(egui::RichText::new(r.name()).small().color(t.text)).truncate());
                });
                if let Some(size) = size {
                    ui.label(egui::RichText::new(size).small().color(t.text_dim));
                }
            })
            .response
            .on_hover_text(&r.path);
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use byob_protocol::EntryRole;

    fn png() -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(6, 4, image::Rgba([10, 20, 30, 255]));
        let mut out = Vec::new();
        image::DynamicImage::ImageRgba8(img).write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png).unwrap();
        out
    }

    #[test]
    fn decodes_png_and_refuses_garbage() {
        let img = decode_image(&png()).unwrap();
        assert_eq!(img.size, [6, 4]);
        assert!(decode_image(b"not an image").is_err());
        assert!(decode_image(b"\x89PNG\r\n\x1a\n").is_err());
    }

    #[test]
    fn requests_once_then_draws_what_arrives() {
        let spec = byob_types::chart::validate(&serde_json::json!({"type": "bar", "x": "m", "series": ["v"], "data": [{"m": "a", "v": 1}]})).unwrap();
        let entry = Entry {
            id: 1,
            role: EntryRole::User,
            content: String::new(),
            reasoning: String::new(),
            done: true,
            error: None,
            stats: None,
            steps: vec![],
            undoable: false,
            undone: false,
            attachments: vec![MediaRef::new("c.chart.json", 1), MediaRef::new("p.png", 2), MediaRef::new("bad.png", 3), MediaRef::new("data.csv", 4)],
        };
        let ctx = egui::Context::default();
        let mut cache = Cache::default();
        let frame = |cache: &mut Cache| {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| cache.show_entry(ui, &Tokens::dark(), &entry));
            out.textures_delta.clear();
        };
        frame(&mut cache);
        frame(&mut cache);
        let reqs = cache.take_requests();
        assert_eq!(reqs.len(), 3, "{reqs:?}");
        assert!(cache.take_requests().is_empty());
        assert!(cache.loading());
        cache.received("c.chart.json", &MediaContent::Chart { spec });
        cache.received("p.png", &MediaContent::Image { mime: "image/png".into(), data: media::encode(&png()) });
        cache.received("bad.png", &MediaContent::Image { mime: "image/png".into(), data: "!!".into() });
        frame(&mut cache);
        assert!(!cache.loading());
        assert!(matches!(cache.items.get(&("bad.png".to_owned(), 3)), Some(Item::Failed(_))));
        assert!(matches!(cache.items.get(&("p.png".to_owned(), 2)), Some(Item::Image(_))));
    }
}
