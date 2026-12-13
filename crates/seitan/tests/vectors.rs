//! Byte compatibility with seitan's Go implementation: `data/vectors.json` and
//! `data/strict_vectors.json` are copied from seitan's `testdata/` (written by its
//! `internal/protocol` tests, which its web client checks too).

use byob_seitan::protocol::{self, InviteSecret, Secret, display_name, hash_token, parse_envelope, reserved_name, sender_tag, unb64};
use serde_json::Value;

fn load(name: &str) -> Value {
    let path = format!("{}/tests/data/{name}", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_else(|| panic!("{k}"))
}

#[test]
fn derivations_and_ciphertexts_match_go() {
    let v = load("vectors.json");
    let secret = Secret::parse(s(&v, "secret")).unwrap();
    let mut fixed = [0u8; 32];
    for (i, b) in fixed.iter_mut().enumerate() {
        *b = i as u8;
    }
    assert_eq!(secret, Secret::from_bytes(fixed));
    let keys = secret.keys();
    assert_eq!(keys.room_id, s(&v, "room_id"));
    assert_eq!(keys.access_token, s(&v, "access_token"));
    assert_eq!(hash_token(&keys.access_token), s(&v, "token_hash"));
    assert_eq!(keys.message_key_string(), s(&v, "message_key"));

    // A message Go sealed opens here, and one sealed here opens with the same keys.
    let env = keys.open(s(&v, "ciphertext")).unwrap();
    assert_eq!((env.sid.as_str(), env.from.as_str(), env.body.as_str(), env.at.as_str()), ("s1", "go", "hi from go", "2026-01-01T00:00:00Z"));
    let again = keys.seal(&env).unwrap();
    assert_eq!(keys.open(&again).unwrap(), env);

    let invite = InviteSecret::parse(s(&v, "invite_secret")).unwrap();
    assert_eq!(invite.id(), s(&v, "invite_id"));
    assert_eq!(invite.open(s(&v, "invite_payload")).unwrap(), secret);
    assert_eq!(s(&v, "invite_payload").len(), protocol::INVITE_PAYLOAD_LEN);
    assert_eq!(invite.seal(&secret).unwrap().len(), protocol::INVITE_PAYLOAD_LEN);

    assert_eq!(sender_tag(s(&v, "sender_tag_sid")), s(&v, "sender_tag"));

    // Close passwords: the token for the fixed room, and what the relay keeps of it.
    let token = protocol::close_token(s(&v, "close_password"), &keys.room_id);
    assert_eq!(token, s(&v, "close_token"));
    assert_eq!(hash_token(&token), s(&v, "close_hash"));
    // Go's known answer (computed independently with Python's hashlib).
    assert_eq!(protocol::close_token("password", "room"), "lbO8UAYLbBtfryzSm1IGcnIEtuaoDlZ24NmqYC0diMs");
}

#[test]
fn strict_decoding_matches_go() {
    let v = load("strict_vectors.json");
    for b in v["b64_reject"].as_array().unwrap() {
        assert!(unb64(b.as_str().unwrap()).is_none(), "accepted {b}");
    }
    let keys = Secret::from_bytes(std::array::from_fn(|i| i as u8)).keys();
    // Each comes as Go sealed it, too: the whole open path must refuse it.
    for r in v["envelope_reject"].as_array().unwrap() {
        let pt = s(r, "pt");
        assert!(parse_envelope(pt.as_bytes()).is_err(), "accepted {pt}");
        assert!(keys.open(s(r, "ct")).is_err(), "opened {pt}");
    }
    for a in v["envelope_accept"].as_array().unwrap() {
        let env = parse_envelope(s(a, "PT").as_bytes()).unwrap_or_else(|e| panic!("{e}: {}", s(a, "PT")));
        assert_eq!((env.sid.as_str(), env.from.as_str(), env.body.as_str()), (s(a, "SID"), s(a, "From"), s(a, "Body")));
    }
    for ct in v["envelope_reject_ct"].as_array().unwrap() {
        let e = keys.open(ct.as_str().unwrap()).unwrap_err();
        assert!(e.0.contains("malformed message"), "{e}");
    }
    for d in v["display_names"].as_array().unwrap() {
        let d = d.as_array().unwrap();
        let (name, tag, want) = (d[0].as_str().unwrap(), d[1].as_str().unwrap(), d[2].as_str().unwrap());
        assert_eq!(display_name(name, tag), want, "{name:?} {tag:?}");
    }
    // The same password typed composed or decomposed gives the same token (NFC first).
    let want = s(&v, "close_token_nfc_ans");
    assert_eq!(protocol::close_token(s(&v, "close_password_nfc"), "room"), want);
    assert_eq!(protocol::close_token(s(&v, "close_password_nfd"), "room"), want);
    // Any length is the user's call; only empty is refused.
    for pw in ["a", "1234", "twelve chars", "🐎", s(&v, "close_password_nfd")] {
        assert!(protocol::check_close_password(pw).is_ok(), "{pw:?}");
    }
    assert!(protocol::check_close_password("").is_err());
    for r in v["reserved_names"].as_array().unwrap() {
        let r = r.as_array().unwrap();
        assert_eq!(reserved_name(r[0].as_str().unwrap()), r[1].as_str() == Some("1"), "{:?}", r[0]);
    }
}
