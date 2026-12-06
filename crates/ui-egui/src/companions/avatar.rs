//! A companion's avatar: its shape (circle, squircle, hexagon, blob) in its color, its icon
//! or glyph (initials, an emoji) in the middle, and a ring saying how it's doing (working:
//! an accent arc going round; waiting for you: the attention color). No stock character:
//! every look is made of these parts.

use byob_protocol::companions::{CompanionStatus, Look, Shape};
use egui::{Color32, FontFamily, FontId, Pos2, Rect, Response, Sense, Stroke, Ui, pos2, vec2};
use egui_phosphor::regular;

/// The icons the New flow offers (Phosphor names), with their glyphs.
pub const ICONS: [(&str, &str); 32] = [
    ("sparkle", regular::SPARKLE),
    ("bird", regular::BIRD),
    ("leaf", regular::LEAF),
    ("plant", regular::PLANT),
    ("flower", regular::FLOWER),
    ("tree", regular::TREE),
    ("butterfly", regular::BUTTERFLY),
    ("feather", regular::FEATHER),
    ("cat", regular::CAT),
    ("dog", regular::DOG),
    ("fish", regular::FISH),
    ("paw-print", regular::PAW_PRINT),
    ("book-open", regular::BOOK_OPEN),
    ("coffee", regular::COFFEE),
    ("compass", regular::COMPASS),
    ("binoculars", regular::BINOCULARS),
    ("heart", regular::HEART),
    ("lightbulb", regular::LIGHTBULB),
    ("moon", regular::MOON),
    ("sun", regular::SUN),
    ("planet", regular::PLANET),
    ("rocket", regular::ROCKET),
    ("mountains", regular::MOUNTAINS),
    ("anchor", regular::ANCHOR),
    ("music-notes", regular::MUSIC_NOTES),
    ("paint-brush", regular::PAINT_BRUSH),
    ("camera", regular::CAMERA),
    ("briefcase", regular::BRIEFCASE),
    ("chart-line-up", regular::CHART_LINE_UP),
    ("envelope", regular::ENVELOPE_SIMPLE),
    ("code", regular::CODE),
    ("wrench", regular::WRENCH),
];

/// The colors the New flow offers (the Spaces' own, and a few more).
pub const COLORS: [&str; 10] = byob_types::companion::COLORS;

/// The shapes, as the New flow names them.
pub const SHAPES: [(Shape, &str); 4] = [(Shape::Circle, "Circle"), (Shape::Squircle, "Squircle"), (Shape::Hexagon, "Hexagon"), (Shape::Blob, "Blob")];

/// The Phosphor outline family (installed with the UI fonts, see `icons::install_fonts`).
const OUTLINE: &str = "phosphor";

/// A name's hash: the same name always gets the same color and blob.
fn hash(name: &str) -> u32 {
    name.trim().to_lowercase().bytes().fold(5381u32, |h, b| h.wrapping_mul(33) ^ u32::from(b))
}

/// Its color: its own, or a calm one picked by its name (never a warning color).
pub fn color(look: &Look, name: &str) -> Color32 {
    if !look.color.is_empty() {
        return crate::sidebar::space_color(&look.color, derived(name));
    }
    derived(name)
}

fn derived(name: &str) -> Color32 {
    crate::sidebar::space_color(&byob_types::companion::derived_color(name), Color32::GRAY)
}

/// The glyph of an icon name: one of [`ICONS`], else a lucide name byob draws, else the sparkle.
fn icon_glyph(name: &str) -> Option<&'static str> {
    ICONS.iter().find(|(n, _)| *n == name).map(|(_, g)| *g)
}

/// Ink that reads on `fill`: near white on dark fills, near black on light ones.
fn ink(fill: Color32) -> Color32 {
    let l = 0.299 * f32::from(fill.r()) + 0.587 * f32::from(fill.g()) + 0.114 * f32::from(fill.b());
    if l > 170.0 { Color32::from_rgb(28, 28, 32) } else { Color32::from_rgb(250, 250, 252) }
}

/// The outline of `shape` in `r`, as points (the circle and squircle are drawn directly).
fn outline(shape: Shape, r: Rect, seed: u32) -> Vec<Pos2> {
    let c = r.center();
    let rad = r.width().min(r.height()) / 2.0;
    match shape {
        Shape::Hexagon => (0..6)
            .map(|i| {
                #[allow(clippy::cast_precision_loss)] // six points
                let a = std::f32::consts::FRAC_PI_3 * i as f32 - std::f32::consts::FRAC_PI_2;
                pos2(c.x + rad * a.cos(), c.y + rad * a.sin())
            })
            .collect(),
        _ => {
            // A soft, slightly uneven round: three gentle lobes turned by the name.
            #[allow(clippy::cast_precision_loss)] // a small number
            let phase = (seed % 628) as f32 / 100.0;
            (0..40)
                .map(|i| {
                    #[allow(clippy::cast_precision_loss)] // forty points
                    let a = std::f32::consts::TAU * i as f32 / 40.0;
                    let k = 0.92 + 0.06 * (3.0 * a + phase).sin() + 0.03 * (2.0 * a - phase).cos();
                    pos2(c.x + rad * k * a.cos(), c.y + rad * k * a.sin())
                })
                .collect()
        }
    }
}

/// Paint an avatar into `r`: shape, color, icon or glyph, status ring. `time` (seconds)
/// turns the working ring; `accent` and `attention` are the ring's colors.
#[allow(clippy::too_many_arguments)] // an avatar's parts
pub fn paint(p: &egui::Painter, r: Rect, look: &Look, name: &str, status: Option<CompanionStatus>, accent: Color32, attention: Color32, time: f64) {
    let ring = matches!(status, Some(CompanionStatus::Working | CompanionStatus::Waiting));
    // The ring sits just inside the square; the shape inside it.
    let body = if ring { r.shrink(r.width() * 0.12) } else { r };
    let mut fill = color(look, name);
    if matches!(status, Some(CompanionStatus::Asleep)) {
        fill = fill.gamma_multiply(0.5);
    }
    let size = body.width().min(body.height());
    match look.shape {
        Shape::Squircle => {
            p.rect_filled(body, size * 0.32, fill);
        }
        Shape::Hexagon | Shape::Blob => {
            p.add(egui::Shape::convex_polygon(outline(look.shape, body, hash(name)), fill, Stroke::NONE));
        }
        Shape::Circle | Shape::Other => {
            p.circle_filled(body.center(), size / 2.0, fill);
        }
    }
    let ink = ink(fill);
    let glyph = look.glyph.trim();
    if glyph.is_empty() {
        let inner = Rect::from_center_size(body.center(), vec2(size * 0.58, size * 0.58));
        match icon_glyph(&look.icon) {
            Some(g) => {
                p.text(inner.center(), egui::Align2::CENTER_CENTER, g, FontId::new(inner.width(), FontFamily::Name(OUTLINE.into())), ink);
            }
            None => match crate::icons::lucide(&look.icon) {
                Some(paint) => paint(p, inner, ink),
                None => {
                    p.text(inner.center(), egui::Align2::CENTER_CENTER, regular::SPARKLE, FontId::new(inner.width(), FontFamily::Name(OUTLINE.into())), ink);
                }
            },
        }
    } else {
        let font = FontId::proportional((size * if glyph.chars().count() > 1 && glyph.is_ascii() { 0.42 } else { 0.5 }).max(6.0));
        p.text(body.center(), egui::Align2::CENTER_CENTER, glyph, font, ink);
    }
    let rr = r.width().min(r.height()) / 2.0 - 1.0;
    let w = (r.width() * 0.07).clamp(1.5, 3.0);
    match status {
        Some(CompanionStatus::Working) => {
            // An accent arc going round.
            #[allow(clippy::cast_possible_truncation)] // an angle
            let start = (time * 3.0 % std::f64::consts::TAU) as f32;
            p.circle_stroke(r.center(), rr, Stroke::new(w, accent.gamma_multiply(0.25)));
            let pts: Vec<Pos2> = (0..=24)
                .map(|i| {
                    #[allow(clippy::cast_precision_loss)] // 25 points
                    let a = start + std::f32::consts::PI * 1.2 * i as f32 / 24.0;
                    pos2(r.center().x + rr * a.cos(), r.center().y + rr * a.sin())
                })
                .collect();
            p.add(egui::Shape::line(pts, Stroke::new(w, accent)));
        }
        Some(CompanionStatus::Waiting) => {
            p.circle_stroke(r.center(), rr, Stroke::new(w, attention));
        }
        _ => {}
    }
}

/// A companion's avatar, `size` points square, with its status ring; hover shows its name.
pub fn avatar(ui: &mut Ui, look: &Look, name: &str, size: f32, status: Option<CompanionStatus>) -> Response {
    sensed(ui, look, name, size, status, Sense::click())
}

/// [`avatar`] that takes no clicks (on a card that opens on a click anywhere).
pub fn face(ui: &mut Ui, look: &Look, name: &str, size: f32, status: Option<CompanionStatus>) -> Response {
    sensed(ui, look, name, size, status, Sense::hover())
}

fn sensed(ui: &mut Ui, look: &Look, name: &str, size: f32, status: Option<CompanionStatus>, sense: Sense) -> Response {
    let (r, resp) = ui.allocate_exact_size(vec2(size, size), sense);
    if ui.is_rect_visible(r) {
        let v = ui.visuals();
        let (accent, attention) = (v.selection.bg_fill, v.warn_fg_color);
        let time = ui.input(|i| i.time);
        paint(ui.painter(), r, look, name, status, accent, attention, time);
        if status == Some(CompanionStatus::Working) {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(33));
        }
    }
    resp
}

/// Several avatars overlapping (a room's members), each `size` points, with a ring of the
/// page's color between them; hover names them all.
pub fn stack(ui: &mut Ui, t: &crate::theme::Tokens, people: &[(Look, String, CompanionStatus)], size: f32) -> Response {
    let step = size * 0.68;
    #[allow(clippy::cast_precision_loss)] // a handful
    let w = if people.is_empty() { size } else { size + step * (people.len() - 1) as f32 };
    let (r, resp) = ui.allocate_exact_size(vec2(w, size), Sense::hover());
    if ui.is_rect_visible(r) {
        let bg = crate::form::card_fill(t);
        let time = ui.input(|i| i.time);
        // The first on top: drawn last.
        for (i, (look, name, status)) in people.iter().enumerate().rev() {
            #[allow(clippy::cast_precision_loss)]
            let at = Rect::from_min_size(pos2(r.left() + step * i as f32, r.top()), vec2(size, size));
            ui.painter().circle_filled(at.center(), size / 2.0 + 1.5, bg);
            let status = matches!(status, CompanionStatus::Working | CompanionStatus::Waiting | CompanionStatus::Asleep).then_some(*status);
            paint(ui.painter(), at, look, name, status, t.accent, t.warning, time);
        }
        if people.iter().any(|p| p.2 == CompanionStatus::Working) {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(33));
        }
    }
    let names: Vec<&str> = people.iter().map(|p| p.1.as_str()).collect();
    resp.on_hover_text(names.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors_come_from_the_look_or_the_name() {
        let own = Look { color: "#ff0000".into(), ..Look::default() };
        assert_eq!(color(&own, "Wren"), Color32::from_rgb(255, 0, 0));
        let none = Look::default();
        assert_eq!(color(&none, "Wren"), color(&none, "wren"), "by name, case aside");
        assert_eq!(color(&none, " Wren "), color(&none, "Wren"), "the New flow's preview, as typed, is the saved name's color");
        assert!(byob_types::companion::NAME_COLORS.iter().any(|c| crate::sidebar::space_color(c, Color32::BLACK) == color(&none, "Robin")));
        // Regression: Juniper got red from its name.
        assert_ne!(color(&none, "Juniper"), crate::sidebar::space_color("#e11d48", Color32::BLACK));
        // A broken color falls back to the name's.
        assert_eq!(color(&Look { color: "red".into(), ..Look::default() }, "Wren"), color(&none, "Wren"));
    }

    #[test]
    fn every_offered_icon_is_a_valid_look() {
        for (name, _) in ICONS {
            let c = byob_protocol::companions::Companion { name: "A".into(), look: Look { icon: name.into(), ..Look::default() }, ..Default::default() };
            assert!(c.validated().is_ok(), "{name}");
        }
        assert!(icon_glyph(byob_types::companion::DEFAULT_ICON).is_some());
    }

    #[test]
    fn shapes_have_outlines_inside_their_square() {
        let r = Rect::from_min_size(Pos2::ZERO, vec2(40.0, 40.0));
        for shape in [Shape::Hexagon, Shape::Blob] {
            let pts = outline(shape, r, hash("Wren"));
            assert!(pts.len() >= 6);
            assert!(pts.iter().all(|p| r.expand(0.5).contains(*p)), "{shape:?}");
        }
        assert_ne!(outline(Shape::Blob, r, hash("Wren")), outline(Shape::Blob, r, hash("Robin")), "each blob its own");
    }

    #[test]
    fn ink_reads_on_its_fill() {
        assert_eq!(ink(Color32::WHITE), Color32::from_rgb(28, 28, 32));
        assert_eq!(ink(Color32::from_rgb(30, 60, 120)), Color32::from_rgb(250, 250, 252));
    }
}
