//! The seitan wire format, byte-compatible with seitan's Go `internal/protocol` (and its web
//! client): the room secret and what is derived from it, the encrypted message envelope,
//! invites, links, sender tags and display names.
//!
//! A room is one 32-byte random secret. From it (HKDF-SHA256, no salt):
//!
//! ```text
//! room id      = HKDF(secret, "seitan/v1/id")[:16]   public, in API paths
//! access token = HKDF(secret, "seitan/v1/access")    sent as Bearer; the relay keeps its SHA-256
//! message key  = HKDF(secret, "seitan/v1/message")   never leaves this machine
//! ```
//!
//! A message is `base64url(nonce ‖ AES-256-GCM(message key, envelope JSON, aad = room id))`.
//! An invite has its own 32-byte secret K: the relay keeps the room secret sealed under
//! `HKDF(K, "seitan/v1/invite-key")`, filed under `HKDF(K, "seitan/v1/invite-id")[:16]`.
//!
//! Decoding is strict, as in seitan's `strict.go`: canonical unpadded base64url only, and an
//! envelope is exactly `{"sid","from","body","at"}` (each once, case-sensitive, strings,
//! `at` an RFC 3339 timestamp), so every client reads the same sender and text.

use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::{aead, digest, hkdf};
use serde::{Deserialize, Serialize};

/// Bytes in a room secret (and an invite secret).
pub const SECRET_SIZE: usize = 32;
const NONCE: usize = 12;
const TAG: usize = 16;
/// The largest message body (UTF-8 bytes) a client sends.
pub const MAX_BODY: usize = 64 << 10;
/// The largest encoded message on the wire (seitan's `MaxCiphertext`: a [`MAX_BODY`] body,
/// room for the envelope and JSON escaping, nonce and tag, base64url).
pub const MAX_CIPHERTEXT: usize = ((MAX_BODY + MAX_BODY / 8 + (4 << 10) + NONCE + TAG) * 4).div_ceil(3);
/// The encoded length of every invite payload.
pub const INVITE_PAYLOAD_LEN: usize = (NONCE + SECRET_SIZE + TAG) * 4 / 3;
/// The display name the relay's own notices use; nobody may post under it.
pub const RELAY_NOTICE_FROM: &str = "seitan.chat";
/// Invite limits the relay enforces.
pub const MAX_INVITE_USES: u32 = 50;
pub const MAX_INVITE_TTL_SECS: u64 = 24 * 3600;
pub const DEFAULT_INVITE_TTL_SECS: u64 = 15 * 60;

/// Something that can't be what it claims to be (a link, a secret, a ciphertext).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invalid(pub String);

impl fmt::Display for Invalid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

fn invalid(s: impl Into<String>) -> Invalid {
    Invalid(s.into())
}

/// Canonical unpadded base64url.
pub fn b64(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Strict base64url: no padding, no non-zero trailing bits, no whitespace or newlines.
pub fn unb64(s: &str) -> Option<Vec<u8>> {
    URL_SAFE_NO_PAD.decode(s).ok()
}

fn random<const N: usize>() -> Result<[u8; N], Invalid> {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).map_err(|e| invalid(format!("no random numbers from the system: {e}")))?;
    Ok(b)
}

struct Len(usize);

impl hkdf::KeyType for Len {
    fn len(&self) -> usize {
        self.0
    }
}

/// `HKDF-SHA256(key, salt = none, info)[..N]` (Go's `hkdf.Key(sha256.New, key, nil, info, N)`).
fn derive<const N: usize>(key: &[u8; SECRET_SIZE], info: &str) -> [u8; N] {
    let mut out = [0u8; N];
    let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, &[]).extract(key);
    let info = [info.as_bytes()];
    // Only fails for lengths over 255 × 32 bytes; N is at most 32.
    if let Ok(okm) = prk.expand(&info, Len(N)) {
        let _ = okm.fill(&mut out);
    }
    out
}

fn aead_key(key: &[u8; 32]) -> Result<aead::LessSafeKey, Invalid> {
    aead::UnboundKey::new(&aead::AES_256_GCM, key).map(aead::LessSafeKey::new).map_err(|_| invalid("bad key"))
}

/// `base64url(nonce ‖ AES-256-GCM(key, pt, aad))`.
fn seal_bytes(key: &[u8; 32], aad: &str, pt: &[u8]) -> Result<String, Invalid> {
    let nonce: [u8; NONCE] = random()?;
    let mut buf = pt.to_vec();
    aead_key(key)?
        .seal_in_place_append_tag(aead::Nonce::assume_unique_for_key(nonce), aead::Aad::from(aad.as_bytes()), &mut buf)
        .map_err(|_| invalid("could not encrypt"))?;
    let mut raw = Vec::with_capacity(NONCE + buf.len());
    raw.extend_from_slice(&nonce);
    raw.extend_from_slice(&buf);
    Ok(b64(&raw))
}

fn open_bytes(key: &[u8; 32], aad: &str, ct: &str, what: &str) -> Result<Vec<u8>, Invalid> {
    let raw = unb64(ct).filter(|r| r.len() >= NONCE).ok_or_else(|| invalid(format!("malformed {what}")))?;
    let (nonce, rest) = raw.split_at(NONCE);
    let nonce = aead::Nonce::try_assume_unique_for_key(nonce).map_err(|_| invalid(format!("malformed {what}")))?;
    let mut buf = rest.to_vec();
    let pt = aead_key(key)?.open_in_place(nonce, aead::Aad::from(aad.as_bytes()), &mut buf).map_err(|_| invalid(format!("{what} failed authentication")))?;
    Ok(pt.to_vec())
}

/// SHA-256 as lowercase hex.
pub fn sha256_hex(data: &[u8]) -> String {
    hex(digest::digest(&digest::SHA256, data).as_ref())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// What the relay stores of an access token (and compares against).
pub fn hash_token(token: &str) -> String {
    sha256_hex(token.as_bytes())
}

/// The header that carries a close token when closing a protected room.
pub const CLOSE_TOKEN_HEADER: &str = "Seitan-Close-Token";
/// PBKDF2 rounds of a close token (seitan raised them from 210,000 in its 2026-12-08 audit).
pub const CLOSE_TOKEN_ITERATIONS: u32 = 600_000;
/// The shortest close password clients accept for a new room (characters, after NFC).
pub const MIN_CLOSE_PASSWORD: usize = 12;

/// A room's close token: `base64url(PBKDF2-HMAC-SHA256(NFC(password), "seitan/v1/close:" +
/// room id, 600000, 32))`. The password never leaves this machine; the relay keeps only
/// [`hash_token`] of the token and compares at close time. Slow on purpose (a fraction of a
/// second): call it off the engine's thread.
pub fn close_token(password: &str, room_id: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    let nfc: String = password.nfc().collect();
    let salt = format!("seitan/v1/close:{room_id}");
    let mut out = [0u8; 32];
    let rounds = std::num::NonZeroU32::new(CLOSE_TOKEN_ITERATIONS).unwrap_or(std::num::NonZeroU32::MIN);
    ring::pbkdf2::derive(ring::pbkdf2::PBKDF2_HMAC_SHA256, rounds, salt.as_bytes(), nfc.as_bytes(), &mut out);
    b64(&out)
}

/// Whether `password` will do for a new room: at least [`MIN_CLOSE_PASSWORD`] characters
/// (Unicode code points, after NFC), as seitan's clients require.
pub fn check_close_password(password: &str) -> Result<(), Invalid> {
    use unicode_normalization::UnicodeNormalization;
    let n = password.nfc().count();
    if n < MIN_CLOSE_PASSWORD {
        return Err(invalid(format!("close password too short ({n} characters): use at least {MIN_CLOSE_PASSWORD}, e.g. a few random words")));
    }
    Ok(())
}

/// A room's root secret. Its `Debug` never shows it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Secret([u8; SECRET_SIZE]);

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Secret(room {})", self.room_id())
    }
}

impl Secret {
    pub fn new() -> Result<Self, Invalid> {
        random().map(Self)
    }

    pub fn from_bytes(b: [u8; SECRET_SIZE]) -> Self {
        Self(b)
    }

    pub fn parse(s: &str) -> Result<Self, Invalid> {
        let raw = unb64(s).filter(|r| r.len() == SECRET_SIZE).ok_or_else(|| invalid("invalid room secret"))?;
        let mut out = [0u8; SECRET_SIZE];
        out.copy_from_slice(&raw);
        Ok(Self(out))
    }

    /// The secret as it appears in a room link.
    pub fn encode(&self) -> String {
        b64(&self.0)
    }

    /// The public id used in API paths.
    pub fn room_id(&self) -> String {
        b64(&derive::<16>(&self.0, "seitan/v1/id"))
    }

    /// Authorizes reads and writes (a Bearer token).
    pub fn access_token(&self) -> String {
        b64(&derive::<32>(&self.0, "seitan/v1/access"))
    }

    fn message_key(&self) -> [u8; 32] {
        derive::<32>(&self.0, "seitan/v1/message")
    }

    /// Everything derived from the secret.
    pub fn keys(&self) -> Keys {
        Keys { room_id: self.room_id(), access_token: self.access_token(), message_key: self.message_key() }
    }

    /// The permanent link: `{server}/r#<secret>`.
    pub fn link(&self, server: &str) -> String {
        format!("{}/r#{}", server.trim_end_matches('/'), self.encode())
    }
}

/// The values derived from a room secret: enough to read and write the room.
#[derive(Clone, PartialEq, Eq)]
pub struct Keys {
    pub room_id: String,
    pub access_token: String,
    message_key: [u8; 32],
}

impl fmt::Debug for Keys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Keys(room {})", self.room_id)
    }
}

impl Keys {
    /// The message key as base64url (test vectors).
    pub fn message_key_string(&self) -> String {
        b64(&self.message_key)
    }

    /// Encrypt an envelope. Fails for a body over [`MAX_BODY`] or a result over [`MAX_CIPHERTEXT`].
    pub fn seal(&self, env: &Envelope) -> Result<String, Invalid> {
        if env.body.len() > MAX_BODY {
            return Err(invalid(format!("message too large: max 64 KiB (this one is {} bytes; split it up)", env.body.len())));
        }
        let pt = serde_json::to_vec(&WireEnvelope { sid: &env.sid, from: &env.from, body: &env.body, at: &env.at }).map_err(|e| invalid(e.to_string()))?;
        self.seal_plaintext(&pt)
    }

    /// Encrypt raw plaintext (test vectors; [`Keys::seal`] for messages).
    pub fn seal_plaintext(&self, pt: &[u8]) -> Result<String, Invalid> {
        let out = seal_bytes(&self.message_key, &self.room_id, pt)?;
        if out.len() > MAX_CIPHERTEXT {
            return Err(invalid(format!("message too large: max 64 KiB ({} bytes encrypted, max {MAX_CIPHERTEXT})", out.len())));
        }
        Ok(out)
    }

    /// Decrypt and authenticate a message, then read its envelope strictly.
    pub fn open(&self, ct: &str) -> Result<Envelope, Invalid> {
        if ct.len() > MAX_CIPHERTEXT {
            return Err(invalid("message too large"));
        }
        let pt = open_bytes(&self.message_key, &self.room_id, ct, "message")?;
        parse_envelope(&pt)
    }
}

/// The plaintext inside every message: who sent it (random sender id and self-chosen
/// name), the text, and when (as the sender said, RFC 3339).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Envelope {
    pub sid: String,
    pub from: String,
    pub body: String,
    pub at: String,
}

impl Envelope {
    /// A message from us, sent now.
    pub fn now(sid: &str, from: &str, body: &str) -> Self {
        let at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        Self { sid: sid.to_owned(), from: from.to_owned(), body: body.to_owned(), at }
    }

    /// `at` as a time (it was checked when the envelope was read).
    pub fn time(&self) -> Option<chrono::DateTime<chrono::FixedOffset>> {
        chrono::DateTime::parse_from_rfc3339(&self.at).ok()
    }
}

#[derive(Serialize)]
struct WireEnvelope<'a> {
    sid: &'a str,
    from: &'a str,
    body: &'a str,
    at: &'a str,
}

/// Exactly these four keys, each once (serde reports duplicates and unknown keys).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StrictEnvelope {
    sid: String,
    from: String,
    body: String,
    at: String,
}

/// Read an envelope plaintext under seitan's strict rules.
pub fn parse_envelope(pt: &[u8]) -> Result<Envelope, Invalid> {
    let text = std::str::from_utf8(pt).map_err(|_| invalid("malformed message: invalid UTF-8"))?;
    let e: StrictEnvelope = serde_json::from_str(text).map_err(|e| invalid(format!("malformed message: {}", one_line_error(&e))))?;
    check_time(&e.at).map_err(|why| invalid(format!("malformed message: \"at\": {why}")))?;
    Ok(Envelope { sid: e.sid, from: e.from, body: e.body, at: e.at })
}

fn one_line_error(e: &serde_json::Error) -> String {
    // serde's text names the key and the position; never the value.
    e.to_string().chars().take(200).collect()
}

/// RFC 3339 as both Go and JavaScript write it: `YYYY-MM-DDTHH:MM:SS`, 1–9 fraction digits,
/// `Z` or `±hh:mm`, with field ranges checked (no leap seconds, real days of the month).
pub fn check_time(s: &str) -> Result<(), String> {
    let bad = || format!("not an RFC 3339 timestamp: {:?}", s.chars().take(64).collect::<String>());
    let b = s.as_bytes();
    let digits = |from: usize, n: usize| -> Option<u32> {
        let part = b.get(from..from + n)?;
        part.iter().try_fold(0u32, |acc, c| c.is_ascii_digit().then(|| acc * 10 + u32::from(c - b'0')))
    };
    let at = |i: usize, c: u8| b.get(i) == Some(&c);
    if b.len() < 20 || !(at(4, b'-') && at(7, b'-') && at(10, b'T') && at(13, b':') && at(16, b':')) {
        return Err(bad());
    }
    let (Some(year), Some(month), Some(day), Some(hour), Some(min), Some(sec)) =
        (digits(0, 4), digits(5, 2), digits(8, 2), digits(11, 2), digits(14, 2), digits(17, 2))
    else {
        return Err(bad());
    };
    let mut i = 19;
    if at(i, b'.') {
        let n = b[i + 1..].iter().take_while(|c| c.is_ascii_digit()).count();
        if !(1..=9).contains(&n) {
            return Err(bad());
        }
        i += 1 + n;
    }
    match b.get(i) {
        Some(b'Z') if b.len() == i + 1 => {}
        Some(b'+' | b'-') if b.len() == i + 6 && at(i + 3, b':') => {
            let (Some(oh), Some(om)) = (digits(i + 1, 2), digits(i + 4, 2)) else { return Err(bad()) };
            if oh > 23 || om > 59 {
                return Err(bad());
            }
        }
        _ => return Err(bad()),
    }
    if !(1..=12).contains(&month) || day < 1 || day > days_in(year, month) || hour > 23 || min > 59 || sec > 59 {
        return Err(bad());
    }
    chrono::DateTime::parse_from_rfc3339(s).map(|_| ()).map_err(|_| bad())
}

fn days_in(year: u32, month: u32) -> u32 {
    match month {
        2 if year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400)) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// An invite's root secret (K). Its `Debug` never shows it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct InviteSecret([u8; SECRET_SIZE]);

impl fmt::Debug for InviteSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "InviteSecret(invite {})", self.id())
    }
}

impl InviteSecret {
    pub fn new() -> Result<Self, Invalid> {
        random().map(Self)
    }

    pub fn from_bytes(b: [u8; SECRET_SIZE]) -> Self {
        Self(b)
    }

    pub fn parse(s: &str) -> Result<Self, Invalid> {
        let raw = unb64(s).filter(|r| r.len() == SECRET_SIZE).ok_or_else(|| invalid("invalid invite secret"))?;
        let mut out = [0u8; SECRET_SIZE];
        out.copy_from_slice(&raw);
        Ok(Self(out))
    }

    pub fn encode(&self) -> String {
        b64(&self.0)
    }

    /// The public invite id used in API paths.
    pub fn id(&self) -> String {
        b64(&derive::<16>(&self.0, "seitan/v1/invite-id"))
    }

    fn key(&self) -> [u8; 32] {
        derive::<32>(&self.0, "seitan/v1/invite-key")
    }

    /// Encrypt a room secret for this invite.
    pub fn seal(&self, room: &Secret) -> Result<String, Invalid> {
        seal_bytes(&self.key(), &self.id(), &room.0)
    }

    /// Recover the room secret from a payload [`InviteSecret::seal`] made.
    pub fn open(&self, payload: &str) -> Result<Secret, Invalid> {
        if payload.len() > 4 * INVITE_PAYLOAD_LEN {
            return Err(invalid("malformed invite payload"));
        }
        let pt = open_bytes(&self.key(), &self.id(), payload, "invite payload")?;
        let b: [u8; SECRET_SIZE] = pt.try_into().map_err(|_| invalid("invite payload failed authentication"))?;
        Ok(Secret(b))
    }

    /// The invite link: `{server}/i#<K>`.
    pub fn link(&self, server: &str) -> String {
        format!("{}/i#{}", server.trim_end_matches('/'), self.encode())
    }
}

/// A pasted seitan link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Link {
    /// `https://host/i#<invite secret>`: works once (or a few times), for a short while.
    Invite { server: String, secret: InviteSecret },
    /// `https://host/r#<room secret>`: the permanent room link (it carries the room key).
    Room { server: String, secret: Secret },
}

impl Link {
    pub fn server(&self) -> &str {
        match self {
            Self::Invite { server, .. } | Self::Room { server, .. } => server,
        }
    }
}

/// Read a room or invite link, on seitan.chat or a self-hosted relay. Only `https://`, or
/// plain `http://` to this machine (`localhost`, `127.0.0.1`, `[::1]`), as seitan's own
/// clients allow: over plain http anyone on the way could post and close the room.
pub fn parse_link(link: &str) -> Result<Link, Invalid> {
    let link = link.trim();
    let u = url::Url::parse(link).map_err(|_| invalid("not a seitan link (expected https://host/i#… or https://host/r#…)"))?;
    let (Some(host), Some(fragment)) = (u.host_str(), u.fragment()) else {
        return Err(invalid("not a seitan link (expected https://host/i#… or https://host/r#…)"));
    };
    if fragment.is_empty() {
        return Err(invalid("not a seitan link: the part after # is missing"));
    }
    let server = relay_base(&u, host)?;
    // seitan's own clients take any other path for a room link; a read-only replay (/t#…)
    // would then pass for a room's key. Only /r (and the bare origin of older links) are rooms.
    match u.path().trim_end_matches('/') {
        "/i" => Ok(Link::Invite { server, secret: InviteSecret::parse(fragment)? }),
        "/r" | "" => Ok(Link::Room { server, secret: Secret::parse(fragment)? }),
        "/t" => Err(invalid("that's a read-only replay link (/t#…): it shows a conversation but can't be joined")),
        _ => Err(invalid("not a seitan link (expected https://host/i#… or https://host/r#…)")),
    }
}

/// `scheme://host[:port]` of a relay, if its scheme is allowed.
fn relay_base(u: &url::Url, host: &str) -> Result<String, Invalid> {
    let local = matches!(host, "localhost" | "127.0.0.1" | "[::1]" | "::1");
    match u.scheme() {
        "https" => {}
        "http" if local => {}
        "http" => {
            return Err(invalid(format!(
                "refusing insecure http:// relay {host}: use https:// (plain http is only allowed for localhost, 127.0.0.1 and [::1])"
            )));
        }
        other => return Err(invalid(format!("unsupported link scheme {other:?}: seitan links start with https://"))),
    }
    Ok(match u.port() {
        Some(p) => format!("{}://{host}:{p}", u.scheme()),
        None => format!("{}://{host}", u.scheme()),
    })
}

/// Check a relay base URL (`https://seitan.chat`, or http to this machine).
pub fn check_relay(server: &str) -> Result<String, Invalid> {
    let u = url::Url::parse(server.trim()).map_err(|_| invalid(format!("invalid relay URL {server:?}")))?;
    let host = u.host_str().ok_or_else(|| invalid(format!("invalid relay URL {server:?}")))?.to_owned();
    relay_base(&u, &host)
}

/// A random participant id (9 bytes, base64url).
pub fn new_sender_id() -> Result<String, Invalid> {
    random::<9>().map(|b| b64(&b))
}

/// The short tag shown after a name: the first 4 hex characters of SHA-256(sender id);
/// empty for no sender id.
pub fn sender_tag(sid: &str) -> String {
    if sid.is_empty() {
        return String::new();
    }
    sha256_hex(sid.as_bytes()).chars().take(4).collect()
}

/// A tag of the shape [`sender_tag`] makes.
pub fn valid_tag(tag: &str) -> bool {
    tag.len() == 4 && tag.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

/// Whitespace as seitan's clients see it: Unicode White_Space plus U+FEFF.
fn is_name_space(c: char) -> bool {
    c.is_whitespace() || c == '\u{feff}'
}

/// The relay's notice name (compared trimmed, ASCII-lowercased).
pub fn reserved_name(name: &str) -> bool {
    name.trim_matches(is_name_space).to_ascii_lowercase() == RELAY_NOTICE_FROM
}

fn needs_quote(name: &str) -> bool {
    if name.is_empty() || name.contains(['#', '＃', '﹟', '"']) || name.to_ascii_lowercase().contains("(you)") {
        return true;
    }
    name.chars().next().is_some_and(is_name_space) || name.chars().last().is_some_and(is_name_space)
}

/// A participant as `name#tag`. A name that could pass for part of someone else's label is
/// quoted (`"alice#3f9a"#c0de`); a missing or malformed tag shows as `#????`. No sanitizing
/// for display: see [`crate::format::one_line`].
pub fn display_name(name: &str, tag: &str) -> String {
    let name = if needs_quote(name) { format!("\"{}\"", name.replace('\\', "\\\\").replace('"', "\\\"")) } else { name.to_owned() };
    let tag = if valid_tag(tag) { tag } else { "????" };
    format!("{name}#{tag}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_tamper() {
        let s = Secret::new().unwrap();
        let k = s.keys();
        let env = Envelope::now("abc", "alice", "hello 🌍");
        let ct = k.seal(&env).unwrap();
        assert_eq!(k.open(&ct).unwrap(), env);
        let other = Secret::new().unwrap().keys();
        assert!(other.open(&ct).is_err());
        let mut raw = ct.into_bytes();
        let n = raw.len() - 2;
        raw[n] = if raw[n] == b'A' { b'B' } else { b'A' };
        assert!(k.open(&String::from_utf8(raw).unwrap()).is_err());
    }

    #[test]
    fn too_large_is_refused() {
        let k = Secret::new().unwrap().keys();
        assert!(k.seal(&Envelope::now("s", "a", &"x".repeat(MAX_BODY))).is_ok());
        assert!(k.seal(&Envelope::now("s", "a", &"x".repeat(MAX_BODY + 1))).unwrap_err().0.contains("too large"));
    }

    #[test]
    fn links() {
        let s = Secret::from_bytes([7; 32]);
        let link = s.link("https://example.com/");
        assert_eq!(parse_link(&link).unwrap(), Link::Room { server: "https://example.com".into(), secret: s });
        let k = InviteSecret::from_bytes([9; 32]);
        let il = k.link("http://127.0.0.1:8080");
        assert_eq!(parse_link(&format!("  {il}\n")).unwrap(), Link::Invite { server: "http://127.0.0.1:8080".into(), secret: k });
        assert!(matches!(parse_link(&k.link("http://[::1]:9")).unwrap(), Link::Invite { .. }));
        for bad in [
            "",
            "example.com/r#abc",
            "https://example.com/r",
            "https://example.com/r#short",
            "http://example.com/i#ICEiIyQlJicoKSorLC0uLzAxMjM0NTY3ODk6Ozw9Pj8",
            "ftp://example.com/i#ICEiIyQlJicoKSorLC0uLzAxMjM0NTY3ODk6Ozw9Pj8",
        ] {
            assert!(parse_link(bad).is_err(), "{bad}");
        }
        // A replay's key is no room key, though both are 32 bytes.
        let replay = format!("https://seitan.chat/t#{}", s.encode());
        assert!(parse_link(&replay).unwrap_err().0.contains("replay"));
        assert!(parse_link(&format!("https://seitan.chat/x/r#{}", s.encode())).is_err());
        assert!(matches!(parse_link(&format!("https://seitan.chat/#{}", s.encode())).unwrap(), Link::Room { .. }));
        // An invite's secret is never taken for a room's (both are 32 bytes).
        assert!(matches!(parse_link("https://seitan.chat/i#ICEiIyQlJicoKSorLC0uLzAxMjM0NTY3ODk6Ozw9Pj8").unwrap(), Link::Invite { .. }));
    }

    #[test]
    fn times() {
        for ok in ["2026-01-01T00:00:00Z", "2024-02-29T23:59:59.123456789+05:30", "2026-01-01T00:00:00.5-01:00"] {
            assert!(check_time(ok).is_ok(), "{ok}");
        }
        for bad in
            ["", "2026-01-01", "2026-02-30T00:00:00Z", "2026-01-01T00:00:00+24:00", "2026-01-01T00:00:00.Z", "2026-01-01T00:00:60Z", "２026-01-01T00:00:00Z"]
        {
            assert!(check_time(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn debug_hides_secrets() {
        let s = Secret::from_bytes([1; 32]);
        assert!(!format!("{s:?} {:?}", s.keys()).contains(&s.encode()));
        let k = InviteSecret::from_bytes([2; 32]);
        assert!(!format!("{k:?}").contains(&k.encode()));
    }
}
