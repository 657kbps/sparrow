use super::palette::{Palette, Rgb};
use std::io::{self, Read, Write};
use std::time::{Duration, Instant};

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

struct Responses<'a> {
    palette: &'a mut Palette,
    count: usize,
    received: std::collections::HashSet<String>,
    pending: String,
}

impl vte::Perform for Responses<'_> {
    fn print(&mut self, character: char) {
        self.pending.push(character);
    }
    fn execute(&mut self, byte: u8) {
        if matches!(byte, b'\n' | b'\t') {
            self.pending.push(char::from(byte));
        }
    }
    fn osc_dispatch(&mut self, parameters: &[&[u8]], _terminated: bool) {
        let parts = parameters
            .iter()
            .map(|part| std::str::from_utf8(part).unwrap_or(""))
            .collect::<Vec<_>>();
        let key = match parts.as_slice() {
            ["10", value] => {
                if let Some(rgb) = rgb(value) {
                    self.palette.foreground = rgb;
                } else {
                    return;
                }
                "foreground".to_string()
            }
            ["11", value] => {
                if let Some(rgb) = rgb(value) {
                    self.palette.background = rgb;
                } else {
                    return;
                }
                "background".to_string()
            }
            ["4", index, value] => {
                let Ok(index) = index.parse::<usize>() else {
                    return;
                };
                let Some(color) = rgb(value) else {
                    return;
                };
                let Some(entry) = self.palette.colors.get_mut(index) else {
                    return;
                };
                *entry = color;
                self.palette.limit = self.palette.limit.max(index + 1);
                format!("palette-{index}")
            }
            _ => return,
        };
        if self.received.insert(key) {
            self.count += 1;
        }
    }
}

/// Query before EventStream owns the terminal input. Never query or change user config files.
#[cfg(unix)]
pub fn detect(palette: &mut Palette) -> io::Result<String> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut tty = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NONBLOCK)
        .open("/dev/tty")?;
    let mut query = String::from("\x1b]10;?\x07\x1b]11;?\x07");
    for index in 0..256 {
        query.push_str(&format!("\x1b]4;{index};?\x07"));
    }
    if std::env::var_os("TMUX").is_some() {
        query = format!("\x1bPtmux;{}\x1b\\", query.replace('\x1b', "\x1b\x1b"));
    }
    tty.write_all(query.as_bytes())?;
    tty.flush()?;
    let deadline = Instant::now() + Duration::from_millis(350);
    let mut responses = Responses {
        palette,
        count: 0,
        received: Default::default(),
        pending: String::new(),
    };
    let mut parser = vte::Parser::new();
    let mut buffer = [0; 8192];
    while Instant::now() < deadline && responses.count < 258 {
        match tty.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => parser.advance(&mut responses, &buffer[..count]),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(5))
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(responses.pending)
}

#[cfg(not(unix))]
pub fn detect(_palette: &mut Palette) -> io::Result<String> {
    Ok(String::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_fragmented_queries_and_keeps_typed_text() {
        let mut palette = Palette::default();
        let mut responses = Responses {
            palette: &mut palette,
            count: 0,
            received: Default::default(),
            pending: String::new(),
        };
        let mut parser = vte::Parser::new();
        for chunk in [
            b"draft\x1b]11;rgb:1d1d/1d1d/2020\x1b".as_slice(),
            b"\\\x1b]4;2;#2ec27e\x07".as_slice(),
        ] {
            parser.advance(&mut responses, chunk);
        }
        assert_eq!(responses.pending, "draft");
        assert_eq!(responses.palette.background, [29, 29, 32]);
        assert_eq!(responses.palette.colors[2], [46, 194, 126]);
    }
}
