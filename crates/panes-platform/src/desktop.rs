//! Shared native tray rendering and input handling.
use super::{
    CommandInvocation, CommandSource, HotkeyBinding, PendingHotkeys, PlatformError, PlatformResult,
};
use global_hotkey::{
    GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState,
    hotkey::{HotKey, HotKeyParseError},
};
use panes_core::Command;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
pub struct RegisteredHotkeys {
    manager: GlobalHotKeyManager,
    keys: HashMap<Command, HotKey>,
    command_by_id: HashMap<u32, Command>,
}

impl RegisteredHotkeys {
    pub fn register(bindings: &[HotkeyBinding]) -> PlatformResult<Self> {
        let manager = GlobalHotKeyManager::new().map_err(|error| {
            PlatformError::Native(format!("failed to create hotkey manager: {error}"))
        })?;
        let mut keys = HashMap::with_capacity(bindings.len());
        let mut command_by_id = HashMap::with_capacity(bindings.len());

        for binding in bindings {
            let hotkey = match parse_hotkey(binding) {
                Ok(hotkey) => hotkey,
                Err(error) => {
                    eprintln!("panes skipped a hotkey: {error:?}");
                    continue;
                }
            };
            if let Err(error) = manager.register(hotkey) {
                eprintln!(
                    "panes skipped hotkey {} for {}: {error}",
                    binding.accelerator,
                    binding.command.label()
                );
                continue;
            }
            command_by_id.insert(hotkey.id(), binding.command);
            keys.insert(binding.command, hotkey);
        }

        Ok(Self {
            manager,
            keys,
            command_by_id,
        })
    }

    pub fn active(&self, command: Command) -> bool {
        self.keys.contains_key(&command)
    }

    // Reserve the new shortcut before releasing the old one. Only publish
    // the new dispatch mapping after the configuration write succeeds.
    pub fn replace(
        &mut self,
        command: Command,
        new: Option<HotKey>,
        save: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        let old = self.keys.get(&command).copied();
        if new == old {
            return save();
        }
        if let Some(key) = new {
            self.manager
                .register(key)
                .map_err(|e| format!("Shortcut unavailable. {e}"))?;
        }
        if let Some(key) = old {
            if let Err(error) = self.manager.unregister(key) {
                if let Some(new) = new {
                    let _ = self.manager.unregister(new);
                }
                return Err(error.to_string());
            }
            self.keys.remove(&command);
            self.command_by_id.remove(&key.id());
        }
        if let Err(error) = save() {
            if let Some(key) = new {
                let _ = self.manager.unregister(key);
            }
            if let Some(key) = old {
                self.manager
                    .register(key)
                    .map_err(|e| format!("{error}. Could not restore shortcut. {e}"))?;
                self.keys.insert(command, key);
                self.command_by_id.insert(key.id(), command);
            }
            return Err(error);
        }
        if let Some(key) = new {
            self.keys.insert(command, key);
            self.command_by_id.insert(key.id(), command);
        }
        Ok(())
    }

    pub fn invocation(&self, id: u32) -> Option<CommandInvocation> {
        self.command_by_id
            .get(&id)
            .map(|&command| CommandInvocation {
                command,
                source: CommandSource::Keyboard,
            })
    }
}

pub fn menu_invocation(commands: &HashMap<String, Command>, id: &str) -> Option<CommandInvocation> {
    commands.get(id).map(|&command| CommandInvocation {
        command,
        source: CommandSource::Menu,
    })
}

pub fn listen(wake: impl Fn() + Send + Sync + 'static) -> Arc<Mutex<PendingHotkeys>> {
    let pending_hotkeys = Arc::new(Mutex::new(PendingHotkeys::default()));
    let hotkey_queue = Arc::clone(&pending_hotkeys);
    GlobalHotKeyEvent::set_event_handler(Some(move |event: GlobalHotKeyEvent| {
        if event.state() != HotKeyState::Pressed {
            return;
        }
        let should_wake = hotkey_queue
            .lock()
            .is_ok_and(|mut queue| queue.enqueue(event.id()));
        if should_wake {
            wake();
        }
    }));

    pending_hotkeys
}
pub fn parse_hotkey(binding: &HotkeyBinding) -> Result<HotKey, PlatformError> {
    binding
        .accelerator
        .parse::<HotKey>()
        .map_err(|error: HotKeyParseError| {
            PlatformError::Native(format!(
                "invalid hotkey {} for {}: {error}",
                binding.accelerator,
                binding.command.label()
            ))
        })
}

pub fn command_menu_id(command: Command) -> String {
    format!("panes.command.{}", command.id())
}

pub const ICON_SIZE: usize = 32;
pub fn icon_pixels(rgb: [u8; 3]) -> Vec<u8> {
    let mut pixels = Vec::with_capacity(ICON_SIZE * ICON_SIZE * 4);
    for y in 0..ICON_SIZE {
        for x in 0..ICON_SIZE {
            pixels.extend_from_slice(&rgb);
            pixels.push(icon_alpha(x, y));
        }
    }
    pixels
}
pub fn icon_alpha(x: usize, y: usize) -> u8 {
    const SAMPLES_PER_AXIS: usize = 4;
    let mut covered_samples = 0;

    for sample_y in 0..SAMPLES_PER_AXIS {
        for sample_x in 0..SAMPLES_PER_AXIS {
            let point_x = x as f32 + (sample_x as f32 + 0.5) / SAMPLES_PER_AXIS as f32;
            let point_y = y as f32 + (sample_y as f32 + 0.5) / SAMPLES_PER_AXIS as f32;
            if icon_contains(point_x, point_y) {
                covered_samples += 1;
            }
        }
    }

    (covered_samples * u8::MAX as usize / (SAMPLES_PER_AXIS * SAMPLES_PER_AXIS)) as u8
}

fn icon_contains(x: f32, y: f32) -> bool {
    let outer_frame = rounded_rect_contains(x, y, 4.0, 4.0, 28.0, 28.0, 5.5)
        && !rounded_rect_contains(x, y, 7.0, 7.0, 25.0, 25.0, 2.5);
    let vertical_divider = (14.5..=17.5).contains(&x) && (7.0..=25.0).contains(&y);
    let horizontal_divider = (14.5..=17.5).contains(&y) && (7.0..=25.0).contains(&x);

    outer_frame || vertical_divider || horizontal_divider
}

fn rounded_rect_contains(
    x: f32,
    y: f32,
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
    radius: f32,
) -> bool {
    if !(left..=right).contains(&x) || !(top..=bottom).contains(&y) {
        return false;
    }

    let nearest_x = x.clamp(left + radius, right - radius);
    let nearest_y = y.clamp(top + radius, bottom - radius);
    let horizontal_distance = x - nearest_x;
    let vertical_distance = y - nearest_y;

    horizontal_distance.mul_add(horizontal_distance, vertical_distance * vertical_distance)
        <= radius * radius
}
