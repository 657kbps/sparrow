use super::palette::{Palette, Rgb};
use std::collections::HashSet;
use std::io::{self, Write};

const ANSI_COLORS: usize = 16;

fn component(value: &str) -> Option<u8> {
    if value.is_empty() || value.len() > 4 {
        return None;
    }
    let number = u32::from_str_radix(value, 16).ok()?;
    let maximum = (1u32 << (value.len() * 4)) - 1;
    Some((f64::from(number) * 255.0 / f64::from(maximum)).round() as u8)
}

fn rgb(value: &str) -> Option<Rgb> {
    if let Some(hex) = value.strip_prefix('#') {
        if hex.len() != 6 || !hex.is_ascii() {
            return None;
        }
        return Some([
            component(&hex[0..2])?,
            component(&hex[2..4])?,
            component(&hex[4..6])?,
        ]);
    }
    let parts = value.strip_prefix("rgb:")?.split('/').collect::<Vec<_>>();
    if parts.len() != 3 {
        return None;
    }
    Some([
        component(parts[0])?,
        component(parts[1])?,
        component(parts[2])?,
    ])
}

fn request(tmux: bool) -> String {
    let mut query = String::from("\x1b]10;?\x07\x1b]11;?\x07");
    // Like pi-agent 1.x, query only the user-customizable ANSI colors. Do not
    // flood the PTY with 256 queries (especially over SSH). The remaining
    // color cube and grayscale entries retain their standard fallback values.
    for index in 0..ANSI_COLORS {
        query.push_str(&format!("\x1b]4;{index};?\x07"));
    }
    if tmux {
        query = format!("\x1bPtmux;{}\x1b\\", query.replace('\x1b', "\x1b\x1b"));
    }
    query
}

pub(super) fn send(writer: &mut impl Write, tmux: bool) -> io::Result<()> {
    // Use the normal output writer, not a /dev/tty descriptor opened with
    // O_NONBLOCK: write_all does not retry WouldBlock after a partial write.
    writer.write_all(request(tmux).as_bytes())?;
    writer.flush()
}

/// Collect on the main input stream, including late SSH replies. There is no
/// competing raw reader or startup deadline that can strand an OSC tail.
#[derive(Default)]
pub(super) struct Probe {
    received: HashSet<String>,
    ansi: [Option<Rgb>; ANSI_COLORS],
}

impl Probe {
    pub(super) fn apply(&mut self, body: &str, palette: &mut Palette) -> bool {
        let parts = body.split(';').collect::<Vec<_>>();
        let (key, value) = match parts.as_slice() {
            ["10", value] | ["11", value] => (parts[0].to_owned(), *value),
            ["4", index, value] => {
                let Ok(index) = index.parse::<usize>() else {
                    return false;
                };
                if index >= ANSI_COLORS {
                    return false;
                }
                (format!("4;{index}"), *value)
            }
            _ => return false,
        };
        let Some(color) = rgb(value) else {
            return false;
        };
        if !self.received.insert(key.clone()) {
            return false;
        }
        match key.as_str() {
            "10" => palette.foreground = color,
            "11" => palette.background = color,
            _ => {
                let index = parts[1].parse::<usize>().expect("validated palette index");
                self.ansi[index] = Some(color);
                // Do not use a half-real, half-guessed ANSI palette for color
                // matching. pi also commits the ANSI palette only when complete.
                if !self.ansi.iter().all(Option::is_some) {
                    return false;
                }
                for (entry, color) in palette.colors.iter_mut().zip(self.ansi) {
                    *entry = color.expect("complete ANSI palette");
                }
                palette.limit = palette.limit.max(ANSI_COLORS);
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_query_including_tmux_fits_under_1024_bytes() {
        for tmux in [false, true] {
            let query = request(tmux);
            assert!(query.len() < 1024);
            assert_eq!(query.matches("]4;").count(), 16);
            assert!(!query.contains("]4;16;"));
            let mut output = Vec::new();
            send(&mut output, tmux).unwrap();
            assert_eq!(output, query.as_bytes());
        }
    }

    #[test]
    fn applies_defaults_and_commits_only_a_complete_ansi_palette() {
        let mut palette = Palette::default();
        let original = palette.colors.clone();
        let mut probe = Probe::default();
        assert!(probe.apply("11;rgb:1d1d/1d1d/2020", &mut palette));
        assert_eq!(palette.background, [29, 29, 32]);
        assert!(!probe.apply("11;#ffffff", &mut palette));
        for index in 0..15 {
            assert!(!probe.apply(&format!("4;{index};#2ec27e"), &mut palette));
        }
        assert_eq!(palette.colors, original);
        assert!(probe.apply("4;15;#2ec27e", &mut palette));
        assert_eq!(&palette.colors[..16], &[[46, 194, 126]; 16]);
        assert_eq!(&palette.colors[16..], &original[16..]);
    }

    #[test]
    fn malformed_and_out_of_range_replies_do_not_change_palette() {
        let mut palette = Palette::default();
        let mut probe = Probe::default();
        for body in [
            "10;rgb:no/no/no",
            "4;256;#ffffff",
            "4;x;#ffffff",
            "11;#中文中",
            "10;#fff",
        ] {
            assert!(!probe.apply(body, &mut palette));
        }
        assert!(probe.apply("10;rgb:f/ff/ffff", &mut palette));
        assert_eq!(palette.foreground, [255; 3]);
    }
}
