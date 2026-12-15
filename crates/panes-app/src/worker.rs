//! A single owner keeps native handles and history on one thread. Never hold
//! a queue lock during native calls or wait for a command from the tray.
use panes_core::LayoutConfig;
use panes_platform::{
    CommandInvocation, CommandSource, MAX_PENDING_HOTKEY_PRESSES, NativePlatform,
};
use panes_runtime::CommandExecutor;
use std::sync::mpsc::{TrySendError, sync_channel};

pub fn start<P: NativePlatform + 'static>(
    create: fn() -> P,
    layout: LayoutConfig,
) -> impl FnMut(CommandInvocation, usize) {
    let (sender, receiver) = sync_channel(MAX_PENDING_HOTKEY_PRESSES);
    std::thread::Builder::new()
        .name("window-commands".into())
        .spawn(move || {
            let mut executor = CommandExecutor::new(create(), layout);
            let trace = std::env::var_os("PANES_TRACE_LATENCY").is_some();
            while let Ok(first) = receiver.recv() {
                let batch = std::iter::once(first)
                    .chain(receiver.try_iter())
                    .take(MAX_PENDING_HOTKEY_PRESSES);
                // Collect before executing so a continuous stream cannot starve a run.
                for (invocation, repeats) in runs(batch) {
                    let mut execute = || {
                        let start = std::time::Instant::now();
                        let result = executor.execute_repeated(invocation, repeats);
                        if trace {
                            eprintln!(
                                "event=command_latency command={} repeats={repeats} elapsed_us={}",
                                invocation.command.id(),
                                start.elapsed().as_micros()
                            );
                        }
                        if let Err(error) = result {
                            super::report_command_failure(invocation, &error);
                        }
                    };
                    #[cfg(target_os = "macos")]
                    objc2::rc::autoreleasepool(|_| execute());
                    #[cfg(not(target_os = "macos"))]
                    execute();
                }
            }
        })
        .expect("start window command worker");

    move |invocation, repeats| {
        for _ in 0..repeats {
            match sender.try_send(invocation) {
                Ok(()) => (),
                Err(TrySendError::Full(_)) => break,
                Err(TrySendError::Disconnected(_)) => {
                    eprintln!("panes window command worker stopped");
                    break;
                }
            }
        }
    }
}

fn runs(batch: impl Iterator<Item = CommandInvocation>) -> Vec<(CommandInvocation, usize)> {
    let mut pending = Vec::new();
    for invocation in batch {
        match pending.last_mut() {
            Some((last, count))
                if invocation.source == CommandSource::Keyboard && *last == invocation =>
            {
                *count += 1
            }
            _ => pending.push((invocation, 1)),
        }
    }
    pending
}

#[test]
fn merges_only_adjacent_keypresses() {
    let key = CommandInvocation {
        command: panes_core::Command::LeftHalf,
        source: CommandSource::Keyboard,
    };
    let menu = CommandInvocation {
        source: CommandSource::Menu,
        ..key
    };
    assert_eq!(
        runs([key, key, menu, menu, key].into_iter()),
        [(key, 2), (menu, 1), (menu, 1), (key, 1)]
    );
}
