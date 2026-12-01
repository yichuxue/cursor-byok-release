//! Cursor BYOK design tokens ported 1:1 from the original `styles/_themes.scss` and
//! `styles/_typography.scss`, plus the bridge into `gpui-component`'s theme.
use gpui_kit::{
    App, Hsla, Pixels, Rgba, Window,
    component::{Theme, ThemeMode},
    px, rgb, rgba,
};

use crate::i18n::ThemeChoice;

// Typography scale (`_typography.scss`).
pub const FONT_2XS: Pixels = px(12.0);
pub const FONT_XS: Pixels = px(13.0);
pub const FONT_BASE: Pixels = px(14.0);
pub const FONT_XL: Pixels = px(18.0);

// Radii (`:root` in `_themes.scss`).
pub const RADIUS_CARD: Pixels = px(14.0);
pub const RADIUS_OVERLAY: Pixels = px(10.0);
pub const RADIUS_CONTROL: Pixels = px(8.0);

// Window chrome (`globals.scss` / `AppFrame.module.scss` / `AppLayout.module.scss`).
pub const HEADER_HEIGHT: Pixels = px(44.0);
pub const FOOTER_HEIGHT: Pixels = px(34.0);
pub const PAGE_PADDING: Pixels = px(20.0);
pub const PAGE_MAX_WIDTH: Pixels = px(1380.0);
pub const TOOLBAR_HEIGHT: Pixels = px(36.0);

// Font families (`globals.scss`).
pub const UI_FONT: &str = ".SystemUIFont";
pub const CODE_FONT: &str = "Menlo";
pub const NUMBER_FONT: &str = "HFKos";

#[derive(Clone, Copy)]
pub struct Palette {
    pub is_dark: bool,
    pub bg_canvas: Hsla,
    pub bg_header: Hsla,
    pub border_header: Hsla,
    pub bg_surface: Hsla,
    pub bg_surface_elevated: Hsla,
    pub bg_surface_subtle: Hsla,
    pub bg_capsule: Hsla,
    pub border_capsule: Hsla,
    pub bg_capsule_active: Hsla,
    pub capsule_active_fg: Hsla,
    pub capsule_active_border: Hsla,
    pub bg_track: Hsla,
    pub bg_progress: Hsla,
    pub bg_pre: Hsla,
    pub bg_statusbar: Hsla,
    pub window_border: Hsla,
    pub border_hairline: Hsla,
    pub border_strong: Hsla,
    pub accent: Hsla,
    pub on_accent: Hsla,
    pub accent_hover: Hsla,
    pub accent_soft: Hsla,
    pub accent_border: Hsla,
    pub accent_text: Hsla,
    pub row_default_bg: Hsla,
    pub success: Hsla,
    pub success_soft: Hsla,
    pub success_border: Hsla,
    pub warning: Hsla,
    pub warning_soft: Hsla,
    pub danger: Hsla,
    pub danger_soft: Hsla,
    pub danger_border: Hsla,
    pub chart_input: Hsla,
    pub chart_cache_read: Hsla,
    pub chart_cache_write: Hsla,
    pub chart_output: Hsla,
    pub chart_total_fill_top: Hsla,
    pub chart_total_fill_bottom: Hsla,
    pub chart_cache_fill_top: Hsla,
    pub chart_cache_fill_bottom: Hsla,
    pub heatmap_levels: [Hsla; 5],
    // `--vscode-*` tokens.
    pub fg_primary: Hsla,
    pub fg_muted: Hsla,
    pub link: Hsla,
    pub list_hover: Hsla,
    pub list_active_bg: Hsla,
    pub input_bg: Hsla,
    pub input_fg: Hsla,
    pub input_border: Hsla,
    pub dropdown_bg: Hsla,
    pub dropdown_border: Hsla,
    pub notifications_bg: Hsla,
    pub notifications_border: Hsla,
    pub checkbox_bg: Hsla,
    pub checkbox_border: Hsla,
    pub scrollbar: Hsla,
    pub scrollbar_hover: Hsla,
    pub selection: Hsla,
    pub mask: Hsla,
}

fn c(value: u32) -> Hsla {
    rgb(value).into()
}

/// The palette of the active theme, readable by any `RenderOnce` component.
pub struct ActivePalette(pub Palette);

impl gpui_kit::Global for ActivePalette {}

pub fn current(cx: &App) -> Palette {
    cx.try_global::<ActivePalette>()
        .map(|active| active.0)
        .unwrap_or_else(|| palette(ThemeChoice::Dark))
}

fn ca(r: u8, g: u8, b: u8, a: f32) -> Hsla {
    Rgba {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a,
    }
    .into()
}

pub fn palette(choice: ThemeChoice) -> Palette {
    match choice {
        ThemeChoice::Dark => Palette {
            is_dark: true,
            bg_canvas: c(0x09090b),
            bg_header: ca(9, 9, 11, 0.88),
            border_header: ca(35, 38, 44, 0.84),
            bg_surface: c(0x111215),
            bg_surface_elevated: c(0x191b20),
            bg_surface_subtle: ca(255, 255, 255, 0.028),
            bg_capsule: ca(255, 255, 255, 0.045),
            border_capsule: ca(255, 255, 255, 0.08),
            bg_capsule_active: c(0x23262d),
            capsule_active_fg: c(0xf4f4f5),
            capsule_active_border: ca(255, 255, 255, 0.09),
            bg_track: ca(244, 244, 245, 0.14),
            bg_progress: ca(244, 244, 245, 0.1),
            bg_pre: ca(244, 244, 245, 0.07),
            bg_statusbar: c(0x0c0d0f),
            window_border: ca(255, 255, 255, 0.12),
            border_hairline: c(0x23262c),
            border_strong: c(0x32363f),
            accent: c(0x0d9f6e),
            on_accent: c(0xffffff),
            accent_hover: c(0x10b47d),
            accent_soft: ca(13, 159, 110, 0.14),
            accent_border: ca(16, 185, 129, 0.4),
            accent_text: c(0x34d399),
            row_default_bg: ca(255, 255, 255, 0.042),
            success: c(0x34d399),
            success_soft: ca(52, 211, 153, 0.11),
            success_border: ca(52, 211, 153, 0.28),
            warning: c(0xf59e0b),
            warning_soft: ca(245, 158, 11, 0.14),
            danger: c(0xf87171),
            danger_soft: ca(248, 113, 113, 0.14),
            danger_border: ca(248, 113, 113, 0.32),
            chart_input: c(0xcbd5e1),
            chart_cache_read: c(0x34d399),
            chart_cache_write: c(0xa78bfa),
            chart_output: c(0xf59e0b),
            chart_total_fill_top: ca(203, 213, 225, 0.18),
            chart_total_fill_bottom: ca(203, 213, 225, 0.01),
            chart_cache_fill_top: ca(52, 211, 153, 0.24),
            chart_cache_fill_bottom: ca(52, 211, 153, 0.01),
            heatmap_levels: [
                ca(244, 244, 245, 0.08),
                c(0x0e3a29),
                c(0x0f6b47),
                c(0x10b981),
                c(0x34d399),
            ],
            fg_primary: c(0xf4f4f5),
            fg_muted: c(0x8e939e),
            link: c(0x34d399),
            list_hover: ca(255, 255, 255, 0.045),
            list_active_bg: ca(16, 185, 129, 0.14),
            input_bg: c(0x0d0e11),
            input_fg: c(0xf4f4f5),
            input_border: c(0x272a32),
            dropdown_bg: c(0x15171c),
            dropdown_border: c(0x2c3038),
            notifications_bg: c(0x191b20),
            notifications_border: c(0x2c3038),
            checkbox_bg: c(0x0d0e11),
            checkbox_border: c(0x32363f),
            scrollbar: ca(244, 244, 245, 0.16),
            scrollbar_hover: ca(244, 244, 245, 0.26),
            selection: ca(13, 159, 110, 0.28),
            mask: ca(5, 8, 15, 0.58),
        },
        ThemeChoice::Light => Palette {
            is_dark: false,
            bg_canvas: c(0xf4f4f5),
            bg_header: ca(250, 250, 250, 0.88),
            border_header: ca(228, 228, 231, 0.86),
            bg_surface: c(0xffffff),
            bg_surface_elevated: c(0xf4f4f5),
            bg_surface_subtle: ca(24, 24, 27, 0.025),
            bg_capsule: ca(24, 24, 27, 0.055),
            border_capsule: ca(24, 24, 27, 0.06),
            bg_capsule_active: c(0xffffff),
            capsule_active_fg: c(0x18181b),
            capsule_active_border: ca(24, 24, 27, 0.08),
            bg_track: ca(24, 24, 27, 0.14),
            bg_progress: ca(24, 24, 27, 0.1),
            bg_pre: ca(24, 24, 27, 0.05),
            bg_statusbar: c(0xfafafa),
            window_border: ca(24, 24, 27, 0.14),
            border_hairline: c(0xe4e4e7),
            border_strong: c(0xd4d4d8),
            accent: c(0x059669),
            on_accent: c(0xffffff),
            accent_hover: c(0x047857),
            accent_soft: ca(5, 150, 105, 0.09),
            accent_border: ca(5, 150, 105, 0.34),
            accent_text: c(0x059669),
            row_default_bg: ca(5, 150, 105, 0.055),
            success: c(0x059669),
            success_soft: c(0xecfdf5),
            success_border: c(0xa7f3d0),
            warning: c(0xd97706),
            warning_soft: ca(217, 119, 6, 0.1),
            danger: c(0xdc2626),
            danger_soft: ca(220, 38, 38, 0.1),
            danger_border: ca(220, 38, 38, 0.28),
            chart_input: c(0x52525b),
            chart_cache_read: c(0x059669),
            chart_cache_write: c(0x7c3aed),
            chart_output: c(0xd97706),
            chart_total_fill_top: ca(82, 82, 91, 0.16),
            chart_total_fill_bottom: ca(82, 82, 91, 0.01),
            chart_cache_fill_top: ca(5, 150, 105, 0.2),
            chart_cache_fill_bottom: ca(5, 150, 105, 0.01),
            heatmap_levels: [
                c(0xececef),
                c(0xbbf7d0),
                c(0x6ee7b7),
                c(0x10b981),
                c(0x059669),
            ],
            fg_primary: c(0x18181b),
            fg_muted: c(0x63636e),
            link: c(0x059669),
            list_hover: ca(24, 24, 27, 0.04),
            list_active_bg: ca(5, 150, 105, 0.1),
            input_bg: c(0xffffff),
            input_fg: c(0x18181b),
            input_border: c(0xd4d4d8),
            dropdown_bg: c(0xffffff),
            dropdown_border: c(0xd4d4d8),
            notifications_bg: c(0xffffff),
            notifications_border: c(0xd4d4d8),
            checkbox_bg: c(0xffffff),
            checkbox_border: c(0xd4d4d8),
            scrollbar: ca(24, 24, 27, 0.14),
            scrollbar_hover: ca(24, 24, 27, 0.24),
            selection: ca(5, 150, 105, 0.18),
            mask: ca(5, 8, 15, 0.58),
        },
    }
}

/// Premultiplied RGBA interpolation between two colors (`t` in `0.0..=1.0`),
/// avoiding HSL hue-sweep artifacts when transitioning between neutral tracks and emerald.
pub fn blend_hsla(from: Hsla, to: Hsla, t: f32) -> Hsla {
    let t = t.clamp(0.0, 1.0);
    let a = Rgba::from(from);
    let b = Rgba::from(to);
    let out_a = a.a + (b.a - a.a) * t;
    if out_a <= 1e-5 {
        return gpui_kit::transparent_black();
    }
    let r = (a.r * a.a + (b.r * b.a - a.r * a.a) * t) / out_a;
    let g = (a.g * a.a + (b.g * b.a - a.g * a.a) * t) / out_a;
    let bl = (a.b * a.a + (b.b * b.a - a.b * a.a) * t) / out_a;
    Rgba {
        r: r.clamp(0.0, 1.0),
        g: g.clamp(0.0, 1.0),
        b: bl.clamp(0.0, 1.0),
        a: out_a.clamp(0.0, 1.0),
    }
    .into()
}

/// Switches `gpui-component` between light/dark and maps the Cursor BYOK tokens onto
/// the component theme so text inputs, scrollbars, and popovers match the original UI.
pub fn apply_theme(choice: ThemeChoice, window: Option<&mut Window>, cx: &mut App) {
    cx.set_global(ActivePalette(palette(choice)));
    let mode = match choice {
        ThemeChoice::Dark => ThemeMode::Dark,
        ThemeChoice::Light => ThemeMode::Light,
    };
    Theme::change(mode, window, cx);
    let p = palette(choice);
    Theme::update(cx, |theme| {
        theme.font_family = UI_FONT.into();
        theme.font_size = FONT_BASE;
        theme.mono_font_family = CODE_FONT.into();
        theme.mono_font_size = FONT_XS;
        theme.radius = RADIUS_CONTROL;
        theme.radius_lg = RADIUS_CARD;
        theme.shadow = false;
        let colors = &mut theme.colors;
        colors.background = p.bg_canvas;
        colors.foreground = p.fg_primary;
        colors.muted_foreground = p.fg_muted;
        colors.border = p.input_border;
        colors.input = p.input_border;
        colors.ring = p.accent;
        colors.caret = p.accent_text;
        colors.selection = p.selection;
        colors.primary = p.accent;
        colors.primary_hover = p.accent_hover;
        colors.primary_active = p.accent_hover;
        colors.primary_foreground = p.on_accent;
        colors.popover = p.dropdown_bg;
        colors.popover_foreground = p.fg_primary;
        colors.list_hover = p.list_hover;
        colors.list_active = p.list_active_bg;
        colors.accent = p.list_active_bg;
        colors.accent_foreground = p.fg_primary;
        colors.scrollbar = rgba(0x00000000).into();
        colors.scrollbar_thumb = p.scrollbar;
        colors.scrollbar_thumb_hover = p.scrollbar_hover;
        colors.switch = p.bg_track;
        colors.success = p.success;
        colors.danger = p.danger;
        colors.warning = p.warning;
        colors.link = p.link;
        colors.title_bar = p.bg_header;
        colors.title_bar_border = p.border_header;
        colors.window_border = p.window_border;
        colors.overlay = p.mask;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blend_hsla_avoids_transparent_dark_fringe_and_preserves_endpoints() {
        let p = palette(ThemeChoice::Dark);
        let start = blend_hsla(gpui_kit::transparent_black(), p.accent, 0.0);
        let mid = blend_hsla(gpui_kit::transparent_black(), p.accent, 0.5);
        let end = blend_hsla(gpui_kit::transparent_black(), p.accent, 1.0);
        assert!(start.a < 1e-4);
        assert!((mid.a - 0.5).abs() < 1e-3);
        let accent_rgba = Rgba::from(p.accent);
        let mid_rgba = Rgba::from(mid);
        assert!((mid_rgba.r - accent_rgba.r).abs() < 1e-3);
        assert!((mid_rgba.g - accent_rgba.g).abs() < 1e-3);
        assert!((end.a - accent_rgba.a).abs() < 1e-3);
    }
}
