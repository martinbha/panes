//! A single owner keeps native handles and history on one thread. Never hold
//! a queue lock during native calls or wait for a command from the tray.
use panes_core::LayoutConfig;
use panes_platform::{
    CommandInvocation, CommandSource, MAX_PENDING_HOTKEY_PRESSES, NativePlatform,
};
use panes_runtime::CommandExecutor;
use std::{
    sync::{
        Arc, Mutex,
        mpsc::{TrySendError, sync_channel},
    },
    time::Instant,
};

struct Run {
    invocation: CommandInvocation,
    repeats: usize,
    queued: Option<Instant>,
}

#[derive(Default)]
struct Pending {
    runs: Vec<Run>,
    presses: usize,
}

impl Pending {
    fn push(&mut self, invocation: CommandInvocation, repeats: usize, trace: bool) -> bool {
        let count = repeats.min(MAX_PENDING_HOTKEY_PRESSES - self.presses);
        if count == 0 {
            return false;
        }
        self.presses += count;
        if let Some(last) = self.runs.last_mut() {
            if invocation.source == CommandSource::Keyboard && last.invocation == invocation {
                last.repeats += count;
                return false;
            }
        }
        self.runs.push(Run {
            invocation,
            repeats: count,
            queued: trace.then(Instant::now),
        });
        self.runs.len() == 1
    }
}

pub fn start<P: NativePlatform + 'static>(
    create: fn() -> P,
    layout: LayoutConfig,
) -> impl FnMut(CommandInvocation, usize) {
    let (sender, receiver) = sync_channel(1);
    let queue = Arc::new(Mutex::new(Pending::default()));
    let pending = Arc::clone(&queue);
    let trace = std::env::var_os("PANES_TRACE_LATENCY").is_some();
    std::thread::Builder::new()
        .name("window-commands".into())
        .spawn(move || {
            let mut executor = CommandExecutor::new(create(), layout);
            while receiver.recv().is_ok() {
                let batch = std::mem::take(&mut *pending.lock().unwrap());
                for Run { invocation, repeats, queued } in batch.runs {
                    let mut execute = || {
                        let started = queued.map(|_| Instant::now());
                        let result = executor.execute_repeated(invocation, repeats);
                        if let (Some(queued), Some(started)) = (queued, started) {
                            eprintln!(
                                "event=command_latency command={} repeats={repeats} queue_us={} execution_us={} total_us={}",
                                invocation.command.id(),
                                started.duration_since(queued).as_micros(),
                                started.elapsed().as_micros(),
                                queued.elapsed().as_micros()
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
        let wake = queue.lock().unwrap().push(invocation, repeats, trace);
        if wake && matches!(sender.try_send(()), Err(TrySendError::Disconnected(_))) {
            eprintln!("panes window command worker stopped");
        }
    }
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
    let mut pending = Pending::default();
    assert!(pending.push(key, 4, false));
    for invocation in [key, menu, menu, key] {
        assert!(!pending.push(invocation, 1, false));
    }
    assert_eq!(
        pending
            .runs
            .iter()
            .map(|r| (r.invocation, r.repeats))
            .collect::<Vec<_>>(),
        [(key, 5), (menu, 1), (menu, 1), (key, 1)]
    );
    assert!(!pending.push(key, usize::MAX, false));
    assert_eq!(pending.presses, MAX_PENDING_HOTKEY_PRESSES);
    assert!(!pending.push(menu, 1, false));
    assert_eq!(pending.runs.len(), 4);
}
