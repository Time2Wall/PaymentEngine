//! Prepares the raw bytes of a file for the CSV reader.

use std::{
    cell::Cell,
    io::{self, Read},
};

/// Bytes in one line, without its end. Far more than a valid row needs.
const MAX_LENGTH: usize = 1024;

/// Never part of UTF-8 text, so a line that holds it is refused.
const INVALID: u8 = 0xFF;

/// Makes letters lower case and cuts lines that are too long, so that one endless line
/// cannot fill the memory.
///
/// A cut line ends with [`INVALID`]. Otherwise its start could pass for a whole row.
pub struct Lines<R> {
    input: R,
    /// Bytes of the current line so far.
    length: usize,
}

impl<R> Lines<R> {
    pub const fn new(input: R) -> Self {
        Self { input, length: 0 }
    }

    /// What to pass on for the next byte, if anything.
    fn next(&mut self, byte: u8) -> Option<u8> {
        if matches!(byte, b'\n' | b'\r') {
            self.length = 0;
            return Some(byte);
        }
        self.length = self.length.saturating_add(1);
        match self.length {
            ..=MAX_LENGTH => Some(byte.to_ascii_lowercase()),
            length if length == MAX_LENGTH.saturating_add(1) => Some(INVALID),
            _ => None,
        }
    }
}

impl<R: Read> Read for Lines<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            let count = self.input.read(buffer)?;
            if count == 0 {
                return Ok(0);
            }
            // Bytes only move towards the start, so none is overwritten before it is read.
            let bytes = Cell::from_mut(&mut *buffer).as_slice_of_cells();
            let mut free = bytes.iter();
            for byte in bytes.iter().take(count) {
                let Some(byte) = self.next(byte.get()) else {
                    continue;
                };
                if let Some(place) = free.next() {
                    place.set(byte);
                }
            }
            let kept = bytes.len().saturating_sub(free.len());
            // Nothing kept is not the end of the input, which 0 would mean.
            if kept > 0 {
                return Ok(kept);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads with a small buffer, so that lines are spread over many reads.
    fn read(text: &[u8], buffer: usize) -> Vec<u8> {
        let mut lines = Lines::new(text);
        let mut buffer = vec![0; buffer];
        let mut result = Vec::new();
        loop {
            let count = lines.read(&mut buffer).unwrap();
            if count == 0 {
                return result;
            }
            result.extend(buffer.iter().take(count));
        }
    }

    #[test]
    fn only_lines_above_the_limit_are_cut_and_marked() {
        let fits = "A".repeat(MAX_LENGTH);
        let text = format!("{fits}\r\n{fits}BCD\nNext É\n{fits}{fits}");
        let mut expected = Vec::new();
        for part in [
            fits.to_ascii_lowercase().as_bytes(),
            b"\r\n",
            fits.to_ascii_lowercase().as_bytes(),
            b"\xFF\n",
            "next É\n".as_bytes(),
            fits.to_ascii_lowercase().as_bytes(),
            b"\xFF",
        ] {
            expected.extend_from_slice(part);
        }
        for buffer in [1, 7, 1024, 10_000] {
            assert_eq!(read(text.as_bytes(), buffer), expected, "{buffer}");
        }
    }
}
