use super::{
    color_math::{contrast, distance},
    recipes::Mode,
};
use ratatui::style::Color;

pub type Rgb = [u8; 3];

#[derive(Clone)]
pub struct Palette {
    pub foreground: Rgb,
    pub background: Rgb,
    pub foreground_known: bool,
    pub background_known: bool,
    pub ansi_known: bool,
    pub colors: Vec<Rgb>,
    pub truecolor: bool,
    pub limit: usize,
}

impl Default for Palette {
    fn default() -> Self {
        let mut colors = vec![
            [0, 0, 0],
            [128, 0, 0],
            [0, 128, 0],
            [128, 128, 0],
            [0, 0, 128],
            [128, 0, 128],
            [0, 128, 128],
            [192, 192, 192],
            [128, 128, 128],
            [255, 0, 0],
            [0, 255, 0],
            [255, 255, 0],
            [0, 0, 255],
            [255, 0, 255],
            [0, 255, 255],
            [255, 255, 255],
        ];
        for r in [0, 95, 135, 175, 215, 255] {
            for g in [0, 95, 135, 175, 215, 255] {
                for b in [0, 95, 135, 175, 215, 255] {
                    colors.push([r, g, b]);
                }
            }
        }
        for index in 0..24 {
            colors.push([8 + index * 10; 3]);
        }
        Self {
            foreground: [229; 3],
            background: [0; 3],
            foreground_known: false,
            background_known: false,
            ansi_known: false,
            colors,
            truecolor: false,
            limit: 256,
        }
    }
}

impl Palette {
    pub fn apply_mode(&mut self, mode: Mode) {
        if mode == Mode::Auto {
            return;
        }
        if !self.foreground_known {
            self.foreground = if mode == Mode::Light {
                [32; 3]
            } else {
                [229; 3]
            };
            self.foreground_known = true;
        }
        if !self.background_known {
            self.background = if mode == Mode::Light {
                [255; 3]
            } else {
                [0; 3]
            };
            self.background_known = true;
        }
        // Explicit mode opts into the standard ANSI fallback when unprobed.
        self.ansi_known = true;
    }

    pub fn environment() -> Self {
        let mut palette = Self::default();
        let color = std::env::var("COLORTERM")
            .unwrap_or_default()
            .to_lowercase();
        let term = std::env::var("TERM").unwrap_or_default().to_lowercase();
        // SSH normally forwards TERM but not COLORTERM. A *-direct terminfo
        // entry is an explicit RGB hint too; xterm-256color alone is not.
        let available = crossterm::style::available_color_count();
        (palette.truecolor, palette.limit) = capabilities(&term, &color, cfg!(windows), available);
        palette
    }

    /// Quantization must not undo contrast correction. Prefer neutral entries
    /// for neutral UI text, but only among candidates that remain readable.
    pub fn output(&self, rgb: Rgb, against: Option<(Rgb, f64)>) -> Color {
        if self.truecolor {
            return Color::Rgb(rgb[0], rgb[1], rgb[2]);
        }
        let readable = |color: Rgb| {
            against.is_none_or(|(background, minimum)| contrast(color, background) >= minimum)
        };
        let neutral = is_neutral(rgb);
        let has_neutral = self
            .colors
            .iter()
            .take(self.limit)
            .enumerate()
            .any(|(index, color)| {
                (index >= 16 || self.ansi_known) && is_neutral(*color) && readable(*color)
            });
        self.colors
            .iter()
            .take(self.limit)
            .enumerate()
            .filter(|(index, _)| *index >= 16 || self.ansi_known)
            .filter(|(_, color)| readable(**color))
            .filter(|(_, color)| !neutral || !has_neutral || is_neutral(**color))
            .min_by(|(_, left), (_, right)| {
                distance(rgb, **left).total_cmp(&distance(rgb, **right))
            })
            .map_or(Color::Reset, |(index, _)| Color::Indexed(index as u8))
    }

    pub fn rgb(&self, color: Color, foreground: bool) -> Option<Rgb> {
        match color {
            Color::Reset if foreground && self.foreground_known => Some(self.foreground),
            Color::Reset if !foreground && self.background_known => Some(self.background),
            Color::Rgb(r, g, b) => Some([r, g, b]),
            Color::Indexed(index) if index >= 16 || self.ansi_known => {
                Some(self.colors[usize::from(index)])
            }
            _ => None,
        }
    }
}

fn capabilities(term: &str, colorterm: &str, windows: bool, available: u16) -> (bool, usize) {
    // Windows Terminal normally sets neither TERM nor COLORTERM. Crossterm
    // checks the native console's VT support and reports RGB as u16::MAX.
    let truecolor = supports_truecolor(term, colorterm) || (windows && available == u16::MAX);
    let limit = if truecolor || term.contains("256") {
        256
    } else {
        usize::from(available).clamp(8, 256)
    };
    (truecolor, limit)
}

fn supports_truecolor(term: &str, colorterm: &str) -> bool {
    matches!(colorterm, "truecolor" | "24bit") || term.ends_with("-direct")
}

fn is_neutral(rgb: Rgb) -> bool {
    rgb.iter().max().unwrap() - rgb.iter().min().unwrap() <= 12
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_windows_vt_support_does_not_require_unix_environment_variables() {
        assert_eq!(capabilities("", "", true, u16::MAX), (true, 256));
        assert_eq!(capabilities("", "", true, 16), (false, 16));
        assert_eq!(capabilities("", "", true, 8), (false, 8));
        assert_eq!(capabilities("xterm-256color", "", false, 256), (false, 256));
        assert_eq!(capabilities("", "truecolor", false, u16::MAX), (true, 256));
    }

    #[test]
    fn ssh_term_is_a_hint_not_a_truecolor_guarantee() {
        assert!(!supports_truecolor("xterm-256color", ""));
        assert!(supports_truecolor("xterm-direct", ""));
        assert!(supports_truecolor("screen-256color", "truecolor"));
        assert!(supports_truecolor("xterm", "24bit"));
        assert!(!supports_truecolor("xterm", ""));
    }
}
