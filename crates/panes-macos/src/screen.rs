use core_graphics::{
    event::CGEvent,
    event_source::{CGEventSource, CGEventSourceStateID},
};
use objc2::MainThreadMarker;
use objc2_app_kit::NSScreen;
use objc2_foundation::{NSRect, NSUInteger};
use panes_core::{Point, Rect};
use panes_platform::{CoordinateSpace, PlatformError, PlatformResult, ScreenId, ScreenInfo};

pub(crate) struct DesktopSnapshot {
    pub(crate) screens: Vec<ScreenInfo>,
    pub(crate) coordinate_space: CoordinateSpace,
}

pub(crate) fn cursor_position_in(space: CoordinateSpace) -> PlatformResult<Point> {
    let source = CGEventSource::new(CGEventSourceStateID::CombinedSessionState)
        .map_err(|()| PlatformError::Native("failed to create macOS event source".to_owned()))?;
    let event = CGEvent::new(source)
        .map_err(|()| PlatformError::Native("failed to read macOS cursor event".to_owned()))?;
    let location = event.location();

    Ok(space.native_point_to_panes(Point::new(location.x, location.y)))
}

pub(crate) fn desktop_snapshot(include_names: bool) -> PlatformResult<DesktopSnapshot> {
    // Only NSScreen enumeration requires AppKit's main thread. Never dispatch
    // synchronously from the main thread (including one-shot invocations).
    let screens = if MainThreadMarker::new().is_some() {
        read_screens(include_names)?
    } else {
        let mut result = Err(PlatformError::NotFound("missing display snapshot"));
        dispatch2::DispatchQueue::main().exec_sync(|| result = read_screens(include_names));
        result?
    };
    // NSScreen always lists the primary display first.
    let primary = screens
        .first()
        .ok_or(PlatformError::NotFound("no macOS screens found"))?;
    let coordinate_space = CoordinateSpace::from_primary_frame(primary.frame);

    Ok(DesktopSnapshot {
        screens,
        coordinate_space,
    })
}

fn main_thread_marker() -> PlatformResult<MainThreadMarker> {
    MainThreadMarker::new().ok_or_else(|| {
        PlatformError::Native("macOS screen APIs must be called on the main thread".to_owned())
    })
}

fn read_screens(include_names: bool) -> PlatformResult<Vec<ScreenInfo>> {
    let mtm = main_thread_marker()?;
    let screens = NSScreen::screens(mtm);
    let count = screens.count();
    let mut result = Vec::with_capacity(count);

    for index in 0..count {
        let screen = screens.objectAtIndex(index);
        result.push(screen_info(&screen, index, include_names));
    }

    Ok(result)
}

fn screen_info(screen: &NSScreen, index: NSUInteger, include_names: bool) -> ScreenInfo {
    let frame = ns_rect_to_rect(screen.frame());
    let work_area = ns_rect_to_rect(screen.visibleFrame());
    let display_id = u64::from(screen.CGDirectDisplayID());
    let id = if display_id == 0 {
        index as u64
    } else {
        display_id
    };

    ScreenInfo {
        id: ScreenId(id),
        name: if include_names {
            screen.localizedName().to_string()
        } else {
            String::new()
        },
        frame,
        work_area,
    }
}

fn ns_rect_to_rect(rect: NSRect) -> Rect {
    Rect::new(
        rect.origin.x,
        rect.origin.y,
        rect.size.width,
        rect.size.height,
    )
}
