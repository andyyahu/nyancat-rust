//! A terminal screen just large enough to read back what the renderer drew.
//!
//! The animation baseline pins the picture a viewer sees, not the bytes that
//! carried it, so an encoder is free to change as long as the cells and their
//! colours come out the same. Anything the renderer is not known to emit
//! panics instead of being skipped: an unread sequence would mean the picture
//! being compared is not the one on the viewer's screen.

const ESC: u8 = 0x1b;

#[derive(Clone, Eq, PartialEq)]
struct Cell<'a> {
    /// The colour sequence in effect when the cell was drawn, without its
    /// `ESC [` and `m`. The palettes restate everything they set in every
    /// sequence, so the latest one describes the cell completely.
    color: &'a [u8],
    glyph: &'a [u8],
}

pub(super) struct Screen<'a> {
    width: usize,
    height: usize,
    row: usize,
    column: usize,
    color: &'a [u8],
    cells: Vec<Cell<'a>>,
}

impl<'a> Screen<'a> {
    pub(super) fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            row: 0,
            column: 0,
            color: b"",
            cells: vec![
                Cell {
                    color: b"",
                    glyph: b" ",
                };
                width * height
            ],
        }
    }

    /// Draws `bytes` on top of what is already on the screen.
    pub(super) fn draw(&mut self, bytes: &'a [u8]) {
        let mut rest = bytes;
        while let Some(&byte) = rest.first() {
            let used = match byte {
                ESC => self.control_sequence(rest),
                b'\n' => {
                    self.row += 1;
                    self.column = 0;
                    1
                }
                b'\r' => {
                    self.column = 0;
                    1
                }
                // Terminals ignore the padding in a telnet newline.
                0 => 1,
                b' '..=b'~' | 0x80.. => {
                    let glyph = &rest[..glyph_len(rest)];
                    self.put(glyph);
                    glyph.len()
                }
                _ => panic!("unexpected control byte {byte:#04x}"),
            };
            rest = &rest[used..];
        }
    }

    /// Whether a viewer sees no difference between the two.
    pub(super) fn matches(&self, other: &Self) -> bool {
        self.cells == other.cells
    }

    /// FNV-1a over every cell, row by row. It only has to notice an accidental
    /// change, and it keeps the baseline free of a hashing dependency.
    pub(super) fn digest(&self) -> u64 {
        let mut hash = 0xcbf2_9ce4_8422_2325;
        for cell in &self.cells {
            for &byte in cell.color.iter().chain(b"m").chain(cell.glyph) {
                hash = (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
            }
        }
        hash
    }

    fn put(&mut self, glyph: &'a [u8]) {
        assert!(
            self.row < self.height && self.column < self.width,
            "drew outside the {}x{} screen at row {}, column {}",
            self.width,
            self.height,
            self.row,
            self.column
        );
        self.cells[self.row * self.width + self.column] = Cell {
            color: self.color,
            glyph,
        };
        self.column += 1;
    }

    fn control_sequence(&mut self, bytes: &'a [u8]) -> usize {
        assert_eq!(bytes.get(1), Some(&b'['), "only CSI sequences are expected");
        let end = bytes
            .iter()
            .skip(2)
            .position(|byte| (b'@'..=b'~').contains(byte))
            .expect("unterminated CSI sequence")
            + 2;
        let parameters = &bytes[2..end];

        match bytes[end] {
            // A reset brings back what an untouched screen starts with.
            b'm' if parameters == b"0" => self.color = b"",
            b'm' => self.color = parameters,
            b'H' => (self.row, self.column) = cursor_position(parameters),
            b'C' => self.column += cursor_distance(parameters),
            b'K' if parameters.is_empty() => self.erase_to(self.row_start() + self.width),
            b'J' if parameters.is_empty() => self.erase_to(self.cells.len()),
            other => panic!(
                "unexpected sequence CSI {}{}",
                String::from_utf8_lossy(parameters),
                other as char
            ),
        }
        end + 1
    }

    fn row_start(&self) -> usize {
        self.row * self.width
    }

    fn erase_to(&mut self, end: usize) {
        let start = self.row_start() + self.column;
        self.cells[start..end].fill(Cell {
            color: self.color,
            glyph: b" ",
        });
    }
}

fn cursor_position(parameters: &[u8]) -> (usize, usize) {
    let text = std::str::from_utf8(parameters).unwrap();
    let mut fields = text.split(';').map(|field| match field {
        "" => 0,
        number => number.parse::<usize>().unwrap() - 1,
    });
    (fields.next().unwrap_or(0), fields.next().unwrap_or(0))
}

fn cursor_distance(parameters: &[u8]) -> usize {
    std::str::from_utf8(parameters).unwrap().parse().unwrap()
}

/// The UTF-8 block is three bytes; every other glyph, the CP437 block
/// included, is one.
fn glyph_len(bytes: &[u8]) -> usize {
    if bytes.starts_with(b"\xe2") { 3 } else { 1 }
}

#[test]
fn different_encodings_of_one_picture_have_one_digest() {
    let mut runs = Screen::new(4, 2);
    runs.draw(b"\x1b[H\x1b[41m  \x1b[42m\x1b[K\n\x1b[41m    ");

    let mut cells = Screen::new(4, 2);
    cells.draw(b"\x1b[41m \x1b[41m \x1b[42m  \x1b[2;1H\x1b[41m \x1b[1C  \x1b[2;2H\x1b[J");
    assert_eq!(runs.digest(), cells.digest());

    cells.draw(b"\x1b[1;2H\x1b[42m ");
    assert_ne!(runs.digest(), cells.digest());
}
