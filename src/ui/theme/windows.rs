//! Native ANSI palette with verified terminal defaults preferred over the
//! legacy console's color slots (which can differ from a Terminal profile).
use super::palette::{Palette, Rgb};

struct Snapshot {
    attributes: u16,
    // Win32 orders the low three index bits as BGR, unlike ANSI's RGB order.
    colors: [Rgb; 16],
}

#[derive(Default)]
pub(super) struct Probe {
    defaults: Option<(usize, usize)>,
    verified: Option<(Rgb, Rgb)>,
}

fn ansi_index(index: usize) -> usize {
    (index & 0b1010) | ((index & 1) << 2) | ((index & 4) >> 2)
}

fn rgb(color: u32) -> Rgb {
    // COLORREF is 0x00BBGGRR, not 0x00RRGGBB.
    [color as u8, (color >> 8) as u8, (color >> 16) as u8]
}

impl Probe {
    fn apply(&mut self, snapshot: Snapshot, palette: &mut Palette) -> bool {
        // Capture defaults before the first frame only. On focus gain the
        // current attributes belong to the last rendered cell, not the user's
        // original foreground/background. Refresh colors, not these indices.
        let (foreground, background) = *self.defaults.get_or_insert((
            usize::from(snapshot.attributes & 15),
            usize::from((snapshot.attributes >> 4) & 15),
        ));
        let colors = std::array::from_fn::<_, 16, _>(|i| snapshot.colors[ansi_index(i)]);
        let (foreground, background) = self
            .verified
            .unwrap_or((snapshot.colors[foreground], snapshot.colors[background]));
        let changed = !palette.foreground_known
            || !palette.background_known
            || !palette.ansi_known
            || palette.foreground != foreground
            || palette.background != background
            || palette.colors[..16] != colors;
        palette.foreground = foreground;
        palette.background = background;
        palette.colors[..16].copy_from_slice(&colors);
        palette.foreground_known = true;
        palette.background_known = true;
        palette.ansi_known = true;
        changed
    }

    #[cfg(windows)]
    pub(super) fn startup(&mut self, palette: &mut Palette) -> std::io::Result<()> {
        if let Some((foreground, background)) = super::windows_osc::query()? {
            self.verified = Some((foreground, background));
            palette.foreground = foreground;
            palette.background = background;
            palette.foreground_known = true;
            palette.background_known = true;
        }
        Ok(())
    }

    #[cfg(windows)]
    pub(super) fn refresh(&mut self, palette: &mut Palette) -> std::io::Result<bool> {
        use windows_sys::Win32::System::Console::{
            CONSOLE_SCREEN_BUFFER_INFOEX, GetConsoleScreenBufferInfoEx, GetStdHandle,
            STD_OUTPUT_HANDLE,
        };
        let mut info = CONSOLE_SCREEN_BUFFER_INFOEX {
            cbSize: std::mem::size_of::<CONSOLE_SCREEN_BUFFER_INFOEX>() as u32,
            ..Default::default()
        };
        // SAFETY: info has the required size and remains writable for the
        // duration of the call. The borrowed process standard handle is not
        // closed here; invalid/non-console handles return an ordinary error.
        if unsafe { GetConsoleScreenBufferInfoEx(GetStdHandle(STD_OUTPUT_HANDLE), &mut info) } == 0
        {
            return Err(std::io::Error::last_os_error());
        }
        Ok(self.apply(
            Snapshot {
                attributes: info.wAttributes,
                colors: info.ColorTable.map(rgb),
            },
            palette,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(attributes: u16) -> Snapshot {
        Snapshot {
            attributes,
            colors: std::array::from_fn(|i| [i as u8 * 15; 3]),
        }
    }

    #[test]
    fn native_palette_decodes_colorref_and_maps_windows_indices_to_ansi() {
        assert_eq!(rgb(0x00332211), [0x11, 0x22, 0x33]);
        assert_eq!(ansi_index(1), 4);
        assert_eq!(ansi_index(4), 1);
        assert_eq!(ansi_index(9), 12);
        assert_eq!(ansi_index(12), 9);
        let mut palette = Palette::default();
        let mut probe = Probe::default();
        assert!(probe.apply(snapshot(0x17), &mut palette));
        assert_eq!(palette.foreground, [105; 3]);
        assert_eq!(palette.background, [15; 3]);
        assert_eq!(palette.colors[1], [60; 3]);
        assert_eq!(palette.colors[4], [15; 3]);
        assert!(palette.foreground_known && palette.background_known && palette.ansi_known);
        assert!(!probe.apply(snapshot(0x17), &mut palette));
    }

    #[test]
    fn verified_terminal_defaults_win_over_legacy_slots_on_focus_refresh() {
        let mut palette = Palette::default();
        let mut probe = Probe {
            verified: Some(([204; 3], [30; 3])),
            ..Default::default()
        };
        probe.apply(snapshot(0x07), &mut palette);
        assert_eq!(palette.foreground, [204; 3]);
        assert_eq!(palette.background, [30; 3]);
        assert!(!probe.apply(snapshot(0x17), &mut palette));
        palette.truecolor = true;
        let panel = super::super::background(
            super::super::Role::Input,
            &palette,
            &super::super::Recipes::default(),
        );
        assert_eq!(panel, ratatui::style::Color::Rgb(47, 47, 47));
    }

    #[test]
    fn focus_refresh_keeps_original_default_indices_not_last_rendered_cell() {
        let mut palette = Palette::default();
        let mut probe = Probe::default();
        probe.apply(snapshot(0x07), &mut palette);
        let mut refreshed = snapshot(0x12);
        refreshed.colors[0] = [30; 3];
        refreshed.colors[7] = [204; 3];
        assert!(probe.apply(refreshed, &mut palette));
        assert_eq!(palette.foreground, [204; 3]);
        assert_eq!(palette.background, [30; 3]);
    }
}
