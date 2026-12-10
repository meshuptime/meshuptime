//! Incremental newline-delimited JSON framing with a bounded line length. A final line
//! without a trailing newline is still delivered (upstream corro-client #591 drops its
//! last byte).

use crate::Error;

#[derive(Debug)]
pub struct NdjsonDecoder {
    buf: Vec<u8>,
    scanned: usize,
    max_line: usize,
}

fn trimmed(line: &[u8]) -> &[u8] {
    let start = line
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(line.len());
    let end = line
        .iter()
        .rposition(|b| !b.is_ascii_whitespace())
        .map_or(start, |i| i + 1);
    &line[start..end.max(start)]
}

impl NdjsonDecoder {
    pub fn new(max_line: usize) -> Self {
        NdjsonDecoder {
            buf: Vec::new(),
            scanned: 0,
            max_line,
        }
    }

    /// Feed bytes; returns every complete non-empty line (without the newline).
    pub fn push(&mut self, bytes: &[u8]) -> Result<Vec<Vec<u8>>, Error> {
        self.buf.extend_from_slice(bytes);
        let mut lines = Vec::new();
        let mut start = 0;
        let mut i = self.scanned;
        while i < self.buf.len() {
            if self.buf[i] == b'\n' {
                let line = trimmed(&self.buf[start..i]);
                if !line.is_empty() {
                    lines.push(line.to_vec());
                }
                start = i + 1;
            }
            i += 1;
        }
        self.buf.drain(..start);
        self.scanned = self.buf.len();
        if self.buf.len() > self.max_line {
            return Err(Error::Protocol(format!(
                "NDJSON line exceeds {} bytes",
                self.max_line
            )));
        }
        Ok(lines)
    }

    /// End of stream: the trailing line, if any, even without a newline.
    pub fn finish(self) -> Result<Option<Vec<u8>>, Error> {
        let line = trimmed(&self.buf);
        Ok(if line.is_empty() {
            None
        } else {
            Some(line.to_vec())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_lines_across_chunks() {
        let mut d = NdjsonDecoder::new(1024);
        assert_eq!(
            d.push(b"{\"a\":1}\n{\"b\"").unwrap(),
            vec![b"{\"a\":1}".to_vec()]
        );
        assert_eq!(d.push(b":2}\n").unwrap(), vec![b"{\"b\":2}".to_vec()]);
        assert_eq!(d.finish().unwrap(), None);
    }

    #[test]
    fn final_line_without_newline_is_kept() {
        let mut d = NdjsonDecoder::new(1024);
        assert_eq!(d.push(b"x\ny").unwrap(), vec![b"x".to_vec()]);
        assert_eq!(
            d.finish().unwrap(),
            Some(b"y".to_vec()),
            "upstream corro-client bug #591"
        );
    }

    #[test]
    fn blank_lines_and_crlf_are_tolerated() {
        let mut d = NdjsonDecoder::new(1024);
        assert_eq!(
            d.push(b"a\r\n\n  \nb\n").unwrap(),
            vec![b"a".to_vec(), b"b".to_vec()]
        );
    }

    #[test]
    fn line_over_limit_is_protocol_error() {
        let mut d = NdjsonDecoder::new(16);
        assert!(matches!(
            d.push(&[b'x'; 20]),
            Err(crate::Error::Protocol(_))
        ));
        let mut d = NdjsonDecoder::new(16);
        assert!(d.push(b"short\n").is_ok());
    }
}
