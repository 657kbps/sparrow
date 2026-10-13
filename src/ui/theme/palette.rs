use ratatui::style::Color;

pub type Rgb = [u8; 3];

#[derive(Clone)]
pub struct Palette {
    pub foreground: Rgb,
    pub background: Rgb,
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
            colors,
            truecolor: false,
            limit: 256,
        }
    }
}

impl Palette {
    pub fn environment() -> Self {
        let mut palette = Self::default();
        let color = std::env::var("COLORTERM")
            .unwrap_or_default()
            .to_lowercase();
        let term = std::env::var("TERM").unwrap_or_default().to_lowercase();
        // SSH normally forwards TERM but not COLORTERM. A *-direct terminfo
        // entry is an explicit RGB hint too; xterm-256color alone is not.
        palette.truecolor = supports_truecolor(&term, &color);
        palette.limit = if palette.truecolor || term.contains("256") {
            256
        } else {
            usize::from(crossterm::style::available_color_count()).clamp(8, 256)
        };
        palette
    }

    pub fn output(&self, rgb: Rgb) -> Color {
        if self.truecolor {
            return Color::Rgb(rgb[0], rgb[1], rgb[2]);
        }
        // Keep derived gray UI colors neutral on limited palettes. Weighted
        // RGB distance alone maps middle gray to ANSI yellow when only eight
        // colors are available. Do not tint the logo/path as a side effect of
        // missing SSH capability hints or an unanswered palette query.
        let neutral = is_neutral(rgb);
        let has_neutral = self
            .colors
            .iter()
            .take(self.limit)
            .any(|color| is_neutral(*color));
        let nearest = self
            .colors
            .iter()
            .take(self.limit)
            .enumerate()
            .filter(|(_, color)| !neutral || !has_neutral || is_neutral(**color))
            .min_by(|(_, left), (_, right)| {
                distance(rgb, **left).total_cmp(&distance(rgb, **right))
            })
            .map_or(0, |(index, _)| index);
        Color::Indexed(nearest as u8)
    }
}

fn supports_truecolor(term: &str, colorterm: &str) -> bool {
    matches!(colorterm, "truecolor" | "24bit") || term.ends_with("-direct")
}

fn is_neutral(rgb: Rgb) -> bool {
    rgb.iter().max().unwrap() - rgb.iter().min().unwrap() <= 12
}

fn distance(left: Rgb, right: Rgb) -> f64 {
    [0.299, 0.587, 0.114]
        .into_iter()
        .enumerate()
        .map(|(index, weight)| (f64::from(left[index]) - f64::from(right[index])).powi(2) * weight)
        .sum()
}

pub fn adjust(rgb: Rgb, amount: f64) -> Rgb {
    if amount == 0.0 {
        return rgb;
    }
    let lum = f64::from(rgb[0]) * 0.299 + f64::from(rgb[1]) * 0.587 + f64::from(rgb[2]) * 0.114;
    rgb.map(|value| {
        let value = if amount < 0.0 {
            f64::from(value) * (1.0 + amount)
        } else if lum < 10.0 {
            255.0 * amount
        } else {
            f64::from(value) * (lum + (255.0 - lum) * amount) / lum
        };
        value.clamp(0.0, 255.0).floor() as u8
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_term_is_a_hint_not_a_truecolor_guarantee() {
        assert!(!supports_truecolor("xterm-256color", ""));
        assert!(supports_truecolor("xterm-direct", ""));
        assert!(supports_truecolor("screen-256color", "truecolor"));
        assert!(supports_truecolor("xterm", "24bit"));
        assert!(!supports_truecolor("xterm", ""));
    }
}
