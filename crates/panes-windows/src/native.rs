use std::{cell::RefCell, collections::HashMap, fmt::Display, mem::size_of, sync::Once};

use panes_core::{Command, CommandCategory, Point, Rect, WindowId};
use panes_platform::desktop::{self, ICON_SIZE, RegisteredHotkeys, command_menu_id};
use panes_platform::{
    CommandInvocation, HotkeyBinding, LaunchAtLoginStatus, MenuEntry, NativePlatform,
    PlatformError, PlatformResult, ScreenId, ScreenInfo, WindowInfo, align_constrained_rect,
    startup_login_status, toggle_login_status,
};
use tao::{
    event::{Event, StartCause},
    event_loop::{ControlFlow, EventLoopBuilder},
};
use tray_icon::{
    Icon, TrayIcon, TrayIconBuilder,
    menu::{
        CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem, Submenu,
        accelerator::Accelerator,
    },
};
use windows::{
    Win32::{
        Foundation::{CloseHandle, FILETIME, HWND, LPARAM, POINT, RECT},
        Graphics::Gdi::{
            EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTONEAREST,
            MONITORINFO, MONITORINFOEXW, MonitorFromRect, MonitorFromWindow,
        },
        System::Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
        UI::{
            HiDpi::{
                DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE,
                DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
            },
            WindowsAndMessaging::{
                GetCursorPos, GetDesktopWindow, GetForegroundWindow, GetShellWindow, GetWindowInfo,
                GetWindowRect, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId,
                IsIconic, IsWindow, IsWindowVisible, IsZoomed, MONITORINFOF_PRIMARY, SW_RESTORE,
                SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER,
                SetWindowPos, ShowWindow, WINDOWINFO, WS_CHILD, WS_EX_TOOLWINDOW, WS_THICKFRAME,
            },
        },
    },
    core::BOOL,
};

use crate::coordinates::{frame_changes, rect_from_edges, rounded_i32};
use panes_platform::CoordinateSpace;

const QUIT_MENU_ID: &str = "panes.quit";
const LAUNCH_AT_LOGIN_MENU_ID: &str = "panes.launch-at-login";

pub struct WindowsPlatform {
    tray: Option<TrayState>,
    hotkeys: Option<RegisteredHotkeys>,
    coordinate_space: RefCell<Option<CoordinateSpace>>,
}

impl WindowsPlatform {
    #[must_use]
    pub fn new() -> Self {
        enable_per_monitor_dpi_awareness();
        Self {
            tray: None,
            hotkeys: None,
            coordinate_space: RefCell::new(None),
        }
    }

    fn invocation_for_menu_id(&self, menu_id: &MenuId) -> Option<CommandInvocation> {
        desktop::menu_invocation(&self.tray.as_ref()?.command_by_menu_id, menu_id.as_ref())
    }

    fn invocation_for_hotkey_id(&self, id: u32) -> Option<CommandInvocation> {
        self.hotkeys.as_ref()?.invocation(id)
    }

    fn set_launch_at_login_status(&self, status: LaunchAtLoginStatus) {
        let Some(tray) = &self.tray else {
            return;
        };
        let (text, enabled, checked) = launch_at_login_menu_item_state(status);
        tray.launch_at_login_item.set_text(text);
        tray.launch_at_login_item.set_enabled(enabled);
        tray.launch_at_login_item.set_checked(checked);
    }
}

impl Default for WindowsPlatform {
    fn default() -> Self {
        Self::new()
    }
}

impl NativePlatform for WindowsPlatform {
    fn platform_name(&self) -> &'static str {
        "windows"
    }

    fn cursor_position(&self) -> PlatformResult<Point> {
        let space = self.coordinate_space()?;
        let mut point = POINT::default();
        // SAFETY: `point` points to initialized writable storage for the documented Win32 call.
        unsafe { GetCursorPos(&mut point) }
            .map_err(|error| native_error("failed to read Windows cursor position", error))?;

        Ok(space.native_point_to_panes(Point::new(f64::from(point.x), f64::from(point.y))))
    }

    fn screens(&self) -> PlatformResult<Vec<ScreenInfo>> {
        self.read_screens(true)
    }

    fn command_screens(&self) -> PlatformResult<Vec<ScreenInfo>> {
        self.read_screens(false)
    }

    fn front_window(&self) -> PlatformResult<Option<WindowInfo>> {
        self.read_foreground(true)
    }

    fn command_window(&self) -> PlatformResult<Option<WindowInfo>> {
        self.read_foreground(false)
    }

    fn set_window_rect(&self, window_id: WindowId, rect: Rect) -> PlatformResult<Rect> {
        let space = self.coordinate_space()?;
        let result = (|| {
            let window = window_from_id(window_id)?;
            let mut info = candidate_window(window)?.ok_or(PlatformError::Unsupported(
                "Windows desktop, shell, child, and tool windows cannot be moved",
            ))?;
            if !unsafe { IsWindowVisible(window).as_bool() } {
                return Err(PlatformError::Unsupported(
                    "hidden Windows windows cannot be moved",
                ));
            }
            if unsafe { IsIconic(window).as_bool() } {
                return Err(PlatformError::Unsupported(
                    "minimized Windows windows cannot be moved",
                ));
            }
            // A maximized window ignores ordinary sizing. Restore it before
            // reading constrained dimensions so alignment uses the actual
            // normal-placement size.
            // SAFETY: `window` was validated immediately above.
            if unsafe { IsZoomed(window).as_bool() } {
                // ShowWindow's return value reports the prior visibility
                // state, not success.
                let _ = unsafe { ShowWindow(window, SW_RESTORE) };
                info = native_window_info(window)?;
            }

            let before = rect_from_win32(info.rcWindow);
            let current = space.native_rect_to_panes(before);
            let is_resizable = info.dwStyle.contains(WS_THICKFRAME);
            let target = if is_resizable {
                rect
            } else {
                let work_area = destination_work_area(space, rect)?;
                align_constrained_rect(current, rect, work_area)
            };
            let (x, y, width, height) = native_rect(space.panes_rect_to_native(target))?;

            // Compare in native pixels after rounding and restoring maximized windows.
            let (moving, resizing) = frame_changes(before, (x, y, width, height), is_resizable);
            if !moving && !resizing {
                return Ok(current);
            }
            let mut flags = SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_NOZORDER;
            if !moving {
                flags |= SWP_NOMOVE;
            }
            if !resizing {
                flags |= SWP_NOSIZE;
            }

            // SAFETY: `window` is valid and the integer coordinates were range checked above.
            unsafe { SetWindowPos(window, None, x, y, width, height, flags) }
                .map_err(|error| native_error("failed to move or resize Windows window", error))?;

            window_rect(window, space)
        })();
        self.coordinate_space.take();
        result
    }

    fn register_hotkeys(&mut self, bindings: &[HotkeyBinding]) -> PlatformResult<()> {
        self.hotkeys = Some(RegisteredHotkeys::register(bindings)?);
        Ok(())
    }

    fn show_tray_menu(&mut self, entries: &[MenuEntry]) -> PlatformResult<()> {
        let status = self
            .launch_at_login_status()
            .unwrap_or(LaunchAtLoginStatus::Unavailable);
        self.show_tray_menu_with_launch_status(entries, status)
    }

    fn launch_at_login_status(&self) -> PlatformResult<LaunchAtLoginStatus> {
        crate::launch_at_login::status()
    }

    fn set_launch_at_login(&self, enabled: bool) -> PlatformResult<()> {
        crate::launch_at_login::set_enabled(enabled)
    }
}

impl WindowsPlatform {
    fn show_tray_menu_with_launch_status(
        &mut self,
        entries: &[MenuEntry],
        launch_at_login_status: LaunchAtLoginStatus,
    ) -> PlatformResult<()> {
        let (menu, command_by_menu_id, launch_at_login_item) =
            build_tray_menu(entries, launch_at_login_status)?;
        let tray_icon = TrayIconBuilder::new()
            .with_tooltip("panes")
            .with_icon(panes_icon()?)
            .with_menu(Box::new(menu.clone()))
            .build()
            .map_err(|error| native_error("failed to build Windows tray icon", error))?;

        self.tray = Some(TrayState {
            _tray_icon: tray_icon,
            _menu: menu,
            command_by_menu_id,
            launch_at_login_item,
        });
        Ok(())
    }

    fn read_foreground(&self, include_title: bool) -> PlatformResult<Option<WindowInfo>> {
        // SAFETY: this reads the system foreground window without dereferencing application memory.
        let window = unsafe { GetForegroundWindow() };
        let Some(info) = candidate_window(window)? else {
            return Ok(None);
        };

        Ok(Some(window_info(
            window,
            &info,
            self.coordinate_space()?,
            include_title,
        )))
    }

    fn read_screens(&self, include_names: bool) -> PlatformResult<Vec<ScreenInfo>> {
        let (space, screens) = native_screens(include_names)?;
        self.coordinate_space.replace(Some(space));
        Ok(screens)
    }

    fn coordinate_space(&self) -> PlatformResult<CoordinateSpace> {
        if let Some(space) = *self.coordinate_space.borrow() {
            return Ok(space);
        }

        let (space, _) = native_screens(false)?;
        self.coordinate_space.replace(Some(space));
        Ok(space)
    }
}

/// Runs the Windows tray and global-hotkey message loop without creating an
/// application window. Each command is forwarded to `handle_command`, with
/// consecutive queued hotkeys coalesced into one native frame update.
pub fn run_keyboard_menu_app_with_handler<F, G>(
    menu_entries: Vec<MenuEntry>,
    hotkey_bindings: Vec<HotkeyBinding>,
    launch_at_login: Option<bool>,
    mut handle_command: F,
    mut persist_launch_at_login: G,
) -> !
where
    F: FnMut(CommandInvocation, usize) + 'static,
    G: FnMut(bool) -> Result<(), String> + 'static,
{
    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    MenuEvent::set_event_handler(Some(move |event| {
        let _ = proxy.send_event(UserEvent::Menu(event));
    }));

    let proxy = event_loop.create_proxy();
    let pending_hotkeys = desktop::listen(move || {
        let _ = proxy.send_event(UserEvent::HotkeysReady);
    });

    let mut platform = WindowsPlatform::new();
    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;

        match event {
            Event::NewEvents(StartCause::Init) => {
                let launch_status = startup_login_status(&platform, launch_at_login);
                if let Err(error) = platform
                    .show_tray_menu_with_launch_status(&menu_entries, launch_status)
                    .and_then(|()| platform.register_hotkeys(&hotkey_bindings))
                {
                    eprintln!("panes failed to start the Windows input runtime: {error:?}");
                    *control_flow = ControlFlow::Exit;
                }
            }
            Event::UserEvent(UserEvent::Menu(event)) => {
                if event.id() == QUIT_MENU_ID {
                    *control_flow = ControlFlow::Exit;
                    return;
                }

                if event.id() == LAUNCH_AT_LOGIN_MENU_ID {
                    platform.set_launch_at_login_status(toggle_login_status(
                        &platform,
                        &mut persist_launch_at_login,
                    ));
                    return;
                }

                if let Some(invocation) = platform.invocation_for_menu_id(event.id()) {
                    handle_command(invocation, 1);
                }
            }
            Event::UserEvent(UserEvent::HotkeysReady) => {
                let runs = pending_hotkeys
                    .lock()
                    .map(|mut queue| queue.drain())
                    .unwrap_or_default();
                for (id, repeats) in runs {
                    if let Some(invocation) = platform.invocation_for_hotkey_id(id) {
                        handle_command(invocation, repeats);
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
    command_by_menu_id: HashMap<String, Command>,
    launch_at_login_item: CheckMenuItem,
}

#[derive(Debug)]
enum UserEvent {
    Menu(MenuEvent),
    HotkeysReady,
}

fn build_tray_menu(
    entries: &[MenuEntry],
    launch_at_login_status: LaunchAtLoginStatus,
) -> PlatformResult<(Menu, HashMap<String, Command>, CheckMenuItem)> {
    let menu = Menu::new();
    let mut command_by_menu_id = HashMap::with_capacity(entries.len());

    let (launch_text, launch_enabled, launch_checked) =
        launch_at_login_menu_item_state(launch_at_login_status);
    let launch_at_login_item = CheckMenuItem::with_id(
        LAUNCH_AT_LOGIN_MENU_ID,
        launch_text,
        launch_enabled,
        launch_checked,
        None,
    );
    menu.append(&launch_at_login_item)
        .map_err(|error| native_error("failed to append launch-at-login menu item", error))?;
    menu.append(&PredefinedMenuItem::separator())
        .map_err(|error| native_error("failed to append menu separator", error))?;

    for category in CommandCategory::ALL {
        let submenu = Submenu::new(category.label(), true);
        let mut has_items = false;

        for entry in entries
            .iter()
            .filter(|entry| entry.command.category() == *category)
        {
            let menu_id = command_menu_id(entry.command);
            let accelerator = entry
                .accelerator
                .as_deref()
                .and_then(|accelerator| accelerator.parse::<Accelerator>().ok());
            let item = MenuItem::with_id(menu_id.clone(), &entry.label, true, accelerator);
            submenu.append(&item).map_err(|error| {
                native_error(
                    format!("failed to append {} menu item", entry.command.label()),
                    error,
                )
            })?;
            command_by_menu_id.insert(menu_id, entry.command);
            has_items = true;
        }

        if has_items {
            menu.append(&submenu).map_err(|error| {
                native_error(
                    format!("failed to append {} submenu", category.label()),
                    error,
                )
            })?;
        }
    }

    menu.append(&PredefinedMenuItem::separator())
        .map_err(|error| native_error("failed to append menu separator", error))?;
    menu.append(&MenuItem::with_id(QUIT_MENU_ID, "Quit Panes", true, None))
        .map_err(|error| native_error("failed to append quit menu item", error))?;

    Ok((menu, command_by_menu_id, launch_at_login_item))
}

fn launch_at_login_menu_item_state(status: LaunchAtLoginStatus) -> (&'static str, bool, bool) {
    match status {
        LaunchAtLoginStatus::Disabled | LaunchAtLoginStatus::Stale => {
            ("Launch at Login", true, false)
        }
        LaunchAtLoginStatus::Enabled => ("Launch at Login", true, true),
        LaunchAtLoginStatus::RequiresApproval => {
            ("Launch at Login (Approval Required)", true, true)
        }
        LaunchAtLoginStatus::Unavailable => ("Launch at Login (Unavailable)", false, false),
    }
}

fn panes_icon() -> PlatformResult<Icon> {
    Icon::from_rgba(
        desktop::icon_pixels([41, 128, 185]),
        ICON_SIZE as u32,
        ICON_SIZE as u32,
    )
    .map_err(|error| native_error("failed to create tray icon", error))
}

#[derive(Default)]
struct MonitorCollector {
    include_names: bool,
    space: Option<CoordinateSpace>,
    screens: Vec<ScreenInfo>,
    error: Option<PlatformError>,
}

fn native_screens(include_names: bool) -> PlatformResult<(CoordinateSpace, Vec<ScreenInfo>)> {
    let mut collector = MonitorCollector {
        include_names,
        ..MonitorCollector::default()
    };
    // SAFETY: the callback receives the valid pointer to `collector` for the duration of this
    // synchronous enumeration, and does not retain it.
    let result = unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(collect_monitor),
            LPARAM(&mut collector as *mut MonitorCollector as isize),
        )
    };

    if let Some(error) = collector.error {
        return Err(error);
    }
    if !result.as_bool() {
        return Err(native_error(
            "failed to enumerate Windows monitors",
            windows::core::Error::from_win32(),
        ));
    }
    if collector.screens.is_empty() {
        return Err(PlatformError::NotFound("no Windows monitors found"));
    }

    // The primary monitor can appear anywhere in the enumeration.
    let space = collector
        .space
        .ok_or(PlatformError::NotFound("Windows primary monitor not found"))?;
    for screen in &mut collector.screens {
        screen.frame = space.native_rect_to_panes(screen.frame);
        screen.work_area = space.native_rect_to_panes(screen.work_area);
    }
    Ok((space, collector.screens))
}

fn destination_work_area(space: CoordinateSpace, rect: Rect) -> PlatformResult<Rect> {
    let (x, y, width, height) = native_rect(space.panes_rect_to_native(rect))?;
    let right = x
        .checked_add(width)
        .ok_or_else(native_coordinate_overflow)?;
    let bottom = y
        .checked_add(height)
        .ok_or_else(native_coordinate_overflow)?;
    let native_target = RECT {
        left: x,
        top: y,
        right,
        bottom,
    };
    // SAFETY: `native_target` remains valid for the duration of this read-only
    // monitor lookup.
    let monitor = unsafe { MonitorFromRect(&raw const native_target, MONITOR_DEFAULTTONEAREST) };
    if monitor.0.is_null() {
        return Err(PlatformError::NotFound(
            "Windows destination monitor not found",
        ));
    }

    let info = monitor_info(monitor, false)?.monitorInfo;
    Ok(space.native_rect_to_panes(rect_from_win32(info.rcWork)))
}

fn native_coordinate_overflow() -> PlatformError {
    PlatformError::Native(
        "Windows window rectangle is outside the native coordinate range".to_owned(),
    )
}

unsafe extern "system" fn collect_monitor(
    monitor: HMONITOR,
    _device_context: HDC,
    _clip_rect: *mut RECT,
    data: LPARAM,
) -> BOOL {
    // SAFETY: EnumDisplayMonitors passes the unique collector pointer synchronously.
    let collector = unsafe { &mut *(data.0 as *mut MonitorCollector) };
    let info = match monitor_info(monitor, collector.include_names) {
        Ok(info) => info,
        Err(error) => {
            collector.error = Some(error);
            return false.into();
        }
    };
    let frame = rect_from_win32(info.monitorInfo.rcMonitor);
    if info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0 {
        collector.space = Some(CoordinateSpace::from_primary_frame(frame));
    }
    let name = if collector.include_names {
        let end = info
            .szDevice
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(info.szDevice.len());
        String::from_utf16_lossy(&info.szDevice[..end])
    } else {
        String::new()
    };
    collector.screens.push(ScreenInfo {
        id: ScreenId(monitor.0 as usize as u64),
        name,
        frame,
        work_area: rect_from_win32(info.monitorInfo.rcWork),
    });
    true.into()
}

fn monitor_info(monitor: HMONITOR, include_name: bool) -> PlatformResult<MONITORINFOEXW> {
    let mut info = MONITORINFOEXW::default();
    // GetMonitorInfoW uses cbSize to decide whether to retrieve the device name.
    info.monitorInfo.cbSize = if include_name {
        size_of::<MONITORINFOEXW>() as u32
    } else {
        size_of::<MONITORINFO>() as u32
    };
    // SAFETY: `info` has the required cbSize and is valid writable storage for GetMonitorInfoW.
    if !unsafe {
        GetMonitorInfoW(
            monitor,
            &mut info as *mut MONITORINFOEXW as *mut MONITORINFO,
        )
    }
    .as_bool()
    {
        return Err(native_error(
            "failed to read Windows monitor information",
            windows::core::Error::from_win32(),
        ));
    }

    Ok(info)
}

fn window_info(
    window: HWND,
    info: &WINDOWINFO,
    space: CoordinateSpace,
    include_title: bool,
) -> WindowInfo {
    let mut process_id = 0;
    // SAFETY: `window` is returned by GetForegroundWindow and `process_id` is writable storage.
    unsafe { GetWindowThreadProcessId(window, Some(&mut process_id)) };

    let bounds = info.rcWindow;
    WindowInfo {
        id: WindowId(window.0 as usize as u64),
        app_id: format!("pid:{process_id}"),
        app_generation: process_generation(process_id),
        title: if include_title {
            window_title(window)
        } else {
            String::new()
        },
        rect: space.native_rect_to_panes(rect_from_win32(bounds)),
        is_resizable: info.dwStyle.contains(WS_THICKFRAME),
        // The runtime turns these states into clear unsupported-window errors rather than trying
        // to move a window the operating system or application has made unavailable.
        is_minimized: unsafe { IsIconic(window).as_bool() },
        is_hidden: !unsafe { IsWindowVisible(window).as_bool() },
        is_fullscreen: is_fullscreen_window(window, bounds),
    }
}

fn process_generation(process_id: u32) -> u64 {
    // Creation time distinguishes separate lifetimes when Windows reuses a
    // process id. Protected processes may deny even limited query access; the
    // pid remains the best available fallback in that case.
    let Ok(process) =
        (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process_id) })
    else {
        return u64::from(process_id);
    };
    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    let result =
        unsafe { GetProcessTimes(process, &mut creation, &mut exit, &mut kernel, &mut user) };
    // SAFETY: `process` is an owned handle returned by OpenProcess above.
    let _ = unsafe { CloseHandle(process) };

    result.map_or(u64::from(process_id), |()| {
        (u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime)
    })
}

fn is_fullscreen_window(window: HWND, window_rect: RECT) -> bool {
    // Maximized windows are intentionally supported: `set_window_rect` restores them before
    // applying a frame. Borderless fullscreen windows cover the monitor without being zoomed.
    if unsafe { IsZoomed(window).as_bool() } {
        return false;
    }

    let monitor = unsafe { MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST) };
    if monitor.0.is_null() {
        return false;
    }

    monitor_info(monitor, false).is_ok_and(|info| info.monitorInfo.rcMonitor == window_rect)
}

// Read fresh bounds and both style words together, including when
// revalidating the handle immediately before a move.
fn candidate_window(window: HWND) -> PlatformResult<Option<WINDOWINFO>> {
    // SAFETY: compare opaque handles without accessing window memory.
    if window.0.is_null() || unsafe { window == GetDesktopWindow() || window == GetShellWindow() } {
        return Ok(None);
    }
    let info = native_window_info(window)?;
    if info.dwStyle.contains(WS_CHILD) || info.dwExStyle.contains(WS_EX_TOOLWINDOW) {
        return Ok(None);
    }
    Ok(Some(info))
}

fn native_window_info(window: HWND) -> PlatformResult<WINDOWINFO> {
    let mut info = WINDOWINFO {
        cbSize: size_of::<WINDOWINFO>() as u32,
        ..WINDOWINFO::default()
    };
    // SAFETY: the buffer has the required cbSize and is writable for this call.
    unsafe { GetWindowInfo(window, &mut info) }.map_err(|error| {
        // SAFETY: IsWindow accepts a potentially stale handle.
        if unsafe { IsWindow(Some(window)).as_bool() } {
            native_error("failed to read Windows window information", error)
        } else {
            PlatformError::NotFound("Windows window no longer exists")
        }
    })?;
    Ok(info)
}

fn window_rect(window: HWND, space: CoordinateSpace) -> PlatformResult<Rect> {
    let mut rect = RECT::default();
    // SAFETY: `rect` is valid writable storage and the caller supplies a valid HWND.
    unsafe { GetWindowRect(window, &mut rect) }
        .map_err(|error| native_error("failed to read Windows window rectangle", error))?;
    Ok(space.native_rect_to_panes(rect_from_win32(rect)))
}

fn window_title(window: HWND) -> String {
    // SAFETY: GetWindowTextLengthW reads only system-managed metadata for this HWND.
    let length = unsafe { GetWindowTextLengthW(window) }.max(0) as usize;
    let mut buffer = vec![0_u16; length + 1];
    // SAFETY: `buffer` has enough writable UTF-16 code units including a terminator.
    let copied = unsafe { GetWindowTextW(window, &mut buffer) }.max(0) as usize;
    String::from_utf16_lossy(&buffer[..copied.min(length)])
}

fn rect_from_win32(rect: RECT) -> Rect {
    rect_from_edges(rect.left, rect.top, rect.right, rect.bottom)
}

fn native_rect(rect: Rect) -> PlatformResult<(i32, i32, i32, i32)> {
    let values = [
        rect.origin.x,
        rect.origin.y,
        rect.size.width,
        rect.size.height,
    ];
    let [Some(x), Some(y), Some(width), Some(height)] = values.map(rounded_i32) else {
        return Err(native_coordinate_overflow());
    };

    if width <= 0 || height <= 0 {
        return Err(PlatformError::Native(
            "Windows window rectangle must have positive dimensions".to_owned(),
        ));
    }

    Ok((x, y, width, height))
}

fn window_from_id(id: WindowId) -> PlatformResult<HWND> {
    if id.0 == 0 {
        return Err(PlatformError::NotFound("Windows window no longer exists"));
    }
    let raw = usize::try_from(id.0).map_err(|_| {
        PlatformError::NotFound("Windows window identifier is not valid on this architecture")
    })?;
    Ok(HWND(raw as *mut _))
}

fn native_error(context: impl Display, error: impl Display) -> PlatformError {
    PlatformError::Native(format!("{context}: {error}"))
}

fn enable_per_monitor_dpi_awareness() {
    static ENABLE_DPI_AWARENESS: Once = Once::new();
    ENABLE_DPI_AWARENESS.call_once(|| {
        // The process may already have a DPI context (for example when panes is hosted by
        // another GUI runtime). That failure is harmless: keep the existing context.
        // SAFETY: both calls only configure the current process before any panes windows exist.
        unsafe {
            if SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).is_err() {
                let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_at_login_menu_item_reflects_native_status() {
        assert_eq!(
            launch_at_login_menu_item_state(LaunchAtLoginStatus::Disabled),
            ("Launch at Login", true, false)
        );
        assert_eq!(
            launch_at_login_menu_item_state(LaunchAtLoginStatus::Enabled),
            ("Launch at Login", true, true)
        );
        assert_eq!(
            launch_at_login_menu_item_state(LaunchAtLoginStatus::Stale),
            ("Launch at Login", true, false)
        );
        assert_eq!(
            launch_at_login_menu_item_state(LaunchAtLoginStatus::Unavailable),
            ("Launch at Login (Unavailable)", false, false)
        );
    }

    #[test]
    fn process_generation_uses_the_current_process_creation_time() {
        let process_id = std::process::id();

        assert_ne!(process_generation(process_id), u64::from(process_id));
    }

    #[test]
    fn window_snapshot_matches_native_bounds_and_filters_tool_windows() {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW,
        };
        use windows::core::w;

        for style in [WINDOW_EX_STYLE::default(), WS_EX_TOOLWINDOW] {
            // SAFETY: use a hidden, thread-owned window of a built-in Win32 class.
            let window = unsafe {
                CreateWindowExW(
                    style,
                    w!("STATIC"),
                    w!("Panes test"),
                    WS_OVERLAPPEDWINDOW,
                    10,
                    20,
                    400,
                    300,
                    None,
                    None,
                    None,
                    None,
                )
            }
            .unwrap();
            let candidate = candidate_window(window);
            let mut bounds = RECT::default();
            // SAFETY: the handle belongs to this thread and bounds is writable.
            let read = unsafe { GetWindowRect(window, &mut bounds) };
            // SAFETY: release the test window before checking the results.
            unsafe { DestroyWindow(window) }.unwrap();
            read.unwrap();
            if style == WS_EX_TOOLWINDOW {
                assert!(candidate.unwrap().is_none());
            } else {
                let info = candidate.unwrap().unwrap();
                assert_eq!(info.rcWindow, bounds);
                assert!(info.dwStyle.contains(WS_THICKFRAME));
            }
        }
    }
}
