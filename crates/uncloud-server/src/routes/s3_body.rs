//! Decoder for the `aws-chunked` request encoding.
//!
//! AWS clients wrap upload bodies as `<hex size>[;chunk-signature=..]\r\n
//! <data>\r\n ... 0\r\n<trailers>\r\n`. The per-chunk signatures and trailing
//! checksums are not verified: the request itself is signed, and the decoded
//! length is checked by the caller.

const MAX_LINE_BYTES: usize = 8 * 1024;

#[derive(Debug, PartialEq, Eq)]
enum State {
    Header,
    Data { remaining: usize },
    DataEnd,
    Trailers,
}

#[derive(Debug)]
pub struct AwsChunkedDecoder {
    state: State,
    line: Vec<u8>,
}

impl AwsChunkedDecoder {
    pub fn new() -> Self {
        Self {
            state: State::Header,
            line: Vec::new(),
        }
    }

    /// Decode the next piece of the body, appending the payload to `out`.
    pub fn decode(&mut self, mut input: &[u8], out: &mut Vec<u8>) -> Result<(), &'static str> {
        while !input.is_empty() {
            if let State::Data { remaining } = &mut self.state {
                let n = input.len().min(*remaining);
                out.extend_from_slice(&input[..n]);
                input = &input[n..];
                *remaining -= n;
                if *remaining == 0 {
                    self.state = State::DataEnd;
                }
                continue;
            }

            let byte = input[0];
            input = &input[1..];
            if byte != b'\n' {
                if self.line.len() >= MAX_LINE_BYTES {
                    return Err("chunk header too long");
                }
                self.line.push(byte);
                continue;
            }
            let line = std::mem::take(&mut self.line);
            let line = line.strip_suffix(b"\r").unwrap_or(&line);
            self.state = match self.state {
                State::Header => match parse_chunk_size(line)? {
                    0 => State::Trailers,
                    remaining => State::Data { remaining },
                },
                State::DataEnd if line.is_empty() => State::Header,
                State::DataEnd => return Err("chunk longer than declared"),
                State::Trailers => State::Trailers,
                State::Data { .. } => unreachable!("handled above"),
            };
        }
        Ok(())
    }

    /// Whether the terminating zero-length chunk has arrived.
    pub fn is_finished(&self) -> bool {
        self.state == State::Trailers
    }
}

fn parse_chunk_size(line: &[u8]) -> Result<usize, &'static str> {
    let size = line.split(|b| *b == b';').next().unwrap_or(line);
    std::str::from_utf8(size)
        .ok()
        .and_then(|s| usize::from_str_radix(s.trim(), 16).ok())
        .ok_or("invalid chunk size")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_in_pieces(body: &[u8], piece: usize) -> Result<(Vec<u8>, bool), &'static str> {
        let mut decoder = AwsChunkedDecoder::new();
        let mut out = Vec::new();
        for part in body.chunks(piece) {
            decoder.decode(part, &mut out)?;
        }
        Ok((out, decoder.is_finished()))
    }

    #[test]
    fn decodes_regardless_of_how_the_body_is_split() {
        let body = b"5;chunk-signature=abc\r\nhe\r\nl\r\nB\r\no wonderful\r\n0;chunk-signature=def\r\nx-amz-checksum-crc32:AAAA==\r\n\r\n";
        for piece in 1..=body.len() {
            assert_eq!(
                decode_in_pieces(body, piece).unwrap(),
                (b"he\r\nlo wonderful".to_vec(), true),
                "piece size {piece}"
            );
        }
    }

    #[test]
    fn detects_truncated_and_malformed_bodies() {
        assert!(!decode_in_pieces(b"5\r\nhel", 3).unwrap().1);
        assert!(!decode_in_pieces(b"5\r\nhello\r\n", 3).unwrap().1);
        assert!(decode_in_pieces(b"zz\r\nhello\r\n", 3).is_err());
        assert!(decode_in_pieces(b"2\r\nhello\r\n0\r\n\r\n", 3).is_err());
        assert!(decode_in_pieces(&[b'1'; MAX_LINE_BYTES + 1], 100).is_err());
    }
}
