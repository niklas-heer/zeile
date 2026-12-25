//! Lines from a stream that may be slow, endless or cut off.

use std::io::{self, ErrorKind, Read};

const CHUNK: usize = 16 * 1024;

/// What [`LineReader`] found.
#[derive(Debug, PartialEq, Eq)]
pub enum Line {
    /// A line without its ending.
    Text(Vec<u8>),
    /// A line over the limit. Its rest is skipped if the caller goes on reading.
    TooLong,
    /// The stream ended. A last line without an ending is dropped: it may be cut off.
    End,
}

/// Splits a stream into lines and never holds more than `max` bytes of one.
///
/// A read that times out loses nothing: the next call goes on where it stopped.
pub struct LineReader<R> {
    inner: R,
    buf: Vec<u8>,
    /// Bytes of `buf` already searched for a line ending.
    searched: usize,
    max: usize,
    skipping: bool,
}

impl<R: Read> LineReader<R> {
    pub fn new(inner: R, max: usize) -> Self {
        Self {
            inner,
            buf: Vec::new(),
            searched: 0,
            max,
            skipping: false,
        }
    }

    /// Whether a line has started and not ended yet.
    pub fn in_line(&self) -> bool {
        self.skipping || !self.buf.is_empty()
    }

    pub fn get_ref(&self) -> &R {
        &self.inner
    }

    /// The next line that is already here, without reading.
    pub fn buffered(&mut self) -> Option<Line> {
        loop {
            let end = self.buf[self.searched..].iter().position(|b| *b == b'\n');
            let Some(end) = end.map(|at| at + self.searched) else {
                if self.skipping {
                    self.buf.clear();
                } else if self.buf.len() > self.max {
                    self.buf = Vec::new();
                    self.searched = 0;
                    self.skipping = true;
                    return Some(Line::TooLong);
                }
                self.searched = self.buf.len();
                return None;
            };
            let mut line: Vec<u8> = self.buf.drain(..=end).collect();
            self.searched = 0;
            // One large source must not pin its memory for the life of the connection.
            if self.buf.is_empty() {
                self.buf.shrink_to(CHUNK);
            }
            if std::mem::take(&mut self.skipping) {
                continue;
            }
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            if line.len() > self.max {
                return Some(Line::TooLong);
            }
            return Some(Line::Text(line));
        }
    }

    /// Reads once. `false` means the stream ended.
    pub fn fill(&mut self) -> io::Result<bool> {
        let mut chunk = [0u8; CHUNK];
        loop {
            match self.inner.read(&mut chunk) {
                Ok(n) => {
                    self.buf.extend_from_slice(&chunk[..n]);
                    return Ok(n > 0);
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
    }

    /// Blocks until there is a line or the stream ends.
    pub fn next_line(&mut self) -> io::Result<Line> {
        loop {
            if let Some(line) = self.buffered() {
                return Ok(line);
            }
            if !self.fill()? {
                return Ok(Line::End);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Hands out one byte at a time, with a timeout before each.
    struct Dribble<'a>(&'a [u8], bool);

    impl Read for Dribble<'_> {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            self.1 = !self.1;
            if self.1 {
                return Err(ErrorKind::WouldBlock.into());
            }
            let Some((first, rest)) = self.0.split_first() else {
                return Ok(0);
            };
            out[0] = *first;
            self.0 = rest;
            Ok(1)
        }
    }

    fn all(text: &[u8], max: usize) -> Vec<Line> {
        let mut reader = LineReader::new(text, max);
        let mut lines = Vec::new();
        loop {
            match reader.next_line().unwrap() {
                Line::End => return lines,
                line => lines.push(line),
            }
        }
    }

    #[test]
    fn splits_lines_and_drops_a_cut_off_tail() {
        assert_eq!(
            all(b"one\r\n\ntwo\nthr", 10),
            [
                Line::Text(b"one".to_vec()),
                Line::Text(Vec::new()),
                Line::Text(b"two".to_vec())
            ]
        );
    }

    #[test]
    fn a_long_line_is_reported_once_and_skipped() {
        let mut text = vec![b'x'; CHUNK * 3];
        text.extend_from_slice(b"\nnext\n12345\n123456\nok\n");
        assert_eq!(
            all(&text, 5),
            [
                Line::TooLong,
                Line::Text(b"next".to_vec()),
                Line::Text(b"12345".to_vec()),
                Line::TooLong,
                Line::Text(b"ok".to_vec())
            ]
        );
    }

    #[test]
    fn a_timeout_loses_nothing() {
        let mut reader = LineReader::new(Dribble(b"slow\n", false), 10);
        let mut waits = 0;
        loop {
            match reader.next_line() {
                Ok(line) => {
                    assert_eq!(line, Line::Text(b"slow".to_vec()));
                    break;
                }
                Err(e) => assert_eq!(e.kind(), ErrorKind::WouldBlock),
            }
            waits += 1;
        }
        assert_eq!(waits, 5);
    }
}
