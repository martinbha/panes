use std::{
    cell::RefCell,
    collections::HashMap,
    ffi::c_void,
    mem::{MaybeUninit, size_of},
    sync::{
        Mutex, TryLockError,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use accessibility::{AXAttribute, AXUIElement, Error as AccessibilityError};
use accessibility_sys::{
    AXError, AXUIElementGetPid, AXUIElementSetAttributeValue, AXValueCreate, AXValueGetType,
    AXValueGetTypeID, AXValueGetValue, AXValueRef, error_string, kAXErrorAPIDisabled,
    kAXErrorAttributeUnsupported, kAXErrorNoValue, kAXFloatingWindowSubrole,
    kAXFocusedApplicationAttribute, kAXMinimizedAttribute, kAXPositionAttribute, kAXRoleAttribute,
    kAXSizeAttribute, kAXSubroleAttribute, kAXSystemDialogSubrole, kAXSystemFloatingWindowSubrole,
    kAXValueTypeCGPoint, kAXValueTypeCGSize, kAXWindowRole, pid_t,
};
use core_foundation::{
    array::CFArray,
    base::{CFType, CFTypeRef, TCFType},
    boolean::CFBoolean,
    string::CFString,
};
use core_graphics::geometry::{CGPoint, CGSize};
use objc2_app_kit::{NSRunningApplication, NSWorkspace};
use panes_core::{RecentWindows, Rect, WindowId};
use panes_platform::{PlatformError, PlatformResult, ScreenId, WindowInfo, align_constrained_rect};

use crate::{accessibility_authorization, coordinates::CoordinateSpace};

const AX_ENHANCED_USER_INTERFACE_ATTRIBUTE: &str = "AXEnhancedUserInterface";
const AX_FULL_SCREEN_ATTRIBUTE: &str = "AXFullScreen";

#[derive(Default)]
pub(crate) struct WindowCache {
    state: RefCell<WindowCacheState>,
}

#[derive(Default)]
struct WindowCacheState {
    next_id: u64,
    windows: HashMap<WindowId, AXUIElement>,
    recent_windows: RecentWindows,
}

impl WindowCache {
    pub(crate) fn remember(&self, id: WindowId, window: AXUIElement) {
        let mut state = self.state.borrow_mut();
        state.windows.insert(id, window);
        touch_cached_window(&mut state, id);
    }

    pub(crate) fn get(&self, id: WindowId) -> Option<AXUIElement> {
        let mut state = self.state.borrow_mut();
        let window = state.windows.get(&id).cloned();
        if window.is_some() {
            touch_cached_window(&mut state, id);
        }
        window
    }

    pub(crate) fn forget(&self, id: WindowId) {
        let mut state = self.state.borrow_mut();
        state.windows.remove(&id);
        state.recent_windows.remove(id);
    }

    /// AXUIElements that refer to the same window compare CFEqual, so a hit
    /// here preserves the window identity across successive accessibility
    /// reads.
    fn id_for(&self, window: &AXUIElement) -> WindowId {
        let mut state = self.state.borrow_mut();
        if let Some((&id, _)) = state.windows.iter().find(|(_, cached)| *cached == window) {
            return id;
        }
        // An equivalent AX object may replace the original and release its address.
        state.next_id += 1;
        WindowId(state.next_id)
    }
}

fn touch_cached_window(state: &mut WindowCacheState, id: WindowId) {
    if let Some(evicted) = state.recent_windows.touch(id) {
        state.windows.remove(&evicted);
    }
}

pub(crate) fn front_window_in(
    cache: &WindowCache,
    space: CoordinateSpace,
    include_title: bool,
) -> PlatformResult<Option<WindowInfo>> {
    ensure_accessibility_permission()?;

    // AXFocusedWindow only exists on application elements, so resolve the
    // focused application first; asking the system-wide element for it
    // always fails with kAXErrorAttributeUnsupported.
    let system = AXUIElement::system_wide();
    let _ = system.set_messaging_timeout(1.0);
    let Some(application) = focused_application(&system)? else {
        return Ok(None);
    };
    let _ = application.set_messaging_timeout(1.0);
    let read = |window| window_info(cache, window, space, include_title);
    if let Some(window) = optional_attribute(&application, &AXAttribute::focused_window())? {
        if let Some(info) = read(window)? {
            return Ok(Some(info));
        }
    }

    // Some Chromium PWAs and system windows only expose the application list.
    let Some(windows) = optional_attribute(&application, &AXAttribute::windows())? else {
        return Ok(None);
    };
    for window in &windows {
        if let Some(info) = read(window.clone())? {
            return Ok(Some(info));
        }
    }
    Ok(None)
}

// Never exit halfway through a temporary change to another application's
// accessibility settings. Only hold this gate across AX calls, never AppKit.
static STOPPING: AtomicBool = AtomicBool::new(false);
static FRAME_WRITE: Mutex<()> = Mutex::new(());

pub(crate) fn try_stop_writes() -> bool {
    STOPPING.store(true, Ordering::Release);
    !matches!(FRAME_WRITE.try_lock(), Err(TryLockError::WouldBlock))
}

struct RestoreEnhancedUi(Option<AXUIElement>);

impl Drop for RestoreEnhancedUi {
    fn drop(&mut self) {
        if let Some(application) = &self.0 {
            if let Err(error) = set_enhanced_user_interface(application, true) {
                eprintln!("panes could not restore enhanced UI: {error:?}");
            }
        }
    }
}

/// Callers reject hidden or minimized windows using the `WindowInfo` returned
/// by `front_window`. Frame writes are intentionally best-effort: macOS apps
/// vary in whether they support changing size, position, or both.
pub(crate) fn set_window_rect_in(
    cache: &WindowCache,
    window_id: WindowId,
    rect: Rect,
    space: CoordinateSpace,
    screens: &[panes_platform::ScreenInfo],
    observed: Option<&WindowInfo>,
) -> PlatformResult<Rect> {
    ensure_accessibility_permission()?;
    let window = cache.get(window_id).ok_or(PlatformError::NotFound(
        "macOS window is not cached; read the front window before moving it",
    ))?;

    let requested_native_rect = space.panes_rect_to_native(rect);
    let (current_native_rect, can_resize) = match observed {
        Some(info) => (space.panes_rect_to_native(info.rect), info.is_resizable),
        None => (native_window_rect(&window)?, is_size_settable(&window)),
    };
    let destination_work_area = destination_work_area(space, requested_native_rect, screens);
    let moved_across_displays = screen_id_for_native_rect(space, current_native_rect, screens)
        .zip(screen_id_for_native_rect(
            space,
            requested_native_rect,
            screens,
        ))
        .is_some_and(|(source, destination)| source != destination);

    // Chromium-based apps can enable this application-level accessibility
    // mode, which prevents ordinary window frame updates. Disable it around
    // the write when present and restore the previous state afterwards.
    let _write = FRAME_WRITE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if STOPPING.load(Ordering::Acquire) {
        return Err(PlatformError::Unsupported(
            "window manager is shutting down",
        ));
    }
    if native_rects_match(current_native_rect, requested_native_rect) {
        return Ok(space.native_rect_to_panes(current_native_rect));
    }
    let _restore = RestoreEnhancedUi(temporarily_disable_enhanced_user_interface(&window));
    apply_window_frame(
        &window,
        space,
        current_native_rect,
        requested_native_rect,
        destination_work_area,
        moved_across_displays,
        can_resize,
    )
}

/// Sub-pixel differences come from float round-tripping through the panes
/// coordinate space, never from a real frame change, so treat them as equal
/// and skip the synchronous write.
fn coordinates_match(left: f64, right: f64) -> bool {
    (left - right).abs() < 0.1
}

fn apply_window_frame(
    window: &AXUIElement,
    space: CoordinateSpace,
    current: Rect,
    requested: Rect,
    destination_work_area: Rect,
    moved_across_displays: bool,
    can_resize: bool,
) -> PlatformResult<Rect> {
    let target = if can_resize {
        requested
    } else {
        align_constrained_rect(current, requested, destination_work_area)
    };
    let size_changed = !coordinates_match(current.size.width, target.size.width)
        || !coordinates_match(current.size.height, target.size.height);
    let position_changed = !coordinates_match(current.origin.x, target.origin.x)
        || !coordinates_match(current.origin.y, target.origin.y);
    let mut first_error = None;

    write_window_frame(
        window,
        target,
        can_resize && size_changed,
        position_changed,
        &mut first_error,
    );

    let mut applied = native_window_rect(window)?;
    if moved_across_displays
        && can_resize
        && !coordinates_match(applied.size.height, target.size.height)
    {
        // Retry the complete frame when the destination display's height has
        // not taken yet. A final delayed attempt gives the target app time to
        // process the display transition before sizing it again.
        write_window_frame(window, target, true, true, &mut first_error);
        applied = native_window_rect(window)?;
        if !coordinates_match(applied.size.height, target.size.height) {
            thread::sleep(Duration::from_millis(25));
            write_window_frame(window, target, true, true, &mut first_error);
            applied = native_window_rect(window)?;
        }
    }

    let aligned = align_constrained_rect(applied, requested, destination_work_area);
    if !coordinates_match(applied.origin.x, aligned.origin.x)
        || !coordinates_match(applied.origin.y, aligned.origin.y)
    {
        remember_first_error(
            &mut first_error,
            set_ax_point(
                window,
                kAXPositionAttribute,
                CGPoint::new(aligned.origin.x, aligned.origin.y),
            ),
        );
        applied = native_window_rect(window)?;
    }

    if native_rects_match(applied, current) && !native_rects_match(requested, current) {
        if let Some(error) = first_error {
            return Err(error);
        }
    }

    Ok(space.native_rect_to_panes(applied))
}

fn write_window_frame(
    window: &AXUIElement,
    target: Rect,
    set_size: bool,
    set_position: bool,
    first_error: &mut Option<PlatformError>,
) {
    // macOS can constrain an AXSize update to the display the window is
    // currently on. Resizing before and after the position update lets the
    // destination display apply its own constraints.
    if set_size {
        remember_first_error(
            first_error,
            set_ax_size(
                window,
                kAXSizeAttribute,
                CGSize::new(target.size.width, target.size.height),
            ),
        );
    }
    if set_position {
        remember_first_error(
            first_error,
            set_ax_point(
                window,
                kAXPositionAttribute,
                CGPoint::new(target.origin.x, target.origin.y),
            ),
        );
    }
    if set_size && (set_position || first_error.is_some()) {
        remember_first_error(
            first_error,
            set_ax_size(
                window,
                kAXSizeAttribute,
                CGSize::new(target.size.width, target.size.height),
            ),
        );
    }
}

fn remember_first_error(first_error: &mut Option<PlatformError>, result: PlatformResult<()>) {
    if first_error.is_none() {
        if let Err(error) = result {
            *first_error = Some(error);
        }
    }
}

fn destination_work_area(
    space: CoordinateSpace,
    requested_native_rect: Rect,
    screens: &[panes_platform::ScreenInfo],
) -> Rect {
    let requested_panes_rect = space.native_rect_to_panes(requested_native_rect);

    screens
        .iter()
        .filter_map(|screen| {
            screen
                .work_area
                .intersection(requested_panes_rect)
                .map(|overlap| (screen.work_area, overlap.area()))
        })
        .max_by(|(_, left_area), (_, right_area)| left_area.total_cmp(right_area))
        .map(|(work_area, _)| space.panes_rect_to_native(work_area))
        .unwrap_or(requested_native_rect)
}

fn screen_id_for_native_rect(
    space: CoordinateSpace,
    native_rect: Rect,
    screens: &[panes_platform::ScreenInfo],
) -> Option<ScreenId> {
    let rect = space.native_rect_to_panes(native_rect);

    screens
        .iter()
        .filter_map(|screen| {
            screen
                .frame
                .intersection(rect)
                .map(|overlap| (screen.id, overlap.area()))
        })
        .max_by(|(left_id, left_area), (right_id, right_area)| {
            left_area
                .total_cmp(right_area)
                .then_with(|| right_id.0.cmp(&left_id.0))
        })
        .map(|(id, _)| id)
}

fn native_rects_match(left: Rect, right: Rect) -> bool {
    coordinates_match(left.origin.x, right.origin.x)
        && coordinates_match(left.origin.y, right.origin.y)
        && coordinates_match(left.size.width, right.size.width)
        && coordinates_match(left.size.height, right.size.height)
}

fn temporarily_disable_enhanced_user_interface(window: &AXUIElement) -> Option<AXUIElement> {
    let application = AXUIElement::application(element_pid(window).ok()?);
    let _ = application.set_messaging_timeout(1.0);

    if optional_custom_cf_boolean(&application, AX_ENHANCED_USER_INTERFACE_ATTRIBUTE)
        .ok()
        .flatten()
        == Some(true)
        && set_enhanced_user_interface(&application, false).is_ok()
    {
        Some(application)
    } else {
        None
    }
}

fn set_enhanced_user_interface(application: &AXUIElement, enabled: bool) -> PlatformResult<()> {
    let attribute = AXAttribute::<CFType>::new(&CFString::from_static_string(
        AX_ENHANCED_USER_INTERFACE_ATTRIBUTE,
    ));
    let value = if enabled {
        CFBoolean::true_value()
    } else {
        CFBoolean::false_value()
    };

    application
        .set_attribute(&attribute, value.as_CFType())
        .map_err(|error| map_accessibility_error("failed to set macOS enhanced UI mode", error))
}

fn focused_application(system: &AXUIElement) -> PlatformResult<Option<AXUIElement>> {
    let attribute = AXAttribute::<CFType>::new(&CFString::from_static_string(
        kAXFocusedApplicationAttribute,
    ));
    let value = match system.attribute(&attribute) {
        Ok(value) => value,
        Err(error) if optional_accessibility_error(&error) => {
            return Ok(frontmost_application());
        }
        Err(error) => {
            // The system-wide lookup can fail even when the frontmost app
            // responds to direct window queries. Resolve it afresh each time.
            if matches!(
                error,
                AccessibilityError::Ax(accessibility_sys::kAXErrorCannotComplete)
            ) {
                if let Some(app) = frontmost_application() {
                    return Ok(Some(app));
                }
            }
            return Err(map_accessibility_error(
                "failed to read focused macOS application",
                error,
            ));
        }
    };

    match value.downcast_into::<AXUIElement>() {
        Some(application) => Ok(Some(application)),
        None => Err(PlatformError::Native(
            "focused macOS application was not an accessibility element".to_owned(),
        )),
    }
}

/// macOS 26 sometimes reports no system-wide focused application even while
/// an app is frontmost; resolve it through NSWorkspace instead.
fn frontmost_application() -> Option<AXUIElement> {
    let front = NSWorkspace::sharedWorkspace().frontmostApplication()?;
    Some(AXUIElement::application(front.processIdentifier()))
}

fn ensure_accessibility_permission() -> PlatformResult<()> {
    if accessibility_authorization::is_trusted() {
        Ok(())
    } else {
        Err(accessibility_authorization::permission_denied())
    }
}

fn window_info(
    cache: &WindowCache,
    window: AXUIElement,
    space: CoordinateSpace,
    include_title: bool,
) -> PlatformResult<Option<WindowInfo>> {
    let attributes = read_attributes(
        &window,
        [
            kAXRoleAttribute,
            kAXSubroleAttribute,
            kAXPositionAttribute,
            kAXSizeAttribute,
            kAXMinimizedAttribute,
            AX_FULL_SCREEN_ATTRIBUTE,
        ],
    )
    .map(WindowAttributes::decode)
    .unwrap_or_default();

    // A missing or malformed batch entry only needs its own fallback.
    let role = match attributes.role {
        Some(role) => Some(role),
        None => optional_attribute(&window, &AXAttribute::role())?,
    };
    if !role.is_some_and(|role| role == kAXWindowRole) {
        return Ok(None);
    }
    let subrole = match attributes.subrole {
        Some(subrole) => Some(subrole),
        None => optional_attribute(&window, &AXAttribute::subrole())?,
    };
    if subrole.is_some_and(|role| !allowed_subrole(&std::borrow::Cow::from(&role))) {
        return Ok(None);
    }

    let pid = element_pid(&window)?;
    let app = NSRunningApplication::runningApplicationWithProcessIdentifier(pid);
    let title = if include_title {
        optional_attribute(&window, &AXAttribute::title())?
            .map(|value| value.to_string())
            .unwrap_or_default()
    } else {
        String::new()
    };
    let rect = match attributes.rect {
        Some(rect) => rect,
        None => native_window_rect(&window)?,
    };
    let info = WindowInfo {
        id: cache.id_for(&window),
        app_id: app
            .as_ref()
            .and_then(|app| app.bundleIdentifier())
            .map(|bundle_id| bundle_id.to_string())
            .unwrap_or_else(|| format!("pid:{pid}")),
        app_generation: process_generation(pid),
        title,
        rect: space.native_rect_to_panes(rect),
        is_resizable: is_size_settable(&window),
        is_minimized: match attributes.minimized {
            Some(value) => value,
            None => optional_attribute(&window, &AXAttribute::minimized())?.is_some_and(bool::from),
        },
        is_hidden: app.as_ref().is_some_and(|app| app.isHidden()),
        is_fullscreen: match attributes.fullscreen {
            Some(value) => value,
            None => optional_custom_cf_boolean(&window, AX_FULL_SCREEN_ATTRIBUTE)?.unwrap_or(false),
        },
    };
    cache.remember(info.id, window);
    Ok(Some(info))
}

#[derive(Default)]
struct WindowAttributes {
    role: Option<CFString>,
    subrole: Option<CFString>,
    rect: Option<Rect>,
    minimized: Option<bool>,
    fullscreen: Option<bool>,
}

impl WindowAttributes {
    fn decode([role, subrole, position, size, minimized, fullscreen]: [CFType; 6]) -> Self {
        Self {
            role: role.downcast_into(),
            subrole: subrole.downcast_into(),
            rect: decode_rect(position, size).ok(),
            minimized: minimized.downcast_into::<CFBoolean>().map(bool::from),
            fullscreen: fullscreen.downcast_into::<CFBoolean>().map(bool::from),
        }
    }
}

fn process_generation(pid: pid_t) -> u64 {
    let mut info = MaybeUninit::<libc::proc_bsdinfo>::zeroed();
    let expected_size = size_of::<libc::proc_bsdinfo>() as i32;
    // SAFETY: `info` points to writable storage of exactly the size passed to
    // proc_pidinfo. The structure is initialized only when the full expected
    // byte count is returned.
    let bytes_read = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            expected_size,
        )
    };
    if bytes_read != expected_size {
        return pid as u64;
    }

    // SAFETY: proc_pidinfo filled the complete proc_bsdinfo structure above.
    let info = unsafe { info.assume_init() };
    info.pbi_start_tvsec
        .saturating_mul(1_000_000)
        .saturating_add(info.pbi_start_tvusec)
}

// Read related attributes in one round trip. Fall back to individual reads
// for apps that reject a batch or return per-attribute errors.
fn read_attributes<const N: usize>(
    window: &AXUIElement,
    names: [&'static str; N],
) -> Option<[CFType; N]> {
    let keys = CFArray::from_CFTypes(&names.map(CFString::from_static_string));
    let mut values = std::ptr::null();
    // SAFETY: Both input objects live through the call and values is a valid out pointer.
    let error = unsafe {
        accessibility_sys::AXUIElementCopyMultipleAttributeValues(
            window.as_concrete_TypeRef(),
            keys.as_concrete_TypeRef(),
            0, // Keep successful entries when an optional attribute is unsupported.
            &mut values,
        )
    };
    if values.is_null() {
        return None;
    }
    // SAFETY: Copy returns an owned array of Core Foundation objects.
    let values = unsafe { CFArray::<CFType>::wrap_under_create_rule(values) };
    let mut entries = values.iter();
    if error != accessibility_sys::kAXErrorSuccess || entries.len() != N {
        return None;
    }
    Some(std::array::from_fn(|_| {
        entries.next().expect("checked array length").clone()
    }))
}

fn allowed_subrole(subrole: &str) -> bool {
    subrole != kAXSystemDialogSubrole
        && subrole != kAXFloatingWindowSubrole
        && subrole != kAXSystemFloatingWindowSubrole
}

fn native_window_rect(window: &AXUIElement) -> PlatformResult<Rect> {
    if let Some([position, size]) =
        read_attributes(window, [kAXPositionAttribute, kAXSizeAttribute])
    {
        if let Ok(rect) = decode_rect(position, size) {
            return Ok(rect);
        }
    }
    decode_rect(
        ax_value(window, kAXPositionAttribute)?,
        ax_value(window, kAXSizeAttribute)?,
    )
}

fn decode_rect(position: CFType, size: CFType) -> PlatformResult<Rect> {
    let position = ax_point(position, kAXPositionAttribute)?;
    let size = ax_size(size, kAXSizeAttribute)?;

    Ok(Rect::new(position.x, position.y, size.width, size.height))
}

fn element_pid(element: &AXUIElement) -> PlatformResult<pid_t> {
    let mut pid = 0;
    // SAFETY: The AXUIElement reference is owned by the accessibility wrapper and the pid out
    // pointer is valid for this call.
    let error = unsafe { AXUIElementGetPid(element.as_concrete_TypeRef(), &mut pid) };
    if error == accessibility_sys::kAXErrorSuccess {
        Ok(pid)
    } else {
        Err(ax_error("failed to read macOS window process id", error))
    }
}

fn optional_custom_cf_boolean(
    element: &AXUIElement,
    name: &'static str,
) -> PlatformResult<Option<bool>> {
    let attribute = AXAttribute::<CFType>::new(&CFString::from_static_string(name));
    Ok(optional_attribute(element, &attribute)?
        .and_then(|value| value.downcast_into::<CFBoolean>())
        .map(bool::from))
}

fn optional_attribute<T: TCFType>(
    element: &AXUIElement,
    attribute: &AXAttribute<T>,
) -> PlatformResult<Option<T>> {
    match element.attribute(attribute) {
        Ok(value) => Ok(Some(value)),
        Err(error) if optional_accessibility_error(&error) => Ok(None),
        Err(error) => Err(map_accessibility_error(
            "failed to read macOS accessibility attribute",
            error,
        )),
    }
}

fn is_size_settable(window: &AXUIElement) -> bool {
    let attribute = AXAttribute::<CFType>::new(&CFString::from_static_string(kAXSizeAttribute));
    window.is_settable(&attribute).unwrap_or(false)
}

fn ax_point(value: CFType, name: &'static str) -> PlatformResult<CGPoint> {
    let value = checked_value(value, name, kAXValueTypeCGPoint)?;
    let ax_value = value.as_CFTypeRef() as AXValueRef;
    let mut point = CGPoint::new(0.0, 0.0);

    // SAFETY: The AXValue type has been checked as CGPoint, and the output pointer targets a
    // valid CGPoint on the stack.
    if unsafe {
        AXValueGetValue(
            ax_value,
            kAXValueTypeCGPoint,
            (&mut point as *mut CGPoint).cast::<c_void>(),
        )
    } {
        Ok(point)
    } else {
        Err(PlatformError::Native(format!(
            "failed to decode {name} as CGPoint"
        )))
    }
}

fn ax_size(value: CFType, name: &'static str) -> PlatformResult<CGSize> {
    let value = checked_value(value, name, kAXValueTypeCGSize)?;
    let ax_value = value.as_CFTypeRef() as AXValueRef;
    let mut size = CGSize::new(0.0, 0.0);

    // SAFETY: The AXValue type has been checked as CGSize, and the output pointer targets a valid
    // CGSize on the stack.
    if unsafe {
        AXValueGetValue(
            ax_value,
            kAXValueTypeCGSize,
            (&mut size as *mut CGSize).cast::<c_void>(),
        )
    } {
        Ok(size)
    } else {
        Err(PlatformError::Native(format!(
            "failed to decode {name} as CGSize"
        )))
    }
}

fn set_ax_point(element: &AXUIElement, name: &'static str, point: CGPoint) -> PlatformResult<()> {
    set_ax_value(
        element,
        name,
        kAXValueTypeCGPoint,
        (&point as *const CGPoint).cast::<c_void>(),
    )
}

fn set_ax_size(element: &AXUIElement, name: &'static str, size: CGSize) -> PlatformResult<()> {
    set_ax_value(
        element,
        name,
        kAXValueTypeCGSize,
        (&size as *const CGSize).cast::<c_void>(),
    )
}

fn set_ax_value(
    element: &AXUIElement,
    name: &'static str,
    value_type: u32,
    value: *const c_void,
) -> PlatformResult<()> {
    let attribute = CFString::from_static_string(name);
    // SAFETY: The caller passes a pointer to the CoreGraphics type that matches value_type.
    let ax_value = unsafe { AXValueCreate(value_type, value) };
    if ax_value.is_null() {
        return Err(PlatformError::Native(format!(
            "failed to create AXValue for {name}"
        )));
    }

    // SAFETY: AXValueCreate follows the Create Rule, so CFType takes ownership of the retain.
    let ax_value = unsafe { CFType::wrap_under_create_rule(ax_value as CFTypeRef) };
    // SAFETY: The element and attribute are valid CoreFoundation references, and ax_value is an
    // AXValue created for this call.
    let error = unsafe {
        AXUIElementSetAttributeValue(
            element.as_concrete_TypeRef(),
            attribute.as_concrete_TypeRef(),
            ax_value.as_CFTypeRef(),
        )
    };

    if error == accessibility_sys::kAXErrorSuccess {
        Ok(())
    } else {
        Err(ax_error("failed to set macOS window frame", error))
    }
}

fn ax_value(element: &AXUIElement, name: &'static str) -> PlatformResult<CFType> {
    let attribute = AXAttribute::<CFType>::new(&CFString::from_static_string(name));
    let value = element
        .attribute(&attribute)
        .map_err(|error| map_accessibility_error("failed to read macOS AXValue", error))?;

    Ok(value)
}

fn checked_value(value: CFType, name: &'static str, expected_type: u32) -> PlatformResult<CFType> {
    // SAFETY: AXValueGetTypeID is a pure CoreFoundation type-id lookup.
    if value.type_of() != unsafe { AXValueGetTypeID() } {
        return Err(PlatformError::Native(format!(
            "{name} was not returned as an AXValue"
        )));
    }

    let ax_value = value.as_CFTypeRef() as AXValueRef;
    // SAFETY: The CF object has been checked as an AXValue.
    let actual_type = unsafe { AXValueGetType(ax_value) };
    if actual_type != expected_type {
        return Err(PlatformError::Native(format!(
            "{name} returned AXValue type {actual_type}, expected {expected_type}"
        )));
    }

    Ok(value)
}

fn optional_accessibility_error(error: &AccessibilityError) -> bool {
    matches!(error, AccessibilityError::NotFound)
        || matches!(error, AccessibilityError::Ax(error) if optional_ax_error(*error))
}

fn optional_ax_error(error: AXError) -> bool {
    error == kAXErrorAttributeUnsupported || error == kAXErrorNoValue
}

fn map_accessibility_error(context: &'static str, error: AccessibilityError) -> PlatformError {
    match error {
        AccessibilityError::NotFound => PlatformError::NotFound(context),
        AccessibilityError::Ax(error) => ax_error(context, error),
        error => PlatformError::Native(format!("{context}: {error}")),
    }
}

fn ax_error(context: &'static str, error: AXError) -> PlatformError {
    if error == kAXErrorAPIDisabled {
        accessibility_authorization::permission_denied()
    } else {
        PlatformError::Native(format!("{context}: {}", error_string(error)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn geometry_values() -> (CFType, CFType) {
        let point = CGPoint::new(-52.0, 41.0);
        let size = CGSize::new(640.0, 480.0);
        // SAFETY: Each pointer matches its AXValue type and Create returns owned objects.
        unsafe {
            (
                CFType::wrap_under_create_rule(AXValueCreate(
                    kAXValueTypeCGPoint,
                    std::ptr::from_ref(&point).cast(),
                ) as CFTypeRef),
                CFType::wrap_under_create_rule(AXValueCreate(
                    kAXValueTypeCGSize,
                    std::ptr::from_ref(&size).cast(),
                ) as CFTypeRef),
            )
        }
    }

    #[test]
    fn batched_geometry_requires_position_then_size() {
        let (position, dimensions) = geometry_values();
        assert_eq!(
            decode_rect(position.clone(), dimensions.clone()).unwrap(),
            Rect::new(-52.0, 41.0, 640.0, 480.0)
        );
        assert!(decode_rect(dimensions, position).is_err());
    }

    #[test]
    fn missing_batch_entries_leave_other_window_attributes_intact() {
        let (position, dimensions) = geometry_values();
        // SAFETY: AXValueCreate copies the AXError and returns an owned value.
        let unsupported = unsafe {
            CFType::wrap_under_create_rule(AXValueCreate(
                accessibility_sys::kAXValueTypeAXError,
                std::ptr::from_ref(&kAXErrorAttributeUnsupported).cast(),
            ) as CFTypeRef)
        };
        let values = WindowAttributes::decode([
            CFString::from_static_string(kAXWindowRole).as_CFType(),
            unsupported.clone(),
            position,
            dimensions,
            CFBoolean::false_value().as_CFType(),
            unsupported,
        ]);
        assert_eq!(values.role.unwrap(), kAXWindowRole);
        assert!(values.subrole.is_none());
        assert_eq!(values.rect, Some(Rect::new(-52.0, 41.0, 640.0, 480.0)));
        assert_eq!(values.minimized, Some(false));
        assert_eq!(values.fullscreen, None);
    }

    #[test]
    fn shutdown_defers_exit_during_a_frame_write() {
        let guard = FRAME_WRITE.lock().unwrap();
        assert!(!try_stop_writes());
        drop(guard);
        assert!(try_stop_writes());
        STOPPING.store(false, Ordering::Release);
    }

    #[test]
    fn cache_ids_survive_equivalent_objects_and_are_never_recycled() {
        let cache = WindowCache::default();
        let element = AXUIElement::system_wide();
        let id = cache.id_for(&element);
        cache.remember(id, element.clone());
        assert_eq!(cache.id_for(&element), id);
        cache.forget(id);
        assert_ne!(cache.id_for(&element), id);
    }

    #[test]
    fn process_generation_uses_the_current_process_start_time() {
        let pid = std::process::id() as pid_t;

        assert_ne!(process_generation(pid), pid as u64);
    }

    #[test]
    fn native_rects_resolve_to_the_display_with_the_largest_overlap() {
        let frames = [
            Rect::new(0.0, 0.0, 1000.0, 800.0),
            Rect::new(1000.0, 0.0, 1200.0, 900.0),
        ];
        let space = CoordinateSpace::from_screen_frames(&frames).unwrap();
        let screens = [
            panes_platform::ScreenInfo {
                id: ScreenId(1),
                name: "First".to_owned(),
                frame: frames[0],
                work_area: frames[0],
            },
            panes_platform::ScreenInfo {
                id: ScreenId(2),
                name: "Second".to_owned(),
                frame: frames[1],
                work_area: frames[1],
            },
        ];

        let first = space.panes_rect_to_native(Rect::new(500.0, 0.0, 500.0, 800.0));
        let second = space.panes_rect_to_native(Rect::new(1000.0, 0.0, 600.0, 900.0));

        assert_eq!(
            screen_id_for_native_rect(space, first, &screens),
            Some(ScreenId(1))
        );
        assert_eq!(
            screen_id_for_native_rect(space, second, &screens),
            Some(ScreenId(2))
        );
    }

    #[test]
    fn constrained_windows_anchor_to_the_matching_half_edge() {
        let work_area = Rect::new(0.0, 0.0, 1000.0, 800.0);
        let actual = Rect::new(200.0, 100.0, 600.0, 800.0);

        let left = align_constrained_rect(actual, Rect::new(0.0, 0.0, 500.0, 800.0), work_area);
        let right = align_constrained_rect(actual, Rect::new(500.0, 0.0, 500.0, 800.0), work_area);

        assert_eq!(left, Rect::new(0.0, 0.0, 600.0, 800.0));
        assert_eq!(right, Rect::new(400.0, 0.0, 600.0, 800.0));
    }

    #[test]
    fn fixed_size_move_uses_the_requested_position() {
        let work_area = Rect::new(0.0, 0.0, 1000.0, 800.0);
        let actual = Rect::new(100.0, 100.0, 200.0, 100.0);
        let target = Rect::new(800.0, 100.0, 200.0, 100.0);

        assert_eq!(
            align_constrained_rect(actual, target, work_area),
            Rect::new(800.0, 100.0, 200.0, 100.0)
        );
    }

    #[test]
    fn oversized_constrained_windows_anchor_at_the_destination_work_area_start() {
        let work_area = Rect::new(0.0, 0.0, 1000.0, 800.0);
        let actual = Rect::new(-500.0, 0.0, 1200.0, 100.0);

        assert_eq!(
            align_constrained_rect(actual, Rect::new(0.0, 0.0, 500.0, 800.0), work_area),
            Rect::new(0.0, 350.0, 1200.0, 100.0)
        );
    }
}
