//! Themes for egui. Two skins, each in light and dark, sharing the same
//! rounded, generously-spaced layout:
//!
//! - [`Skin::Apple`]: restrained soft neutrals with one blue accent.
//! - [`Skin::Warm`]: cream / terracotta by day, warm charcoal by night.

use eframe::egui::{self, Color32, Rounding, Stroke, Visuals};

/// Height of one standard control in toolbar rows. Buttons pick it up via
/// `interact_size.y`; text inputs via the app's `control_edit` helper. One
/// value, so a row mixing the two shares a single centreline instead of
/// looking vertically ragged.
pub const CONTROL_HEIGHT: f32 = 28.0;

/// Which colour skin to paint with.
#[derive(Clone, Copy, PartialEq)]
pub enum Skin {
    Apple,
    Warm,
}

/// Resolved palette for one skin + mode.
struct Palette {
    accent: Color32,
    panel: Color32,
    window: Color32,
    extreme: Color32,
    faint: Color32,
    border: Color32,
    btn: Color32,
    btn_hover: Color32,
    /// Warm text override, or `None` to keep egui's default.
    text: Option<Color32>,
}

const fn rgb(r: u8, g: u8, b: u8) -> Color32 {
    Color32::from_rgb(r, g, b)
}

fn palette(skin: Skin, dark: bool) -> Palette {
    match (skin, dark) {
        (Skin::Apple, true) => Palette {
            accent: rgb(10, 132, 255), // iOS systemBlue (dark)
            panel: rgb(30, 30, 32),
            window: rgb(38, 38, 41),
            extreme: rgb(22, 22, 24),
            faint: rgb(44, 44, 47),
            border: rgb(58, 58, 63),
            btn: rgb(52, 52, 56),
            btn_hover: rgb(64, 64, 69),
            text: None,
        },
        (Skin::Apple, false) => Palette {
            accent: rgb(0, 122, 255), // iOS systemBlue (light)
            panel: rgb(246, 246, 248),
            window: rgb(255, 255, 255),
            extreme: rgb(255, 255, 255),
            faint: rgb(236, 236, 240),
            border: rgb(220, 220, 226),
            btn: rgb(255, 255, 255),
            btn_hover: rgb(244, 244, 247),
            text: None,
        },
        (Skin::Warm, false) => Palette {
            accent: rgb(204, 120, 92), // terracotta
            panel: rgb(250, 249, 245), // warm cream
            window: rgb(255, 254, 250),
            extreme: rgb(255, 255, 255),
            faint: rgb(240, 238, 230),
            border: rgb(228, 225, 214),
            btn: rgb(245, 243, 236),
            btn_hover: rgb(237, 234, 224),
            text: Some(rgb(61, 61, 58)),
        },
        (Skin::Warm, true) => Palette {
            accent: rgb(224, 122, 88), // terracotta, lifted for the dark ground
            panel: rgb(48, 47, 44),    // warm charcoal — deliberately not black
            window: rgb(56, 54, 51),
            extreme: rgb(42, 41, 38),
            faint: rgb(64, 62, 58),
            border: rgb(84, 81, 74),
            btn: rgb(66, 64, 60),
            btn_hover: rgb(82, 79, 73),
            text: Some(rgb(242, 240, 234)), // warm near-white, not tan
        },
    }
}

/// `c` moved a share of the way, in percent, towards the grey `to`.
fn towards(c: Color32, to: u8, percent: u32) -> Color32 {
    let mix = |x: u8| ((u32::from(x) * (100 - percent) + u32::from(to) * percent) / 100) as u8;
    rgb(mix(c.r()), mix(c.g()), mix(c.b()))
}

/// Apply the theme to the context for the given skin and mode.
pub fn apply(ctx: &egui::Context, skin: Skin, dark: bool) {
    let Palette {
        accent,
        panel,
        window,
        extreme,
        faint,
        border,
        btn,
        btn_hover,
        text,
    } = palette(skin, dark);

    let mut v = if dark {
        Visuals::dark()
    } else {
        Visuals::light()
    };

    v.panel_fill = panel;
    v.window_fill = window;
    v.extreme_bg_color = extreme;
    v.faint_bg_color = faint;
    v.override_text_color = text;
    v.window_rounding = Rounding::same(12.0);
    v.window_stroke = Stroke::new(1.0_f32, border);
    v.selection.bg_fill = Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 90);
    // Also the text colour of a selected tab or row, where the plain accent
    // all but disappears into its own fill.
    let selected = if dark {
        towards(accent, 255, 75)
    } else {
        towards(accent, 0, 30)
    };
    v.selection.stroke = Stroke::new(1.0_f32, selected);
    v.hyperlink_color = accent;

    let rounding = Rounding::same(8.0);
    v.widgets.noninteractive.rounding = rounding;
    v.widgets.inactive.rounding = rounding;
    v.widgets.hovered.rounding = rounding;
    v.widgets.active.rounding = rounding;
    v.widgets.open.rounding = rounding;

    v.widgets.inactive.weak_bg_fill = btn;
    v.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, border);
    v.widgets.hovered.weak_bg_fill = btn_hover;
    v.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, accent);
    // egui takes the colour of all `strong` text from `active.fg_stroke`, so it
    // stays egui's own (black on light, white on dark). White here, to suit a
    // solid accent button, once made every heading invisible on light themes.
    v.widgets.active.weak_bg_fill = v.selection.bg_fill;
    v.widgets.active.bg_stroke = Stroke::new(1.0_f32, accent);

    // No hover/active growth: an expanding cell inside a grid reflows the whole
    // row, which reads as a shake when hovering dense tables (the memory view).
    for w in [
        &mut v.widgets.noninteractive,
        &mut v.widgets.inactive,
        &mut v.widgets.hovered,
        &mut v.widgets.active,
        &mut v.widgets.open,
    ] {
        w.expansion = 0.0;
    }

    ctx.set_visuals(v);

    ctx.style_mut(|s| {
        use egui::{FontFamily, FontId, TextStyle};
        s.spacing.item_spacing = egui::vec2(8.0, 8.0);
        s.spacing.button_padding = egui::vec2(12.0, 6.0);
        s.spacing.window_margin = egui::Margin::same(14.0);
        s.spacing.interact_size.y = CONTROL_HEIGHT;
        s.text_styles.insert(
            TextStyle::Heading,
            FontId::new(21.0, FontFamily::Proportional),
        );
        s.text_styles
            .insert(TextStyle::Body, FontId::new(14.0, FontFamily::Proportional));
        s.text_styles.insert(
            TextStyle::Button,
            FontId::new(14.0, FontFamily::Proportional),
        );
        s.text_styles.insert(
            TextStyle::Monospace,
            FontId::new(13.0, FontFamily::Monospace),
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// WCAG relative luminance.
    fn luminance(c: Color32) -> f32 {
        let [r, g, b, _] = egui::Rgba::from(c).to_array();
        0.2126 * r + 0.7152 * g + 0.0722 * b
    }

    fn contrast(a: Color32, b: Color32) -> f32 {
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    /// `over` painted on top of the opaque `under`.
    fn painted(over: Color32, under: Color32) -> Color32 {
        let keep = 255 - u32::from(over.a());
        let mix = |o: u8, u: u8| (u32::from(o) + u32::from(u) * keep / 255).min(255) as u8;
        rgb(
            mix(over.r(), under.r()),
            mix(over.g(), under.g()),
            mix(over.b(), under.b()),
        )
    }

    #[test]
    fn text_is_readable_in_every_theme() {
        for skin in [Skin::Apple, Skin::Warm] {
            for dark in [false, true] {
                let ctx = egui::Context::default();
                apply(&ctx, skin, dark);
                let v = ctx.style().visuals.clone();
                let pressed = painted(v.widgets.active.weak_bg_fill, v.panel_fill);
                let chosen = painted(v.selection.bg_fill, v.panel_fill);
                let selected = v.override_text_color.unwrap_or(v.selection.stroke.color);
                // 4.5 is WCAG's floor for text; a button's state gets the
                // 3.0 of an interface part.
                for (what, text, ground, floor) in [
                    ("plain", v.text_color(), v.panel_fill, 4.5),
                    ("strong", v.strong_text_color(), v.panel_fill, 4.5),
                    ("window", v.strong_text_color(), v.window_fill, 4.5),
                    ("selected", selected, chosen, 3.0),
                    ("pressed", v.widgets.active.text_color(), pressed, 3.0),
                ] {
                    let c = contrast(text, ground);
                    assert!(c >= floor, "{what} text, dark={dark}: contrast {c:.1}");
                }
            }
        }
    }
}
