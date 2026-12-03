use std::fmt;

const PUNYCODE_BASE: f64 = 36.0;
const PUNYCODE_TMIN: f64 = 1.0;
const PUNYCODE_TMAX: f64 = 26.0;
const PUNYCODE_SKEW: f64 = 38.0;
const PUNYCODE_DAMP: f64 = 700.0;
const PUNYCODE_INITIAL_BIAS: f64 = 72.0;
const PUNYCODE_INITIAL_N: f64 = 128.0;

#[derive(Debug, Clone, PartialEq)]
pub enum DecodeError {
    Malformed,
    InvalidCodePoint(f64),
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DecodeError::Malformed => f.write_str("null"),
            DecodeError::InvalidCodePoint(cp) => {
                write!(f, "Invalid code point {}", js_number(*cp))
            }
        }
    }
}

impl std::error::Error for DecodeError {}

fn js_number(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 1e21 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
}

fn to_int32(value: f64) -> i32 {
    if !value.is_finite() {
        return 0;
    }
    let modulo = value.trunc().rem_euclid(4_294_967_296.0);
    if modulo >= 2_147_483_648.0 {
        (modulo - 4_294_967_296.0) as i32
    } else {
        modulo as i32
    }
}

pub fn is_ace_prefixed(value: &str) -> bool {
    value.to_lowercase().starts_with("xn--")
}

fn adapt(delta: f64, num_points: f64, first_time: bool) -> f64 {
    let mut delta = if first_time {
        (delta / PUNYCODE_DAMP).floor()
    } else {
        f64::from(to_int32(delta) >> 1)
    };
    delta += (delta / num_points).floor();
    let mut k = 0.0;
    let limit = f64::from(to_int32((PUNYCODE_BASE - PUNYCODE_TMIN) * PUNYCODE_TMAX) >> 1);
    while delta > limit {
        delta = (delta / (PUNYCODE_BASE - PUNYCODE_TMIN)).floor();
        k += PUNYCODE_BASE;
    }
    k + (((PUNYCODE_BASE - PUNYCODE_TMIN + 1.0) * delta) / (delta + PUNYCODE_SKEW)).floor()
}

fn threshold(k: f64, bias: f64) -> f64 {
    if k <= bias {
        PUNYCODE_TMIN
    } else if k >= bias + PUNYCODE_TMAX {
        PUNYCODE_TMAX
    } else {
        k - bias
    }
}

fn from_code_points(code_points: &[f64]) -> Result<String, DecodeError> {
    let mut units: Vec<u16> = Vec::with_capacity(code_points.len());
    for &cp in code_points {
        if cp.fract() != 0.0 || !(0.0..=1_114_111.0).contains(&cp) {
            return Err(DecodeError::InvalidCodePoint(cp));
        }
        let cp = cp as u32;
        if cp >= 0x1_0000 {
            let v = cp - 0x1_0000;
            units.push(0xd800 + (v >> 10) as u16);
            units.push(0xdc00 + (v & 0x3ff) as u16);
        } else {
            units.push(cp as u16);
        }
    }
    Ok(String::from_utf16_lossy(&units))
}

pub fn decode(value: &str) -> Result<String, DecodeError> {
    let units: Vec<u16> = value.encode_utf16().collect();
    let mut output: Vec<f64> = Vec::new();
    let mut n = PUNYCODE_INITIAL_N;
    let mut i = 0.0;
    let mut bias = PUNYCODE_INITIAL_BIAS;
    let delim_idx = units.iter().rposition(|&u| u == u16::from(b'-'));
    if let Some(delim) = delim_idx.filter(|&d| d > 0) {
        for &cp in &units[..delim] {
            if cp >= 128 {
                return Err(DecodeError::Malformed);
            }
            output.push(f64::from(cp));
        }
    }
    let mut in_idx = delim_idx.map_or(0, |d| d + 1);
    while in_idx < units.len() {
        let old_i = i;
        let mut w = 1.0;
        let mut k = PUNYCODE_BASE;
        loop {
            if in_idx >= units.len() {
                return Err(DecodeError::Malformed);
            }
            let ch = units[in_idx];
            in_idx += 1;
            let digit = if (0x61..=0x7a).contains(&ch) {
                f64::from(ch - 0x61)
            } else if (0x30..=0x39).contains(&ch) {
                f64::from(ch - 0x30 + 26)
            } else {
                return Err(DecodeError::Malformed);
            };
            i += digit * w;
            let t = threshold(k, bias);
            if digit < t {
                break;
            }
            w *= PUNYCODE_BASE - t;
            k += PUNYCODE_BASE;
        }
        let out_len = (output.len() + 1) as f64;
        bias = adapt(i - old_i, out_len, old_i == 0.0);
        n += (i / out_len).floor();
        i %= out_len;
        let at = (i as usize).min(output.len());
        output.insert(at, n);
        i += 1.0;
    }
    from_code_points(&output)
}

fn digit_to_char(digit: f64) -> char {
    let digit = digit as u32;
    let code = if digit < 26 {
        digit + 0x61
    } else {
        digit - 26 + 0x30
    };
    char::from_u32(code).unwrap_or('\u{fffd}')
}

pub fn encode(input: &str) -> String {
    let basic: String = input.chars().filter(char::is_ascii).collect();
    let basic_length = basic.len() as f64;
    let mut result = String::new();
    if basic_length > 0.0 {
        result.push_str(&basic);
        result.push('-');
    }
    let code_points: Vec<f64> = input.chars().map(|c| f64::from(c as u32)).collect();
    let total = code_points.len() as f64;
    let mut n = PUNYCODE_INITIAL_N;
    let mut delta = 0.0;
    let mut bias = PUNYCODE_INITIAL_BIAS;
    let mut handled = basic_length;
    while handled < total {
        let mut m = f64::INFINITY;
        for &cp in &code_points {
            if cp >= n && cp < m {
                m = cp;
            }
        }
        delta += (m - n) * (handled + 1.0);
        n = m;
        for &cp in &code_points {
            if cp < n {
                delta += 1.0;
            }
            if cp == n {
                let mut q = delta;
                let mut k = PUNYCODE_BASE;
                loop {
                    let t = threshold(k, bias);
                    if q < t {
                        break;
                    }
                    let digit = t + ((q - t) % (PUNYCODE_BASE - t));
                    result.push(digit_to_char(digit));
                    q = ((q - t) / (PUNYCODE_BASE - t)).floor();
                    k += PUNYCODE_BASE;
                }
                result.push(digit_to_char(q));
                bias = adapt(delta, handled + 1.0, handled == basic_length);
                delta = 0.0;
                handled += 1.0;
            }
        }
        delta += 1.0;
        n += 1.0;
    }
    result
}
