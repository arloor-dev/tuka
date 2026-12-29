//! Byte offsets are absolute. A slow consumer never blocks the producer.
//! On overflow, discard the rest of an incomplete terminal sequence before
//! letting a new parser consume output.
use std::collections::VecDeque;
const CAP: usize = 8 << 20;
const CHUNK: usize = 64 << 10;

#[derive(Default)]
pub(super) struct Ring {
    data: VecDeque<u8>,
    pub end: u64,
    pub start: Boundary,
}
impl Ring {
    pub fn base(&self) -> u64 {
        self.end - self.data.len() as u64
    }
    pub fn cost(&self) -> usize {
        self.data.len().div_ceil(CHUNK) * CHUNK
    }
    pub fn append(&mut self, input: &[u8]) {
        for bytes in input.chunks(CHUNK) {
            let count = (self.data.len() + bytes.len()).saturating_sub(CAP);
            for b in self.data.drain(..count) {
                self.start.push(b);
            }
            self.data.extend(bytes);
            self.end += bytes.len() as u64;
        }
    }
    pub fn chunk(&self, seq: u64) -> &[u8] {
        let offset = (seq - self.base()) as usize;
        let (a, b) = self.data.as_slices();
        let raw = if offset < a.len() {
            &a[offset..]
        } else {
            &b[offset - a.len()..]
        };
        &raw[..raw.len().min(CHUNK)]
    }
}

#[derive(Default, Clone)]
pub(super) struct Boundary {
    state: u8,
    utf8: u8,
    more: bool,
    header: Vec<u8>,
}
impl Boundary {
    pub fn safe(&self) -> bool {
        self.state == 0 && self.utf8 == 0 && !self.more
    }
    pub fn push(&mut self, b: u8) {
        match b {
            0x18 | 0x1a => {
                *self = Self::default();
                return;
            }
            0x1b => {
                self.state = b'E';
                self.utf8 = 0;
                return;
            }
            _ => (),
        }
        match self.state {
            0 => {
                self.utf8 = match b {
                    0..=127 => 0,
                    128..=191 => self.utf8.saturating_sub(1),
                    192..=223 => 1,
                    224..=239 => 2,
                    _ => 3,
                }
            }
            b'E' => {
                self.state = match b {
                    b'[' => b'C',
                    b']' => b'O',
                    b'P' | b'X' | b'^' => b'S',
                    b'_' => b'A',
                    0x30..=0x7e => 0,
                    _ => b'E',
                }
            }
            b'C' if (0x40..=0x7e).contains(&b) => self.state = 0,
            b'O' if b == 7 => self.state = 0,
            b'A' if b == b'G' => {
                self.state = b'G';
                self.header.clear();
            }
            b'A' => self.state = b'S',
            b'G' if b == b';' => {
                self.more = self.header.split(|ch| *ch == b',').any(|s| s == b"m=1");
                self.state = b'S'
            }
            b'G' if self.header.len() < 256 => self.header.push(b),
            b'G' => {
                self.more = true;
                self.state = b'S'
            }
            _ => (),
        }
    }
}
