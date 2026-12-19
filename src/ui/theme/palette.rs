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
        let raw_term = std::env::var("TERM").unwrap_or_default();
        let term = raw_term.to_lowercase();
        // SSH normally forwards TERM but not COLORTERM. Read the active binary
        // terminfo entry directly (using raw TERM because terminfo names are
        // case-sensitive, with no external command) so entries like xterm-ghostty
        // keep their declared color depth and RGB support when sshd drops COLORTERM.
        let available = crossterm::style::available_color_count();
        let terminfo = if supports_truecolor(&term, &color) {
            Terminfo::default()
        } else {
            read_terminfo(&raw_term)
        };
        (palette.truecolor, palette.limit) = capabilities(&term, &color, available, terminfo);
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

const MAX_TERMINFO_BYTES: u64 = 65_536;
const TERMINFO_LEGACY_MAGIC: i16 = 0x011a;
const TERMINFO_EXTENDED_MAGIC: i16 = 0x021e;
const TERMINFO_MAX_COLORS_INDEX: usize = 13;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct Terminfo {
    truecolor: bool,
    colors: Option<usize>,
}

fn terminfo_dirs() -> Vec<std::path::PathBuf> {
    let mut dirs = Vec::new();
    if let Some(dir) = std::env::var_os("TERMINFO").filter(|value| !value.is_empty()) {
        dirs.push(std::path::PathBuf::from(dir));
    }
    if let Ok(home) = crate::paths::home() {
        dirs.push(home.join(".terminfo"));
    }
    if let Some(list) = std::env::var_os("TERMINFO_DIRS") {
        for entry in std::env::split_paths(&list) {
            if entry.as_os_str().is_empty() {
                dirs.push(std::path::PathBuf::from("/usr/share/terminfo"));
            } else {
                dirs.push(entry);
            }
        }
    }
    for standard in [
        "/etc/terminfo",
        "/lib/terminfo",
        "/usr/share/terminfo",
        "/usr/share/misc/terminfo",
    ] {
        dirs.push(std::path::PathBuf::from(standard));
    }
    dirs
}

fn read_terminfo(term: &str) -> Terminfo {
    read_terminfo_from_dirs(term, &terminfo_dirs()).unwrap_or_default()
}

fn read_terminfo_from_dirs(term: &str, dirs: &[std::path::PathBuf]) -> Option<Terminfo> {
    if term.is_empty()
        || term == "dumb"
        || term.starts_with('.')
        || term.contains(['/', '\\', '\0'])
    {
        return None;
    }
    let first_char = term.chars().next()?;
    let first_byte = term.as_bytes()[0];
    let hex_subdir = format!("{first_byte:02x}");
    let char_subdir = first_char.to_string();
    for dir in dirs {
        for subdir in [&char_subdir, &hex_subdir] {
            let path = dir.join(subdir).join(term);
            let Ok(file) = std::fs::File::open(&path) else {
                continue;
            };
            let Ok(metadata) = file.metadata() else {
                continue;
            };
            if !metadata.is_file() || metadata.len() > MAX_TERMINFO_BYTES {
                continue;
            }
            use std::io::Read;
            let mut bytes = Vec::with_capacity(metadata.len() as usize);
            if file
                .take(MAX_TERMINFO_BYTES + 1)
                .read_to_end(&mut bytes)
                .is_err()
                || bytes.len() as u64 > MAX_TERMINFO_BYTES
            {
                continue;
            }
            if let Some(info) = parse_terminfo(&bytes) {
                return Some(info);
            }
        }
    }
    None
}

fn read_i16(data: &[u8], offset: usize) -> Option<i16> {
    let bytes: [u8; 2] = data.get(offset..offset.checked_add(2)?)?.try_into().ok()?;
    Some(i16::from_le_bytes(bytes))
}

fn read_nonneg_usize(data: &[u8], offset: usize) -> Option<usize> {
    let value = read_i16(data, offset)?;
    usize::try_from(value).ok()
}

fn read_num(data: &[u8], offset: usize, wide: bool) -> Option<usize> {
    if wide {
        let bytes: [u8; 4] = data.get(offset..offset.checked_add(4)?)?.try_into().ok()?;
        usize::try_from(i32::from_le_bytes(bytes)).ok()
    } else {
        usize::try_from(read_i16(data, offset)?).ok()
    }
}

fn cstr(table: &[u8], start: usize) -> Option<&[u8]> {
    let tail = table.get(start..)?;
    let len = tail.iter().position(|&byte| byte == 0)?;
    Some(&tail[..len])
}

/// Parse a compiled `term(5)` binary entry (legacy 16-bit `0x011a` and
/// extended 32-bit `0x021e`) for `max_colors` and truecolor capabilities.
fn parse_terminfo(data: &[u8]) -> Option<Terminfo> {
    let magic = read_i16(data, 0)?;
    let wide = match magic {
        TERMINFO_LEGACY_MAGIC => false,
        TERMINFO_EXTENDED_MAGIC => true,
        _ => return None,
    };
    let name_size = read_nonneg_usize(data, 2)?;
    let bool_count = read_nonneg_usize(data, 4)?;
    let num_count = read_nonneg_usize(data, 6)?;
    let str_count = read_nonneg_usize(data, 8)?;
    let str_table_size = read_nonneg_usize(data, 10)?;
    let num_width = if wide { 4 } else { 2 };

    let mut pos = 12usize.checked_add(name_size)?.checked_add(bool_count)?;
    if pos % 2 == 1 {
        pos = pos.checked_add(1)?;
    }
    let num_start = pos;
    pos = pos.checked_add(num_count.checked_mul(num_width)?)?;
    pos = pos.checked_add(str_count.checked_mul(2)?)?;
    pos = pos.checked_add(str_table_size)?;
    if pos > data.len() {
        return None;
    }

    let colors = if num_count > TERMINFO_MAX_COLORS_INDEX {
        read_num(
            data,
            num_start + TERMINFO_MAX_COLORS_INDEX * num_width,
            wide,
        )
        .filter(|&count| count > 0)
    } else {
        None
    };

    if pos % 2 == 1 {
        pos = pos.checked_add(1)?;
    }
    let ext_truecolor = data
        .get(pos..)
        .and_then(|ext| parse_extended_truecolor(ext, wide))
        .unwrap_or(false);
    let truecolor = ext_truecolor || colors.is_some_and(|count| count >= 16_777_216);
    Some(Terminfo { truecolor, colors })
}

fn parse_extended_truecolor(ext: &[u8], wide: bool) -> Option<bool> {
    if ext.len() < 10 {
        return None;
    }
    let num_width = if wide { 4 } else { 2 };
    let ext_bools = read_nonneg_usize(ext, 0)?;
    let ext_nums = read_nonneg_usize(ext, 2)?;
    let ext_strs = read_nonneg_usize(ext, 4)?;
    let _ext_str_count = read_nonneg_usize(ext, 6)?;
    let ext_table_size = read_nonneg_usize(ext, 8)?;

    let mut pos = 10usize;
    let bool_start = pos;
    pos = pos.checked_add(ext_bools)?;
    if pos % 2 == 1 {
        pos = pos.checked_add(1)?;
    }
    let num_start = pos;
    pos = pos.checked_add(ext_nums.checked_mul(num_width)?)?;
    let str_offset_start = pos;
    pos = pos.checked_add(ext_strs.checked_mul(2)?)?;
    let name_offset_start = pos;
    let total_ext = ext_bools.checked_add(ext_nums)?.checked_add(ext_strs)?;
    pos = pos.checked_add(total_ext.checked_mul(2)?)?;
    let table_end = pos.checked_add(ext_table_size)?;
    let table = ext.get(pos..table_end)?;

    // Extended capability names immediately follow the last valid string value.
    let mut name_base = 0usize;
    for index in 0..ext_strs {
        let offset = read_i16(ext, str_offset_start + index * 2)?;
        if let Ok(start) = usize::try_from(offset) {
            let len = cstr(table, start)?.len();
            name_base = name_base.max(start.checked_add(len)?.checked_add(1)?);
        }
    }

    let mut tc = false;
    let mut rgb = false;
    let mut has_setrgbf = false;
    let mut has_setrgbb = false;

    for index in 0..ext_bools {
        let Ok(offset) = usize::try_from(read_i16(ext, name_offset_start + index * 2)?) else {
            continue;
        };
        let name = cstr(table, name_base.checked_add(offset)?)?;
        if ext[bool_start + index] == 1 {
            tc |= name == b"Tc";
            rgb |= name == b"RGB";
        }
    }
    for index in 0..ext_nums {
        let name_slot = ext_bools + index;
        let Ok(offset) = usize::try_from(read_i16(ext, name_offset_start + name_slot * 2)?) else {
            continue;
        };
        let name = cstr(table, name_base.checked_add(offset)?)?;
        if name == b"RGB"
            && read_num(ext, num_start + index * num_width, wide).is_some_and(|n| n > 0)
        {
            rgb = true;
        }
    }
    for index in 0..ext_strs {
        let name_slot = ext_bools + ext_nums + index;
        let Ok(offset) = usize::try_from(read_i16(ext, name_offset_start + name_slot * 2)?) else {
            continue;
        };
        let name = cstr(table, name_base.checked_add(offset)?)?;
        if read_i16(ext, str_offset_start + index * 2)? >= 0 {
            has_setrgbf |= name == b"setrgbf";
            has_setrgbb |= name == b"setrgbb";
        }
    }

    Some(tc || rgb || (has_setrgbf && has_setrgbb))
}

fn capabilities(term: &str, colorterm: &str, available: u16, terminfo: Terminfo) -> (bool, usize) {
    let truecolor = supports_truecolor(term, colorterm) || terminfo.truecolor;
    let limit = if truecolor || term.contains("256") {
        256
    } else if let Some(colors) = terminfo.colors {
        colors.clamp(8, 256)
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
    fn terminal_capabilities_follow_environment_hints() {
        let none = Terminfo::default();
        assert_eq!(capabilities("xterm-256color", "", 256, none), (false, 256));
        assert_eq!(capabilities("", "truecolor", u16::MAX, none), (true, 256));
        assert_eq!(capabilities("", "", 16, none), (false, 16));
        assert_eq!(
            capabilities(
                "xterm-ghostty",
                "",
                8,
                Terminfo {
                    truecolor: true,
                    colors: Some(256),
                }
            ),
            (true, 256)
        );
        assert_eq!(
            capabilities(
                "alacritty",
                "",
                8,
                Terminfo {
                    truecolor: false,
                    colors: Some(256),
                }
            ),
            (false, 256)
        );
        assert_eq!(
            capabilities(
                "xterm-16color",
                "",
                8,
                Terminfo {
                    truecolor: false,
                    colors: Some(16),
                }
            ),
            (false, 16)
        );
    }

    fn build_terminfo(
        wide: bool,
        max_colors: i32,
        ext_bools: &[(&str, u8)],
        ext_nums: &[(&str, i32)],
        ext_strs: &[(&str, Option<&str>)],
    ) -> Vec<u8> {
        let name = b"test|test term\0";
        let num_count: i16 = 14;
        let mut out = Vec::new();
        let magic = if wide {
            TERMINFO_EXTENDED_MAGIC
        } else {
            TERMINFO_LEGACY_MAGIC
        };
        for field in [magic, name.len() as i16, 0, num_count, 0, 0] {
            out.extend_from_slice(&field.to_le_bytes());
        }
        out.extend_from_slice(name);
        if out.len() % 2 == 1 {
            out.push(0);
        }
        for index in 0..usize::from(num_count.unsigned_abs()) {
            let value = if index == TERMINFO_MAX_COLORS_INDEX {
                max_colors
            } else {
                -1
            };
            if wide {
                out.extend_from_slice(&value.to_le_bytes());
            } else {
                out.extend_from_slice(&(value as i16).to_le_bytes());
            }
        }
        if ext_bools.is_empty() && ext_nums.is_empty() && ext_strs.is_empty() {
            return out;
        }
        let mut values = Vec::new();
        let mut str_offsets = Vec::new();
        for (_, value) in ext_strs {
            match value {
                Some(text) => {
                    str_offsets.push(values.len() as i16);
                    values.extend_from_slice(text.as_bytes());
                    values.push(0);
                }
                None => str_offsets.push(-1),
            }
        }
        let mut names = Vec::new();
        let mut name_offsets = Vec::new();
        for label in ext_bools
            .iter()
            .map(|(n, _)| *n)
            .chain(ext_nums.iter().map(|(n, _)| *n))
            .chain(ext_strs.iter().map(|(n, _)| *n))
        {
            name_offsets.push(names.len() as i16);
            names.extend_from_slice(label.as_bytes());
            names.push(0);
        }
        let ext_table_size = (values.len() + names.len()) as i16;
        let ext_str_count = (ext_strs.len() + name_offsets.len()) as i16;
        for field in [
            ext_bools.len() as i16,
            ext_nums.len() as i16,
            ext_strs.len() as i16,
            ext_str_count,
            ext_table_size,
        ] {
            out.extend_from_slice(&field.to_le_bytes());
        }
        for (_, flag) in ext_bools {
            out.push(*flag);
        }
        if ext_bools.len() % 2 == 1 {
            out.push(0);
        }
        for (_, value) in ext_nums {
            if wide {
                out.extend_from_slice(&value.to_le_bytes());
            } else {
                out.extend_from_slice(&(*value as i16).to_le_bytes());
            }
        }
        for offset in str_offsets.into_iter().chain(name_offsets) {
            out.extend_from_slice(&offset.to_le_bytes());
        }
        out.extend_from_slice(&values);
        out.extend_from_slice(&names);
        out
    }

    #[test]
    fn binary_terminfo_parser_handles_legacy_extended_and_malformed_entries() {
        let macos_ghostty = build_terminfo(
            false,
            256,
            &[("Tc", 1)],
            &[],
            &[
                ("setrgbf", Some("\x1b[38:2:%p1%d:%p2%d:%p3%dm")),
                ("setrgbb", Some("\x1b[48:2:%p1%d:%p2%d:%p3%dm")),
            ],
        );
        assert_eq!(
            parse_terminfo(&macos_ghostty),
            Some(Terminfo {
                truecolor: true,
                colors: Some(256),
            })
        );

        let linux_direct = build_terminfo(true, 16_777_216, &[("RGB", 1)], &[], &[]);
        assert_eq!(
            parse_terminfo(&linux_direct),
            Some(Terminfo {
                truecolor: true,
                colors: Some(16_777_216),
            })
        );

        let linux_256 = build_terminfo(true, 256, &[], &[], &[]);
        assert_eq!(
            parse_terminfo(&linux_256),
            Some(Terminfo {
                truecolor: false,
                colors: Some(256),
            })
        );

        let cancelled_tc = build_terminfo(false, 256, &[("Tc", 2)], &[], &[]);
        assert_eq!(
            parse_terminfo(&cancelled_tc),
            Some(Terminfo {
                truecolor: false,
                colors: Some(256),
            })
        );

        let numeric_rgb = build_terminfo(true, 256, &[], &[("RGB", 8)], &[]);
        assert_eq!(
            parse_terminfo(&numeric_rgb),
            Some(Terminfo {
                truecolor: true,
                colors: Some(256),
            })
        );

        let setrgb_only = build_terminfo(
            false,
            256,
            &[],
            &[],
            &[
                ("setrgbf", Some("\x1b[38;2;%p1%d;%p2%d;%p3%dm")),
                ("setrgbb", Some("\x1b[48;2;%p1%d;%p2%d;%p3%dm")),
            ],
        );
        assert_eq!(
            parse_terminfo(&setrgb_only),
            Some(Terminfo {
                truecolor: true,
                colors: Some(256),
            })
        );

        let plain_xterm = build_terminfo(false, 8, &[], &[], &[]);
        assert_eq!(
            parse_terminfo(&plain_xterm),
            Some(Terminfo {
                truecolor: false,
                colors: Some(8),
            })
        );

        let absent_colors = build_terminfo(false, -1, &[], &[], &[]);
        assert_eq!(
            parse_terminfo(&absent_colors),
            Some(Terminfo {
                truecolor: false,
                colors: None,
            })
        );

        assert_eq!(parse_terminfo(b""), None);
        assert_eq!(parse_terminfo(b"not terminfo bytes"), None);
        assert_eq!(parse_terminfo(&macos_ghostty[..20]), None);
    }

    #[test]
    fn terminfo_lookup_supports_char_and_hex_subdirs_and_rejects_traversal() {
        let root = tempfile::tempdir().unwrap();
        let entry = build_terminfo(false, 256, &[("Tc", 1)], &[], &[]);
        let linux_dir = root.path().join("linux");
        std::fs::create_dir_all(linux_dir.join("x")).unwrap();
        std::fs::write(linux_dir.join("x/xterm-ghostty"), &entry).unwrap();

        let mac_dir = root.path().join("mac");
        std::fs::create_dir_all(mac_dir.join("78")).unwrap();
        std::fs::write(mac_dir.join("78/xterm-ghostty"), &entry).unwrap();

        let expected = Some(Terminfo {
            truecolor: true,
            colors: Some(256),
        });
        assert_eq!(
            read_terminfo_from_dirs("xterm-ghostty", &[linux_dir]),
            expected
        );
        assert_eq!(
            read_terminfo_from_dirs("xterm-ghostty", std::slice::from_ref(&mac_dir)),
            expected
        );
        for rejected in [
            "",
            "dumb",
            "../x/xterm-ghostty",
            "x/xterm-ghostty",
            ".hidden",
        ] {
            assert_eq!(
                read_terminfo_from_dirs(rejected, std::slice::from_ref(&mac_dir)),
                None
            );
        }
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
