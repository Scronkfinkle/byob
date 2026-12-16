//! Every app setting, declared once: what it is called, what it does, the words people search
//! for it by, and where it lives (a tab and a section). The pages draw their settings from
//! this list in order and the search matches against it, so the two can't drift apart.
//!
//! How each one is drawn is [`ByobApp::control`](crate::ByobApp) (an exhaustive match on
//! [`Key`]). Lists that aren't settings (saved models, plugins, themes, color roles) are one
//! [`Kind::Block`] entry each here; their items are searched separately ([`super::search`]).

use super::Tab;

macro_rules! keys {
    ($($(#[$doc:meta])* $k:ident),* $(,)?) => {
        /// One setting (or block) of the settings screen.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum Key { $($(#[$doc])* $k,)* }
        impl Key {
            /// Every key, in declaration order.
            #[cfg_attr(not(test), allow(dead_code))]
            pub const ALL: &'static [Key] = &[$(Key::$k,)*];
        }
    };
}

keys! {
    ModelList, VisionRole, SubagentRole, UtilityRole, ReviewerRole,
    Instructions, Approvals, ReviewTimeout, ToolCalls, Subagents, Compaction, ModelImages, PluginLoading, ToolCalling, WorkspaceSettings,
    Phone, PluginList,
    Mode, ThemePair, Accent, Background, Foreground, Font, Radius, ChartColors, MessageLayout, UserBubble, ReplyBubble, BubblePadding, LineSpacing, ShownPreset, ShownList, ThinkingSize, Controls, Backdrop, Glass, Frost, PanelGap, Arrangement, ImportTheme, ExportTheme, ResetLook, ResetAppearance,
    Zoom, TextSize, CodeSize, CodeFont, Density, ColumnWidth, ChatListWidth, ArtifactPane, HighContrast, ReduceMotion, ResetText,
    ColorRoles,
    KeepRunning, StartAtLogin,
}

/// How a setting is laid out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Name and description on the left, the control on the right.
    Row,
    /// Name and description, the control under them (long text).
    Wide,
    /// A list drawn across the section (no name of its own: the section heading names it).
    Block,
}

/// A group of settings within a tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Section {
    pub tab: Tab,
    pub id: &'static str,
    /// Empty: no heading (a page with one block).
    pub title: &'static str,
    pub blurb: &'static str,
}

/// One setting.
#[derive(Debug, Clone, Copy)]
pub struct Setting {
    pub key: Key,
    /// For `--settings-section` and deep links.
    pub id: &'static str,
    pub section: &'static Section,
    pub name: &'static str,
    pub desc: &'static str,
    /// Other words people use for it (lower case, space separated).
    pub keywords: &'static str,
    pub kind: Kind,
}

const fn sec(tab: Tab, id: &'static str, title: &'static str, blurb: &'static str) -> Section {
    Section { tab, id, title, blurb }
}

pub static SAVED_MODELS: Section =
    sec(Tab::Models, "saved-models", "Saved models", "Chats use the default one unless their project or the chat picks another.");
pub static ROLES: Section = sec(Tab::Models, "roles", "Roles", "Saved models that do jobs for the others.");
pub static INSTRUCTIONS: Section = sec(Tab::Defaults, "instructions", "", "");
pub static AUTONOMY: Section = sec(Tab::Defaults, "autonomy", "Permissions and limits", "What the model may do on its own before it has to ask or answer.");
pub static REQUESTS: Section = sec(Tab::Defaults, "requests", "Context and requests", "What goes to the model with each request.");
pub static SCOPES: Section = sec(
    Tab::Defaults,
    "workspaces",
    "Projects and chats",
    "A project can change each of these for its chats, and a chat for itself (the sliders next to its title in the header).",
);
pub static PHONE: Section =
    sec(Tab::Plugins, "phone", "My phone", "byob can text you when a routine finds something or needs you, and you can answer from your phone.");
pub static PLUGINS: Section = sec(Tab::Plugins, "plugins", "", "");
// Appearance's page: what everyone sets.
pub static THEME: Section = sec(Tab::Appearance, "theme", "Look", "");
pub static MESSAGES: Section = sec(Tab::Appearance, "messages", "Messages", "");
// Appearance's Advanced (folded on the page): fine-tuning, grouped by what it changes.
pub static COLORS_ADV: Section = sec(Tab::Appearance, "colors-advanced", "Colors", "Your own colors on top of the theme, for this theme only.");
pub static MSG_STYLE: Section = sec(Tab::Appearance, "message-style", "Message style", "How messages are drawn.");
pub static SHOWN: Section = sec(
    Tab::Appearance,
    "shown",
    "What's shown",
    "Which details appear around messages and in the window, and in what order. You can also ask byob, e.g. \"hide the token counts\".",
);
pub static SCENE: Section = sec(
    Tab::Appearance,
    "scene",
    "Backdrop and glass (experimental)",
    "A scene drawn behind byob with the panels as glass, the parts placed anywhere, and controls to match. Or ask byob, e.g. \"put a rainy city behind the chat\".",
);
pub static STYLE: Section = sec(Tab::Appearance, "style", "Shape", "");
pub static THEME_FILES: Section = sec(Tab::Appearance, "theme-files", "Theme files", "Save this look to share it, or add a theme someone shared.");
pub static RESET_ADV: Section = sec(Tab::Appearance, "reset-advanced", "", "");
// After Advanced, the page's last row.
pub static RESET_LOOK: Section = sec(Tab::Appearance, "reset", "", "");

/// The sections under Appearance's Advanced (shown on the page when it's opened).
pub static ADVANCED: &[&Section] = &[&COLORS_ADV, &STYLE, &MSG_STYLE, &SHOWN, &THEME_FILES, &RESET_ADV];

/// Is `sec` one of Advanced's (shown when Advanced is opened)?
pub fn is_advanced(sec: &Section) -> bool {
    ADVANCED.iter().any(|a| std::ptr::eq(*a, sec))
}
pub static SIZE: Section = sec(Tab::Text, "size", "Size", "");
pub static FONTS: Section = sec(Tab::Text, "fonts", "Fonts", "");
pub static LAYOUT: Section = sec(Tab::Text, "layout", "Layout", "How the window shares its space.");
pub static ACCESSIBILITY: Section = sec(Tab::Text, "accessibility", "Accessibility", "");
pub static RESET_TEXT: Section = sec(Tab::Text, "reset", "Reset", "");
pub static COLORS: Section = sec(Tab::Colors, "colors", "", "");
// System: the desktop app on this computer (not in a browser).
pub static BACKGROUND: Section = sec(Tab::System, "background", "In the background", "What byob does when you close its window, and when you log in.");

/// Every section, in page order.
pub static SECTIONS: &[&Section] = &[
    &SAVED_MODELS,
    &ROLES,
    &INSTRUCTIONS,
    &AUTONOMY,
    &REQUESTS,
    &SCOPES,
    &PHONE,
    &PLUGINS,
    &THEME,
    &MESSAGES,
    &COLORS_ADV,
    &STYLE,
    &MSG_STYLE,
    &SHOWN,
    &SCENE,
    &THEME_FILES,
    &RESET_ADV,
    &RESET_LOOK,
    &SIZE,
    &FONTS,
    &LAYOUT,
    &ACCESSIBILITY,
    &RESET_TEXT,
    &COLORS,
    &BACKGROUND,
];

const fn s(key: Key, id: &'static str, section: &'static Section, name: &'static str, desc: &'static str, keywords: &'static str, kind: Kind) -> Setting {
    Setting { key, id, section, name, desc, keywords, kind }
}

use Kind::{Block, Row, Wide};

/// Every setting, in page order.
pub static SETTINGS: &[Setting] = &[
    // Models: engine-wide, for every window and browser tab.
    s(
        Key::ModelList,
        "model-list",
        &SAVED_MODELS,
        "Saved models",
        "Add the models your servers run, test them, pick the default.",
        "model models add server endpoint connection url api key provider openai ollama llama vllm lm studio default test duplicate delete profile",
        Block,
    ),
    s(
        Key::VisionRole,
        "vision-role",
        &ROLES,
        "Vision helper",
        "Answers questions about images for a model that can't see them.",
        "images pictures see vision role",
        Row,
    ),
    s(
        Key::SubagentRole,
        "subagent-role",
        &ROLES,
        "Subagent model",
        "The model delegated tasks run on, unless the call, the agent, a project or a chat picks another.",
        "subagents delegate role",
        Row,
    ),
    s(
        Key::UtilityRole,
        "utility-role",
        &ROLES,
        "Titles & summaries",
        "Names chats and writes the summaries that compact them (else the chat's model); a small, fast one will do.",
        "utility title summary compaction small fast role",
        Row,
    ),
    s(
        Key::ReviewerRole,
        "reviewer-role",
        &ROLES,
        "Reviewer",
        "In Reviewed mode, okays commands and the like or leaves them to you (unset: the titles model, else the chat's).",
        "reviewer review reviewed approve approvals permissions judge check commands safety yolo role",
        Row,
    ),
    // Chats: the global layer of the layered settings (settings.json).
    s(
        Key::Instructions,
        "instructions",
        &INSTRUCTIONS,
        "Custom instructions",
        "Added to the system prompt of every chat: how to answer, what to know about you.",
        "system prompt custom instructions persona rules",
        Wide,
    ),
    s(
        Key::Approvals,
        "approvals",
        &AUTONOMY,
        "Approvals",
        "Which tool calls run without asking. Reads always run; edits, network and commands can ask first.",
        "permissions ask confirm allow safety read only edits sandbox trust",
        Row,
    ),
    s(
        Key::ReviewTimeout,
        "review-timeout",
        &AUTONOMY,
        "Reviewer timeout",
        "In Reviewed mode, how long the reviewer may take before you're asked instead.",
        "reviewer review reviewed approvals timeout wait seconds slow time limit",
        Row,
    ),
    s(
        Key::ToolCalls,
        "tool-calls",
        &AUTONOMY,
        "Tool calls per turn",
        "How many tools the model may call in one reply before it has to answer. Long jobs need more.",
        "limit max maximum steps loop iterations",
        Row,
    ),
    s(
        Key::Subagents,
        "subagents",
        &AUTONOMY,
        "Subagents",
        "Whether the model may hand tasks to subagents (the delegate tool).",
        "delegate agents parallel",
        Row,
    ),
    s(
        Key::Compaction,
        "compaction",
        &REQUESTS,
        "Compaction",
        "Summarize older messages when a request passes this much of the context window.",
        "context window summarize summarise summary tokens auto compact memory",
        Row,
    ),
    s(
        Key::ModelImages,
        "model-images",
        &REQUESTS,
        "Images to the model",
        "Re-encode the images the model looks at as JPEG when that makes them smaller.",
        "jpeg quality vision attachments size compress pictures",
        Row,
    ),
    s(
        Key::PluginLoading,
        "load-plugins",
        &REQUESTS,
        "Load plugins",
        "When plugins like spreadsheets, charts and mail go to the model. Loading them only when needed keeps requests small.",
        "prefill prompt size slow first reply faster speed request tokens context on demand up front always cache caching tools load plugins",
        Wide,
    ),
    s(
        Key::ToolCalling,
        "tool-calling",
        &REQUESTS,
        "Tool calling",
        "How tools reach the model: as native tool calls, or described in the prompt for models without them.",
        "function calling native prompt tools format mode",
        Row,
    ),
    s(
        Key::WorkspaceSettings,
        "workspace-settings",
        &SCOPES,
        "This project",
        "Its defaults for its chats, and where its commands run (Docker, Nix, this machine).",
        "workspace docker container nix environment folder project",
        Row,
    ),
    // Plugins: My phone (a channel plugin's setup), then the list.
    s(
        Key::Phone,
        "my-phone",
        &PHONE,
        "My phone",
        "Where byob texts you: set up Telegram, pair your phone, send a test message.",
        "phone text sms message telegram notify notification channel pair bot mobile shoot me a text",
        Block,
    ),
    s(
        Key::PluginList,
        "plugin-list",
        &PLUGINS,
        "Plugins",
        "Tools, skills and servers byob can use; their switches and settings.",
        "plugins extensions tools mcp servers skills trust enable disable reload",
        Block,
    ),
    // Appearance: this device only. The page: what everyone sets.
    s(Key::Mode, "mode", &THEME, "Mode", "Light, dark, or follow the system.", "dark mode light mode night system appearance", Row),
    s(
        Key::ThemePair,
        "theme-pair",
        &THEME,
        "Theme",
        "Its colors. Import a theme, or copy this look to share it.",
        "scheme palette light theme dark theme import copy export catppuccin gruvbox nord solarized dracula tokyo rose pine",
        Row,
    ),
    s(Key::Accent, "accent", &THEME, "Accent", "Buttons, focus and what's selected.", "color colour highlight tint brand buttons", Row),
    s(Key::Font, "font", &THEME, "Font", "The typeface of the interface and the chat.", "typeface inter ubuntu", Row),
    s(
        Key::MessageLayout,
        "message-layout",
        &MESSAGES,
        "Layout",
        "One column, or a chat with your messages on the right.",
        "align alignment stacked side right left bubbles",
        Row,
    ),
    s(
        Key::ThinkingSize,
        "thinking-size",
        &MESSAGES,
        "Thinking size",
        "Measure a reply's thinking in tokens (about) or characters.",
        "tokens characters chars count length reasoning thought counter tokenizer",
        Row,
    ),
    s(
        Key::ShownPreset,
        "shown-preset",
        &MESSAGES,
        "Detail",
        "Everything, or details on hover and fewer labels.",
        "layout minimal clean clutter busy details hide show preset simple",
        Row,
    ),
    // Appearance's Advanced (on the page, folded).
    s(Key::Background, "background", &COLORS_ADV, "Background", "The color behind everything.", "background color colour bg canvas", Row),
    s(Key::Foreground, "foreground", &COLORS_ADV, "Text color", "The color of text.", "foreground text color colour fg ink", Row),
    s(
        Key::ChartColors,
        "chart-colors",
        &COLORS_ADV,
        "Chart colors",
        "The theme's colors, or a set people with color blindness can tell apart.",
        "colorblind colour color blind palette graphs plots accessibility charts",
        Row,
    ),
    s(Key::Radius, "radius", &STYLE, "Corner radius", "How round buttons, cards and messages are.", "rounded corners shape roundness", Row),
    s(Key::UserBubble, "user-bubble", &MSG_STYLE, "Your messages", "Filled, outlined or plain.", "bubble user style filled outlined minimal", Row),
    s(Key::ReplyBubble, "reply-bubble", &MSG_STYLE, "Replies", "Filled, outlined or plain.", "assistant bubble response answer style", Row),
    s(
        Key::BubblePadding,
        "bubble-padding",
        &MSG_STYLE,
        "Message padding",
        "Space between a message's edge and its text.",
        "padding inset margin space bubble indent",
        Row,
    ),
    s(Key::LineSpacing, "line-spacing", &MSG_STYLE, "Line spacing", "Space between the lines of messages.", "line height leading spacing density text", Row),
    s(
        Key::ShownList,
        "shown-list",
        &SHOWN,
        "Each part",
        "Show, hide or move each part.",
        "layout hide show hover order reorder move tokens time speed stats header model chip context meter wordmark shortcuts hints labels you byob thinking plugins toolbar",
        Block,
    ),
    s(Key::Controls, "controls", &SCENE, "Controls", "How buttons are drawn.", "buttons hud plate pill style widgets", Row),
    s(Key::Backdrop, "backdrop", &SCENE, "Backdrop", "A scene behind the panels.", "background shader scene wallpaper animated stars wgsl", Row),
    s(Key::Glass, "glass", &SCENE, "Glass", "How much the panels hide the backdrop.", "transparency opacity translucent see-through panels", Row),
    s(Key::Frost, "frost", &SCENE, "Frosted glass", "Blur the backdrop behind the panels.", "blur frosted glass acrylic mica", Row),
    s(Key::PanelGap, "panel-gap", &SCENE, "Space between panels", "Where the backdrop shows around docked panels.", "gap margin spacing panels", Row),
    s(Key::Arrangement, "arrangement", &SCENE, "Arrangement", "Where the window's parts are.", "layout free floating move panels place drag focus docked", Row),
    s(
        Key::ExportTheme,
        "export-theme",
        &THEME_FILES,
        "Save as a theme",
        "Keep this look under a name, as a file or in your themes.",
        "save export share json file",
        Row,
    ),
    s(Key::ImportTheme, "import-theme", &THEME_FILES, "Add a theme", "From a .json theme file.", "import load file json reload folder", Row),
    s(Key::ResetLook, "reset-look", &RESET_ADV, "Reset advanced", "Colors, message style, corners and charts go back to the theme's.", "defaults restore", Row),
    s(
        Key::ResetAppearance,
        "reset-appearance",
        &RESET_LOOK,
        "Reset to default",
        "Themes, accent, text, layout and colors back to the defaults. Imported themes stay.",
        "defaults restore factory everything reset all",
        Row,
    ),
    // Text & layout: this device only.
    s(Key::Zoom, "zoom", &SIZE, "Zoom", "Everything bigger or smaller: text, icons and spacing.", "scale magnify interface size bigger smaller ui", Row),
    s(Key::TextSize, "text-size", &SIZE, "Text size", "Text in the chat and the interface.", "font size bigger larger smaller", Row),
    s(Key::CodeSize, "code-size", &SIZE, "Code size", "Code blocks and inline code.", "monospace font size", Row),
    s(Key::CodeFont, "code-font", &FONTS, "Code font", "The typeface of code.", "monospace typeface hack jetbrains mono", Row),
    s(Key::Density, "density", &LAYOUT, "Density", "How much space around and between things.", "compact spacious comfortable spacing padding", Row),
    s(
        Key::ColumnWidth,
        "column-width",
        &LAYOUT,
        "Conversation width",
        "How wide the conversation gets in a wide window.",
        "column max width reading measure",
        Row,
    ),
    s(Key::ChatListWidth, "chat-list-width", &LAYOUT, "Chat list width", "You can also drag the list's edge.", "sidebar width", Row),
    s(Key::ArtifactPane, "artifact-pane", &LAYOUT, "Artifact pane", "How much of the window the artifact pane takes.", "side panel split width share", Row),
    s(
        Key::HighContrast,
        "high-contrast",
        &ACCESSIBILITY,
        "High contrast",
        "Brighter secondary text and borders.",
        "contrast visibility vision legibility",
        Row,
    ),
    s(Key::ReduceMotion, "reduce-motion", &ACCESSIBILITY, "Reduce motion", "No spinners, animations or smooth scrolling.", "animation motion vestibular", Row),
    s(
        Key::ResetText,
        "reset-text",
        &RESET_TEXT,
        "Reset text & layout",
        "Zoom, sizes, fonts, spacing and layout back to the defaults.",
        "defaults restore",
        Row,
    ),
    // Colors: every role of the current theme, this device only.
    s(
        Key::ColorRoles,
        "color-roles",
        &COLORS,
        "Color roles",
        "Every color of the current theme, each with a picker.",
        "color colour override hex palette custom roles background text border syntax code",
        Block,
    ),
    // System: the desktop app only.
    s(
        Key::KeepRunning,
        "keep-running",
        &BACKGROUND,
        "Keep running in the background",
        "Closing the window hides it; byob goes on in the tray, so routines still run.",
        "tray close quit hide minimize routines daemon system tray menu bar",
        Row,
    ),
    s(
        Key::StartAtLogin,
        "start-at-login",
        &BACKGROUND,
        "Start byob when you log in",
        "It starts hidden, in the tray.",
        "login startup boot autostart launch background",
        Row,
    ),
];

/// The setting for `key`.
pub fn get(key: Key) -> Option<&'static Setting> {
    SETTINGS.iter().find(|s| s.key == key)
}

/// A setting by its id.
pub fn by_id(id: &str) -> Option<&'static Setting> {
    SETTINGS.iter().find(|s| s.id == id)
}

/// The words of a query: lower case, split at spaces.
pub fn words(query: &str) -> Vec<String> {
    query.split_whitespace().map(str::to_ascii_lowercase).collect()
}

/// How well `s` matches every word (`None`: some word doesn't match): its name counts most,
/// then the description, then keywords, its section and its tab.
pub fn score(s: &Setting, words: &[String]) -> Option<u32> {
    if words.is_empty() {
        return None;
    }
    let name = s.name.to_ascii_lowercase();
    let desc = s.desc.to_ascii_lowercase();
    let rest = format!("{} {} {}", s.keywords, s.section.title.to_ascii_lowercase(), s.section.tab.label().to_ascii_lowercase());
    let mut total = 0;
    for w in words {
        total += if name.split(|c: char| !c.is_alphanumeric()).any(|p| p.starts_with(w.as_str())) {
            8
        } else if name.contains(w.as_str()) {
            6
        } else if desc.contains(w.as_str()) {
            3
        } else if rest.contains(w.as_str()) {
            2
        } else {
            return None;
        };
    }
    Some(total)
}

/// `text` contains every word (ASCII case ignored).
pub fn matches_all(text: &str, words: &[String]) -> bool {
    let lower = text.to_ascii_lowercase();
    !words.is_empty() && words.iter().all(|w| lower.contains(w.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_key_is_declared_once_with_a_unique_id_in_page_order() {
        for k in Key::ALL {
            assert_eq!(SETTINGS.iter().filter(|s| s.key == *k).count(), 1, "{k:?}");
        }
        let mut ids: Vec<&str> = SETTINGS.iter().map(|s| s.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), SETTINGS.len(), "ids are unique");
        // Settings run in section order, sections in tab order: a page draws them as listed.
        let at = |s: &Setting| SECTIONS.iter().position(|x| std::ptr::eq(*x, s.section));
        let order: Vec<usize> = SETTINGS.iter().map(|s| at(s).unwrap()).collect();
        assert!(order.windows(2).all(|w| w[0] <= w[1]), "{order:?}");
        let tabs: Vec<usize> = SECTIONS.iter().map(|s| Tab::ALL.iter().position(|t| *t == s.tab).unwrap()).collect();
        assert!(tabs.windows(2).all(|w| w[0] <= w[1]), "{tabs:?}");
        // Every section has a setting; every tab a section.
        for sec in SECTIONS {
            assert!(SETTINGS.iter().any(|s| std::ptr::eq(s.section, *sec)), "{}", sec.id);
        }
        for tab in Tab::ALL {
            assert!(SECTIONS.iter().any(|s| s.tab == tab), "{tab:?}");
        }
        // Ids don't clash with the tab names `--settings-section` also takes.
        for s in SETTINGS {
            assert!(Tab::ALL.iter().all(|t| t.id() != s.id), "{}", s.id);
        }
    }

    #[test]
    fn descriptions_are_one_readable_sentence_or_two() {
        for s in SETTINGS {
            assert!(!s.name.is_empty() && s.desc.len() <= 120, "{}: {} characters", s.id, s.desc.len());
            assert!(s.desc.ends_with('.'), "{}", s.id);
            assert_eq!(s.keywords, s.keywords.to_ascii_lowercase(), "{}", s.id);
        }
    }

    #[test]
    fn search_matches_names_descriptions_and_keywords_and_ranks_names_first() {
        let find = |q: &str| {
            let w = words(q);
            let mut hits: Vec<(&str, u32)> = SETTINGS.iter().filter_map(|s| score(s, &w).map(|n| (s.id, n))).collect();
            hits.sort_by_key(|h| std::cmp::Reverse(h.1));
            hits.into_iter().map(|h| h.0).collect::<Vec<_>>()
        };
        assert_eq!(find("accent").first(), Some(&"accent"), "by name");
        assert!(find("color blindness").contains(&"chart-colors"), "by description");
        assert!(find("dark mode").contains(&"mode"), "by keyword");
        assert!(find("SYSTEM PROMPT").contains(&"instructions"), "case ignored");
        assert!(find("sidebar").contains(&"chat-list-width"));
        // How people put a slow first reply.
        for q in ["prefill", "prompt size", "slow first reply", "load plugins", "plugins up front"] {
            assert_eq!(find(q).first(), Some(&"load-plugins"), "{q}: {:?}", find(q));
        }
        assert!(find("font").iter().take(2).all(|id| ["font", "code-font"].contains(id)), "{:?}", find("font"));
        assert!(find("xyzzy").is_empty());
        assert!(find("").is_empty());
    }
}
