//! Global visual themes for the 428×140 secondary display.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgba(pub u8, pub u8, pub u8, pub u8);

impl Rgba {
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self(r, g, b, 255)
    }

    fn luminance(self) -> f32 {
        let linear = |v: u8| {
            let x = v as f32 / 255.;
            if x <= 0.04045 { x / 12.92 } else { ((x + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * linear(self.0) + 0.7152 * linear(self.1) + 0.0722 * linear(self.2)
    }

    pub fn contrast(self, other: Self) -> f32 {
        let a = self.luminance();
        let b = other.luminance();
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    pub fn badge_text(self, preferred: Self) -> Self {
        if self.contrast(preferred) >= 4.5 { return preferred; }
        let black = Self::rgb(0, 0, 0);
        let white = Self::rgb(255, 255, 255);
        if self.contrast(black) > self.contrast(white) { black } else { white }
    }

    pub const fn with_alpha(self, a: u8) -> Self {
        Self(self.0, self.1, self.2, a)
    }
}

pub fn parse_hex_color(input: &str, default: Rgba) -> Rgba {
    let s = input.trim().trim_start_matches('#');
    if !s.is_ascii() { return default; }
    let hex = if s.len() == 3 {
        let mut expanded = String::with_capacity(6);
        for c in s.chars() {
            expanded.push(c);
            expanded.push(c);
        }
        expanded
    } else if s.len() == 6 {
        s.to_string()
    } else {
        return default;
    };
    let r = u8::from_str_radix(&hex[0..2], 16);
    let g = u8::from_str_radix(&hex[2..4], 16);
    let b = u8::from_str_radix(&hex[4..6], 16);
    match (r, g, b) {
        (Ok(r), Ok(g), Ok(b)) => Rgba::rgb(r, g, b),
        _ => default,
    }
}

pub fn hex_of(c: Rgba) -> String {
    format!("#{:02x}{:02x}{:02x}", c.0, c.1, c.2)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThemeMeta {
    pub id: String,
    pub label: String,
    pub accent: String,
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct ScreenTheme {
    pub id: String,
    pub bg_tl: Rgba,
    pub bg_br: Rgba,
    pub bg_glow: Rgba,
    pub card_fill: Rgba,
    pub card_border: Rgba,
    pub divider: Rgba,
    pub track: Rgba,
    pub text_primary: Rgba,
    pub text_secondary: Rgba,
    pub text_muted: Rgba,
    pub accent_primary: Rgba,
    pub accent_secondary: Rgba,
    pub accent_ok: Rgba,
    pub accent_danger: Rgba,
    pub badge_fg_dark: Rgba,
    pub wallpaper_path: Option<String>,
    pub wallpaper_scrim: u8,
}

pub fn theme_catalog() -> Vec<ThemeMeta> {
    vec![
        ThemeMeta {
            id: "industrial".into(),
            label: "工业碳黑".into(),
            accent: "#ff7a1a".into(),
        },
        ThemeMeta {
            id: "oled".into(),
            label: "OLED 纯黑".into(),
            accent: "#f4f6fa".into(),
        },
        ThemeMeta {
            id: "cyber".into(),
            label: "赛博青紫".into(),
            accent: "#38d9ff".into(),
        },
        ThemeMeta {
            id: "warm".into(),
            label: "暖灰纸感".into(),
            accent: "#d96b27".into(),
        },
        ThemeMeta {
            id: "wallpaper".into(),
            label: "自定义壁纸".into(),
            accent: "#ff7a1a".into(),
        },
    ]
}

impl ScreenTheme {
    pub fn from_id(id: &str, wallpaper_path: &str) -> Self {
        match id.trim().to_ascii_lowercase().as_str() {
            "oled" => Self {
                id: "oled".into(),
                bg_tl: Rgba::rgb(0, 0, 0),
                bg_br: Rgba::rgb(4, 5, 8),
                bg_glow: Rgba(255, 255, 255, 10),
                card_fill: Rgba(22, 24, 30, 220),
                card_border: Rgba(255, 255, 255, 26),
                divider: Rgba(255, 255, 255, 32),
                track: Rgba(38, 42, 52, 255),
                text_primary: Rgba::rgb(250, 251, 254),
                text_secondary: Rgba::rgb(174, 182, 198),
                text_muted: Rgba::rgb(112, 120, 136),
                accent_primary: Rgba::rgb(245, 247, 252),
                accent_secondary: Rgba::rgb(96, 188, 255),
                accent_ok: Rgba::rgb(68, 228, 168),
                accent_danger: Rgba::rgb(255, 92, 108),
                badge_fg_dark: Rgba::rgb(8, 10, 14),
                wallpaper_path: None,
                wallpaper_scrim: 0,
            },
            "cyber" => Self {
                id: "cyber".into(),
                bg_tl: Rgba::rgb(8, 16, 36),
                bg_br: Rgba::rgb(34, 15, 58),
                bg_glow: Rgba(56, 217, 255, 34),
                card_fill: Rgba(18, 26, 52, 200),
                card_border: Rgba(74, 160, 255, 48),
                divider: Rgba(72, 118, 168, 86),
                track: Rgba(36, 50, 82, 255),
                text_primary: Rgba::rgb(242, 248, 255),
                text_secondary: Rgba::rgb(168, 194, 224),
                text_muted: Rgba::rgb(110, 138, 174),
                accent_primary: Rgba::rgb(255, 118, 42),
                accent_secondary: Rgba::rgb(56, 217, 255),
                accent_ok: Rgba::rgb(66, 236, 178),
                accent_danger: Rgba::rgb(255, 86, 120),
                badge_fg_dark: Rgba::rgb(10, 14, 24),
                wallpaper_path: None,
                wallpaper_scrim: 0,
            },
            "warm" => Self {
                id: "warm".into(),
                bg_tl: Rgba::rgb(244, 238, 228),
                bg_br: Rgba::rgb(230, 222, 208),
                bg_glow: Rgba(217, 107, 39, 18),
                card_fill: Rgba(255, 252, 246, 215),
                card_border: Rgba(120, 102, 82, 42),
                divider: Rgba(130, 114, 96, 68),
                track: Rgba(210, 200, 185, 255),
                text_primary: Rgba::rgb(28, 24, 20),
                text_secondary: Rgba::rgb(82, 72, 62),
                text_muted: Rgba::rgb(132, 118, 102),
                accent_primary: Rgba::rgb(217, 107, 39),
                accent_secondary: Rgba::rgb(32, 132, 168),
                accent_ok: Rgba::rgb(42, 158, 106),
                accent_danger: Rgba::rgb(206, 64, 64),
                badge_fg_dark: Rgba::rgb(255, 250, 244),
                wallpaper_path: None,
                wallpaper_scrim: 0,
            },
            "wallpaper" => Self {
                id: "wallpaper".into(),
                bg_tl: Rgba::rgb(14, 17, 23),
                bg_br: Rgba::rgb(20, 24, 34),
                bg_glow: Rgba(255, 122, 26, 28),
                card_fill: Rgba(12, 15, 22, 165),
                card_border: Rgba(255, 255, 255, 42),
                divider: Rgba(255, 255, 255, 52),
                track: Rgba(42, 48, 62, 210),
                text_primary: Rgba::rgb(250, 252, 255),
                text_secondary: Rgba::rgb(204, 214, 228),
                text_muted: Rgba::rgb(154, 168, 186),
                accent_primary: Rgba::rgb(255, 122, 26),
                accent_secondary: Rgba::rgb(56, 217, 255),
                accent_ok: Rgba::rgb(68, 230, 172),
                accent_danger: Rgba::rgb(255, 92, 108),
                badge_fg_dark: Rgba::rgb(12, 14, 18),
                wallpaper_path: if wallpaper_path.trim().is_empty() {
                    None
                } else {
                    Some(crate::settings::media_path(wallpaper_path).to_string_lossy().into_owned())
                },
                wallpaper_scrim: 145,
            },
            _ => Self {
                // Default: Industrial minimalist dark (Teenage Engineering / Elgato vibe)
                id: "industrial".into(),
                bg_tl: Rgba::rgb(11, 13, 18),
                bg_br: Rgba::rgb(21, 24, 32),
                bg_glow: Rgba(255, 122, 26, 24),
                card_fill: Rgba(26, 30, 39, 228),
                card_border: Rgba(255, 255, 255, 22),
                divider: Rgba(255, 255, 255, 34),
                track: Rgba(38, 43, 54, 255),
                text_primary: Rgba::rgb(245, 247, 251),
                text_secondary: Rgba::rgb(166, 176, 192),
                text_muted: Rgba::rgb(108, 118, 136),
                accent_primary: Rgba::rgb(255, 122, 26),
                accent_secondary: Rgba::rgb(56, 217, 255),
                accent_ok: Rgba::rgb(62, 230, 168),
                accent_danger: Rgba::rgb(255, 94, 108),
                badge_fg_dark: Rgba::rgb(12, 14, 18),
                wallpaper_path: None,
                wallpaper_scrim: 0,
            },
        }
    }
}

#[test]
fn badge_foregrounds_cover_user_colors_and_all_themes() {
    for theme in ["warm", "dark", "cyber", "oled", "wallpaper"] {
        let t = ScreenTheme::from_id(theme, "");
        for fill in [t.accent_primary, t.accent_ok, Rgba::rgb(255, 255, 255),
            Rgba::rgb(255, 238, 0), Rgba::rgb(117, 117, 117), Rgba::rgb(5, 10, 20)] {
            assert!(fill.contrast(fill.badge_text(t.badge_fg_dark)) >= 4.5);
        }
    }
}
