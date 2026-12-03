use std::collections::HashMap;

use super::sigv4::crc32;

const PRELUDE: usize = 8;
const MINIMUM: usize = PRELUDE + 8;

pub(super) struct FrameMessage {
    pub headers: HashMap<String, String>,
    pub payload: Vec<u8>,
}

#[derive(Default)]
pub(super) struct FrameDecoder {
    buffer: Vec<u8>,
}

fn u32_at(data: &[u8], offset: usize) -> u32 {
    u32::from_be_bytes([
        data[offset],
        data[offset + 1],
        data[offset + 2],
        data[offset + 3],
    ])
}

impl FrameDecoder {
    pub fn push(&mut self, chunk: &[u8]) {
        self.buffer.extend_from_slice(chunk);
    }

    pub fn has_partial(&self) -> bool {
        !self.buffer.is_empty()
    }

    pub fn next_message(&mut self) -> Result<Option<FrameMessage>, String> {
        if self.buffer.len() < 4 {
            return Ok(None);
        }
        let total = u32_at(&self.buffer, 0) as usize;
        if total < MINIMUM {
            return Err(
                "Provided message too short to accommodate event stream message overhead".into(),
            );
        }
        if self.buffer.len() < total {
            return Ok(None);
        }
        let frame: Vec<u8> = self.buffer.drain(..total).collect();
        let headers_length = u32_at(&frame, 4) as usize;
        let expected_prelude = u32_at(&frame, PRELUDE);
        let actual_prelude = crc32(&frame[..PRELUDE]);
        if expected_prelude != actual_prelude {
            return Err(format!(
                "The prelude checksum specified in the message ({expected_prelude}) does not match the calculated CRC32 checksum ({actual_prelude})"
            ));
        }
        let expected_message = u32_at(&frame, total - 4);
        let actual_message = crc32(&frame[..total - 4]);
        if expected_message != actual_message {
            return Err(format!(
                "The message checksum ({actual_message}) did not match the expected value of {expected_message}"
            ));
        }
        let headers_end = PRELUDE + 4 + headers_length;
        if headers_end > total - 4 {
            return Err("Unrecognized header type tag".into());
        }
        let headers = parse_headers(&frame[PRELUDE + 4..headers_end])?;
        Ok(Some(FrameMessage {
            headers,
            payload: frame[headers_end..total - 4].to_vec(),
        }))
    }
}

fn parse_headers(data: &[u8]) -> Result<HashMap<String, String>, String> {
    let mut headers = HashMap::new();
    let mut position = 0;
    let truncated = || "Unrecognized header type tag".to_owned();
    while position < data.len() {
        let name_length = usize::from(data[position]);
        position += 1;
        let name = data
            .get(position..position + name_length)
            .ok_or_else(truncated)?;
        let name = String::from_utf8_lossy(name).into_owned();
        position += name_length;
        let tag = *data.get(position).ok_or_else(truncated)?;
        position += 1;
        let (value, advance) = match tag {
            0 => ("true".to_owned(), 0),
            1 => ("false".to_owned(), 0),
            2 => (String::new(), 1),
            3 => (String::new(), 2),
            4 => (String::new(), 4),
            5 | 8 => (String::new(), 8),
            6 | 7 => {
                let length_bytes = data.get(position..position + 2).ok_or_else(truncated)?;
                let length = usize::from(u16::from_be_bytes([length_bytes[0], length_bytes[1]]));
                let bytes = data
                    .get(position + 2..position + 2 + length)
                    .ok_or_else(truncated)?;
                (String::from_utf8_lossy(bytes).into_owned(), 2 + length)
            }
            9 => (String::new(), 16),
            _ => return Err(truncated()),
        };
        position += advance;
        headers.insert(name, value);
    }
    Ok(headers)
}
