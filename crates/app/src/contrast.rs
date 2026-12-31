//! A theme with as much contrast as there is.

use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::*;

/// What Windows says about its contrast theme. The layout is fixed by the API.
#[repr(C)]
struct HighContrast {
    size: u32,
    flags: u32,
    scheme: *mut u16,
}

#[link(name = "user32")]
unsafe extern "system" {
    fn SystemParametersInfoW(action: u32, size: u32, value: *mut HighContrast, notify: u32) -> i32;
}

pub fn windows_wants_it() -> bool {
    const GET_HIGH_CONTRAST: u32 = 0x42;
    let size = size_of::<HighContrast>() as u32;
    let mut h = HighContrast { size, flags: 0, scheme: std::ptr::null_mut() };
    // SAFETY: the value has the documented layout and size.
    unsafe { SystemParametersInfoW(GET_HIGH_CONTRAST, size, &mut h, 0) != 0 && h.flags & 1 != 0 }
}

pub fn apply(cx: &mut App) {
    let color = |c: u32| Hsla::from(rgb(c));
    let (black, white) = (color(0x00_0000), color(0xFF_FFFF));
    let (blue, yellow, green, red, purple) = (color(0x5C_C8FF), color(0xFF_FF00), color(0x3F_F23F), color(0xFF_7B7B), color(0xE0_A0FF));
    Theme::update(cx, |t| {
        t.mode = ThemeMode::Dark;
        std::sync::Arc::make_mut(&mut t.highlight_theme).style.editor_background = Some(black);
        let c = &mut t.colors;
        for back in [
            &mut c.background,
            &mut c.popover,
            &mut c.table,
            &mut c.table_even,
            &mut c.table_head,
            &mut c.table_foot,
            &mut c.tab,
            &mut c.tab_bar,
            &mut c.title_bar,
            &mut c.status_bar,
            &mut c.sidebar,
            &mut c.list,
            &mut c.list_even,
            &mut c.list_head,
            &mut c.muted,
            &mut c.group_box,
            &mut c.button,
        ] {
            *back = black;
        }
        for text in [
            &mut c.foreground,
            &mut c.popover_foreground,
            &mut c.muted_foreground,
            &mut c.table_head_foreground,
            &mut c.table_foot_foreground,
            &mut c.tab_foreground,
            &mut c.tab_active_foreground,
            &mut c.sidebar_foreground,
            &mut c.secondary_foreground,
            &mut c.button_foreground,
            &mut c.button_secondary_foreground,
            &mut c.group_box_foreground,
            &mut c.accent_foreground,
            &mut c.caret,
        ] {
            *text = white;
        }
        for line in [
            &mut c.border,
            &mut c.input,
            &mut c.window_border,
            &mut c.sidebar_border,
            &mut c.title_bar_border,
            &mut c.status_bar_border,
            &mut c.table_row_border,
            &mut c.scrollbar_thumb,
            &mut c.scrollbar_thumb_hover,
        ] {
            *line = white;
        }
        // What is chosen has a dark blue behind white letters.
        for chosen in [
            &mut c.secondary,
            &mut c.button_secondary,
            &mut c.tab_active,
            &mut c.selection,
            &mut c.accent,
            &mut c.list_active,
            &mut c.list_hover,
            &mut c.table_active,
            &mut c.table_hover,
            &mut c.secondary_hover,
            &mut c.secondary_active,
            &mut c.button_hover,
        ] {
            *chosen = color(0x00_4A8F);
        }
        (c.primary, c.primary_foreground, c.primary_hover, c.primary_active) = (yellow, black, white, white);
        (c.button_primary, c.button_primary_foreground, c.button_primary_hover, c.button_primary_active) = (yellow, black, white, white);
        (c.ring, c.link, c.blue, c.info) = (yellow, blue, blue, blue);
        (c.yellow, c.warning, c.green, c.success) = (yellow, yellow, green, green);
        (c.red, c.danger, c.danger_foreground, c.magenta) = (red, red, black, purple);
    });
}
