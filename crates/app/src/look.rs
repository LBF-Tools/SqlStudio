//! The colors of the app: three levels that lie on each other, and one color that
//! says where to look. Contrast is at least 4.5 to 1 for everything that is read.

use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::*;

struct Palette {
    /// What is worked in: the editor and the results.
    paper: u32,
    /// What is around it: tree, tabs, bars.
    frame: u32,
    /// What lies above: menus, dialogs, fields.
    raised: u32,
    hover: u32,
    /// Behind the row or tab that is chosen.
    chosen: u32,
    line: u32,
    text: u32,
    quiet: u32,
    accent: u32,
    accent_hover: u32,
    accent_active: u32,
    danger: u32,
    warning: u32,
    success: u32,
    blue: u32,
    green: u32,
    yellow: u32,
    magenta: u32,
    cyan: u32,
}

const DARK: Palette = Palette {
    paper: 0x1B_1E25,
    frame: 0x14_161B,
    raised: 0x23_2730,
    hover: 0x25_2A34,
    chosen: 0x27_3754,
    line: 0x2C_313C,
    text: 0xE3_E6EC,
    quiet: 0x9A_A3B2,
    accent: 0x3F_7CF0,
    accent_hover: 0x55_8DF5,
    accent_active: 0x33_69D4,
    danger: 0xE5_5B5B,
    warning: 0xE6_A83C,
    success: 0x4C_B782,
    blue: 0x6F_A8FF,
    green: 0x63_C995,
    yellow: 0xE8_BD5A,
    magenta: 0xC2_94F5,
    cyan: 0x5C_C4D6,
};

const LIGHT: Palette = Palette {
    paper: 0xFF_FFFF,
    frame: 0xF4_F5F8,
    raised: 0xFF_FFFF,
    hover: 0xE9_ECF1,
    chosen: 0xD8_E5FD,
    line: 0xDF_E2E9,
    text: 0x1C_2029,
    quiet: 0x5D_6675,
    accent: 0x25_62DE,
    accent_hover: 0x1D_54C6,
    accent_active: 0x18_47AA,
    danger: 0xC9_3434,
    warning: 0x96_5E00,
    success: 0x1B_7F4F,
    blue: 0x1F_5FD6,
    green: 0x1B_7F4F,
    yellow: 0x96_6400,
    magenta: 0x85_44C9,
    cyan: 0x0B_7388,
};

pub fn apply(mode: ThemeMode, cx: &mut App) {
    let p = if mode == ThemeMode::Light { &LIGHT } else { &DARK };
    let color = |c: u32| Hsla::from(rgb(c));
    let white = color(0xFF_FFFF);
    Theme::update(cx, |t| {
        (t.radius, t.radius_lg) = (px(6.0), px(10.0));
        // The editor has a background of its own.
        let editor = &mut std::sync::Arc::make_mut(&mut t.highlight_theme).style;
        (editor.editor_background, editor.editor_gutter_background) = (Some(color(p.paper)), None);
        // Comments are there to be read, not to shine.
        editor.syntax.comment = serde_json::from_value(serde_json::json!({ "color": format!("#{:06X}", p.quiet) })).ok();
        (editor.editor_active_line, editor.editor_line_number) = (Some(color(p.hover).opacity(0.6)), Some(color(p.quiet).opacity(0.75)));
        let c = &mut t.colors;
        for (value, places) in [
            (p.paper, vec![&mut c.background, &mut c.table, &mut c.table_even, &mut c.list, &mut c.list_even, &mut c.tab_active]),
            (
                p.frame,
                vec![
                    &mut c.title_bar,
                    &mut c.sidebar,
                    &mut c.tab_bar,
                    &mut c.tab,
                    &mut c.status_bar,
                    &mut c.table_head,
                    &mut c.table_foot,
                    &mut c.list_head,
                    &mut c.tab_bar_segmented,
                ],
            ),
            (
                p.raised,
                vec![
                    &mut c.popover,
                    &mut c.button,
                    &mut c.muted,
                    &mut c.group_box,
                    &mut c.accordion,
                    &mut c.skeleton,
                    &mut c.description_list_label,
                ],
            ),
            (
                p.hover,
                vec![
                    &mut c.accent,
                    &mut c.secondary,
                    &mut c.button_secondary,
                    &mut c.list_hover,
                    &mut c.table_hover,
                    &mut c.secondary_hover,
                    &mut c.secondary_active,
                    &mut c.button_hover,
                    &mut c.button_active,
                    &mut c.button_secondary_hover,
                    &mut c.button_secondary_active,
                    &mut c.sidebar_accent,
                ],
            ),
            (p.chosen, vec![&mut c.selection, &mut c.list_active, &mut c.table_active]),
            (
                p.line,
                vec![
                    &mut c.border,
                    &mut c.sidebar_border,
                    &mut c.title_bar_border,
                    &mut c.status_bar_border,
                    &mut c.table_row_border,
                    &mut c.window_border,
                    &mut c.input,
                ],
            ),
            (
                p.text,
                vec![
                    &mut c.foreground,
                    &mut c.popover_foreground,
                    &mut c.accent_foreground,
                    &mut c.secondary_foreground,
                    &mut c.button_foreground,
                    &mut c.button_secondary_foreground,
                    &mut c.tab_active_foreground,
                    &mut c.sidebar_foreground,
                    &mut c.sidebar_accent_foreground,
                    &mut c.group_box_foreground,
                    &mut c.table_foot_foreground,
                    &mut c.description_list_label_foreground,
                    &mut c.caret,
                ],
            ),
            (p.quiet, vec![&mut c.muted_foreground, &mut c.tab_foreground, &mut c.table_head_foreground]),
            (
                p.accent,
                vec![
                    &mut c.primary,
                    &mut c.button_primary,
                    &mut c.ring,
                    &mut c.progress_bar,
                    &mut c.slider_bar,
                    &mut c.sidebar_primary,
                    &mut c.list_active_border,
                    &mut c.table_active_border,
                    &mut c.drag_border,
                ],
            ),
            (p.accent_hover, vec![&mut c.primary_hover, &mut c.button_primary_hover]),
            (p.accent_active, vec![&mut c.primary_active, &mut c.button_primary_active]),
            (p.danger, vec![&mut c.danger, &mut c.button_danger, &mut c.red]),
            (p.warning, vec![&mut c.warning]),
            (p.success, vec![&mut c.success]),
            (p.blue, vec![&mut c.blue, &mut c.link, &mut c.info, &mut c.list_highlight_foreground]),
            (p.green, vec![&mut c.green]),
            (p.yellow, vec![&mut c.yellow]),
            (p.magenta, vec![&mut c.magenta]),
            (p.cyan, vec![&mut c.cyan]),
        ] {
            places.into_iter().for_each(|place| *place = color(value));
        }
        for on_color in [
            &mut c.primary_foreground,
            &mut c.button_primary_foreground,
            &mut c.danger_foreground,
            &mut c.button_danger_foreground,
            &mut c.sidebar_primary_foreground,
        ] {
            *on_color = white;
        }
    });
}
