//! Images for models that may not see them.

use super::*;

/// A 1×1 PNG.
const PIXEL: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06,
    0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0xda, 0x63, 0x60, 0x60, 0xf8, 0x5f, 0x0f, 0x00, 0x02, 0x87,
    0x01, 0x80, 0xeb, 0x47, 0xba, 0x92, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

/// Regression: with a server whose vision byob couldn't tell (most besides llama-server),
/// an image went to a model that can't take images, the server refused the request and the
/// reply failed. The request goes again without the images, and the user is told.
#[test]
fn a_model_that_refuses_images_gets_the_request_without_them() {
    let mut w = World::new();
    std::fs::write(w.project.join("chart.png"), PIXEL).unwrap();
    w.model.calls("look_at_image", json!({"path": "chart.png"}));
    w.model.answers(|r| {
        assert!(r.0.to_string().contains("data:image/"), "the image was sent");
        Answer::http(400, "image input is not supported - hint: if this is unexpected, you may need to provide the mmproj")
    });
    w.model.answers(|r| {
        assert!(!r.0.to_string().contains("data:image/"), "the image was sent again");
        Answer::text("I can't see images, sorry.")
    });
    let turn = w.send("what's in chart.png?");
    assert_eq!(turn.error, None);
    assert_eq!(turn.text(), "I can't see images, sorry.");
    assert!(w.seen.notices.iter().any(|(_, t)| t.contains("can't take images")), "{:?}", w.seen.notices);
}

/// An 8×8 PNG of one color, different for each `i`.
pub(super) fn png(i: u8) -> Vec<u8> {
    let img = image::RgbImage::from_pixel(8, 8, image::Rgb([i.wrapping_mul(25), 255 - i, i]));
    let mut out = Vec::new();
    image::DynamicImage::ImageRgb8(img).write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png).unwrap();
    out
}

/// The images a request carries.
pub(super) fn images_in(r: &Request) -> usize {
    r.messages().iter().map(|m| m["content"].as_array().map_or(0, |parts| parts.iter().filter(|p| p["type"] == "image_url").count())).sum()
}

/// `n` images uploaded, as paths to attach.
fn upload_pictures(w: &mut World, n: u8) -> Vec<String> {
    (0..n).map(|i| w.upload(&format!("shot{i}.png"), &png(i))).collect()
}

/// Regression: with eight attached images in a chat, an image a tool showed mid-turn pushed
/// the oldest attachment's image out of its message (the count of images shown took in
/// both), so the request changed from that early message on and the server's prompt cache
/// missed; the next turn put the image back and missed again. Tool images have their own
/// budget: the turn's later requests start with the earlier ones' messages unchanged.
#[test]
fn a_tools_image_leaves_the_earlier_attachments_as_sent() {
    let mut w = World::new();
    let shots = upload_pictures(&mut w, 8);
    w.model.says("Eight squares.");
    assert_eq!(w.send_with("what are these?", shots).error, None);
    std::fs::write(w.project.join("chart.png"), png(99)).unwrap();
    w.model.calls("look_at_image", json!({"path": "chart.png"}));
    w.model.says("A chart.");
    assert_eq!(w.send("and chart.png?").error, None);
    let reqs = w.model.requests();
    let (before, after) = (&reqs[1], &reqs[2]);
    assert_eq!(images_in(before), 8);
    assert_eq!(images_in(after), 9, "the attachments and the tool's image");
    assert_eq!(after.messages()[..before.messages().len()], before.messages()[..], "the request changed before the tool's result");
}

/// Regression: a message with ten images went with all ten the first time, but the next
/// turn's rebuilt history showed only eight of them, so the request changed at that message.
/// The same images are shown both times.
#[test]
fn a_message_with_many_images_goes_the_same_on_the_next_turn() {
    let mut w = World::new();
    let shots = upload_pictures(&mut w, 10);
    w.model.says("Ten squares.");
    assert_eq!(w.send_with("what are these?", shots).error, None);
    w.model.says("Still ten.");
    assert_eq!(w.send("how many?").error, None);
    let reqs = w.model.requests();
    let (first, next) = (&reqs[0], &reqs[1]);
    assert!(images_in(first) <= crate::turn::MAX_LIVE_IMAGES, "{} images shown", images_in(first));
    assert_eq!(next.messages()[..first.messages().len()], first.messages()[..], "the request changed at the message");
}

/// Regression: a server of unknown vision that refused a request with images without saying
/// it was the images (a bare 400) failed the turn. Now that a chat's earlier images go along
/// on every turn, every later turn failed too. The request goes again without the images,
/// and the endpoint remembers: later turns send none.
#[test]
fn a_server_that_refuses_images_without_saying_so_gets_none_after() {
    let mut w = World::new();
    let shot = w.upload("shot.png", &png(1));
    w.model.answers(|r| {
        assert_eq!(images_in(r), 1, "the image was sent");
        Answer::http(400, "Bad Request")
    });
    w.model.answers(|r| {
        assert_eq!(images_in(r), 0, "the image was sent again");
        Answer::text("I can't see it.")
    });
    assert_eq!(w.send_with("what is this?", vec![shot]).error, None);
    w.model.answers(|r| {
        assert_eq!(images_in(r), 0, "a later turn sent the image");
        Answer::text("Still can't.")
    });
    assert_eq!(w.send("and now?").error, None);
    assert_eq!(w.model.requests().len(), 3);
}

/// Regression: an image refusal was forgotten after its turn; each later turn (sending the
/// chat's earlier images again) was refused first, then sent again without them.
#[test]
fn an_image_refusal_is_remembered_for_later_turns() {
    let mut w = World::new();
    let shot = w.upload("shot.png", &png(1));
    w.model.answers(|_| Answer::http(400, "image input is not supported - hint: if this is unexpected, you may need to provide the mmproj"));
    w.model.says("I can't see images, sorry.");
    assert_eq!(w.send_with("what is this?", vec![shot]).error, None);
    w.model.answers(|r| {
        assert_eq!(images_in(r), 0, "a later turn sent the image");
        Answer::text("Still can't.")
    });
    assert_eq!(w.send("and now?").error, None);
    assert_eq!(w.model.requests().len(), 3);
}

/// Regression: Retry sent a message's stored attachments again without the limit uploads
/// keep to (only the store's cap of 32 applied), so a tampered chat could put 20 files on
/// one message. A message keeps to the limit however it starts.
#[test]
fn a_retried_message_keeps_to_the_attachment_limit() {
    let mut w = World::new();
    let store = w.store();
    let chat = crate::chats::new_chat_id();
    store.create_chat(&chat, "Tampered", &w.project).unwrap();
    let files = (0..20).map(|i| byob_store::Attachment { path: format!("uploads/{i}.txt"), size: 1, preview: None }).collect();
    store.append_message(&chat, &byob_store::NewMessage { attachments: files, ..byob_store::NewMessage::user("look") }).unwrap();
    let reply = store.append_message(&chat, &byob_store::NewMessage::assistant_streaming(None)).unwrap();
    store.finish_message(reply, Some("server error"), None).unwrap();
    drop(store);
    w.restart();
    w.open_chat(&chat);
    w.model.answers(|r| {
        let named = r.user_texts()[0].matches("\n- uploads/").count();
        assert_eq!(named, byob_protocol::media::MAX_ATTACHMENTS);
        Answer::text("ok")
    });
    w.tell(ClientMsg::Retry);
    let error = w.wait(|m| match m {
        ServerMsg::EntryFinished { error, .. } => Some(error.clone()),
        _ => None,
    });
    assert_eq!(error, None);
    w.model.check();
}
