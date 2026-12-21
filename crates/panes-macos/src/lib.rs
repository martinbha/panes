#![cfg(target_os = "macos")]

use std::{
    cell::RefCell,
    fmt::Display,
    rc::Rc,
    time::{Duration, Instant},
};

mod accessibility_authorization;
mod launch_at_login;
mod screen;
mod window;

use objc2::MainThreadMarker;
use objc2_app_kit::{NSAlert, NSApplication};
use objc2_foundation::NSString;
use panes_core::{CommandCategory, Point, Rect, WindowId};
use panes_platform::desktop::{self, ICON_SIZE, RegisteredHotkeys};
use panes_platform::settings::{Commands, Preference, SETTINGS_ID, Settings};
use panes_platform::{
    CommandInvocation, HotkeyBinding, LaunchAtLoginStatus, MenuEntry, NativePlatform,
    PlatformError, PlatformResult, ScreenInfo, WindowInfo, default_hotkey_bindings,
    default_menu_entries, startup_login_status, toggle_launch_at_login,
};
use tao::{
    event::{Event, StartCause, WindowEvent},
    event_loop::{ControlFlow, EventLoopBuilder},
    platform::macos::{ActivationPolicy, EventLoopExtMacOS},
};
use tray_icon::{
    Icon, TrayIcon, TrayIconBuilder,
    menu::{
        Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem,
        accelerator::{Accelerator, CMD_OR_CTRL, Code},
    },
};

const QUIT_MENU_ID: &str = "panes.quit";
const GUIDE_MENU_ID: &str = "panes.guide";
const ACCESSIBILITY_POLL_INTERVAL: Duration = Duration::from_secs(1);

pub struct MacOsPlatform {
    tray: Option<TrayState>,
    hotkeys: Option<RegisteredHotkeys>,
    windows: window::WindowCache,
    desktop: RefCell<Option<Rc<screen::DesktopSnapshot>>>,
}

impl MacOsPlatform {
    #[must_use]
    pub fn new() -> Self {
        Self {
            tray: None,
            hotkeys: None,
            windows: window::WindowCache::default(),
            desktop: RefCell::new(None),
        }
    }

    fn invocation_for_menu_id(&self, menu_id: &MenuId) -> Option<CommandInvocation> {
        self.tray.as_ref()?.commands.invocation(menu_id.as_ref())
    }

    fn invocation_for_hotkey_id(&self, id: u32) -> Option<CommandInvocation> {
        self.hotkeys.as_ref()?.invocation(id)
    }
}

impl Default for MacOsPlatform {
    fn default() -> Self {
        Self::new()
    }
}

impl NativePlatform for MacOsPlatform {
    fn platform_name(&self) -> &'static str {
        "macos"
    }

    fn cursor_position(&self) -> PlatformResult<Point> {
        let snapshot = self.desktop_snapshot()?;
        screen::cursor_position_in(snapshot.coordinate_space)
    }

    fn screens(&self) -> PlatformResult<Vec<ScreenInfo>> {
        self.read_screens(true)
    }

    fn command_screens(&self) -> PlatformResult<Vec<ScreenInfo>> {
        self.read_screens(false)
    }

    fn front_window(&self) -> PlatformResult<Option<WindowInfo>> {
        let snapshot = self.desktop_snapshot()?;
        window::front_window_in(&self.windows, snapshot.coordinate_space, true)
    }

    fn command_window(&self) -> PlatformResult<Option<WindowInfo>> {
        window::front_window_in(
            &self.windows,
            self.desktop_snapshot()?.coordinate_space,
            false,
        )
    }

    fn apply_command_rect(&self, window: &WindowInfo, rect: Rect) -> PlatformResult<Rect> {
        self.apply_frame(window.id, rect, Some(window))
    }

    fn set_window_rect(&self, window_id: WindowId, rect: Rect) -> PlatformResult<Rect> {
        self.apply_frame(window_id, rect, None)
    }

    fn forget_window(&self, window_id: WindowId) {
        self.windows.forget(window_id);
    }

    fn register_hotkeys(&mut self, bindings: &[HotkeyBinding]) -> PlatformResult<()> {
        self.hotkeys = Some(RegisteredHotkeys::register(bindings)?);
        Ok(())
    }

    fn show_tray_menu(&mut self, entries: &[MenuEntry]) -> PlatformResult<()> {
        self.create_tray(entries)
    }

    fn launch_at_login_status(&self) -> PlatformResult<LaunchAtLoginStatus> {
        launch_at_login::status()
    }

    fn set_launch_at_login(&self, enabled: bool) -> PlatformResult<()> {
        launch_at_login::set_enabled(enabled)
    }
}

impl MacOsPlatform {
    fn create_tray(&mut self, entries: &[MenuEntry]) -> PlatformResult<()> {
        let (menu, commands) = build_tray_menu(entries)?;
        let icon = panes_icon()?;
        let tray_icon = TrayIconBuilder::new()
            .with_tooltip("panes")
            .with_icon(icon)
            .with_icon_as_template(true)
            .with_menu(Box::new(menu.clone()))
            .build()
            .map_err(|error| native_error("failed to build macOS tray icon", error))?;

        self.tray = Some(TrayState {
            _tray_icon: tray_icon,
            _menu: menu,
            commands,
        });
        Ok(())
    }
    fn apply_frame(
        &self,
        window_id: WindowId,
        rect: Rect,
        observed: Option<&WindowInfo>,
    ) -> PlatformResult<Rect> {
        let snapshot = self.desktop_snapshot()?;
        let result = window::set_window_rect_in(
            &self.windows,
            window_id,
            rect,
            snapshot.coordinate_space,
            &snapshot.screens,
            observed,
        );
        self.desktop.take();
        result
    }

    fn read_screens(&self, include_names: bool) -> PlatformResult<Vec<ScreenInfo>> {
        let snapshot = Rc::new(screen::desktop_snapshot(include_names)?);
        let screens = snapshot.screens.clone();
        self.desktop.replace(Some(snapshot));
        Ok(screens)
    }

    fn desktop_snapshot(&self) -> PlatformResult<Rc<screen::DesktopSnapshot>> {
        if let Some(snapshot) = self.desktop.borrow().clone() {
            return Ok(snapshot);
        }

        let snapshot = Rc::new(screen::desktop_snapshot(false)?);
        self.desktop.replace(Some(snapshot.clone()));
        Ok(snapshot)
    }
}

pub fn run_keyboard_menu_app() -> ! {
    run_keyboard_menu_app_with_handler(
        default_menu_entries(),
        default_hotkey_bindings(),
        None,
        |invocation, repeats| {
            println!(
                "received {:?} command from {:?} (x{repeats})",
                invocation.command, invocation.source
            );
        },
        |_| Ok(()),
    )
}

/// Runs the tray-menu and hotkey event loop, calling `handle_command` with
/// each invocation and the number of identical presses it stands for. Hotkey
/// presses that arrive while an earlier command still blocks the main thread
/// are queued and drained in one batch; consecutive identical invocations
/// collapse into a single call with `repeats > 1` so the handler can apply
/// one combined frame change instead of replaying the burst.
pub fn run_keyboard_menu_app_with_handler<F, G>(
    mut menu_entries: Vec<MenuEntry>,
    hotkey_bindings: Vec<HotkeyBinding>,
    launch_at_login: Option<bool>,
    mut handle_command: F,
    mut persist: G,
) -> !
where
    F: FnMut(CommandInvocation, usize) + 'static,
    G: FnMut(Preference) -> Result<(), String> + 'static,
{
    // Run as an accessory app (like LSUIElement): panes never takes focus,
    // so the frontmost application keeps its focused window while the user
    // clicks the tray menu, and no Dock icon appears.
    let mut event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    event_loop.set_activation_policy(ActivationPolicy::Accessory);
    event_loop.set_activate_ignoring_other_apps(false);
    let proxy = event_loop.create_proxy();
    MenuEvent::set_event_handler(Some(move |event| {
        let _ = proxy.send_event(UserEvent::Menu(event));
    }));

    let proxy = event_loop.create_proxy();
    let pending_hotkeys = desktop::listen(move || {
        let _ = proxy.send_event(UserEvent::HotkeysReady);
    });

    let mut platform = MacOsPlatform::new();
    let mut next_accessibility_check = None;
    let mut quitting = false;

    let settings_proxy = event_loop.create_proxy();
    let mut settings: Option<Settings> = None;
    event_loop.run(move |event, target, control_flow| {
        if matches!(&event, Event::UserEvent(UserEvent::Menu(event)) if event.id() == QUIT_MENU_ID)
        {
            quitting = true;
        }
        if quitting {
            *control_flow = if window::try_stop_writes() {
                ControlFlow::Exit
            } else {
                // Keep pumping AppKit events while a frame write finishes.
                ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(20))
            };
            return;
        }
        *control_flow = next_accessibility_check.map_or(ControlFlow::Wait, ControlFlow::WaitUntil);

        match event {
            Event::NewEvents(StartCause::Init) => {
                let _ = startup_login_status(&platform, launch_at_login);
                if let Err(error) = platform
                    .show_tray_menu(&menu_entries)
                    .and_then(|()| platform.register_hotkeys(&hotkey_bindings))
                {
                    eprintln!("panes failed to start native macOS input runtime: {error:?}");
                    *control_flow = ControlFlow::Exit;
                    return;
                }

                if !accessibility_authorization::is_trusted()
                    && !accessibility_authorization::prompt()
                {
                    let next = Instant::now() + ACCESSIBILITY_POLL_INTERVAL;
                    next_accessibility_check = Some(next);
                    *control_flow = ControlFlow::WaitUntil(next);
                }
            }
            Event::NewEvents(StartCause::ResumeTimeReached { .. }) => {
                next_accessibility_check = (!accessibility_authorization::is_trusted())
                    .then(|| Instant::now() + ACCESSIBILITY_POLL_INTERVAL);
                *control_flow =
                    next_accessibility_check.map_or(ControlFlow::Wait, ControlFlow::WaitUntil);
                if next_accessibility_check.is_none() {
                    let _ = settings_proxy.send_event(UserEvent::Settings("refresh".into()));
                }
            }
            Event::UserEvent(UserEvent::Menu(event)) => {
                if event.id() == GUIDE_MENU_ID {
                    show_guide(&menu_entries);
                    return;
                }

                if event.id() == SETTINGS_ID {
                    let mtm = MainThreadMarker::new().unwrap();
                    #[allow(deprecated)]
                    NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
                    let proxy = settings_proxy.clone();
                    if let Err(error) = Settings::open(&mut settings, target, move |message| {
                        let _ = proxy.send_event(UserEvent::Settings(message));
                    }) {
                        let alert = NSAlert::new(mtm);
                        alert.setMessageText(&NSString::from_str("Could not open Panes Settings"));
                        alert.setInformativeText(&NSString::from_str(&error));
                        let _ = alert.runModal();
                    }
                    return;
                }

                if let Some(invocation) = platform.invocation_for_menu_id(event.id()) {
                    handle_command(invocation, 1);
                }
            }
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                settings = None;
            }
            Event::UserEvent(UserEvent::Settings(message)) => {
                let Some(page) = settings.as_mut() else {
                    return;
                };
                let result = match message.as_str() {
                    "login" => toggle_launch_at_login(&platform, &mut |enabled| {
                        persist(Preference::Login(enabled))
                    })
                    .map(|_| ())
                    .map_err(|e| e.to_string()),
                    "permission" => {
                        if accessibility_authorization::prompt() {
                            Ok(())
                        } else {
                            let next = Instant::now() + ACCESSIBILITY_POLL_INTERVAL;
                            next_accessibility_check = Some(next);
                            *control_flow = ControlFlow::WaitUntil(next);
                            accessibility_authorization::open_settings()
                                .map_err(|e| format!("{e:?}"))
                        }
                    }
                    _ => page.edit(
                        &message,
                        &mut menu_entries,
                        platform.hotkeys.as_mut().unwrap(),
                        &platform.tray.as_ref().unwrap().commands,
                        &mut persist,
                    ),
                };
                if message != "record" && message != "stop" {
                    page.render(
                        &menu_entries,
                        platform.hotkeys.as_ref().unwrap(),
                        platform
                            .launch_at_login_status()
                            .unwrap_or(LaunchAtLoginStatus::Unavailable),
                        Some(accessibility_authorization::is_trusted()),
                        result.err(),
                    );
                }
            }
            Event::UserEvent(UserEvent::HotkeysReady) => {
                let runs = pending_hotkeys
                    .lock()
                    .map(|mut queue| queue.drain())
                    .unwrap_or_default();
                for (id, repeats) in runs {
                    if let Some(invocation) = platform.invocation_for_hotkey_id(id) {
                        if !settings
                            .as_ref()
                            .is_some_and(|page| page.capture(invocation.command))
                        {
                            handle_command(invocation, repeats);
                        }
                    }
                }
            }
            _ => {}
        }
    })
}

struct TrayState {
    _tray_icon: TrayIcon,
    _menu: Menu,
    commands: Commands,
}

#[derive(Debug)]
enum UserEvent {
    Menu(MenuEvent),
    HotkeysReady,
    Settings(String),
}

fn build_tray_menu(entries: &[MenuEntry]) -> PlatformResult<(Menu, Commands)> {
    let (menu, commands) = Commands::build(entries)?;
    let guide = MenuItem::with_id(GUIDE_MENU_ID, "Guide", true, None);
    menu.append(&guide)
        .map_err(|error| native_error("failed to append guide menu item", error))?;

    let separator = PredefinedMenuItem::separator();
    menu.append(&separator)
        .map_err(|error| native_error("failed to append menu separator", error))?;

    let quit = MenuItem::with_id(QUIT_MENU_ID, "Quit Panes", true, Some(quit_accelerator()));
    menu.append(&quit)
        .map_err(|error| native_error("failed to append quit menu item", error))?;

    Ok((menu, commands))
}

fn quit_accelerator() -> Accelerator {
    Accelerator::new(Some(CMD_OR_CTRL), Code::KeyQ)
}

/// Shows a native alert listing every enabled action and its shortcut.
fn show_guide(entries: &[MenuEntry]) {
    let Some(mtm) = MainThreadMarker::new() else {
        eprintln!("panes can only show the guide from the main thread");
        return;
    };

    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str("panes commands"));
    alert.setInformativeText(&NSString::from_str(&guide_text(entries)));

    // Bring the modal panel to the front even though panes is an accessory
    // app that never activates on its own.
    #[allow(deprecated)]
    NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
    let _ = alert.runModal();
}

fn guide_text(entries: &[MenuEntry]) -> String {
    let mut text = String::new();

    for category in CommandCategory::ALL {
        let rows = entries
            .iter()
            .filter(|entry| entry.command.category() == *category)
            .collect::<Vec<_>>();
        if rows.is_empty() {
            continue;
        }

        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(category.label());
        text.push('\n');
        for entry in rows {
            let shortcut = entry
                .accelerator
                .as_deref()
                .map_or_else(|| "\u{2014}".to_owned(), pretty_accelerator);
            text.push_str(&format!("{shortcut}\u{2002}\u{2002}{}\n", entry.label));
        }
    }

    text
}

/// Formats an accelerator string like `Control+Alt+ArrowLeft` using macOS
/// keyboard symbols.
fn pretty_accelerator(accelerator: &str) -> String {
    accelerator
        .split('+')
        .map(|part| match part {
            "Control" | "Ctrl" => "\u{2303}",
            "Alt" | "Option" => "\u{2325}",
            "Shift" => "\u{21e7}",
            "Super" | "Meta" | "Command" | "Cmd" => "\u{2318}",
            "ArrowLeft" => "\u{2190}",
            "ArrowRight" => "\u{2192}",
            "ArrowUp" => "\u{2191}",
            "ArrowDown" => "\u{2193}",
            "Enter" | "Return" => "\u{23ce}",
            "Backspace" => "\u{232b}",
            "Escape" => "\u{238b}",
            "Space" => "Space",
            "Equal" => "=",
            "Minus" => "-",
            other => other
                .strip_prefix("Digit")
                .or_else(|| other.strip_prefix("Key"))
                .unwrap_or(other),
        })
        .collect()
}

fn panes_icon() -> PlatformResult<Icon> {
    Icon::from_rgba(
        desktop::icon_pixels([0, 0, 0]),
        ICON_SIZE as u32,
        ICON_SIZE as u32,
    )
    .map_err(|error| native_error("failed to create tray icon", error))
}

fn native_error(context: impl Display, error: impl Display) -> PlatformError {
    PlatformError::Native(format!("{context}: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use desktop::{command_menu_id, icon_alpha, parse_hotkey};
    use panes_core::Command;

    #[test]
    fn default_hotkey_bindings_all_parse() {
        for binding in default_hotkey_bindings() {
            parse_hotkey(&binding).unwrap_or_else(|error| {
                panic!(
                    "default accelerator {} for {} does not parse: {error:?}",
                    binding.accelerator,
                    binding.command.label()
                )
            });
        }
    }

    #[test]
    fn pretty_accelerator_uses_macos_symbols() {
        assert_eq!(
            pretty_accelerator("Control+Alt+ArrowLeft"),
            "\u{2303}\u{2325}\u{2190}"
        );
        assert_eq!(
            pretty_accelerator("Control+Alt+Shift+ArrowUp"),
            "\u{2303}\u{2325}\u{21e7}\u{2191}"
        );
        assert_eq!(
            pretty_accelerator("Control+Alt+Digit1"),
            "\u{2303}\u{2325}1"
        );
        assert_eq!(pretty_accelerator("Control+Alt+U"), "\u{2303}\u{2325}U");
        assert_eq!(pretty_accelerator("Control+Alt+Equal"), "\u{2303}\u{2325}=");
    }

    #[test]
    fn quit_uses_the_native_command_q_accelerator() {
        let accelerator = quit_accelerator();

        assert!(accelerator.modifiers().contains(CMD_OR_CTRL));
        assert_eq!(accelerator.key(), Code::KeyQ);
    }

    #[test]
    fn guide_text_groups_actions_by_category_with_shortcuts() {
        let entries = vec![
            MenuEntry {
                command: Command::LeftHalf,
                label: "Left Half".to_owned(),
                accelerator: Some("Control+Alt+ArrowLeft".to_owned()),
            },
            MenuEntry {
                command: Command::CenterHalf,
                label: "Center Half".to_owned(),
                accelerator: None,
            },
            MenuEntry {
                command: Command::Grow,
                label: "Grow".to_owned(),
                accelerator: Some("Control+Alt+Equal".to_owned()),
            },
        ];

        let text = guide_text(&entries);

        assert_eq!(
            text,
            "Halves\n\u{2303}\u{2325}\u{2190}\u{2002}\u{2002}Left Half\n\u{2014}\u{2002}\u{2002}Center Half\n\nResize\n\u{2303}\u{2325}=\u{2002}\u{2002}Grow\n"
        );
    }

    #[test]
    fn command_menu_ids_are_namespaced() {
        assert_eq!(
            command_menu_id(Command::LeftHalf),
            "panes.command.left-half"
        );
    }

    #[test]
    fn tray_icon_uses_antialiased_rounded_geometry() {
        assert_eq!(icon_alpha(0, 0), 0);
        assert_eq!(icon_alpha(10, 5), u8::MAX);
        assert_eq!(icon_alpha(5, 10), u8::MAX);
        assert_eq!(icon_alpha(10, 10), 0);
        assert_eq!(icon_alpha(16, 10), u8::MAX);
        assert_eq!(icon_alpha(10, 16), u8::MAX);
        assert!((1..u8::MAX).contains(&icon_alpha(5, 5)));
    }
}
