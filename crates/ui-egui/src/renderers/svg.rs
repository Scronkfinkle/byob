//! SVG pictures: drawn from the picture the engine sends with the source (it draws SVGs,
//! so the browser needs no SVG renderer; cap `artifact_pictures`). The card and the pane
//! show the picture (on white: SVGs often leave the background transparent), and the pane's
//! Source switch shows the text. Without a picture (an SVG that can't be drawn, or an engine
//! that sends none) both show the source with a short note why.

use std::rc::Rc;

use byob_protocol::artifact::{Picture, TYPE_SVG};
use byob_protocol::media;
use egui::RichText;

use super::{ArtifactCx, ArtifactRenderer, ArtifactRenderers, Place, RendererCaps};

/// Tallest a picture is drawn in a card.
const CARD_HEIGHT: f32 = 260.0;

pub fn register(r: &mut ArtifactRenderers) {
    let svg: Rc<dyn ArtifactRenderer> = Rc::new(Svg);
    r.register_rc(TYPE_SVG, Rc::clone(&svg));
    r.native("svg", svg);
}

pub struct Svg;

/// What a version shows.
enum Shown {
    Picture(egui::TextureHandle),
    /// No picture: the source, and why.
    Source {
        text: String,
        why: String,
    },
}

fn shown<'a>(ui: &egui::Ui, cx: &'a mut ArtifactCx<'_>) -> super::Fetch<&'a mut Shown> {
    let ctx = ui.ctx().clone();
    let name = format!("artifact-svg-{}-{}", cx.artifact.id, cx.version);
    cx.prepared_with_picture(move |bytes, picture| {
        let why = match picture {
            None => "this byob doesn't draw SVGs".to_owned(),
            Some(Picture { data: Some(data), .. }) => match media::decode(data).and_then(|b| crate::media::decode_image(&b)) {
                Ok(img) => return Ok(Shown::Picture(ctx.load_texture(name, img, egui::TextureOptions::LINEAR))),
                Err(e) => e,
            },
            Some(Picture { error, .. }) => error.clone().unwrap_or_else(|| "it couldn't be drawn".into()),
        };
        Ok(Shown::Source { text: String::from_utf8_lossy(bytes).into_owned(), why })
    })
}

/// The note over the source when there is no picture.
fn note(ui: &mut egui::Ui, t: &crate::theme::Tokens, why: &str) {
    ui.add(egui::Label::new(RichText::new(format!("Showing the source: {why}")).small().color(t.text_faint)).wrap());
}

impl ArtifactRenderer for Svg {
    fn caps(&self) -> RendererCaps {
        RendererCaps { source_view: true, ..RendererCaps::text("image") }
    }

    fn card(&self, ui: &mut egui::Ui, cx: &mut ArtifactCx<'_>) {
        let (t, name) = (cx.t, cx.artifact.filename.clone());
        match super::ready(ui, t, Place::Card, &name, shown(ui, cx)) {
            Some(Shown::Picture(tex)) => super::image::draw(ui, t, tex, CARD_HEIGHT, Some(egui::Color32::WHITE)),
            Some(Shown::Source { text, why }) => {
                note(ui, t, why);
                super::card_lines(ui, t, text, |l| RichText::new(l).monospace());
            }
            None => {}
        }
    }

    fn pane(&self, ui: &mut egui::Ui, cx: &mut ArtifactCx<'_>) {
        let (t, name) = (cx.t, cx.artifact.filename.clone());
        match super::ready(ui, t, Place::Pane, &name, shown(ui, cx)) {
            Some(Shown::Picture(tex)) => {
                egui::ScrollArea::both().auto_shrink([false, false]).show(ui, |ui| super::image::draw(ui, t, tex, f32::INFINITY, Some(egui::Color32::WHITE)));
            }
            Some(Shown::Source { text, why }) => {
                note(ui, t, why);
                super::source(ui, text);
            }
            None => {}
        }
    }
}
