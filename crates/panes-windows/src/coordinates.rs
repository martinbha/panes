use panes_core::Rect;

pub(crate) fn rect_from_edges(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
    Rect::new(
        f64::from(left),
        f64::from(top),
        f64::from(right - left),
        f64::from(bottom - top),
    )
}

pub(crate) fn rounded_i32(value: f64) -> Option<i32> {
    if !value.is_finite() {
        return None;
    }

    let rounded = value.round();
    (rounded >= f64::from(i32::MIN) && rounded <= f64::from(i32::MAX)).then_some(rounded as i32)
}

pub(crate) fn frame_changes(
    before: Rect,
    (x, y, width, height): (i32, i32, i32, i32),
    resizable: bool,
) -> (bool, bool) {
    let moving = before.origin.x != f64::from(x) || before.origin.y != f64::from(y);
    let resizing = resizable
        && (before.size.width != f64::from(width) || before.size.height != f64::from(height));
    (moving, resizing)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_changes_requested_native_dimensions() {
        let before = Rect::new(-100., 0., 800., 600.);
        for (target, resizable, expected) in [
            ((-100, 0, 800, 600), true, (false, false)),
            ((0, 0, 800, 600), true, (true, false)),
            ((-100, 0, 800, 700), true, (false, true)),
            ((0, 0, 900, 600), true, (true, true)),
            ((0, 0, 900, 600), false, (true, false)),
        ] {
            assert_eq!(frame_changes(before, target, resizable), expected);
        }
    }

    #[test]
    fn preserves_negative_virtual_desktop_coordinates() {
        assert_eq!(
            rect_from_edges(-1920, -100, 0, 980),
            Rect::new(-1920.0, -100.0, 1920.0, 1080.0)
        );
    }

    #[test]
    fn rounds_valid_native_coordinates() {
        assert_eq!(rounded_i32(12.5), Some(13));
        assert_eq!(rounded_i32(-12.5), Some(-13));
        assert_eq!(rounded_i32(f64::from(i32::MAX)), Some(i32::MAX));
    }

    #[test]
    fn rejects_unrepresentable_native_coordinates() {
        assert_eq!(rounded_i32(f64::NAN), None);
        assert_eq!(rounded_i32(f64::INFINITY), None);
        assert_eq!(rounded_i32(f64::from(i32::MAX) + 1.0), None);
    }
}
