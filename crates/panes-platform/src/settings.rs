//! Shared tray commands and the on-demand, local settings window.
use crate::{
    CommandInvocation, CommandSource, LaunchAtLoginStatus, MenuEntry, PlatformError,
    PlatformResult, default_hotkey_bindings,
    desktop::{RegisteredHotkeys, command_menu_id},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use panes_core::{Command, CommandCategory};
use serde_json::json;
use std::collections::HashMap;
use tao::{
    dpi::LogicalSize,
    event_loop::EventLoopWindowTarget,
    window::{Window, WindowBuilder},
};
use tray_icon::menu::{Menu, MenuItem, PredefinedMenuItem, Submenu};
use wry::{WebContext, WebView, WebViewBuilder};

pub const SETTINGS_ID: &str = "panes.settings";

pub enum Preference {
    Login(bool),
    Shortcut(Command, String),
}

pub struct Commands(HashMap<Command, MenuItem>);

impl Commands {
    pub fn invocation(&self, id: &str) -> Option<CommandInvocation> {
        let command = Command::from_id(id.strip_prefix("panes.command.")?)?;
        self.0.contains_key(&command).then_some(CommandInvocation {
            command,
            source: CommandSource::Menu,
        })
    }

    pub fn build(entries: &[MenuEntry]) -> PlatformResult<(Menu, Self)> {
        let menu = Menu::new();
        let mut items = HashMap::new();
        let fail = |error| PlatformError::Native(format!("Could not build tray menu: {error}"));
        for category in CommandCategory::ALL {
            let submenu = Submenu::new(category.label(), true);
            let mut populated = false;
            for entry in entries
                .iter()
                .filter(|entry| entry.command.category() == *category)
            {
                let key = entry.accelerator.as_deref().and_then(|s| s.parse().ok());
                let item =
                    MenuItem::with_id(command_menu_id(entry.command), &entry.label, true, key);
                submenu.append(&item).map_err(fail)?;
                items.insert(entry.command, item);
                populated = true;
            }
            if populated {
                menu.append(&submenu).map_err(fail)?;
            }
        }
        if !items.is_empty() {
            menu.append(&PredefinedMenuItem::separator())
                .map_err(fail)?;
        }
        menu.append(&MenuItem::with_id(SETTINGS_ID, "Settings…", true, None))
            .map_err(fail)?;
        Ok((menu, Self(items)))
    }
}

// Bundle the page with the executable so installed builds need no network
// access, working directory, or system font installation.
fn settings_html() -> String {
    let medium = include_bytes!("../../../assets/fonts/BricolageGrotesque-Medium.ttf");
    let bold = include_bytes!("../../../assets/fonts/BricolageGrotesque-Bold.ttf");
    include_str!("settings.html")
        .replace("{{version}}", env!("CARGO_PKG_VERSION"))
        .replace(
            "{{icon}}",
            include_str!("../../../assets/macos/AppIcon.svg"),
        )
        .replace("{{license}}", include_str!("../../../assets/fonts/OFL.txt"))
        .replace("{{medium}}", &STANDARD.encode(medium))
        .replace("{{bold}}", &STANDARD.encode(bold))
}

pub struct Settings {
    view: WebView,
    window: Window,
    recording: bool,
}

impl Settings {
    pub fn open<T: 'static>(
        slot: &mut Option<Self>,
        target: &EventLoopWindowTarget<T>,
        send: impl Fn(String) + 'static,
    ) -> Result<(), String> {
        if let Some(settings) = slot {
            settings.window.set_minimized(false);
            settings.window.set_focus();
            let _ = settings.view.focus();
            return Ok(());
        }
        let window = WindowBuilder::new()
            .with_title("Panes Settings")
            .with_inner_size(LogicalSize::new(700., 640.))
            .with_min_inner_size(LogicalSize::new(640., 540.))
            .build(target)
            .map_err(|e| e.to_string())?;
        let mut context = WebContext::new(dirs::cache_dir().map(|p| p.join("panes/settings")));
        let builder = WebViewBuilder::new_with_web_context(&mut context);
        // Let the recorder receive browser shortcuts such as Ctrl+F.
        #[cfg(target_os = "windows")]
        let builder = wry::WebViewBuilderExtWindows::with_browser_accelerator_keys(builder, false);
        let view = builder
            .with_devtools(false)
            .with_hotkeys_zoom(false)
            .with_html(settings_html())
            .with_navigation_handler(|url| url == "about:blank")
            .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny)
            .with_ipc_handler(move |request| send(request.into_body()))
            .build(&window)
            .map_err(|e| e.to_string())?;
        *slot = Some(Self {
            window,
            view,
            recording: false,
        });
        Ok(())
    }

    pub fn render(
        &self,
        entries: &[MenuEntry],
        keys: &RegisteredHotkeys,
        login: LaunchAtLoginStatus,
        trusted: Option<bool>,
        error: Option<String>,
    ) {
        let defaults = default_hotkey_bindings();
        let rows: Vec<_> = entries
            .iter()
            .map(|entry| {
                let original = defaults.iter().find(|b| b.command == entry.command);
                json!({
                    "id": entry.command.id(),
                    "label": entry.label,
                    "group": entry.command.category().label(),
                    "key": entry.accelerator,
                    "active": keys.active(entry.command),
                    "original": original.map(|b| &b.accelerator)
                })
            })
            .collect();
        let state = json!({
            "rows": rows,
            "trusted": trusted,
            "enabled": login.is_configured(),
            "available": login.is_available(),
            "approval": login == LaunchAtLoginStatus::RequiresApproval,
            "error": error
        });
        let _ = self
            .view
            .evaluate_script(&format!("window.render?.({state})"));
    }

    // Already registered combinations are intercepted by the OS before
    // the recorder can see them. Route those back to the editor.
    pub fn capture(&self, command: Command) -> bool {
        if !self.recording {
            return false;
        }
        let _ = self
            .view
            .evaluate_script(&format!("window.captured('{}')", command.id()));
        true
    }

    pub fn edit(
        &mut self,
        message: &str,
        entries: &mut [MenuEntry],
        keys: &mut RegisteredHotkeys,
        commands: &Commands,
        persist: &mut impl FnMut(Preference) -> Result<(), String>,
    ) -> Result<(), String> {
        self.recording = message == "record";
        let Some((id, shortcut)) = message.split_once(' ') else {
            return Ok(());
        };
        let command = Command::from_id(id).ok_or("Unknown command")?;
        let key = validate(entries, command, shortcut)?;
        let entry = entries
            .iter_mut()
            .find(|e| e.command == command)
            .ok_or("Command disabled")?;
        let item = commands.0.get(&command).ok_or("Missing menu item")?;
        let accelerator = if key.is_some() {
            Some(shortcut.parse().map_err(|_| "Unsupported shortcut")?)
        } else {
            None
        };
        keys.replace(command, key, || {
            persist(Preference::Shortcut(command, shortcut.to_owned()))
        })?;
        entry.accelerator = key.map(|_| shortcut.to_owned());
        item.set_accelerator(accelerator)
            .map_err(|e| format!("Shortcut saved, but the menu could not refresh. {e}"))
    }
}

fn validate(
    entries: &[MenuEntry],
    command: Command,
    shortcut: &str,
) -> Result<Option<HotKey>, String> {
    if shortcut.is_empty() {
        return Ok(None);
    }
    let key = shortcut
        .parse::<HotKey>()
        .map_err(|_| "Unsupported key combination.")?;
    if !key
        .mods
        .intersects(Modifiers::CONTROL | Modifiers::ALT | Modifiers::SUPER)
    {
        return Err("Include Control, Alt, Option, Command or Windows.".into());
    }
    if cfg!(target_os = "macos") && key.mods == Modifiers::SUPER && key.key == Code::KeyQ {
        return Err("Command Q is reserved for Quit.".into());
    }
    for entry in entries {
        if entry.command != command
            && entry.accelerator.as_deref().and_then(|s| s.parse().ok()) == Some(key)
        {
            return Err(format!("Already assigned to {}.", entry.label));
        }
    }
    Ok(Some(key))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shortcut_validation_checks_aliases_and_allows_clearing() {
        let entries = crate::default_menu_entries();
        for key in ["Ctrl+Alt+ArrowRight", "A", "Shift+KeyA", "Control+NotAKey"] {
            assert!(validate(&entries, Command::LeftHalf, key).is_err());
        }
        assert!(validate(&entries, Command::LeftHalf, "Ctrl+Alt+ArrowLeft").is_ok());
        assert_eq!(validate(&entries, Command::LeftHalf, "").unwrap(), None);
    }
}
