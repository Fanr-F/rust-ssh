//! Tracks whether the remote is in the terminal alternate screen by scanning
//! the raw SSH byte stream for xterm private mode sequences.
//!
//! Modes `47`, `1047` and `1049` switch buffers. Mode `1048` only saves or
//! restores the cursor and is intentionally ignored. Combined parameter lists
//! such as `ESC[?1049;25h` and sequences split across SSH chunks are handled.

const TAIL_SIZE: usize = 32;
const ALT_SCREEN_MODES: [&[u8]; 3] = [b"47", b"1047", b"1049"];

#[derive(Clone, Debug, Default)]
pub struct AltScreenTracker {
    tail: Vec<u8>,
    active: bool,
}

impl AltScreenTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn feed(&mut self, chunk: &[u8]) {
        if chunk.is_empty() {
            return;
        }
        let mut text = Vec::with_capacity(self.tail.len() + chunk.len());
        text.extend_from_slice(&self.tail);
        text.extend_from_slice(chunk);

        let mut i = 0usize;
        let len = text.len();
        while i + 3 < len {
            if text[i] == 0x1b && text[i + 1] == b'[' && text[i + 2] == b'?' {
                let params_start = i + 3;
                let mut j = params_start;
                while j < len && (text[j].is_ascii_digit() || text[j] == b';') {
                    j += 1;
                }
                if j < len && (text[j] == b'h' || text[j] == b'l') {
                    let params = &text[params_start..j];
                    let matches_alt = params
                        .split(|&b| b == b';')
                        .any(|mode| ALT_SCREEN_MODES.contains(&mode));
                    if matches_alt {
                        self.active = text[j] == b'h';
                    }
                    i = j + 1;
                    continue;
                }
                // Incomplete or unrelated private sequence: continue scanning
                // from the next byte after ESC (the sequence may be split and
                // completed in the next chunk).
            }
            i += 1;
        }

        if text.len() > TAIL_SIZE {
            self.tail = text[len - TAIL_SIZE..].to_vec();
        } else {
            self.tail = text;
        }
    }

    pub fn active(&self) -> bool {
        self.active
    }

    pub fn reset(&mut self) {
        self.tail.clear();
        self.active = false;
    }
}
