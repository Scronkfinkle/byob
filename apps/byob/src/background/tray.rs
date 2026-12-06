//! The tray icon: Open byob · N waiting for you · Companions ▸ (each: Talk, Check in now,
//! Pause or Wake) · Run ▸ (each routine) · Pause routines · Quit byob, and an attention state
//! when a run or a companion waits for you.
//!
//! - Linux and the BSDs: a StatusNotifierItem (ksni) on its own thread. Without a host for
//!   those (i3bar, polybar, dwm, older XFCE) but with an X11 system tray, an XEmbed icon
//!   instead ([`super::xembed`]), whose menu byob draws. With neither (GNOME without the
//!   AppIndicator extension) it reports [`Event::TrayHost`]`(false)` and byob carries on.
//! - macOS and Windows: tray-icon on the main thread (made from `App::logic`, inside the
//!   event loop); its clicks come through its global handlers onto the [`Bus`].

use byob_protocol::companions::{CompanionStatus, words};

use super::{Bus, Event};

/// What the menu shows. The tray redraws it when this changes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Menu {
    /// Routines to start from Run ▸; none: no Run submenu.
    pub routines: Vec<Routine>,
    pub paused: bool,
    /// Something waits for you (a run or a companion asks for approval): the icon says so.
    pub attention: bool,
    /// Companions for Companions ▸; none: no submenu.
    pub companions: Vec<TrayCompanion>,
    /// The window's colors, for a menu byob draws itself (the X11 tray's; the other trays
    /// draw their own).
    #[cfg_attr(any(target_os = "macos", target_os = "windows"), allow(dead_code))]
    pub look: Look,
}

pub type Rgb = [u8; 3];

/// The menu's colors.
#[cfg_attr(any(target_os = "macos", target_os = "windows"), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Look {
    pub bg: Rgb,
    pub fg: Rgb,
    /// The item under the pointer.
    pub hover_bg: Rgb,
    pub hover_fg: Rgb,
    pub border: Rgb,
}

impl Default for Look {
    fn default() -> Self {
        Self { bg: [32, 33, 36], fg: [226, 228, 232], hover_bg: [62, 99, 221], hover_fg: [255, 255, 255], border: [70, 72, 78] }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Routine {
    pub id: String,
    pub label: String,
}

/// A companion in the menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayCompanion {
    pub id: String,
    pub name: String,
    pub status: CompanionStatus,
    /// Approvals it waits on, and questions it asked you that are open.
    pub waiting: u32,
    /// It asked you a question that's still open (it needs you too).
    pub asking: bool,
    /// What it works on now, if it works on an item of its own.
    pub doing: Option<String>,
}

impl TrayCompanion {
    /// What needs you: its approvals, and its open question as one.
    pub fn needs(&self) -> u32 {
        self.waiting.saturating_add(u32::from(self.asking))
    }

    /// Its submenu's label: its name, and how it's doing ("needs you", "working on …",
    /// "paused"; resting says nothing).
    pub fn label(&self) -> String {
        let how = match self.status {
            _ if self.needs() > 1 => format!("{} ({})", words::NEEDS_YOU.to_lowercase(), self.needs()),
            _ if self.needs() > 0 => words::NEEDS_YOU.to_lowercase(),
            CompanionStatus::Working => match &self.doing {
                Some(d) => format!("{} {}", words::WORKING_ON.to_lowercase(), short_words(d, 40)),
                None => words::WORKING.to_lowercase(),
            },
            CompanionStatus::Asleep => words::PAUSED.to_lowercase(),
            _ => return self.name.clone(),
        };
        format!("{} · {how}", self.name)
    }

    /// Whether it may check in now (not while paused).
    pub fn can_check_in(&self) -> bool {
        self.status != CompanionStatus::Asleep
    }

    /// Pause or Resume.
    pub fn toggle_label(&self) -> &'static str {
        if self.status == CompanionStatus::Asleep { "Resume" } else { "Pause" }
    }
}

/// `s` in at most `max` characters (an ellipsis when cut).
fn short_words(s: &str, max: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= max { s.to_owned() } else { format!("{}…", s.chars().take(max.saturating_sub(1)).collect::<String>().trim_end()) }
}

impl Menu {
    /// Approvals companions wait on and questions they asked, all together.
    pub fn waiting(&self) -> u32 {
        self.companions.iter().map(TrayCompanion::needs).fold(0, u32::saturating_add)
    }

    /// "N waiting for you", when something waits.
    pub fn waiting_label(&self) -> Option<String> {
        let n = self.waiting();
        (n > 0).then(|| format!("{n} waiting for you"))
    }
}

const OPEN: &str = "open";
const PAUSE: &str = "pause";
const QUIT: &str = "quit";
const RUN: &str = "run:";
const TALK: &str = "talk:";
const CHECK_IN: &str = "checkin:";
const AWAKE: &str = "awake:";
const WAITING: &str = "waiting";

/// The menu item ids of companion `id`: Talk, Check in now, Pause or Wake.
pub fn companion_ids(id: &str) -> [String; 3] {
    [format!("{TALK}{id}"), format!("{CHECK_IN}{id}"), format!("{AWAKE}{id}")]
}

/// The event a menu item's id stands for.
pub fn event_for(id: &str) -> Option<Event> {
    let rest = |prefix: &str| id.strip_prefix(prefix).filter(|r| !r.is_empty()).map(str::to_owned);
    match id {
        OPEN => Some(Event::Show),
        PAUSE => Some(Event::TogglePause),
        QUIT => Some(Event::Quit),
        WAITING => Some(Event::OpenWaiting),
        _ => rest(RUN)
            .map(Event::Run)
            .or_else(|| rest(TALK).map(Event::Talk))
            .or_else(|| rest(CHECK_IN).map(Event::CheckIn))
            .or_else(|| rest(AWAKE).map(Event::ToggleAwake)),
    }
}

/// The icon, 64×64 RGBA.
pub fn icon_rgba() -> Option<(u32, u32, Vec<u8>)> {
    let decoder = png::Decoder::new(std::io::Cursor::new(&include_bytes!("../../assets/tray-icon.png")[..]));
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    if info.color_type != png::ColorType::Rgba || info.bit_depth != png::BitDepth::Eight {
        return None;
    }
    buf.truncate(info.buffer_size());
    Some((info.width, info.height, buf))
}

pub struct Tray {
    imp: imp::Tray,
    menu: Menu,
}

impl Tray {
    /// Put the icon up. On Linux this returns at once; whether a tray host took it arrives
    /// as [`Event::TrayHost`].
    pub fn start(bus: &Bus, menu: Menu) -> Result<Self, String> {
        Ok(Self { imp: imp::Tray::start(bus, &menu)?, menu })
    }

    pub fn set_menu(&mut self, menu: Menu) {
        if menu != self.menu {
            self.imp.set_menu(&menu);
            self.menu = menu;
        }
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
mod imp {
    use std::sync::{Arc, Mutex, PoisonError};

    use ksni::blocking::TrayMethods;

    use super::{Menu, OPEN, PAUSE, QUIT, RUN, WAITING, companion_ids, event_for, icon_rgba};
    use crate::background::{Bus, Event};

    struct Sni {
        bus: Bus,
        menu: Menu,
        icon: Vec<ksni::Icon>,
    }

    impl Sni {
        fn item(&self, id: &str, label: &str) -> ksni::MenuItem<Self> {
            let id = id.to_owned();
            ksni::menu::StandardItem {
                label: label.to_owned(),
                activate: Box::new(move |this: &mut Self| {
                    if let Some(e) = event_for(&id) {
                        this.bus.send(e);
                    }
                }),
                ..Default::default()
            }
            .into()
        }
    }

    impl ksni::Tray for Sni {
        fn id(&self) -> String {
            "byob".into()
        }
        fn title(&self) -> String {
            "byob".into()
        }
        fn icon_pixmap(&self) -> Vec<ksni::Icon> {
            self.icon.clone()
        }
        fn attention_icon_pixmap(&self) -> Vec<ksni::Icon> {
            self.icon.clone()
        }
        fn status(&self) -> ksni::Status {
            if self.menu.attention { ksni::Status::NeedsAttention } else { ksni::Status::Active }
        }
        fn tool_tip(&self) -> ksni::ToolTip {
            let description = if self.menu.attention { "Something is waiting for you" } else { "Running in the background" };
            ksni::ToolTip { title: "byob".into(), description: description.into(), ..Default::default() }
        }
        fn activate(&mut self, _x: i32, _y: i32) {
            self.bus.send(Event::Show);
        }
        fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
            let mut items = vec![self.item(OPEN, "Open byob")];
            if let Some(label) = self.menu.waiting_label() {
                items.push(self.item(WAITING, &label));
            }
            if !self.menu.companions.is_empty() {
                let submenu = self
                    .menu
                    .companions
                    .iter()
                    .map(|c| {
                        let [talk, check_in, awake] = companion_ids(&c.id);
                        let mut submenu = vec![self.item(&talk, "Talk")];
                        if c.can_check_in() {
                            submenu.push(self.item(&check_in, "Check in now"));
                        }
                        submenu.push(self.item(&awake, c.toggle_label()));
                        ksni::menu::SubMenu { label: c.label(), submenu, ..Default::default() }.into()
                    })
                    .collect();
                items.push(ksni::menu::SubMenu { label: byob_types::companion::words::TITLE_MANY.into(), submenu, ..Default::default() }.into());
            }
            if !self.menu.routines.is_empty() {
                let submenu = self.menu.routines.iter().map(|r| self.item(&format!("{RUN}{}", r.id), &r.label)).collect();
                items.push(ksni::menu::SubMenu { label: "Run".into(), submenu, ..Default::default() }.into());
            }
            items.push(
                ksni::menu::CheckmarkItem {
                    label: "Pause routines".into(),
                    checked: self.menu.paused,
                    activate: Box::new(|this: &mut Self| {
                        if let Some(e) = event_for(PAUSE) {
                            this.bus.send(e);
                        }
                    }),
                    ..Default::default()
                }
                .into(),
            );
            items.push(ksni::MenuItem::Separator);
            items.push(self.item(QUIT, "Quit byob"));
            items
        }
        fn watcher_online(&self) {
            self.bus.send(Event::TrayHost(true));
        }
        fn watcher_offline(&self, reason: ksni::OfflineReason) -> bool {
            log::info!("the tray host went away ({reason:?})");
            self.bus.send(Event::TrayHost(false));
            // Keep the item: it comes back when a host does.
            true
        }
    }

    #[derive(Default)]
    struct Shared {
        handle: Option<ksni::blocking::Handle<Sni>>,
        /// The XEmbed icon, where no StatusNotifierItem host is.
        x: Option<crate::background::xembed::XTray>,
        menu: Menu,
        dropped: bool,
    }

    pub struct Tray {
        shared: Arc<Mutex<Shared>>,
    }

    /// ARGB32, big-endian, as the spec wants.
    fn argb(rgba: &[u8]) -> Vec<u8> {
        rgba.as_chunks::<4>().0.iter().flat_map(|&[r, g, b, a]| [a, r, g, b]).collect()
    }

    impl Tray {
        pub fn start(bus: &Bus, menu: &Menu) -> Result<Self, String> {
            let shared = Arc::new(Mutex::new(Shared { menu: menu.clone(), ..Default::default() }));
            let icon = icon_rgba()
                .and_then(|(w, h, px)| Some(ksni::Icon { width: i32::try_from(w).ok()?, height: i32::try_from(h).ok()?, data: argb(&px) }))
                .into_iter()
                .collect();
            let sni = Sni { bus: bus.clone(), menu: menu.clone(), icon };
            let (bus, slot) = (bus.clone(), shared.clone());
            // Registering waits on D-Bus: not on the window's thread.
            std::thread::Builder::new()
                .name("byob-tray".into())
                .spawn(move || {
                    let spawned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| sni.spawn()));
                    match spawned {
                        Ok(Ok(handle)) => {
                            let mut s = slot.lock().unwrap_or_else(PoisonError::into_inner);
                            if s.dropped {
                                drop(handle.shutdown());
                                return;
                            }
                            let menu = s.menu.clone();
                            handle.update(|t| t.menu = menu);
                            s.handle = Some(handle);
                            drop(s);
                            log::info!("tray icon up");
                            bus.send(Event::TrayHost(true));
                        }
                        Ok(Err(e)) => {
                            log::info!("no StatusNotifierItem host ({e}); trying an X11 system tray");
                            xembed(&bus, &slot);
                        }
                        Err(_) => {
                            log::warn!("the StatusNotifierItem panicked; trying an X11 system tray");
                            xembed(&bus, &slot);
                        }
                    }
                })
                .map_err(|e| format!("couldn't start the tray: {e}"))?;
            Ok(Self { shared })
        }

        pub fn set_menu(&mut self, menu: &Menu) {
            let mut s = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
            s.menu = menu.clone();
            if let Some(x) = &s.x {
                x.set_menu(menu);
            }
            if let Some(h) = &s.handle {
                let menu = menu.clone();
                h.update(|t| t.menu = menu);
            }
        }
    }

    impl Drop for Tray {
        fn drop(&mut self) {
            let mut s = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
            s.dropped = true;
            s.x = None;
            if let Some(h) = s.handle.take() {
                drop(h.shutdown());
            }
        }
    }

    /// The XEmbed icon instead (it says [`Event::TrayHost`] itself as trays come and go).
    fn xembed(bus: &Bus, slot: &Mutex<Shared>) {
        if std::env::var_os("DISPLAY").is_none() {
            log::info!("no tray icon: no StatusNotifierItem host and no X display");
            bus.send(Event::TrayHost(false));
            return;
        }
        let menu = slot.lock().unwrap_or_else(PoisonError::into_inner).menu.clone();
        match crate::background::xembed::XTray::start(bus.clone(), &menu) {
            Ok(x) => {
                let mut s = slot.lock().unwrap_or_else(PoisonError::into_inner);
                if !s.dropped {
                    // The menu may have changed while it started.
                    if s.menu != menu {
                        x.set_menu(&s.menu);
                    }
                    s.x = Some(x);
                }
            }
            Err(e) => {
                log::info!("no tray icon: {e}");
                bus.send(Event::TrayHost(false));
            }
        }
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn pixels_become_argb() {
            assert_eq!(super::argb(&[1, 2, 3, 4, 5, 6, 7, 8]), [4, 1, 2, 3, 8, 5, 6, 7]);
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
mod imp {
    use tray_icon::menu::{CheckMenuItem, IsMenuItem, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
    use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

    use super::{Menu, OPEN, PAUSE, QUIT, RUN, WAITING, companion_ids, event_for, icon_rgba};
    use crate::background::{Bus, Event};

    pub struct Tray {
        icon: TrayIcon,
    }

    fn log_err<E: std::fmt::Display>(r: Result<(), E>) {
        if let Err(e) = r {
            log::warn!("tray menu: {e}");
        }
    }

    fn build(menu: &Menu) -> tray_icon::menu::Menu {
        let m = tray_icon::menu::Menu::new();
        log_err(m.append(&MenuItem::with_id(OPEN, "Open byob", true, None)));
        if let Some(label) = menu.waiting_label() {
            log_err(m.append(&MenuItem::with_id(WAITING, label, true, None)));
        }
        if !menu.companions.is_empty() {
            let all = Submenu::new(byob_types::companion::words::TITLE_MANY, true);
            for c in &menu.companions {
                let [talk, check_in, awake] = companion_ids(&c.id);
                let sub = Submenu::new(c.label(), true);
                log_err(sub.append(&MenuItem::with_id(talk, "Talk", true, None)));
                if c.can_check_in() {
                    log_err(sub.append(&MenuItem::with_id(check_in, "Check in now", true, None)));
                }
                log_err(sub.append(&MenuItem::with_id(awake, c.toggle_label(), true, None)));
                log_err(all.append(&sub));
            }
            log_err(m.append(&all));
        }
        if !menu.routines.is_empty() {
            let items: Vec<MenuItem> = menu.routines.iter().map(|r| MenuItem::with_id(format!("{RUN}{}", r.id), &r.label, true, None)).collect();
            let refs: Vec<&dyn IsMenuItem> = items.iter().map(|i| i as &dyn IsMenuItem).collect();
            let sub = Submenu::new("Run", true);
            log_err(sub.append_items(&refs));
            log_err(m.append(&sub));
        }
        log_err(m.append(&CheckMenuItem::with_id(PAUSE, "Pause routines", true, menu.paused, None)));
        log_err(m.append(&PredefinedMenuItem::separator()));
        log_err(m.append(&MenuItem::with_id(QUIT, "Quit byob", true, None)));
        m
    }

    fn tooltip(menu: &Menu) -> &'static str {
        if menu.attention { "byob: something is waiting for you" } else { "byob is running in the background" }
    }

    impl Tray {
        pub fn start(bus: &Bus, menu: &Menu) -> Result<Self, String> {
            // The handlers are global and set once; every tray of this process uses the same bus.
            let b = bus.clone();
            MenuEvent::set_event_handler(Some(move |e: MenuEvent| {
                if let Some(ev) = event_for(&e.id.0) {
                    b.send(ev);
                }
            }));
            let b = bus.clone();
            TrayIconEvent::set_event_handler(Some(move |e: TrayIconEvent| match e {
                TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } | TrayIconEvent::DoubleClick { .. } => {
                    b.send(Event::Show)
                }
                _ => {}
            }));
            let mut builder = TrayIconBuilder::new().with_menu(Box::new(build(menu))).with_tooltip(tooltip(menu));
            if let Some(icon) = icon_rgba().and_then(|(w, h, px)| tray_icon::Icon::from_rgba(px, w, h).ok()) {
                builder = builder.with_icon(icon);
            }
            // Windows: a left click opens byob, the menu is on the right button.
            #[cfg(target_os = "windows")]
            let builder = builder.with_menu_on_left_click(false);
            let icon = builder.build().map_err(|e| format!("couldn't make the tray icon: {e}"))?;
            bus.send(Event::TrayHost(true));
            Ok(Self { icon })
        }

        pub fn set_menu(&mut self, menu: &Menu) {
            self.icon.set_menu(Some(Box::new(build(menu))));
            log_err(self.icon.set_tooltip(Some(tooltip(menu))));
        }
    }
}

#[cfg(not(any(unix, windows)))]
mod imp {
    use super::Menu;
    use crate::background::Bus;

    pub struct Tray;

    impl Tray {
        pub fn start(_bus: &Bus, _menu: &Menu) -> Result<Self, String> {
            Err("no tray on this system".into())
        }
        pub fn set_menu(&mut self, _menu: &Menu) {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_ids_stand_for_events() {
        assert_eq!(event_for(OPEN), Some(Event::Show));
        assert_eq!(event_for(PAUSE), Some(Event::TogglePause));
        assert_eq!(event_for(QUIT), Some(Event::Quit));
        assert_eq!(event_for("run:morning-news"), Some(Event::Run("morning-news".into())));
        assert_eq!(event_for("run:"), None);
        assert_eq!(event_for("nope"), None);
        let [talk, check_in, awake] = companion_ids("wren");
        assert_eq!(event_for(&talk), Some(Event::Talk("wren".into())));
        assert_eq!(event_for(&check_in), Some(Event::CheckIn("wren".into())));
        assert_eq!(event_for(&awake), Some(Event::ToggleAwake("wren".into())));
        assert_eq!(event_for(WAITING), Some(Event::OpenWaiting));
        assert_eq!(event_for("talk:"), None);
    }

    /// The menu lists companions (paused ones say so, and offer Wake) and how many approvals
    /// wait, all together.
    #[test]
    fn the_menu_lists_companions_and_the_waiting_count() {
        let c = |id: &str, status, waiting| TrayCompanion { id: id.into(), name: id.to_uppercase(), status, waiting, asking: false, doing: None };
        let mut working = c("ada", CompanionStatus::Working, 0);
        working.doing = Some("Compare two shed kits that fit the slab by the fence".into());
        let menu = Menu {
            companions: vec![c("wren", CompanionStatus::Waiting, 2), c("robin", CompanionStatus::Asleep, 0), c("finch", CompanionStatus::Idle, 1), working],
            ..Menu::default()
        };
        assert_eq!(menu.waiting(), 3);
        assert_eq!(menu.waiting_label().as_deref(), Some("3 waiting for you"));
        assert_eq!(menu.companions[0].label(), "WREN · needs you (2)");
        assert_eq!((menu.companions[1].label().as_str(), menu.companions[1].toggle_label()), ("ROBIN · paused", "Resume"));
        assert_eq!((menu.companions[2].toggle_label()), "Pause");
        assert_eq!(menu.companions[3].label(), "ADA · working on Compare two shed kits that fit the slab…", "what it works on, short");
        assert_eq!(Menu::default().waiting_label(), None, "nothing waits: no item");
    }

    #[test]
    fn the_icon_is_there() {
        let (w, h, px) = icon_rgba().unwrap();
        assert_eq!((w, h, px.len()), (64, 64, 64 * 64 * 4));
    }
}
