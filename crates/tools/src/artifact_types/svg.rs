//! SVG pictures (`.svg`): text the model writes and edits like any other (checked to be an
//! SVG before it is saved), drawn as a picture for clients that can show one (see
//! [`crate::svg`]). Clients that don't know the type show its source: it is
//! [`ArtifactKind::Text`] to them.

use std::sync::Arc;

use byob_protocol::ArtifactKind;
use byob_protocol::artifact::{MAX_PICTURE_BYTES, TYPE_SVG};

use super::{ArtifactHooks, ArtifactType, ArtifactTypes};
use crate::svg;

pub fn register(types: &ArtifactTypes) {
    types.register(
        ArtifactType::new(TYPE_SVG, "image", ArtifactKind::Text)
            .suffixes(&[".svg"])
            .describe(".svg (an icon, logo, diagram or illustration, shown as a picture)")
            .hooks(Arc::new(Svg)),
    );
}

struct Svg;

impl ArtifactHooks for Svg {
    fn check(&self, content: &str) -> Result<(String, String), String> {
        svg::check(content).map_err(|e| format!("a .svg artifact must be an SVG that can be drawn: {e}"))?;
        Ok((content.to_owned(), String::new()))
    }

    fn picture(&self, bytes: &[u8]) -> Option<Result<Vec<u8>, String>> {
        Some(svg::render(bytes, svg::MAX_SIDE, MAX_PICTURE_BYTES).map(|(_, png)| png))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn svgs_are_text_checked_and_drawn() {
        let types = ArtifactTypes::builtin();
        let t = types.for_filename("Logo.SVG");
        assert_eq!((t.content_type.as_str(), t.kind, t.text), (TYPE_SVG, ArtifactKind::Text, true));
        let ok = r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><circle cx="5" cy="5" r="4" fill="teal"/></svg>"#;
        assert_eq!(t.hooks.check(ok).unwrap().0, ok, "saved as written");
        let e = t.hooks.check("<svg><g></svg>").unwrap_err();
        assert!(e.starts_with("a .svg artifact must be an SVG"), "{e}");
        let png = t.hooks.picture(ok.as_bytes()).unwrap().unwrap();
        assert_eq!(crate::images::sniff(&png), Some("image/png"));
        assert!(t.hooks.picture(b"<svg").unwrap().is_err());
        // Other types have no picture.
        assert!(types.for_filename("a.md").hooks.picture(b"# x").is_none());
    }
}
