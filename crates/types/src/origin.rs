//! What a chat's `origin` says it belongs to.
//!
//! A chat made by byob rather than by the user is filed under what made it: a routine's run
//! (`origin` is the routine's id, as since 13.19), a companion's home or work chat
//! (`companion:<id>`), a room (`room:<id>`). Every reader of `chats.origin` goes through
//! [`Origin::parse`], so a companion's chat never looks like a routine's run.

/// A chat's origin, read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    /// A routine's run: the routine's id.
    Routine(String),
    /// A companion's chat: the companion's id.
    Companion(String),
    /// A room's chat: the room's id.
    Room(String),
    /// Something a newer byob (or a plugin) wrote, `kind:rest`, kept as it was.
    Other(String),
}

/// The prefix of a companion's chats.
pub const COMPANION: &str = "companion:";
/// The prefix of a room's chat.
pub const ROOM: &str = "room:";

impl Origin {
    /// Read an origin: `companion:<id>`, `room:<id>`, any other `kind:rest`, or a bare
    /// routine id.
    pub fn parse(s: &str) -> Self {
        if let Some(id) = s.strip_prefix(COMPANION) {
            return Self::Companion(id.to_owned());
        }
        if let Some(id) = s.strip_prefix(ROOM) {
            return Self::Room(id.to_owned());
        }
        if s.is_empty() || s.contains(':') {
            return Self::Other(s.to_owned());
        }
        Self::Routine(s.to_owned())
    }

    /// The routine whose run this is.
    pub fn routine(&self) -> Option<&str> {
        match self {
            Self::Routine(id) => Some(id),
            _ => None,
        }
    }

    /// The companion whose chat this is.
    pub fn companion(&self) -> Option<&str> {
        match self {
            Self::Companion(id) => Some(id),
            _ => None,
        }
    }

    /// The room whose chat this is.
    pub fn room(&self) -> Option<&str> {
        match self {
            Self::Room(id) => Some(id),
            _ => None,
        }
    }
}

/// [`Origin::parse`].
pub fn parse(s: &str) -> Origin {
    Origin::parse(s)
}

/// The routine of an optional origin (`chats.origin` is nullable).
pub fn routine_of(origin: Option<&str>) -> Option<&str> {
    origin.filter(|o| matches!(Origin::parse(o), Origin::Routine(_)))
}

/// The origin of companion `id`'s chats.
pub fn companion(id: &str) -> String {
    format!("{COMPANION}{id}")
}

/// The origin of room `id`'s chat.
pub fn room(id: &str) -> String {
    format!("{ROOM}{id}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origins_parse() {
        assert_eq!(parse("loom-deals"), Origin::Routine("loom-deals".into()));
        assert_eq!(parse("companion:wren"), Origin::Companion("wren".into()));
        assert_eq!(parse("room:garden"), Origin::Room("garden".into()));
        assert_eq!(parse("other:thing"), Origin::Other("other:thing".into()));
        assert_eq!(parse(""), Origin::Other(String::new()));
        assert_eq!(parse(&companion("wren")).companion(), Some("wren"));
        assert_eq!(parse(&room("garden")).room(), Some("garden"));
        assert_eq!(parse("companion:wren").routine(), None, "a companion's chat isn't a routine's run");
        assert_eq!(routine_of(Some("loom")), Some("loom"));
        assert_eq!(routine_of(Some("companion:wren")), None);
        assert_eq!(routine_of(None), None);
    }
}
