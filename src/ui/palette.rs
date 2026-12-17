//! Semantic Light & Dark `Theme` palettes (`ColorToken`) and shared `StyleSheetPlugin` classes.

use mirui::prelude::*;
use mirui::ui::widgets::ParagraphStyle;

pub const THEME_LIGHT_ID: &str = "amap-light";
pub const THEME_DARK_ID: &str = "amap-dark";

/// Map a dark-mode boolean to the registered `Theme` identifier.
pub const fn theme_id_for(dark: bool) -> &'static str {
    if dark {
        THEME_DARK_ID
    } else {
        THEME_LIGHT_ID
    }
}

/// Daylight translucent floating HUD & controls palette.
pub fn light_theme() -> Theme {
    Theme::light()
        .with_info(ThemeInfo::new(
            THEME_LIGHT_ID,
            "AMap Daylight",
            "Translucent daylight frosted HUD and crisp cobalt interactive chips",
        ))
        .with_many([
            (ColorToken::Surface, Color::rgba(248, 250, 252, 232)),
            (ColorToken::OnSurface, Color::rgb(15, 23, 42)),
            (ColorToken::SurfaceVariant, Color::rgba(226, 232, 240, 240)),
            (ColorToken::OnSurfaceVariant, Color::rgb(71, 85, 105)),
            (ColorToken::Outline, Color::rgba(148, 163, 184, 180)),
            (ColorToken::Primary, Color::rgb(37, 99, 235)),
            (ColorToken::OnPrimary, Color::rgb(255, 255, 255)),
            (ColorToken::Secondary, Color::rgb(29, 78, 216)),
            (ColorToken::OnSecondary, Color::rgb(255, 255, 255)),
            (ColorToken::Tertiary, Color::rgb(79, 70, 229)),
            (ColorToken::OnTertiary, Color::rgb(255, 255, 255)),
            (ColorToken::Success, Color::rgb(21, 128, 61)),
            (ColorToken::Error, Color::rgb(220, 38, 38)),
            (ColorToken::Shadow, Color::rgba(15, 23, 42, 70)),
        ])
}

/// Night translucent floating HUD & controls palette.
pub fn dark_theme() -> Theme {
    Theme::dark()
        .with_info(ThemeInfo::new(
            THEME_DARK_ID,
            "AMap Night",
            "Translucent dark slate HUD and luminous cobalt interactive chips",
        ))
        .with_many([
            (ColorToken::Surface, Color::rgba(15, 23, 42, 224)),
            (ColorToken::OnSurface, Color::rgb(241, 245, 249)),
            (ColorToken::SurfaceVariant, Color::rgba(30, 41, 59, 236)),
            (ColorToken::OnSurfaceVariant, Color::rgb(148, 163, 184)),
            (ColorToken::Outline, Color::rgba(100, 116, 139, 155)),
            (ColorToken::Primary, Color::rgb(62, 110, 255)),
            (ColorToken::OnPrimary, Color::rgb(248, 250, 252)),
            (ColorToken::Secondary, Color::rgb(96, 165, 250)),
            (ColorToken::OnSecondary, Color::rgb(15, 23, 42)),
            (ColorToken::Tertiary, Color::rgb(129, 140, 248)),
            (ColorToken::OnTertiary, Color::rgb(15, 23, 42)),
            (ColorToken::Success, Color::rgb(134, 239, 172)),
            (ColorToken::Error, Color::rgb(252, 165, 165)),
            (ColorToken::Shadow, Color::rgba(0, 0, 0, 145)),
        ])
}

/// Register both Light and Dark themes in the application's `ThemeCatalog` and activate `dark`.
pub fn install_themes<B, F>(app: &mut App<B, F>, dark: bool)
where
    B: Surface,
    F: RendererFactory<B>,
{
    app.register_theme(light_theme());
    app.register_theme(dark_theme());
    app.set_theme(theme_id_for(dark))
        .expect("map theme registered");
}

/// Shared declarative stylesheet classes installed via `StyleSheetPlugin`.
pub fn stylesheet_plugin() -> StyleSheetPlugin {
    StyleSheetPlugin::new()
        .class(
            "hud-card",
            style!(
                width: 496,
                height: 104,
                padding: (12, 7),
                gap: 2,
                bg_color: ColorToken::Surface,
                border: (ColorToken::Outline, 1),
                border_radius: 10
            ),
        )
        .class(
            "toolbar",
            style!(
                width: 496,
                height: 100,
                padding: (8, 6),
                gap: 5,
                bg_color: ColorToken::Surface,
                border: (ColorToken::Outline, 1),
                border_radius: 10
            ),
        )
        .class(
            "badge",
            style!(
                padding: (7, 2),
                bg_color: ColorToken::SurfaceVariant,
                border: (ColorToken::Outline, 1),
                border_radius: 6
            ),
        )
        .class(
            "chip",
            style!(
                height: 26,
                padding: (6, 2),
                border_radius: 7,
                border: (ColorToken::Outline, 1),
                normal_color: ColorToken::SurfaceVariant,
                pressed_color: ColorToken::Primary,
                pressed_text_color: ColorToken::OnPrimary,
                text_color: ColorToken::OnSurface,
                font_size: 11
            ),
        )
        .class(
            "chip.active",
            style!(
                normal_color: ColorToken::Primary,
                pressed_color: ColorToken::Secondary,
                border: (ColorToken::Primary, 1),
                text_color: ColorToken::OnPrimary
            ),
        )
        .class(
            "icon-btn",
            style!(
                height: 26,
                padding: (6, 2),
                border_radius: 7,
                border: (ColorToken::Outline, 1),
                normal_color: ColorToken::SurfaceVariant,
                pressed_color: ColorToken::Primary,
                pressed_text_color: ColorToken::OnPrimary,
                text_color: ColorToken::OnSurface,
                font_size: 11
            ),
        )
        .class(
            "hud-title",
            style!(
                height: 19,
                font_size: 13,
                text_color: ColorToken::OnSurface,
                paragraph: ParagraphStyle::label_start()
            ),
        )
        .class(
            "hud-badge-text",
            style!(
                height: 15,
                font_size: 10,
                text_color: ColorToken::Primary,
                paragraph: ParagraphStyle::label()
            ),
        )
        .class(
            "hud-provider",
            style!(
                height: 16,
                font_size: 11,
                text_color: ColorToken::Success,
                paragraph: ParagraphStyle::label_start()
            ),
        )
        .class(
            "hud-camera",
            style!(
                height: 16,
                font_size: 11,
                text_color: ColorToken::Primary,
                paragraph: ParagraphStyle::label_start()
            ),
        )
        .class(
            "hud-meta",
            style!(
                height: 16,
                font_size: 11,
                text_color: ColorToken::OnSurfaceVariant,
                paragraph: ParagraphStyle::label_start()
            ),
        )
        .class(
            "hud-inspector",
            style!(
                height: 16,
                font_size: 11,
                text_color: ColorToken::Error,
                paragraph: ParagraphStyle::label_start()
            ),
        )
        .class(
            "hud-inspector.idle",
            style!(
                height: 16,
                font_size: 11,
                text_color: ColorToken::OnSurfaceVariant,
                paragraph: ParagraphStyle::label_start()
            ),
        )
}
