//! Run with cargo bench -p panes-runtime --bench commands.
//! For native execution times run PANES_TRACE_LATENCY=1 cargo run --release -p panes-app
//! and invoke commands from the tray or keyboard.
use panes_core::{Command, MAX_TRACKED_WINDOWS, Point, Rect, WindowHistory, WindowId};
use panes_platform::{
    CommandInvocation, CommandSource, HotkeyBinding, MenuEntry, NativePlatform, PendingHotkeys,
    PlatformResult, ScreenId, ScreenInfo, WindowInfo,
};
use panes_runtime::CommandExecutor;
use std::{cell::Cell, hint::black_box, time::Instant};

struct Desktop(Cell<Rect>);
impl NativePlatform for Desktop {
    fn platform_name(&self) -> &'static str {
        "benchmark"
    }
    fn cursor_position(&self) -> PlatformResult<Point> {
        Ok(Point::new(0., 0.))
    }
    fn screens(&self) -> PlatformResult<Vec<ScreenInfo>> {
        Ok((0..4)
            .map(|index| {
                let frame = Rect::new(index as f64 * 1920., 0., 1920., 1080.);
                ScreenInfo {
                    id: ScreenId(index),
                    name: String::new(),
                    frame,
                    work_area: frame,
                }
            })
            .collect())
    }
    fn front_window(&self) -> PlatformResult<Option<WindowInfo>> {
        Ok(Some(WindowInfo {
            id: WindowId(1),
            app_id: "bench".into(),
            app_generation: 1,
            title: String::new(),
            rect: self.0.get(),
            is_resizable: true,
            is_hidden: false,
            is_minimized: false,
            is_fullscreen: false,
        }))
    }
    fn set_window_rect(&self, _: WindowId, rect: Rect) -> PlatformResult<Rect> {
        self.0.set(rect);
        Ok(rect)
    }
    fn register_hotkeys(&mut self, _: &[HotkeyBinding]) -> PlatformResult<()> {
        unreachable!()
    }
    fn show_tray_menu(&mut self, _: &[MenuEntry]) -> PlatformResult<()> {
        unreachable!()
    }
}

fn measure<T>(name: &str, mut operation: impl FnMut(usize) -> T) {
    let iterations = 50_000;
    let start = Instant::now();
    for i in 0..iterations {
        black_box(operation(i));
    }
    println!(
        "{name}: {:.1} ns/op",
        start.elapsed().as_nanos() as f64 / iterations as f64
    );
}

fn main() {
    let rect = Rect::new(100., 100., 600., 400.);
    let mut history = WindowHistory::default();
    for id in 0..MAX_TRACKED_WINDOWS {
        history.set_restore_rect(WindowId(id as u64), rect);
    }
    measure("full history", |i| {
        history.record_command(
            WindowId((i % MAX_TRACKED_WINDOWS) as u64),
            Command::Center,
            rect,
        )
    });
    let mut keys = PendingHotkeys::default();
    measure("64 hotkeys", |_| {
        for _ in 0..64 {
            keys.enqueue(1);
        }
        keys.drain()
    });
    let mut executor = CommandExecutor::with_default_config(Desktop(Cell::new(rect)));
    for repeats in [1, 16] {
        measure(&format!("four displays, {repeats} presses"), |i| {
            executor
                .execute_repeated(
                    CommandInvocation {
                        command: if i % 16 < 8 {
                            Command::RightHalf
                        } else {
                            Command::LeftHalf
                        },
                        source: CommandSource::Keyboard,
                    },
                    repeats,
                )
                .unwrap()
        });
    }
}
