//! Settings, Phone: connects phones, lists them, and keeps this computer reachable while its user is away.
use super::*;
use super::settings::model::content_key;
use crate::phone::setup::{self, Asking, Device, Problem, Status};
use crate::reachable::{self, Check};
use buadive_core::{DEVICE, PhoneMode};
use buadive_cursor::apps::AppCatalog;
use rune::Pixels;
use rune_kit::{Select, SelectAppearance, SelectState, State};
use std::cell::RefCell;
use std::time::Instant;

static ICON_PHONE: Icon = Icon {
    name: "buadive-phone",
    view: 24.0,
    body: r#"<rect x="7" y="3" width="10" height="18" rx="2.5" stroke="currentColor" stroke-width="1.75" fill="none"/><path d="M11 18h2" stroke="currentColor" stroke-width="1.75" stroke-linecap="round"/>"#,
};
static ICON_WARN: Icon = Icon {
    name: "buadive-warn",
    view: 24.0,
    body: r#"<path d="M12 4l9 15.5H3zM12 10v4M12 16.8v.1" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};
static ICON_CHECK: Icon = Icon {
    name: "buadive-check",
    view: 24.0,
    body: r#"<path d="M5 12.5l4.5 4.5L19 7.5" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};

const CODE_SIZE: f32 = 236.0;
/// Below this window width the cards no longer fit beside each other.
const WIDE: f32 = 1000.0;
const CHECK_EVERY: Duration = Duration::from_secs(15);
/// Whether the window is on this tab. The heartbeat reads it from another thread.
static SHOWN: AtomicBool = AtomicBool::new(false);

fn amber() -> Color { Color::srgb(0xFBBF24) }

pub(super) struct PhoneTab {
    pub(super) status: Status,
    pub(super) checks: Vec<Check>,
    /// Each phone gets Control from a switch here, because there is no Screen Sharing to sign in to.
    control_switches: bool,
    /// Kept here while the daily wake is off, when the settings have no time.
    wake_time: String,
    wake_picker: SelectState,
    /// The administrator password dialog is open.
    waking: bool,
    /// The same dialog, for the closed lid, or on a PC for its lock screen.
    allowing: bool,
    /// Phones can use the PC while it is locked.
    lock_screen: bool,
    error: Option<String>,
    code: RefCell<Option<(String, u32, Pixels)>>,
}

impl Default for PhoneTab {
    fn default() -> Self {
        Self {
            status: Status::default(),
            checks: Vec::new(),
            control_switches: cfg!(windows),
            wake_time: "08:00".into(),
            wake_picker: SelectState::default(),
            waking: false,
            allowing: false,
            lock_screen: false,
            error: None,
            code: RefCell::default(),
        }
    }
}

pub(super) fn note_shown(s: &CompanionState) {
    let shown = s.setup_page.is_none() && !s.menu_open && s.tab == ActiveTab::Models && s.settings_page == PAGE_PHONE;
    SHOWN.store(shown, Ordering::Relaxed);
}

/// Follows the phone server and the reachability checks from the window's heartbeat.
pub(super) struct Watch {
    handle: AppHandle<CompanionState>,
    deps: Arc<AppDeps>,
    follow: Follow,
    checks_stale: bool,
    checked: Option<Instant>,
    checking: Arc<AtomicBool>,
}

#[derive(Default)]
struct Follow {
    last: Status,
    told: Option<Instant>,
    code_until: Option<Instant>,
}

impl Follow {
    /// The new status, and whether a phone started asking. Reading keeps codes alive, so a hidden tab
    /// only reads until the code it last showed has run out, or when a phone asks without one. The window
    /// clears parts of what it shows by itself, so an open tab hears an unchanged status again every second.
    fn read(&mut self, shown: bool, asking: bool, now: Instant, status: impl FnOnce() -> Status) -> Option<(Status, bool)> {
        if !shown && !asking && self.last.asking.is_none() && self.code_until.is_none_or(|until| now >= until) {
            return None;
        }
        let mut status = status();
        if let Some(code) = &mut status.code {
            if shown { self.code_until = Some(now + code.left); }
            code.left = Duration::from_secs(code.left.as_secs());
        }
        let stale = shown && self.told.is_none_or(|at| now.duration_since(at) >= Duration::from_secs(1));
        if status == self.last && !stale { return None; }
        let id = |status: &Status| status.asking.as_ref().map(|asking| asking.id.clone());
        let asks = id(&status).is_some_and(|new| id(&self.last) != Some(new));
        self.last = status.clone();
        self.told = Some(now);
        Some((status, asks))
    }
}

impl Watch {
    pub(super) fn new(handle: AppHandle<CompanionState>, deps: Arc<AppDeps>) -> Self {
        Self { handle, deps, follow: Follow::default(), checks_stale: true, checked: None, checking: Arc::default() }
    }

    pub(super) fn tick(&mut self, config: &AppConfig, changed: bool) {
        let shown = SHOWN.load(Ordering::Relaxed) && self.handle.is_visible() && self.handle.is_minimized() != Some(true);
        if let Some((status, asks)) = self.follow.read(shown, setup::asking(), Instant::now(), setup::status) {
            if asks { self.handle.open(); }
            self.handle.update(move |s, tx| {
                s.show_phone_status(status, asks);
                if asks { tx.scroll_to_y(content_key(PAGE_PHONE), 0.0); }
            });
        }
        self.checks_stale |= changed || !shown || self.checked.is_none_or(|at| at.elapsed() >= CHECK_EVERY);
        if shown && config.phone_page && self.checks_stale && !self.checking.swap(true, Ordering::Relaxed) {
            self.checks_stale = false;
            self.checked = Some(Instant::now());
            let (handle, checking, config) = (self.handle.clone(), Arc::clone(&self.checking), config.clone());
            self.deps.runtime.spawn_blocking(move || {
                let (checks, lock_screen) = (reachable::checks(&config), lock_screen_helper());
                handle.update(move |s, _| {
                    s.phone.checks = checks;
                    if !s.phone.allowing { s.phone.lock_screen = lock_screen; }
                });
                checking.store(false, Ordering::Relaxed);
            });
        }
    }
}

impl CompanionState {
    fn show_phone_status(&mut self, status: Status, asks: bool) {
        self.phone.status = status;
        if asks {
            self.setup_page = None;
            self.menu_open = false;
            self.tab = ActiveTab::Models;
            self.settings_page = PAGE_PHONE;
        }
    }

    fn off_thread<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
        done: impl FnOnce(&mut CompanionState, T) + Send + 'static,
    ) {
        let (Some(deps), Some(handle)) = (&self.deps, self.app_handle.clone()) else { return };
        deps.runtime.spawn_blocking(move || {
            let result = work();
            handle.update(move |s, _| done(s, result));
        });
    }

    fn open_link(&mut self, link: &'static str) {
        self.phone.error = None;
        self.off_thread(move || AppCatalog::open_url(link), |s, result| {
            s.phone.error = result.err().map(|e| format!("Couldn't open it. {e:#}"));
        });
    }

    fn open_tailscale(&mut self) {
        self.phone.error = None;
        self.off_thread(start_tailscale, |s, started| {
            if !started {
                s.phone.error = Some("Couldn't open Tailscale. Open it yourself and sign in.".into());
            }
        });
    }

    fn toggle_phone_page(&mut self) {
        self.cfg_snapshot.phone_page = !self.cfg_snapshot.phone_page;
        self.cfg_snapshot.phone_tip_seen = true;
        self.phone_config_changed();
    }

    fn use_tailscale(&mut self) {
        self.cfg_snapshot.phone_mode = PhoneMode::Tailscale;
        self.cfg_snapshot.phone_wifi_network = None;
        self.phone_config_changed();
    }

    fn use_wifi(&mut self) {
        self.cfg_snapshot.phone_mode = PhoneMode::Wifi;
        self.phone_config_changed();
    }

    /// The code and any problem belong to the way phones connected until now.
    fn phone_config_changed(&mut self) {
        self.phone.error = None;
        self.phone.checks.clear();
        self.phone.status.code = None;
        self.phone.status.problem = None;
        self.commit_config(true);
    }

    fn allow_this_network(&mut self) {
        self.off_thread(setup::current_network, |s, network| s.agree_to_wifi(network));
    }

    fn agree_to_wifi(&mut self, network: Option<String>) {
        // The user may have picked Tailscale while the network was looked up.
        if self.cfg_snapshot.phone_mode != PhoneMode::Wifi { return; }
        match network {
            Some(_) => {
                self.cfg_snapshot.phone_wifi_network = network;
                self.phone_config_changed();
            }
            None => self.phone.error = Some(format!("This {DEVICE} isn't on a network. Connect it to Wi-Fi first.")),
        }
    }

    fn answer_phone(&mut self, allow: bool) {
        if let Some(asking) = self.phone.status.asking.take() {
            if self.deps.is_some() { setup::answer(&asking.id, allow); }
        }
    }

    fn remove_phone(&mut self, id: &str) {
        self.phone.status.devices.retain(|device| device.id != id);
        if self.deps.is_some() { setup::remove(id); }
    }

    fn toggle_phone_control(&mut self, id: &str) {
        let busy = self.deps.as_ref().map_or(self.live_status.running, |deps| deps.harness.live_status.read().running);
        let Some(device) = self.phone.status.devices.iter_mut().find(|device| device.id == id) else { return };
        // Any phone may give Dive a task and open this window, so the task itself could be using the switch.
        if busy && !device.control {
            self.phone.error = Some("Dive is working on a task. Stop it, then turn on Control.".into());
            return;
        }
        self.phone.error = None;
        device.control = !device.control;
        if self.deps.is_some() { setup::set_control(id, device.control); }
    }

    fn toggle_open_at_login(&mut self) {
        let next = !self.cfg_snapshot.launch_at_startup;
        self.off_thread(move || crate::startup::set_launch_at_startup(next), move |s, result| match result {
            Ok(()) => {
                s.phone.error = None;
                s.cfg_snapshot.launch_at_startup = next;
                s.commit_config(true);
            }
            Err(e) => s.phone.error = Some(format!("Couldn't change opening at login. {e:#}")),
        });
    }

    fn toggle_stay_unlocked(&mut self) {
        if self.phone.allowing { return; }
        self.phone.error = None;
        if self.cfg_snapshot.stay_unlocked {
            self.cfg_snapshot.stay_unlocked = false;
            self.commit_config(true);
            return;
        }
        self.phone.allowing = self.deps.is_some();
        self.off_thread(reachable::allow_closed_lid, |s, result| s.stay_unlocked_allowed(result));
    }

    fn stay_unlocked_allowed(&mut self, result: anyhow::Result<()>) {
        self.phone.allowing = false;
        match result {
            Ok(()) => {
                self.cfg_snapshot.stay_unlocked = true;
                self.commit_config(true);
            }
            Err(e) => self.phone.error = Some(format!("Couldn't turn on staying unlocked. {e:#}")),
        }
    }

    fn toggle_lock_screen(&mut self) {
        if self.phone.allowing { return; }
        let on = !self.phone.lock_screen;
        self.phone.error = None;
        self.phone.allowing = self.deps.is_some();
        self.off_thread(move || change_lock_screen_helper(on), move |s, result| {
            s.phone.allowing = false;
            match result {
                Ok(()) => s.phone.lock_screen = on,
                Err(e) => s.phone.error = Some(format!("Couldn't change control of the locked PC. {e:#}")),
            }
        });
    }

    fn wake_time(&self) -> &str {
        self.cfg_snapshot.daily_wake.as_deref().unwrap_or(&self.phone.wake_time)
    }

    fn set_wake(&mut self, time: Option<String>) {
        if self.phone.waking { return; }
        self.phone.waking = self.deps.is_some();
        self.phone.error = None;
        let wanted = time.clone();
        self.off_thread(move || reachable::set_daily_wake(wanted.as_deref()), move |s, result| {
            s.phone.waking = false;
            match result {
                Ok(()) => {
                    s.phone.wake_time = s.wake_time().to_owned();
                    s.cfg_snapshot.daily_wake = time;
                    s.commit_config(true);
                }
                Err(e) => s.phone.error = Some(format!("The wake time didn't change. {e:#}")),
            }
        });
    }

    fn pick_wake_time(&mut self, time: &str) {
        if self.cfg_snapshot.daily_wake.is_some() {
            self.set_wake(Some(time.to_owned()));
        } else {
            self.phone.wake_time = time.to_owned();
        }
    }

    fn close_phone_tip(&mut self, set_up: bool) {
        self.cfg_snapshot.phone_tip_seen = true;
        self.commit_config(true);
        if set_up {
            self.tab = ActiveTab::Models;
            self.settings_page = PAGE_PHONE;
        }
    }
}

fn lock_screen_helper() -> bool {
    #[cfg(windows)]
    return crate::phone::lockscreen::installed();
    #[cfg(not(windows))]
    return false;
}

fn change_lock_screen_helper(_on: bool) -> anyhow::Result<()> {
    #[cfg(windows)]
    return crate::phone::lockscreen::change(_on);
    #[cfg(not(windows))]
    anyhow::bail!("This works on a PC only.")
}

fn start_tailscale() -> bool {
    #[cfg(target_os = "macos")]
    return std::process::Command::new("/usr/bin/open").args(["-a", "Tailscale"]).status().is_ok_and(|status| status.success());
    // It keeps running, so nobody waits for it.
    #[cfg(windows)]
    return crate::phone::tailscale_program()
        .is_some_and(|program| std::process::Command::new(program.with_file_name("tailscale-ipn.exe")).spawn().is_ok());
    #[cfg(target_os = "linux")]
    return false;
}

fn note(line: impl Into<String>) -> El {
    text(line.into()).font(inter_style(12.0, 400.0).lh(17.0)).color(text_muted()).wrap()
}

fn strong(line: impl Into<String>) -> El {
    text(line.into()).font(inter_style(13.0, 600.0).lh(18.0)).color(text_primary()).wrap()
}

fn button(label: &str, key: &'static str, main: bool, k: &Kit, press: impl Fn(&mut CompanionState) + 'static) -> El {
    Button::new(label)
        .variant(if main { ButtonVariant::Contrast } else { ButtonVariant::Neutral })
        .control_size(ControlSize::Large)
        .on_press(press)
        .build(k)
        .key(key)
}

/// Offered once on the Timeline.
pub(super) fn tip(s: &CompanionState, k: &Kit) -> Option<El> {
    if cfg!(target_os = "linux") || s.cfg_snapshot.phone_tip_seen || s.cfg_snapshot.phone_page {
        return None;
    }
    Some(row().w_full().px(24.0).pt(16.0).child(
        row().key("phone-tip").w_full().px(16.0).py(14.0).gap(14.0).items_center().radius(12.0)
            .fill(bg_elevated()).border(1.0, border_subtle())
            .child(logo(40.0))
            .child(col().grow(1.0).shrink().min_w(0.0).gap(2.0)
                .child(strong("Use Dive from your phone"))
                .child(note(format!("Talk to Dive and control this {DEVICE} when you're away from it."))))
            .child(button("Set up", "phone-tip-setup", true, k, |s| s.close_phone_tip(true)))
            .child(button("Not now", "phone-tip-later", false, k, |s| s.close_phone_tip(false))),
    ))
}

pub(super) fn pane(s: &CompanionState, k: &Kit, cx: &Cx<CompanionState>) -> El {
    let wide = cx.window_size().0 >= WIDE;
    let group = || if wide { row() } else { col() }.w_full().gap(16.0);
    let part = |el: El| if wide { el.grow(1.0).shrink().flex_basis(0.0).min_w(0.0) } else { el.w_full() };
    let mut overlays = Vec::new();
    let side = col().center().child(code_side(s, k, cx.env().scale));
    let side = if wide { side.w(CODE_SIZE).min_h(CODE_SIZE + 46.0) } else { side.w_full() };
    // In a narrow window a question below the steps could be out of sight.
    let parts = if !wide && asked(s) { [side, connect(s, k)] } else { [part(connect(s, k)), side] };
    let setup = group().px(16.0).py(16.0).gap(if wide { 28.0 } else { 20.0 }).radius(10.0)
        .fill(bg_surface()).border(1.0, border_subtle())
        .children(parts);
    col().w_full().gap(16.0)
        .child(setup)
        .children(s.phone.error.as_ref().map(|error| warning(error)))
        .child(group()
            .child(part(phones(s, k)))
            .child(part(away(s, k, &mut overlays))))
        .children(overlays)
}

fn asked(s: &CompanionState) -> bool {
    s.cfg_snapshot.phone_page && s.phone.status.asking.is_some()
}

fn agreed(s: &CompanionState) -> bool {
    s.cfg_snapshot.phone_mode == PhoneMode::Tailscale || s.cfg_snapshot.phone_wifi_network.is_some()
}

fn connect(s: &CompanionState, k: &Kit) -> El {
    let wifi = s.cfg_snapshot.phone_mode == PhoneMode::Wifi;
    let side = col().gap(16.0).child(toggle_row(
        "Use Dive from your phone",
        &format!("Talk to Dive and control this {DEVICE} from iPhone or Android."),
        s.cfg_snapshot.phone_page,
        "sw-phone-page",
        |s: &mut CompanionState| s.toggle_phone_page(),
        k,
    ));
    if !s.cfg_snapshot.phone_page {
        return side.child(note("Phones you allowed can't connect while this is off."));
    }
    let side = side.child(
        SegmentedControl::new(&["Anywhere, with Tailscale", "Same Wi-Fi only"], Some(usize::from(wifi)))
            .key("seg-phone-mode")
            .label("Where you will use it")
            .fit()
            .on_pick(|s: &mut CompanionState, at, _| if at == 0 { s.use_tailscale() } else { s.use_wifi() })
            .build(k),
    );
    if !agreed(s) {
        return side.child(risk(k));
    }
    if let Some(problem) = &s.phone.status.problem {
        return side.child(blocked(problem, wifi, k));
    }
    let steps: &[(&str, &str)] = if wifi {
        &[
            (&format!("Connect your phone to the same Wi-Fi as this {DEVICE}"), ""),
            ("Scan the code with your phone's camera", ""),
            ("Accept the security warning", &format!("It appears because this {DEVICE} made its own certificate.")),
            ("Click Allow here when your phone shows up", ""),
        ]
    } else {
        &[
            ("Install Tailscale on your phone", &format!("Sign in with the same account as this {DEVICE}.")),
            ("Scan the code with your phone's camera", ""),
            ("Click Allow here when your phone shows up", ""),
        ]
    };
    side.child(col().w_full().gap(10.0).children(steps.iter().enumerate().map(|(at, (step, detail))| {
        row().w_full().gap(10.0)
            .child(row().size(22.0, 22.0).radius(11.0).fill(bg_hover()).center()
                .child(text((at + 1).to_string()).font(inter_style(11.5, 600.0).lh(14.0)).color(text_primary())))
            .child(col().grow(1.0).shrink().min_w(0.0).pt(2.0).gap(1.0)
                .child(text(*step).font(inter_style(13.0, 450.0).lh(18.0)).color(text_primary()).wrap())
                .children((!detail.is_empty()).then(|| note(*detail))))
    })))
    .children(wifi.then(|| note(if cfg!(windows) { "Page not loading? Windows Firewall or a work firewall may block it." }
        else { "Page not loading? A work firewall may block it." })))
}

/// Shown until the user accepts what same Wi-Fi means, for the network this computer is on now.
fn risk(k: &Kit) -> El {
    let ink = Color::srgb(0xFDE68A);
    let points = [
        "Everyone on this Wi-Fi can reach Dive's connection page. They still can't get in unless you click Allow.",
        &format!("Your phone will show a security warning, because this {DEVICE} makes its own certificate."),
        "Use it only on Wi-Fi you trust, never in a cafe, hotel or shared office.",
    ];
    col().w_full().px(14.0).py(14.0).gap(10.0).radius(10.0).fill(Color::srgb(0x241B08)).border(1.0, Color::srgb(0x6B4A0E))
        .child(row().gap(8.0).items_center()
            .child(icon(&ICON_WARN, 17.0).color(amber()))
            .child(strong("Less safe than Tailscale").color(amber())))
        .children(points.map(|point| row().w_full().gap(9.0)
            .child(col().pt(7.0).child(el().size(4.0, 4.0).radius(2.0).fill(ink)))
            .child(note(point).color(ink).grow(1.0).shrink().min_w(0.0))))
        .child(row().flex_wrap().gap(8.0).pt(4.0)
            .child(button("I understand, continue", "wifi-agree", false, k, |s| s.allow_this_network()))
            .child(button("Use Tailscale", "wifi-tailscale", true, k, |s| s.use_tailscale())))
}

fn blocked(problem: &Problem, wifi: bool, k: &Kit) -> El {
    let get = |main| button("Get Tailscale", "get-tailscale", main, k, |s| {
        s.open_link(if cfg!(windows) { "https://tailscale.com/download/windows" } else { "https://tailscale.com/download/mac" });
    });
    let open = |main| button("Open Tailscale", "open-tailscale", main, k, |s| s.open_tailscale());
    let switch = |main| button("Use Tailscale", "use-tailscale", main, k, |s| s.use_tailscale());
    let allow = |label, main| button(label, "allow-network", main, k, |s| s.allow_this_network());
    let network = || button("Open Wi-Fi settings", "wifi-settings", true, k, |s| {
        s.open_link(if cfg!(windows) { "ms-settings:network-wifi" }
            else { "x-apple.systempreferences:com.apple.wifi-settings-extension" });
    });
    let (title, body, actions) = match problem {
        Problem::NoTailscale => (
            format!("Tailscale isn't on this {DEVICE}"),
            format!("It connects your phone and {DEVICE} privately, from any network. Install it and sign in, then come back."),
            vec![get(true)],
        ),
        Problem::TailscaleOff => (
            format!("Tailscale isn't running on this {DEVICE}"),
            format!("It connects your phone and {DEVICE} privately, from any network. Open it and sign in{}, then come back.",
                if cfg!(windows) { " from its icon in the tray" } else { "" }),
            vec![open(true), get(false)],
        ),
        Problem::WifiNotAgreed => return risk(k),
        Problem::OtherNetwork => (
            "Paused on this network".to_owned(),
            format!("This {DEVICE} left the Wi-Fi you allowed. Phones can't connect here."),
            vec![allow("Allow on this network", false), switch(true)],
        ),
        Problem::NoNetwork => (
            format!("This {DEVICE} isn't connected"),
            "Join a Wi-Fi network, then come back.".to_owned(),
            if wifi { vec![network(), switch(false)] } else { vec![network()] },
        ),
        Problem::Failed(reason) => (
            "Phones can't connect right now".to_owned(),
            format!("{reason}\nDive keeps trying."),
            vec![if wifi { switch(true) } else { open(true) }],
        ),
    };
    col().w_full().px(14.0).py(14.0).gap(8.0).radius(10.0).fill(bg_elevated())
        .child(strong(title))
        .child(note(body))
        .child(row().flex_wrap().gap(8.0).pt(4.0).children(actions))
}

fn code_side(s: &CompanionState, k: &Kit, scale: f32) -> El {
    let on = s.cfg_snapshot.phone_page;
    if let Some(asking) = s.phone.status.asking.as_ref().filter(|_| asked(s)) {
        return question(asking, k);
    }
    let code = s.phone.status.code.as_ref().filter(|_| on && agreed(s) && s.phone.status.problem.is_none());
    let caption = match code {
        Some(code) => {
            let left = code.left.as_secs();
            let line = format!("New code in {}:{:02}", left / 60, left % 60);
            if s.cfg_snapshot.phone_mode == PhoneMode::Wifi { format!("Works on this Wi-Fi only\n{line}") } else { format!("Works once. {line}") }
        }
        None if !on => "Turn this on to get a code".into(),
        None if !agreed(s) => "Continue to get a code".into(),
        None if s.phone.status.problem.is_some() => "No code yet".into(),
        None => "Getting a code…".into(),
    };
    let picture = code_picture(&s.phone.code, code.map_or("BUA Dive", |code| &code.url), scale);
    col().items_center().gap(12.0)
        .child(row().size(CODE_SIZE, CODE_SIZE).center().radius(14.0).fill(Color::srgb(0xFFFFFF))
            .role("img").label(if code.is_some() { "Code to scan with your phone" } else { "No code yet" })
            .opacity(if code.is_some() { 1.0 } else { 0.16 })
            .children(picture))
        .child(note(caption).align(rune::Align::Center))
}

fn question(asking: &Asking, k: &Kit) -> El {
    col().w_full().max_w(CODE_SIZE).items_center().gap(12.0)
        .child(strong("A phone wants to connect").font(inter_style(15.0, 600.0).lh(20.0)))
        .child(note(asking.name.clone()).align(rune::Align::Center).wrap_anywhere().max_lines(2))
        .children(asking.page.as_deref().map(|page| {
            let computer = page.trim_start_matches("https://").split('.').next().unwrap_or_default();
            note(format!("It asks from Dive's page on {computer}, which could then use this computer too."))
                .align(rune::Align::Center).wrap_anywhere()
        }))
        .child(text(format!("{:02}", asking.number)).font(inter_style(60.0, 600.0).lh(64.0)).color(text_primary()))
        .child(note("Allow it only if your phone shows the same number.").align(rune::Align::Center))
        .child(row().gap(8.0)
            .child(button("Allow", "phone-allow", true, k, |s| s.answer_phone(true)))
            .child(button("Don't allow", "phone-deny", false, k, |s| s.answer_phone(false))))
}

/// A code with whole device pixels for its squares, so it stays sharp at every display scale.
fn code_picture(cache: &RefCell<Option<(String, u32, Pixels)>>, url: &str, scale: f32) -> Option<El> {
    let room = (CODE_SIZE * scale) as u32;
    let mut cache = cache.borrow_mut();
    if cache.as_ref().is_none_or(|(text, size, _)| text != url || *size != room) {
        *cache = Some((url.to_owned(), room, draw_code(url, room)?));
    }
    let (_, _, pixels) = cache.as_ref()?;
    let side = pixels.size().0 as f32 / scale;
    Some(row().size(side, side).center().pixels(pixels)
        .child(row().size(44.0, 44.0).radius(11.0).fill(bg_surface()).center().child(logo(38.0))))
}

fn draw_code(url: &str, room: u32) -> Option<Pixels> {
    /// Phones need this many empty squares on each side. The white card gives them.
    const QUIET: i32 = 4;
    let code = qrcodegen::QrCode::encode_text(url, qrcodegen::QrCodeEcc::High).ok()?;
    let square = (room as i32 / (code.size() + 2 * QUIET)).max(1);
    let side = code.size() * square;
    let rgba = (0..side * side)
        .flat_map(|at| if code.get_module(at % side / square, at / side / square) { [9, 9, 11, 255] } else { [255; 4] })
        .collect();
    Some(Pixels::from_rgba(side as u32, side as u32, rgba))
}

fn phones(s: &CompanionState, k: &Kit) -> El {
    let devices = &s.phone.status.devices;
    let mut list = col().key("allowed-phones").w_full().gap(12.0).max_h(172.0).min_h(0.0).shrink().scroll(ScrollSpec::default());
    if devices.is_empty() {
        list = list.child(note("None yet. A phone you allow stays here until you remove it."));
    }
    for device in devices {
        let id = device.id.clone();
        list = list.child(row().w_full().pr(6.0).gap(12.0).items_center()
            .child(icon(&ICON_PHONE, 19.0).color(text_muted()))
            .child(col().grow(1.0).shrink().min_w(0.0).gap(1.0)
                .child(text(device.name.clone()).font(inter_style(13.0, 500.0).lh(17.0)).color(text_primary())
                    .wrap_anywhere().max_lines(2))
                .child(note(used(device, chrono::Utc::now().timestamp_millis()))))
            .children(s.phone.control_switches.then(|| control_switch(device, k)))
            .child(Button::new("Remove").variant(ButtonVariant::Neutral)
                .on_press(move |s: &mut CompanionState| s.remove_phone(&id))
                .build(k).key(format!("phone-remove-{}", device.id)).label(format!("Remove {}", device.name))));
    }
    let checks = Some(&s.phone.checks).filter(|checks| s.cfg_snapshot.phone_page && !checks.is_empty());
    let title = if devices.len() > 2 { format!("Allowed phones  ·  {}", devices.len()) } else { "Allowed phones".into() };
    let about = s.phone.control_switches && !devices.is_empty();
    let card = section_card(&title, list)
        .children(about.then(|| note(format!("Control lets a phone use this {DEVICE}'s mouse and keyboard."))));
    card.children(checks.into_iter().flat_map(|checks| {
        std::iter::once(strong("Before you leave").pt(6.0)).chain(checks.iter().map(|check| if check.ok {
            mark(&ICON_CHECK, &check.text, text_muted(), text_primary())
        } else {
            warning(&check.text)
        }))
    }))
}

fn control_switch(device: &Device, k: &Kit) -> El {
    let id = device.id.clone();
    row().gap(8.0).items_center()
        .child(note("Control"))
        .child(Switch::new(device.control)
            .key(format!("phone-control-{}", device.id))
            .label(format!("Let {} control this {DEVICE}", device.name))
            .hide_label()
            .track_on_color(text_primary())
            .on_toggle(move |s: &mut CompanionState| s.toggle_phone_control(&id))
            .build(k))
}

fn warning(line: &str) -> El {
    mark(&ICON_WARN, line, amber(), amber())
}

fn mark(sign: &'static Icon, line: &str, sign_ink: Color, ink: Color) -> El {
    row().w_full().gap(9.0)
        .child(icon(sign, 16.0).color(sign_ink))
        .child(note(line).color(ink).grow(1.0).shrink().min_w(0.0))
}

/// Times are milliseconds since 1970.
fn used(device: &Device, now: i64) -> String {
    let (verb, at) = match device.last_used {
        Some(at) if at > device.added => ("Last used", at),
        _ => ("Added", device.added),
    };
    if (now - at).abs() < 60_000 { return format!("{verb} just now"); }
    let day = |at: i64| chrono::DateTime::from_timestamp_millis(at).unwrap_or_default().with_timezone(&chrono::Local).date_naive();
    let (then, today) = (day(at), day(now));
    let when = match (today - then).num_days() {
        ..=0 => "today".into(),
        1 => "yesterday".into(),
        days @ 2..=6 => format!("{days} days ago"),
        _ if chrono::Datelike::year(&then) == chrono::Datelike::year(&today) => then.format("%-d %B").to_string(),
        _ => then.format("%-d %B %Y").to_string(),
    };
    format!("{verb} {when}")
}

fn wake(s: &CompanionState, k: &Kit, overlays: &mut Vec<El>) -> El {
    let hours: Vec<String> = (0..24).map(|hour| format!("{hour:02}:00")).collect();
    let time = s.wake_time();
    let state = if s.phone.waking { State::Disabled } else { State::Rest };
    row().w_full().py(4.0).gap(12.0).items_center()
        .child(col().grow(1.0).shrink().min_w(0.0).gap(2.0)
            .child(text("Wake every day").font(inter_style(13.0, 500.0).lh(16.0)).color(text_primary()))
            .child(text(if s.phone.waking { "Waiting for your password" } else { "In case it fell asleep." })
                .font(inter_style(11.5, 400.0).lh(15.0)).color(text_dim()).wrap()))
        .child(Select::new("wake-time", &hours)
            .appearance(SelectAppearance::Field)
            .width(84.0)
            .label("Wake time")
            .state(state)
            .current(Some(time))
            .current_label(Some(time))
            .open_state(&s.phone.wake_picker, |s: &mut CompanionState| &mut s.phone.wake_picker)
            .on_choose(|s: &mut CompanionState, time, _| s.pick_wake_time(time))
            .build(k, overlays))
        .child(Switch::new(s.cfg_snapshot.daily_wake.is_some())
            .key("sw-daily-wake")
            .label("Wake every day")
            .hide_label()
            .track_on_color(text_primary())
            .state(state)
            .on_toggle(|s: &mut CompanionState| {
                let time = s.cfg_snapshot.daily_wake.is_none().then(|| s.wake_time().to_owned());
                s.set_wake(time);
            })
            .build(k))
}

fn away(s: &CompanionState, k: &Kit, overlays: &mut Vec<El>) -> El {
    let (login, about) = if cfg!(windows) { ("Start with Windows", "Phones can connect once you have signed in.") }
        else { ("Open Dive at login", "And reopen it if it stops.") };
    let stays = cfg!(target_os = "macos") && s.cfg_snapshot.stay_unlocked;
    let lid = stays.then(|| row().w_full().py(4.0).gap(12.0).items_center().flex_wrap()
        .child(col().grow(1.0).shrink().min_w(0.0).gap(2.0)
            .child(text("With the lid closed").font(inter_style(13.0, 500.0).lh(16.0)).color(text_primary()))
            .child(text(if s.cfg_snapshot.closed_lid_on_battery { "On battery until it is at 20%. Don't carry it in a bag." } else { "On battery it sleeps and locks." })
                .font(inter_style(11.5, 400.0).lh(15.0)).color(text_dim()).wrap()))
        .child(SegmentedControl::new(&["Plugged in", "Always"], Some(usize::from(s.cfg_snapshot.closed_lid_on_battery)))
            .key("closed-lid").fit().on_pick(|s: &mut CompanionState, at, _| {
                s.cfg_snapshot.closed_lid_on_battery = at == 1;
                s.commit_config(true);
            }).build(k)));
    section_card("While you're away", col().w_full().gap(10.0)
        .child(toggle_row(
            &format!("Keep this {DEVICE} awake"),
            if stays { "Also when no phone is connected. Then the screen still turns off and locks." }
                else { "The screen still turns off and locks. The lid must stay open." },
            s.cfg_snapshot.keep_awake,
            "sw-keep-awake",
            |s: &mut CompanionState| {
                s.cfg_snapshot.keep_awake = !s.cfg_snapshot.keep_awake;
                s.commit_config(true);
            },
            k,
        ))
        .children(cfg!(target_os = "macos").then(|| toggle_row(
            "Stay unlocked while a phone is connected",
            if s.phone.allowing { "Waiting for your password" }
                else if stays { "Anyone at this Mac can use it meanwhile." }
                else { "Also with the lid closed. Anyone at this Mac can use it meanwhile. Asks for your password once." },
            stays,
            "sw-stay-unlocked",
            |s: &mut CompanionState| s.toggle_stay_unlocked(),
            k,
        )))
        .children(lid)
        .children(s.phone.control_switches.then(|| toggle_row(
            "Control this PC while it's locked",
            if s.phone.allowing { "Answer Windows' question to go on" }
                else if s.phone.lock_screen { "Phones with Control can see the lock screen and type your password." }
                else { "Phones with Control can then unlock it with your password. Windows asks for permission once." },
            s.phone.lock_screen,
            "sw-lock-screen",
            |s: &mut CompanionState| s.toggle_lock_screen(),
            k,
        )))
        .child(toggle_row(
            login,
            about,
            s.cfg_snapshot.launch_at_startup,
            "sw-open-at-login",
            |s: &mut CompanionState| s.toggle_open_at_login(),
            k,
        ))
        .children(cfg!(target_os = "macos").then(|| wake(s, k, overlays))))
}

/// Sample states for `--snap`.
pub(super) fn preview(s: &mut CompanionState, state: &str) {
    s.tab = ActiveTab::Models;
    s.settings_page = PAGE_PHONE;
    s.speech_installed = true;
    s.cfg_snapshot.phone_page = true;
    let day = 24 * 60 * 60 * 1000;
    let now = chrono::Utc::now().timestamp_millis();
    let phone = |id: usize, name: &str, used: Option<i64>| Device { id: id.to_string(), name: name.into(), added: if used.is_some() { 0 } else { now }, last_used: used, control: id == 0 };
    let code = |url: &str| Some(setup::Code { url: url.into(), left: Duration::from_secs(272) });
    s.phone.status.code = code("https://my-mac.tail1234.ts.net:8443/#pair=Yb7kQ2mVx9LpRt4sWc8NfA");
    let problem = |s: &mut CompanionState, problem| { s.phone.status.code = None; s.phone.status.problem = Some(problem); };
    let wifi = |s: &mut CompanionState| {
        s.cfg_snapshot.phone_mode = PhoneMode::Wifi;
        s.cfg_snapshot.phone_wifi_network = Some("sample".into());
        s.phone.status.code = code("https://192.168.1.24:8789/#pair=Yb7kQ2mVx9LpRt4sWc8NfA");
    };
    match state {
        "asking" => s.phone.status.asking = Some(Asking { id: "a".into(), name: "OnePlus 13".into(), number: 7, page: None }),
        "asking-page" => s.phone.status.asking = Some(Asking {
            id: "a".into(), name: "OnePlus 13".into(), number: 7, page: Some("https://mac-mini.tail1234.ts.net:8443".into()),
        }),
        "off" => {
            s.cfg_snapshot.phone_page = false;
            s.phone.status.devices = vec![phone(0, "OnePlus", Some(now))];
        }
        "risk" => { wifi(s); s.cfg_snapshot.phone_wifi_network = None; }
        "wifi" => wifi(s),
        "moved" => { wifi(s); problem(s, Problem::OtherNetwork); }
        "offline" => { wifi(s); problem(s, Problem::NoNetwork); }
        "missing" => problem(s, Problem::NoTailscale),
        "stopped" => problem(s, Problem::TailscaleOff),
        "failed" => problem(s, Problem::Failed(format!("Another program on this {DEVICE} already uses port 8788."))),
        "picker" => s.phone.wake_picker.open(),
        "waking" => s.phone.waking = true,
        "unlocked" => s.cfg_snapshot.stay_unlocked = true,
        "allowing" => s.phone.allowing = true,
        "starting" => s.phone.status.code = None,
        "full" => {
            s.cfg_snapshot.keep_awake = true;
            (s.cfg_snapshot.stay_unlocked, s.cfg_snapshot.closed_lid_on_battery) = (true, true);
            s.cfg_snapshot.daily_wake = Some("07:00".into());
            s.phone.error = Some("The wake time didn't change. The administrator password wasn't given.".into());
            s.phone.checks = vec![
                Check { ok: false, text: format!("Tailscale signs out in 7 days. Turn off key expiry for this {DEVICE}.") },
                Check { ok: false, text: "On battery. Plug in to stay reachable.".into() },
                Check { ok: true, text: "Screen Sharing is on".into() },
            ];
            s.phone.status.devices = vec![
                phone(0, "OnePlus", Some(now)),
                phone(1, "Galaxy Tab S9 Ultra in the living room, next to the television and the plants", Some(now - 40 * day)),
                phone(2, "AVeryLongDeviceNameWithoutAnySpacesThatWouldOtherwisePushTheRemoveButtonAway", Some(now - 2 * day)),
                phone(3, "iPhone", None),
                phone(4, "Pixel", Some(now - 400 * day)),
            ];
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STATES: [&str; 18] = ["", "asking", "asking-page", "off", "risk", "wifi", "moved", "offline", "missing", "stopped", "failed",
        "starting", "full", "picker", "waking", "unlocked", "allowing", "unknown"];

    fn window(state: &'static str, size: (f32, f32)) -> rune::Runtime<CompanionState> {
        let mut rt = App::new(AppSpec::new("Phone tab test", size, CompanionState::preview_demo, view))
            .init(move || {
                let mut s = CompanionState::preview_demo();
                preview(&mut s, state);
                s
            })
            .headless_runtime(size, rune::Env::new(true, 1.0));
        for font in rune_theme_opencode::FONTS { rt.add_font(font.to_vec()); }
        rt.set_font_families(rune_theme_opencode::FAMILIES.0, rune_theme_opencode::FAMILIES.1);
        settle(&mut rt);
        rt
    }

    fn settle(rt: &mut rune::Runtime<CompanionState>) {
        for _ in 0..3 { rt.frame(0.5); }
    }

    fn click(rt: &mut rune::Runtime<CompanionState>, key: &str) {
        rt.click(key);
        settle(rt);
    }

    fn shows(rt: &rune::Runtime<CompanionState>, words: &str) -> bool {
        rt.elements().iter().any(|e| e.text.as_deref().is_some_and(|text| text.contains(words)))
    }

    #[test]
    fn nothing_spills_out_at_any_window_size() {
        for state in STATES {
            for size in [(390.0, 700.0), (600.0, 500.0), (780.0, 520.0), (999.0, 700.0), (1000.0, 700.0), (1140.0, 720.0), (1900.0, 1100.0)] {
                for switches in [false, true] {
                    let mut rt = window(state, size);
                    rt.update(|s, _| s.phone.control_switches = switches);
                    settle(&mut rt);
                    let spills = rt.overflow_warnings();
                    assert!(spills.is_empty(), "{state} at {size:?}, switches: {switches}: {spills:?}");
                }
            }
        }
    }

    #[test]
    fn the_tab_is_in_the_settings_and_never_names_the_other_kind_of_computer() {
        let other = if cfg!(target_os = "macos") { "PC" } else { "Mac" };
        for state in STATES {
            let rt = window(state, (1140.0, 900.0));
            assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("Phone")) && shows(&rt, &format!("Keep this {DEVICE} awake")), "{state}");
            let wrong: Vec<_> = rt.elements().iter().filter_map(|e| e.text.clone()).filter(|text| text.contains(other)).collect();
            assert!(wrong.is_empty(), "{state}: {wrong:?}");
        }
    }

    #[test]
    fn same_wifi_needs_consent_and_tailscale_withdraws_it() {
        let mut rt = window("risk", (1140.0, 900.0));
        assert!(shows(&rt, "Less safe than Tailscale") && shows(&rt, "Continue to get a code"));
        rt.update(|s, _| s.agree_to_wifi(None));
        settle(&mut rt);
        assert!(shows(&rt, "isn't on a network") && shows(&rt, "Less safe than Tailscale"));

        rt.update(|s, _| s.agree_to_wifi(Some("home".into())));
        settle(&mut rt);
        assert_eq!(rt.state.cfg_snapshot.phone_wifi_network.as_deref(), Some("home"));
        assert!(!shows(&rt, "Less safe than Tailscale") && shows(&rt, "Accept the security warning"));

        rt.update(|s, _| s.use_tailscale());
        assert_eq!(rt.state.cfg_snapshot.phone_wifi_network, None);
        rt.update(|s, _| s.agree_to_wifi(Some("late answer".into())));
        assert_eq!(rt.state.cfg_snapshot.phone_wifi_network, None);
    }

    #[test]
    fn a_question_brings_the_tab_forward_and_can_be_answered() {
        let mut rt = window("", (780.0, 520.0));
        rt.update(|s, _| { s.tab = ActiveTab::Timeline; s.setup_page = Some(1); s.menu_open = true; });
        settle(&mut rt);
        let asking = Asking { id: "a".into(), name: "Phone".into(), number: 4, page: Some("https://mac-mini.tail1234.ts.net:8443".into()) };
        rt.update(|s, _| s.show_phone_status(Status { asking: Some(asking), ..Status::default() }, true));
        settle(&mut rt);
        assert!(shows(&rt, "A phone wants to connect") && shows(&rt, "04") && shows(&rt, "page on mac-mini,"));
        let (_, bottom) = rt.find("phone-allow").unwrap();
        assert!(bottom < 520.0, "Allow is in sight in the smallest window");
        click(&mut rt, "phone-allow");
        assert!(rt.state.phone.status.asking.is_none());
        assert!(!shows(&rt, "A phone wants to connect"));
    }

    #[test]
    fn the_tip_shows_until_it_is_answered_or_the_page_is_on() {
        for (key, tab) in [("phone-tip-setup", ActiveTab::Models), ("phone-tip-later", ActiveTab::Timeline)] {
            let mut rt = window("off", (1140.0, 720.0));
            rt.update(|s, _| s.tab = ActiveTab::Timeline);
            settle(&mut rt);
            click(&mut rt, key);
            assert!(rt.state.cfg_snapshot.phone_tip_seen && rt.state.tab == tab);
            assert!(!rt.state.cfg_snapshot.phone_page, "setting up starts with everything off");
            rt.update(|s, _| s.tab = ActiveTab::Timeline);
            settle(&mut rt);
            assert!(rt.find("phone-tip").is_none());
        }
        let mut rt = window("", (1140.0, 720.0));
        rt.update(|s, _| s.tab = ActiveTab::Timeline);
        settle(&mut rt);
        assert!(rt.find("phone-tip").is_none());
    }

    #[test]
    fn switches_and_the_wake_time_do_what_they_say() {
        let mut rt = window("off", (1140.0, 900.0));
        click(&mut rt, "sw-phone-page");
        click(&mut rt, "sw-keep-awake");
        assert!(rt.state.cfg_snapshot.phone_page && rt.state.cfg_snapshot.keep_awake);
        click(&mut rt, "phone-remove-0");
        assert!(rt.state.phone.status.devices.is_empty() && shows(&rt, "None yet."));
        if !cfg!(target_os = "macos") { return assert!(!shows(&rt, "Wake every day")); }
        click(&mut rt, "wake-time-trigger");
        click(&mut rt, "option5");
        assert_eq!(rt.state.wake_time(), "05:00");
        assert_eq!(rt.state.cfg_snapshot.daily_wake, None, "picking a time doesn't turn it on");
    }

    #[test]
    fn only_a_pc_has_a_control_switch_for_each_phone() {
        let mut rt = window("full", (1140.0, 900.0));
        rt.update(|s, _| s.phone.control_switches = false);
        settle(&mut rt);
        assert!(rt.find("phone-remove-0").is_some() && rt.find("phone-control-0").is_none() && !shows(&rt, "Control lets"));
        rt.update(|s, _| s.phone.control_switches = true);
        settle(&mut rt);
        assert!(shows(&rt, "Control lets a phone"));
        let on = |rt: &rune::Runtime<CompanionState>| rt.state.phone.status.devices.iter().map(|d| d.control).collect::<Vec<_>>();
        assert_eq!(on(&rt), [true, false, false, false, false]);
        click(&mut rt, "phone-control-0");
        click(&mut rt, "phone-control-1");
        assert_eq!(on(&rt), [false, true, false, false, false]);
        assert_eq!(CompanionState::preview_demo().phone.control_switches, cfg!(windows));

        rt.update(|s, _| s.live_status.running = true);
        settle(&mut rt);
        click(&mut rt, "phone-control-0");
        assert!(shows(&rt, "Dive is working on a task"));
        assert_eq!(on(&rt), [false, true, false, false, false], "a phone's task can't turn it on");
        click(&mut rt, "phone-control-1");
        assert_eq!(on(&rt), [false; 5], "turning it off always works");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn staying_unlocked_waits_for_the_password_and_then_offers_the_lid() {
        let mut rt = window("", (1140.0, 1100.0));
        assert!(rt.find("closed-lid").is_none());
        rt.update(|s, _| s.stay_unlocked_allowed(Err(anyhow::anyhow!("Cancelled, so nothing changed."))));
        settle(&mut rt);
        assert!(!rt.state.cfg_snapshot.stay_unlocked && shows(&rt, "Cancelled"));
        rt.update(|s, _| s.stay_unlocked_allowed(Ok(())));
        settle(&mut rt);
        assert!(rt.state.cfg_snapshot.stay_unlocked && !rt.state.cfg_snapshot.closed_lid_on_battery);
        assert!(shows(&rt, "On battery it sleeps and locks."));
        rt.click_by_role("radio", "Always");
        settle(&mut rt);
        assert!(rt.state.cfg_snapshot.closed_lid_on_battery && shows(&rt, "until it is at 20%"));
        click(&mut rt, "sw-stay-unlocked");
        assert!(!rt.state.cfg_snapshot.stay_unlocked, "off needs no password");
    }

    #[test]
    fn a_hidden_tab_listens_until_its_code_runs_out() {
        let start = Instant::now();
        let at = |secs| start + Duration::from_secs(secs);
        let code = |left| Status { code: Some(setup::Code { url: "u".into(), left: Duration::from_millis(left) }), ..Status::default() };
        let asking = |id: &str| Status { asking: Some(Asking { id: id.into(), name: "Phone".into(), number: 1, page: None }), ..Status::default() };
        let mut follow = Follow::default();
        assert!(follow.read(false, false, start, || panic!("a tab never shown makes no codes")).is_none());
        assert!(follow.read(true, false, start, || code(300_000)).is_some());
        assert!(follow.read(true, false, start, || code(300_900)).is_none(), "redraws once a second");
        assert_eq!(follow.read(false, false, at(299), || asking("a")).map(|(_, asks)| asks), Some(true));
        assert!(follow.read(false, false, at(301), || asking("a")).is_none(), "asks once");
        assert_eq!(follow.read(false, false, at(302), || asking("b")).map(|(_, asks)| asks), Some(true));
        assert_eq!(follow.read(false, false, at(303), Status::default).map(|(_, asks)| asks), Some(false));
        assert!(follow.read(false, false, at(304), || panic!("the code has run out")).is_none());
        assert_eq!(follow.read(false, true, at(305), || asking("c")).map(|(_, asks)| asks), Some(true), "without a code");
    }

    #[test]
    fn a_problem_the_window_cleared_comes_back_while_it_lasts() {
        let start = Instant::now();
        let missing = || Status { problem: Some(Problem::NoTailscale), ..Status::default() };
        let mut follow = Follow::default();
        let mut rt = window("missing", (1140.0, 900.0));
        assert!(follow.read(true, false, start, missing).is_some());
        assert!(follow.read(true, false, start + Duration::from_millis(120), missing).is_none());

        // Off and on again before the server looks at the settings changes nothing for it.
        click(&mut rt, "sw-phone-page");
        click(&mut rt, "sw-phone-page");
        assert!(shows(&rt, "Getting a code"));
        let (status, asks) = follow.read(true, false, start + Duration::from_secs(2), missing).expect("the window hears it again");
        rt.update(|s, _| s.show_phone_status(status, asks));
        settle(&mut rt);
        assert!(!asks && shows(&rt, &format!("Tailscale isn't on this {DEVICE}")));
        assert!(follow.read(false, false, start + Duration::from_secs(9), || panic!("nobody is looking")).is_none());
    }

    #[test]
    fn last_use_reads_as_a_day() {
        let now = 1_750_000_000_000;
        let phone = |added, last_used| Device { id: String::new(), name: String::new(), added, last_used, control: false };
        assert_eq!(used(&phone(now, None), now), "Added just now");
        assert_eq!(used(&phone(now, Some(now)), now), "Added just now");
        assert_eq!(used(&phone(0, Some(now - 3 * 86_400_000)), now), "Last used 3 days ago");
        assert!(used(&phone(0, Some(now - 400 * 86_400_000)), now).ends_with("2024"));
    }
}
