//! SVG pictures: an SVG drawn to a PNG on the engine's side, for clients (artifacts, media,
//! the Library) and the model. The browser and older clients get a plain image; nothing
//! that runs in the browser needs an SVG renderer.
//!
//! An SVG is untrusted input (the model wrote it, or a tool, or it was uploaded). Drawing it:
//! - **loads nothing**: `<image>` and `<feImage>` references resolve to nothing (files, URLs
//!   and `data:` images alike), there is no resources folder, external XML entities are
//!   dropped, and compressed SVGZ isn't read;
//! - **uses only installed fonts**: text is set in the fonts of the machine byob runs on
//!   (fontdb's system font folders, loaded once). A file can't point at a font file; on a
//!   machine without fonts, text is left out;
//! - **is capped**: at most [`MAX_SVG_BYTES`] of input, elements nested at most
//!   [`MAX_DEPTH`] deep, at most [`MAX_ELEMENTS`] elements once each `<use>` counts what it
//!   repeats, and at most `max_side` pixels (≤ [`MAX_SIDE`]) on the longer side;
//! - **runs apart**: in its own thread with a big stack, at most [`MAX_AT_ONCE`] at a time, and
//!   is given up after [`TIME_LIMIT`] (a drawing that runs over finishes on its own and keeps
//!   its place until then, so slow pictures can't pile up). Callers are already off the
//!   engine's loop; this keeps one pathological file from tying up the rest.

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError, mpsc};
use std::time::Duration;

use byob_protocol::media::size_label;
use resvg::usvg::{self, roxmltree};
use resvg::{tiny_skia, usvg::fontdb};

/// Largest SVG drawn.
pub const MAX_SVG_BYTES: usize = byob_protocol::artifact::MAX_PICTURE_SOURCE_BYTES;
/// Deepest nesting of elements (and of `<use>` references) drawn.
pub const MAX_DEPTH: usize = 128;
/// Most elements drawn, counting what each `<use>` repeats.
pub const MAX_ELEMENTS: u64 = 100_000;
/// Longest side of a picture, in pixels.
pub const MAX_SIDE: u32 = 2048;
/// Small pictures (icons) are drawn this big on the longer side, so they aren't a blur.
const MIN_SIDE: u32 = 512;
/// Pictures drawn at the same time.
pub const MAX_AT_ONCE: usize = 2;
/// How long a drawing (waiting for its turn included) may take.
pub const TIME_LIMIT: Duration = Duration::from_secs(20);
/// Stack of the drawing thread (parsing and drawing recurse into the element tree).
const STACK_BYTES: usize = 64 * 1024 * 1024;
/// XML nodes (elements, text, comments) parsed at most.
const MAX_XML_NODES: u32 = 200_000;

/// A file name that is an SVG's.
pub fn is_svg_name(name: &str) -> bool {
    name.to_ascii_lowercase().ends_with(".svg")
}

/// Check that `text` is an SVG byob can draw (parsed, not drawn).
pub fn check(text: &str) -> Result<(), String> {
    let bytes = text.as_bytes().to_vec();
    apart(move || parse(&bytes).map(|_| ()))
}

/// Draw SVG `bytes` as an image at most `max_side` pixels (≤ [`MAX_SIDE`]) on its longer side
/// and `max_bytes` encoded. Returns its MIME type and bytes. Blocks for up to [`TIME_LIMIT`].
pub fn render(bytes: &[u8], max_side: u32, max_bytes: usize) -> Result<(&'static str, Vec<u8>), String> {
    if bytes.len() > MAX_SVG_BYTES {
        return Err(too_big(bytes.len()));
    }
    let max_side = max_side.clamp(1, MAX_SIDE);
    let bytes = bytes.to_vec();
    let png = apart(move || draw(&bytes, max_side))?;
    crate::images::fit(png, max_side, max_bytes)
}

fn too_big(len: usize) -> String {
    format!("too big to draw ({}; at most {})", size_label(len as u64), size_label(MAX_SVG_BYTES as u64))
}

/// Run `work` in a drawing thread when there is room (see the module docs).
fn apart<T: Send + 'static>(work: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("byob-svg".into())
        .stack_size(STACK_BYTES)
        .spawn(move || {
            let _turn = Turn::take();
            let result = catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|_| Err("internal error while drawing it".into()));
            let _ = tx.send(result);
        })
        .map_err(|e| format!("can't start drawing it: {e}"))?;
    rx.recv_timeout(TIME_LIMIT).map_err(|_| "it took too long to draw".to_owned())?
}

/// One of the [`MAX_AT_ONCE`] places to draw, held while drawing.
struct Turn;

static DRAWING: Mutex<usize> = Mutex::new(0);
static FREED: Condvar = Condvar::new();

impl Turn {
    fn take() -> Self {
        let mut n = DRAWING.lock().unwrap_or_else(PoisonError::into_inner);
        while *n >= MAX_AT_ONCE {
            n = FREED.wait(n).unwrap_or_else(PoisonError::into_inner);
        }
        *n = n.saturating_add(1);
        Self
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        let mut n = DRAWING.lock().unwrap_or_else(PoisonError::into_inner);
        *n = n.saturating_sub(1);
        FREED.notify_one();
    }
}

/// The fonts text is set in: the system's, loaded once.
fn fonts() -> Arc<fontdb::Database> {
    static FONTS: OnceLock<Arc<fontdb::Database>> = OnceLock::new();
    Arc::clone(FONTS.get_or_init(|| {
        let mut db = fontdb::Database::new();
        db.load_system_fonts();
        Arc::new(db)
    }))
}

/// usvg's options: nothing loaded from anywhere (see the module docs).
fn options() -> usvg::Options<'static> {
    usvg::Options {
        resources_dir: None,
        image_href_resolver: usvg::ImageHrefResolver { resolve_data: Box::new(|_, _, _| None), resolve_string: Box::new(|_, _| None) },
        fontdb: fonts(),
        ..usvg::Options::default()
    }
}

/// Parse `bytes` as an SVG within the limits.
fn parse(bytes: &[u8]) -> Result<usvg::Tree, String> {
    if bytes.len() > MAX_SVG_BYTES {
        return Err(too_big(bytes.len()));
    }
    let text = std::str::from_utf8(bytes).map_err(|_| "not a valid SVG: it isn't UTF-8 text".to_owned())?;
    let xml = roxmltree::ParsingOptions { allow_dtd: true, nodes_limit: MAX_XML_NODES, entity_resolver: None };
    let doc = roxmltree::Document::parse_with_options(text, xml).map_err(|e| format!("not a valid SVG: {e}"))?;
    if doc.root_element().tag_name().name() != "svg" {
        return Err("not a valid SVG: it doesn't start with <svg>".into());
    }
    within_limits(&doc)?;
    usvg::Tree::from_xmltree(&doc, &options()).map_err(|e| format!("not a valid SVG: {e}"))
}

/// Nesting and size, counting what `<use>` repeats.
fn within_limits(doc: &roxmltree::Document<'_>) -> Result<(), String> {
    let mut ids: HashMap<&str, roxmltree::Node<'_, '_>> = HashMap::new();
    for n in doc.descendants().filter(roxmltree::Node::is_element) {
        if n.ancestors().take(MAX_DEPTH.saturating_add(2)).count() > MAX_DEPTH {
            return Err(format!("too deeply nested to draw (more than {MAX_DEPTH} levels)"));
        }
        if let Some(id) = n.attribute("id") {
            ids.entry(id).or_insert(n);
        }
    }
    let mut counted = HashMap::new();
    let total = elements(doc.root_element(), &ids, &mut counted, 0)?;
    if total > MAX_ELEMENTS {
        return Err(format!("too many elements to draw (more than {MAX_ELEMENTS}, counting what <use> repeats)"));
    }
    Ok(())
}

/// How many elements `n` draws, counting each `<use>`'s target where it's used. A reference
/// back into an element being counted counts as one (usvg leaves such loops out).
fn elements<'a, 'i>(
    n: roxmltree::Node<'a, 'i>,
    ids: &HashMap<&str, roxmltree::Node<'a, 'i>>,
    counted: &mut HashMap<roxmltree::NodeId, u64>,
    depth: usize,
) -> Result<u64, String> {
    // Children and `<use>` hops: past this, it would be nested too deeply anyway.
    if depth > MAX_DEPTH.saturating_mul(4) {
        return Err(format!("too deeply nested to draw (more than {MAX_DEPTH} levels)"));
    }
    if let Some(n) = counted.get(&n.id()) {
        return Ok(*n);
    }
    counted.insert(n.id(), 1);
    let mut total: u64 = 1;
    for child in n.children().filter(roxmltree::Node::is_element) {
        total = total.saturating_add(elements(child, ids, counted, depth.saturating_add(1))?);
        if total > MAX_ELEMENTS {
            return Ok(total);
        }
    }
    if n.tag_name().name() == "use" {
        let href = n.attribute(("http://www.w3.org/1999/xlink", "href")).or_else(|| n.attribute("href"));
        if let Some(target) = href.and_then(|h| h.strip_prefix('#')).and_then(|id| ids.get(id)) {
            total = total.saturating_add(elements(*target, ids, counted, depth.saturating_add(1))?);
        }
    }
    counted.insert(n.id(), total);
    Ok(total)
}

/// Parse and draw: a PNG at most `max_side` on its longer side.
fn draw(bytes: &[u8], max_side: u32) -> Result<Vec<u8>, String> {
    let tree = parse(bytes)?;
    let size = tree.size();
    let (w, h) = (size.width(), size.height());
    let long = w.max(h);
    if !(long.is_finite() && long > 0.0) {
        return Err("it has no size".into());
    }
    #[allow(clippy::cast_precision_loss)] // small integers
    let target = long.clamp(MIN_SIDE.min(max_side) as f32, max_side as f32);
    let scale = target / long;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // finite, clamped to 1..=max_side
    let side = |v: f32| ((v * scale).round().max(1.0) as u32).min(max_side);
    let mut pixmap = tiny_skia::Pixmap::new(side(w), side(h)).ok_or("can't draw it at that size")?;
    resvg::render(&tree, tiny_skia::Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    pixmap.encode_png().map_err(|e| format!("can't encode the picture: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED_SQUARE: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20" viewBox="0 0 40 20">
        <rect width="40" height="20" fill="blue"/><rect x="20" width="20" height="20" fill="red"/></svg>"#;

    fn pixel(png: &[u8], x: u32, y: u32) -> [u8; 4] {
        let img = image::load_from_memory(png).unwrap().to_rgba8();
        img.get_pixel(x, y).0
    }

    fn size(png: &[u8]) -> (u32, u32) {
        crate::images::dimensions(png).unwrap()
    }

    /// Drawn at a useful size (small pictures are scaled up), in its own colors.
    #[test]
    fn an_svg_draws_with_the_expected_colors() {
        let (mime, png) = render(RED_SQUARE.as_bytes(), MAX_SIDE, 2_000_000).unwrap();
        assert_eq!(mime, "image/png");
        assert_eq!(size(&png), (512, 256));
        assert_eq!(pixel(&png, 100, 128), [0, 0, 255, 255], "left half blue");
        assert_eq!(pixel(&png, 400, 128), [255, 0, 0, 255], "right half red");
        assert!(check(RED_SQUARE).is_ok());
    }

    #[test]
    fn malformed_svgs_are_refused_with_a_reason() {
        for (bad, why) in [
            ("<svg xmlns='http://www.w3.org/2000/svg'><rect></svg>", "not a valid SVG"),
            ("<html><body/></html>", "doesn't start with <svg>"),
            ("just words", "not a valid SVG"),
            ("", "not a valid SVG"),
        ] {
            let e = render(bad.as_bytes(), 256, 100_000).unwrap_err();
            assert!(e.contains(why), "{bad}: {e}");
            assert!(check(bad).is_err());
        }
        assert!(render(b"\xff\xfe<svg/>", 256, 100_000).unwrap_err().contains("UTF-8"));
    }

    /// `<image>` references to a file (by path and file: URL), a web address and a `data:`
    /// image all draw nothing: the blue under them shows.
    #[test]
    fn external_images_are_never_loaded() {
        let dir = tempfile::tempdir().unwrap();
        let red = dir.path().join("red.png");
        image::RgbaImage::from_pixel(8, 8, image::Rgba([255, 0, 0, 255])).save(&red).unwrap();
        let mut data = Vec::new();
        image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(8, 8, image::Rgba([255, 0, 0, 255])))
            .write_to(&mut std::io::Cursor::new(&mut data), image::ImageFormat::Png)
            .unwrap();
        let path = red.to_string_lossy().into_owned();
        for href in [
            path.clone(),
            format!("file://{path}"),
            "http://127.0.0.1:9/red.png".into(),
            format!("data:image/png;base64,{}", byob_protocol::media::encode(&data)),
        ] {
            let svg = format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="8" height="8">
                <rect width="8" height="8" fill="blue"/><image width="8" height="8" xlink:href="{href}"/><image width="8" height="8" href="{href}"/></svg>"#
            );
            let (_, png) = render(svg.as_bytes(), 64, 100_000).unwrap();
            assert_eq!(pixel(&png, 32, 32), [0, 0, 255, 255], "{href}");
        }
        // Not even a filter's image.
        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><filter id="f"><feImage href="{path}"/></filter>
            <rect width="8" height="8" fill="blue"/><rect width="8" height="8" fill="blue" filter="url(#f)"/></svg>"#
        );
        let (_, png) = render(svg.as_bytes(), 64, 100_000).unwrap();
        assert_eq!(pixel(&png, 32, 32), [0, 0, 255, 255]);
    }

    #[test]
    fn oversized_input_and_dimensions_are_capped() {
        // Too many bytes.
        let big = format!("<svg xmlns='http://www.w3.org/2000/svg'><!--{}--></svg>", "x".repeat(MAX_SVG_BYTES));
        assert!(render(big.as_bytes(), 256, 100_000).unwrap_err().contains("too big to draw"));
        assert!(check(&big).is_err());
        // Huge dimensions: drawn at most MAX_SIDE (or what was asked) on the longer side.
        let huge = r#"<svg xmlns="http://www.w3.org/2000/svg" width="1000000" height="500000"><rect width="1000000" height="500000" fill="red"/></svg>"#;
        let (_, png) = render(huge.as_bytes(), 100_000, 10_000_000).unwrap();
        assert_eq!(size(&png), (MAX_SIDE, MAX_SIDE / 2));
        let (_, png) = render(huge.as_bytes(), 300, 10_000_000).unwrap();
        assert_eq!(size(&png), (300, 150));
        // Deep nesting.
        let deep = format!("<svg xmlns='http://www.w3.org/2000/svg'>{}{}</svg>", "<g>".repeat(MAX_DEPTH + 5), "</g>".repeat(MAX_DEPTH + 5));
        assert!(render(deep.as_bytes(), 256, 100_000).unwrap_err().contains("too deeply nested"));
        // Exponential <use>: each level draws the one before twice (2^40 rects).
        let mut bomb =
            String::from("<svg xmlns='http://www.w3.org/2000/svg' xmlns:xlink='http://www.w3.org/1999/xlink'><defs><rect id='l0' width='1' height='1'/>");
        for i in 1..=40 {
            bomb.push_str(&format!("<g id='l{i}'><use xlink:href='#l{}'/><use xlink:href='#l{}'/></g>", i - 1, i - 1));
        }
        bomb.push_str("</defs><use xlink:href='#l40'/></svg>");
        assert!(render(bomb.as_bytes(), 256, 100_000).unwrap_err().contains("too many elements"));
        // A <use> loop is not an error (usvg leaves it out).
        let looped =
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="4"><g id="a"><use href="#a"/><rect width="4" height="4" fill="red"/></g></svg>"##;
        assert!(render(looped.as_bytes(), 64, 100_000).is_ok());
        // Entity expansion ("billion laughs") is refused by the XML parser.
        let mut laughs = String::from("<?xml version='1.0'?><!DOCTYPE svg [<!ENTITY a0 'ha'>");
        for i in 1..=12 {
            laughs.push_str(&format!("<!ENTITY a{i} '{}'>", format!("&a{};", i - 1).repeat(10)));
        }
        laughs.push_str("]><svg xmlns='http://www.w3.org/2000/svg'><text>&a12;</text></svg>");
        assert!(render(laughs.as_bytes(), 64, 100_000).is_err());
        // The encoded picture is kept to its byte budget too.
        let (_, png) = render(RED_SQUARE.as_bytes(), MAX_SIDE, 1).unwrap();
        assert!(size(&png).0 <= 256);
    }
}
