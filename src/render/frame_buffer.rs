use std::io::{self, Write};

pub(super) struct FrameBuffer {
    bytes: Vec<u8>,
}

impl FrameBuffer {
    pub(super) fn with_capacity(capacity: usize) -> Self {
        Self {
            bytes: Vec::with_capacity(capacity),
        }
    }

    pub(super) fn clear(&mut self) {
        self.bytes.clear();
    }

    pub(super) fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub(super) fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }

    pub(super) fn push_byte(&mut self, byte: u8) {
        self.bytes.push(byte);
    }

    pub(super) fn push_bytes(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
    }

    /// Appends the first `len` bytes of `padded` at the cost of copying an array
    /// of a size known in advance.
    #[inline]
    pub(super) fn push_padded<const N: usize>(&mut self, (padded, len): (&[u8; N], usize)) {
        let end = self.bytes.len() + len;
        self.bytes.extend_from_slice(padded);
        self.bytes.truncate(end);
    }

    /// Appends `pattern` repeated `count` times. A run of identical cells thus
    /// costs one fill instead of one `extend_from_slice` (memcpy) per cell. The
    /// two-column blocks are a byte pair, which collapses to a single memset.
    pub(super) fn push_repeated(&mut self, pattern: &[u8], count: usize) {
        match pattern {
            [byte, same] if byte == same => {
                self.bytes.resize(self.bytes.len() + 2 * count, *byte);
            }
            _ => {
                self.bytes.reserve(count * pattern.len());
                for _ in 0..count {
                    self.bytes.extend_from_slice(pattern);
                }
            }
        }
    }

    pub(super) fn push_newlines(&mut self, telnet: bool, count: usize) {
        for _ in 0..count {
            if telnet {
                self.push_bytes(b"\r\0\n");
            } else {
                self.push_byte(b'\n');
            }
        }
    }

    pub(super) fn push_frame_prefix(&mut self, clear_screen: bool) {
        if clear_screen {
            self.push_bytes(b"\x1b[H");
        } else {
            self.push_bytes(b"\x1b[u");
        }
    }

    /// Makes sure that `lines` more lines follow the cursor's, by scrolling if
    /// need be, and saves the place where they start. Drawing that much from
    /// there does not scroll any more, so the place stays right.
    pub(super) fn push_room(&mut self, telnet: bool, lines: usize) {
        if lines > 0 {
            self.push_newlines(telnet, lines);
            let _ = write!(self, "\x1b[{lines}A");
        }
        self.push_bytes(b"\x1b[s");
    }

    /// Moves the cursor to a zero-based line and column.
    pub(super) fn push_cursor_position(&mut self, line: usize, column: usize) {
        let _ = write!(self, "\x1b[{};{}H", line + 1, column + 1);
    }

    pub(super) fn push_cursor_right(&mut self, columns: usize) {
        let _ = write!(self, "\x1b[{columns}C");
    }

    pub(super) fn push_spaces(&mut self, count: i32) {
        let count = count.max(0) as usize;
        self.bytes.resize(self.bytes.len() + count, b' ');
    }
}

impl Write for FrameBuffer {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.push_bytes(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_repeated_matches_naive_repetition() {
        let mut fast = FrameBuffer::with_capacity(64);
        let mut naive = FrameBuffer::with_capacity(64);

        for (pattern, count) in [
            (&b"  "[..], 5usize),                  // byte pair -> memset fast path
            (&b"\xdb\xdb"[..], 3),                 // uniform CP437 block
            (&b"\xe2\x96\x88\xe2\x96\x88"[..], 4), // multi-byte UTF-8 block
            (&b"  "[..], 0),                       // zero count
            (&b""[..], 7),                         // empty pattern
        ] {
            fast.clear();
            naive.clear();
            fast.push_repeated(pattern, count);
            for _ in 0..count {
                naive.push_bytes(pattern);
            }
            assert_eq!(
                fast.as_bytes(),
                naive.as_bytes(),
                "pattern {pattern:?} x{count}"
            );
        }
    }

    #[test]
    fn push_padded_leaves_the_padding_out() {
        let mut buffer = FrameBuffer::with_capacity(0);

        buffer.push_padded((b"ab\0\0", 2));
        buffer.push_padded((b"\0\0\0\0", 0));
        buffer.push_padded((b"cdef", 4));

        assert_eq!(buffer.as_bytes(), b"abcdef");
    }

    #[test]
    fn frame_buffer_uses_terminal_newlines() {
        let mut buffer = FrameBuffer::with_capacity(16);

        buffer.push_newlines(false, 2);

        assert_eq!(buffer.as_bytes(), b"\n\n");
    }

    #[test]
    fn frame_buffer_uses_telnet_newlines() {
        let mut buffer = FrameBuffer::with_capacity(16);

        buffer.push_newlines(true, 2);

        assert_eq!(buffer.as_bytes(), b"\r\0\n\r\0\n");
    }

    #[test]
    fn room_is_made_before_its_start_is_saved() {
        let mut buffer = FrameBuffer::with_capacity(16);

        buffer.push_room(false, 3);
        assert_eq!(buffer.as_bytes(), b"\n\n\n\x1b[3A\x1b[s");

        // Moving up by zero lines would move up by one.
        buffer.clear();
        buffer.push_room(true, 0);
        assert_eq!(buffer.as_bytes(), b"\x1b[s");
    }

    #[test]
    fn frame_buffer_prefix_tracks_clear_screen_mode() {
        let mut buffer = FrameBuffer::with_capacity(8);

        buffer.push_frame_prefix(true);
        assert_eq!(buffer.as_bytes(), b"\x1b[H");

        buffer.clear();
        buffer.push_frame_prefix(false);
        assert_eq!(buffer.as_bytes(), b"\x1b[u");
    }
}
