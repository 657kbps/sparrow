//! Minimal fixed-size terminal screen for setup's 80×24 PTY assertions.
//! Ratatui emits differential cursor updates, not complete text on every draw.

pub(super) fn text(output: &[u8]) -> String {
    let mut screen = Screen {
        cells: [[' '; 80]; 24],
        x: 0,
        y: 0,
    };
    vte::Parser::new().advance(&mut screen, output);
    screen
        .cells
        .iter()
        .map(|row| row.iter().collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

struct Screen {
    cells: [[char; 80]; 24],
    x: usize,
    y: usize,
}

impl vte::Perform for Screen {
    fn print(&mut self, c: char) {
        if self.x >= 80 {
            self.x = 0;
            self.y = (self.y + 1).min(23);
        }
        self.cells[self.y][self.x] = c;
        self.x += unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
    }

    fn execute(&mut self, byte: u8) {
        match byte {
            b'\r' => self.x = 0,
            b'\n' => self.y = (self.y + 1).min(23),
            8 => self.x = self.x.saturating_sub(1),
            _ => {}
        }
    }

    fn csi_dispatch(&mut self, params: &vte::Params, _: &[u8], _: bool, action: char) {
        let values = params.iter().map(|p| usize::from(p[0])).collect::<Vec<_>>();
        let value = |index: usize, default| {
            values
                .get(index)
                .copied()
                .filter(|v| *v != 0)
                .unwrap_or(default)
        };
        match action {
            'H' | 'f' => {
                self.y = (value(0, 1) - 1).min(23);
                self.x = (value(1, 1) - 1).min(79);
            }
            'G' => self.x = (value(0, 1) - 1).min(79),
            'd' => self.y = (value(0, 1) - 1).min(23),
            'A' => self.y = self.y.saturating_sub(value(0, 1)),
            'B' => self.y = (self.y + value(0, 1)).min(23),
            'C' => self.x = (self.x + value(0, 1)).min(79),
            'D' => self.x = self.x.saturating_sub(value(0, 1)),
            'J' => {
                let mode = values.first().copied().unwrap_or(0);
                for y in 0..24 {
                    for x in 0..80 {
                        if mode >= 2
                            || (mode == 0 && (y, x) >= (self.y, self.x))
                            || (mode == 1 && (y, x) <= (self.y, self.x))
                        {
                            self.cells[y][x] = ' ';
                        }
                    }
                }
            }
            'K' => {
                let mode = values.first().copied().unwrap_or(0);
                for x in 0..80 {
                    if mode == 2 || (mode == 0 && x >= self.x) || (mode == 1 && x <= self.x) {
                        self.cells[self.y][x] = ' ';
                    }
                }
            }
            _ => {}
        }
    }
}

#[test]
fn cursor_deltas_reconstruct_the_current_step_instead_of_old_frames() {
    let output = b"\x1b[3;3HChoose a provider\x1b[3;4Honfigure y\x1b[3;15Hur p\x1b[3;20Hovider";
    assert!(text(output).contains("Configure your provider"));
    assert!(!text(output).contains("Choose a provider"));
}
