use std::{fmt, sync::Arc};

pub const MAX_UUID_V7_TIMESTAMP: i64 = 0xffff_ffff_ffff;
const MAX_SEQUENCE: u64 = (1 << 41) - 1;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UuidV7Error {
    TimestampOutOfRange,
    SequenceExhausted,
}

impl fmt::Display for UuidV7Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TimestampOutOfRange => write!(
                formatter,
                "UUIDv7 timestamp must be an integer between 0 and {MAX_UUID_V7_TIMESTAMP}"
            ),
            Self::SequenceExhausted => formatter.write_str("UUIDv7 generator sequence exhausted"),
        }
    }
}

impl std::error::Error for UuidV7Error {}

type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;
type RandomFill = Arc<dyn Fn(&mut [u8]) + Send + Sync>;

pub struct UuidV7Generator {
    now: Clock,
    random: RandomFill,
    last_ordinary_timestamp: i64,
    sequence: Option<u64>,
}

impl Default for UuidV7Generator {
    fn default() -> Self {
        Self::with_sources(
            Arc::new(crate::utils::event_stream::now_ms),
            Arc::new(|bytes| rand::fill(bytes)),
        )
    }
}

impl UuidV7Generator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_sources(now: Clock, random: RandomFill) -> Self {
        Self {
            now,
            random,
            last_ordinary_timestamp: -1,
            sequence: None,
        }
    }

    pub fn next(&mut self, timestamp_ms: Option<f64>) -> Result<String, UuidV7Error> {
        let requested = timestamp_ms.unwrap_or_else(|| (self.now)() as f64);
        if !requested.is_finite()
            || requested.fract() != 0.0
            || !(0.0..=MAX_UUID_V7_TIMESTAMP as f64).contains(&requested)
        {
            return Err(UuidV7Error::TimestampOutOfRange);
        }
        let requested = requested as i64;
        let effective = match timestamp_ms {
            Some(_) => requested,
            None => requested.max(self.last_ordinary_timestamp),
        };
        if timestamp_ms.is_none() {
            self.last_ordinary_timestamp = effective;
        }

        let mut bytes = [0u8; 16];
        (self.random)(&mut bytes);
        let sequence = match self.sequence {
            None => {
                (u64::from(bytes[1]) << 32)
                    | (u64::from(bytes[2]) << 24)
                    | (u64::from(bytes[3]) << 16)
                    | (u64::from(bytes[4]) << 8)
                    | u64::from(bytes[5])
            }
            Some(MAX_SEQUENCE) => return Err(UuidV7Error::SequenceExhausted),
            Some(sequence) => sequence + 1,
        };
        self.sequence = Some(sequence);

        let timestamp = effective as u64;
        for (index, byte) in bytes.iter_mut().take(6).enumerate() {
            *byte = ((timestamp >> ((5 - index) * 8)) & 0xff) as u8;
        }
        bytes[6] = 0x70 | ((sequence >> 37) & 0x0f) as u8;
        bytes[7] = ((sequence >> 29) & 0xff) as u8;
        bytes[8] = 0x80 | ((sequence >> 23) & 0x3f) as u8;
        bytes[9] = ((sequence >> 15) & 0xff) as u8;
        bytes[10] = ((sequence >> 7) & 0xff) as u8;
        bytes[11] = (((sequence & 0x7f) << 1) as u8) | (bytes[11] & 0x01);

        let hex = hex::encode(bytes);
        Ok(format!(
            "{}-{}-{}-{}-{}",
            &hex[0..8],
            &hex[8..12],
            &hex[12..16],
            &hex[16..20],
            &hex[20..32]
        ))
    }
}
