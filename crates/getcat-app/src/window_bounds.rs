//! Initial main-window placement derived from the display's work area.
//!
//! `WindowBounds::centered` clamps the window to exactly the work-area height on small
//! screens, putting the client rect at the top edge. The Windows backend then grows the
//! client rect by the OS frame (`calculate_window_rect` subtracts half the border offset
//! from `top`), pushing our self-drawn title bar above the screen where it can't be
//! clicked or dragged. We keep a margin around the window instead, and maximize when
//! even the minimum layout can't fit.

use gpui_kit::*;

/// Room left on every side for the OS frame (Windows 10/11 caption + borders are
/// ~31–40 px) so the title bar always lands inside the work area.
const FRAME_MARGIN: Pixels = px(48.);
/// Default window size on screens with room to spare.
pub const PREFERRED_SIZE: Size<Pixels> = size(px(1280.), px(820.));
/// Smallest size the layout is designed for.
pub const MIN_SIZE: Size<Pixels> = size(px(800.), px(520.));

/// Bounds to open the main window with, plus the minimum size to enforce.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InitialWindow {
    pub bounds: WindowBounds,
    pub min_size: Size<Pixels>,
}

/// Placement for a display whose usable area (taskbar / dock excluded) is `visible`.
pub fn initial_window(visible: Bounds<Pixels>) -> InitialWindow {
    // Never shrink the usable area below half the screen, so absurdly small work areas
    // still yield a positive, centered size instead of zero.
    let available = size(
        visible.size.width - FRAME_MARGIN * 2.,
        visible.size.height - FRAME_MARGIN * 2.,
    )
    .max(&(visible.size / 2.));
    // On laptops like 1366×768 at 125 % even the minimum layout doesn't fit with
    // margins: open maximized, as native apps do there.
    let too_small = available.width < MIN_SIZE.width || available.height < MIN_SIZE.height;
    // The minimum must fit the screen too, or the OS would force the window past its edges.
    let min_size = MIN_SIZE.min(&available);
    // For a maximized window this is the restore size, so "restore" stays on screen as well.
    let window_size = PREFERRED_SIZE.min(&available);
    let placed = Bounds::centered_at(visible.center(), window_size);
    InitialWindow {
        bounds: if too_small {
            WindowBounds::Maximized(placed)
        } else {
            WindowBounds::Windowed(placed)
        },
        min_size,
    }
}

#[cfg(test)]
mod tests {
    // Explicit imports: a glob of `gpui_kit` would shadow the std `#[test]` attribute.
    use super::{FRAME_MARGIN, MIN_SIZE, PREFERRED_SIZE, initial_window};
    use gpui_kit::{Bounds, Pixels, WindowBounds, point, px, size};

    fn work_area(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
    }

    fn assert_inside(inner: Bounds<Pixels>, outer: Bounds<Pixels>) {
        assert!(
            inner.left() >= outer.left()
                && inner.top() >= outer.top()
                && inner.right() <= outer.right()
                && inner.bottom() <= outer.bottom(),
            "{inner:?} not inside {outer:?}"
        );
    }

    #[test]
    fn large_screen_uses_preferred_size_centered() {
        // 1920×1080 @ 100 % with a 40 px taskbar
        let visible = work_area(0., 0., 1920., 1040.);
        let win = initial_window(visible);
        let WindowBounds::Windowed(b) = win.bounds else {
            panic!("expected windowed, got {:?}", win.bounds);
        };
        assert_eq!(b.size, PREFERRED_SIZE);
        assert_eq!(b.center(), visible.center());
        assert_eq!(win.min_size, MIN_SIZE);
    }

    #[test]
    fn short_screen_keeps_frame_margin_above_title_bar() {
        // 1366×768 @ 100 %: the old 820 px height filled the whole work area
        let visible = work_area(0., 0., 1366., 728.);
        let win = initial_window(visible);
        let WindowBounds::Windowed(b) = win.bounds else {
            panic!("expected windowed, got {:?}", win.bounds);
        };
        assert_eq!(b.size, size(px(1270.), px(632.)));
        assert!(b.top() - visible.top() >= FRAME_MARGIN);
        assert!(visible.bottom() - b.bottom() >= FRAME_MARGIN);
        assert_eq!(win.min_size, MIN_SIZE);
    }

    #[test]
    fn tiny_screen_opens_maximized_with_on_screen_restore_size() {
        // 1366×768 @ 125 %: ~1093×582 logical work area
        let visible = work_area(0., 0., 1092.8, 582.4);
        let win = initial_window(visible);
        let WindowBounds::Maximized(restore) = win.bounds else {
            panic!("expected maximized, got {:?}", win.bounds);
        };
        assert_inside(restore, visible);
        assert!(restore.top() - visible.top() >= FRAME_MARGIN);
        assert!(win.min_size.width <= restore.size.width);
        assert!(win.min_size.height <= restore.size.height);
    }

    #[test]
    fn respects_work_area_offset_from_top_taskbar_or_secondary_display() {
        // Secondary monitor to the right with a taskbar docked on top
        let visible = work_area(1920., 40., 1366., 728.);
        let win = initial_window(visible);
        let b = win.bounds.get_bounds();
        assert_inside(b, visible);
        assert!(b.top() - visible.top() >= FRAME_MARGIN);
    }

    #[test]
    fn degenerate_work_area_still_fits() {
        let visible = work_area(0., 0., 120., 80.);
        let win = initial_window(visible);
        let b = win.bounds.get_bounds();
        assert!(matches!(win.bounds, WindowBounds::Maximized(_)));
        assert_inside(b, visible);
        assert!(b.size.width > px(0.) && b.size.height > px(0.));
        assert!(win.min_size.width <= b.size.width && win.min_size.height <= b.size.height);
    }
}
