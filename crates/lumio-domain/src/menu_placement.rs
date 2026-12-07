//! Viewport placement for pop-up menus, so a menu opened near an edge stays fully visible.
//! Port of `menuPlacement.ts`.

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Viewport {
    pub vw: f32,
    pub vh: f32,
    /// Minimum gap to keep from the window edges.
    pub margin: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MenuPlacement {
    pub left: f32,
    pub top: f32,
    /// Set when the menu is taller than the window and must scroll.
    pub max_height: Option<f32>,
}

/// Where to put a menu of `width`×`height` opened at the pointer (`x`, `y`): below/right of it when
/// that fits, otherwise flipped up/left; a menu taller than the window is capped and scrolls.
pub fn place_menu(x: f32, y: f32, width: f32, height: f32, v: Viewport) -> MenuPlacement {
    let room = v.vh - 2.0 * v.margin;
    let (top, max_height) = if height > room {
        (v.margin, Some(room))
    } else if y + height <= v.vh - v.margin {
        (y, None)
    } else if y - height >= v.margin {
        (y - height, None)
    } else {
        (v.vh - v.margin - height, None)
    };
    let left = if x + width <= v.vw - v.margin { x } else { v.margin.max(x - width) };
    MenuPlacement { left, top, max_height }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ItemRect {
    pub top: f32,
    pub bottom: f32,
    pub left: f32,
    pub right: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
}

/// Which side of its parent item a submenu opens on, and how far to move it up to stay on screen
/// (it starts aligned with the parent's top).
pub fn place_submenu(parent: ItemRect, width: f32, height: f32, v: Viewport) -> (Side, f32) {
    let side = if parent.right + width <= v.vw - v.margin || parent.left - width < v.margin { Side::Right } else { Side::Left };
    let overflow = parent.top + height - (v.vh - v.margin);
    let shift_y = if overflow > 0.0 { -overflow.min(parent.top - v.margin) } else { 0.0 };
    (side, shift_y)
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIEW: Viewport = Viewport { vw: 1000.0, vh: 800.0, margin: 8.0 };

    fn at(left: f32, top: f32, max_height: Option<f32>) -> MenuPlacement {
        MenuPlacement { left, top, max_height }
    }

    #[test]
    fn opens_at_pointer_when_it_fits() {
        assert_eq!(place_menu(100.0, 100.0, 200.0, 300.0, VIEW), at(100.0, 100.0, None));
    }

    #[test]
    fn opens_upwards_near_bottom() {
        assert_eq!(place_menu(100.0, 700.0, 200.0, 300.0, VIEW), at(100.0, 400.0, None));
    }

    #[test]
    fn sits_against_bottom_margin_when_neither_fits() {
        assert_eq!(place_menu(100.0, 200.0, 200.0, 700.0, VIEW), at(100.0, 92.0, None));
    }

    #[test]
    fn taller_than_window_is_capped() {
        assert_eq!(place_menu(100.0, 400.0, 200.0, 900.0, VIEW), at(100.0, 8.0, Some(784.0)));
    }

    #[test]
    fn opens_left_near_right_edge() {
        assert_eq!(place_menu(950.0, 100.0, 200.0, 100.0, VIEW).left, 750.0);
        assert_eq!(place_menu(150.0, 100.0, 995.0, 100.0, VIEW).left, 8.0);
    }

    const PARENT: ItemRect = ItemRect { top: 100.0, bottom: 130.0, left: 300.0, right: 500.0 };

    #[test]
    fn submenu_right_when_it_fits() {
        assert_eq!(place_submenu(PARENT, 200.0, 150.0, VIEW), (Side::Right, 0.0));
    }

    #[test]
    fn submenu_flips_left() {
        assert_eq!(place_submenu(ItemRect { left: 700.0, right: 900.0, ..PARENT }, 200.0, 150.0, VIEW).0, Side::Left);
    }

    #[test]
    fn submenu_moves_up_but_not_past_top_margin() {
        assert_eq!(place_submenu(ItemRect { top: 700.0, bottom: 730.0, ..PARENT }, 200.0, 150.0, VIEW).1, -58.0);
        assert_eq!(place_submenu(PARENT, 200.0, 900.0, VIEW).1, -92.0);
    }
}
