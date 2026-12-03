use std::cmp::Ordering;
use std::fmt;

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct BigInt {
    negative: bool,
    digits: Vec<u8>,
}

impl BigInt {
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim_matches(js_whitespace);
        let (negative, signed, text) = match text.as_bytes().first() {
            Some(b'-') => (true, true, &text[1..]),
            Some(b'+') => (false, true, &text[1..]),
            _ => (false, false, text),
        };
        if signed && text.is_empty() {
            return None;
        }
        if !signed && let Some((radix, digits)) = prefixed_integer(text) {
            if digits.is_empty() {
                return None;
            }
            let mut decimal = vec![0];
            for digit in digits.chars() {
                multiply_add(&mut decimal, radix, digit.to_digit(radix)?);
            }
            return Some(Self {
                negative: false,
                digits: decimal,
            });
        }
        if !text.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let digits: Vec<_> = text
            .trim_start_matches('0')
            .bytes()
            .map(|b| b - b'0')
            .collect();
        Some(Self {
            negative: negative && !digits.is_empty(),
            digits: if digits.is_empty() { vec![0] } else { digits },
        })
    }

    pub fn from_integer(number: f64) -> Option<Self> {
        if !number.is_finite() || number.fract() != 0.0 {
            return None;
        }
        Self::parse(&format!("{number:.0}"))
    }

    pub fn is_zero(&self) -> bool {
        self.digits == [0]
    }

    pub fn is_multiple_of(&self, divisor: &Self) -> bool {
        if divisor.is_zero() {
            return false;
        }
        if self.is_zero() || divisor.digits == [1] {
            return true;
        }
        if magnitude_cmp(&self.digits, &divisor.digits).is_lt() {
            return false;
        }
        let mut remainder = Vec::new();
        for &digit in &self.digits {
            if !remainder.is_empty() || digit != 0 {
                remainder.push(digit);
            }
            while !magnitude_cmp(&remainder, &divisor.digits).is_lt() {
                subtract(&mut remainder, &divisor.digits);
            }
        }
        remainder.is_empty()
    }

    pub(crate) fn cmp_number(&self, number: f64) -> Option<Ordering> {
        if number.is_nan() {
            return None;
        }
        if number.is_infinite() {
            return Some(if number.is_sign_positive() {
                Ordering::Less
            } else {
                Ordering::Greater
            });
        }
        let integer = Self::from_integer(number.trunc())?;
        Some(self.cmp(&integer).then_with(|| {
            0.0_f64
                .partial_cmp(&number.fract())
                .unwrap_or(Ordering::Equal)
        }))
    }
}

impl Ord for BigInt {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self.negative, other.negative) {
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            (false, false) => magnitude_cmp(&self.digits, &other.digits),
            (true, true) => magnitude_cmp(&other.digits, &self.digits),
        }
    }
}

impl PartialOrd for BigInt {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for BigInt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.negative {
            f.write_str("-")?;
        }
        for digit in &self.digits {
            write!(f, "{digit}")?;
        }
        Ok(())
    }
}

fn multiply_add(digits: &mut Vec<u8>, radix: u32, mut carry: u32) {
    for digit in digits.iter_mut().rev() {
        carry += u32::from(*digit) * radix;
        *digit = (carry % 10) as u8;
        carry /= 10;
    }
    while carry != 0 {
        digits.insert(0, (carry % 10) as u8);
        carry /= 10;
    }
}

fn magnitude_cmp(left: &[u8], right: &[u8]) -> Ordering {
    left.len().cmp(&right.len()).then_with(|| left.cmp(right))
}

fn subtract(left: &mut Vec<u8>, right: &[u8]) {
    let mut borrow = 0;
    let mut right = right.iter().rev().copied();
    for digit in left.iter_mut().rev() {
        let subtrahend = right.next().unwrap_or(0) + borrow;
        borrow = u8::from(*digit < subtrahend);
        *digit = *digit + borrow * 10 - subtrahend;
    }
    let zeros = left.iter().take_while(|&&digit| digit == 0).count();
    left.drain(..zeros);
}

fn prefixed_integer(text: &str) -> Option<(u32, &str)> {
    match text.as_bytes().get(..2)? {
        b"0x" | b"0X" => Some((16, &text[2..])),
        b"0o" | b"0O" => Some((8, &text[2..])),
        b"0b" | b"0B" => Some((2, &text[2..])),
        _ => None,
    }
}

pub(crate) fn js_whitespace(c: char) -> bool {
    matches!(c, '\t'..='\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}')
}

pub(crate) fn parse_number(text: &str) -> f64 {
    let text = text.trim_matches(js_whitespace);
    match text {
        "" => 0.0,
        "Infinity" | "+Infinity" => f64::INFINITY,
        "-Infinity" => f64::NEG_INFINITY,
        _ if prefixed_integer(text).is_some() => BigInt::parse(text)
            .and_then(|integer| integer.to_string().parse().ok())
            .unwrap_or(f64::NAN),
        _ if text
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'.' | b'+' | b'-' | b'e' | b'E')) =>
        {
            text.parse().unwrap_or(f64::NAN)
        }
        _ => f64::NAN,
    }
}

fn decimal(number: f64) -> (u64, i32) {
    let text = serde_json::Number::from_f64(number.abs())
        .map(|n| n.to_string())
        .unwrap_or_default();
    let (mantissa, exponent) = text.split_once(['e', 'E']).unwrap_or((&text, "0"));
    let mut exponent = exponent.parse().unwrap_or(0);
    let (integer, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    exponent -= fraction.len() as i32;
    let digits = format!("{integer}{fraction}");
    let significant = digits.trim_end_matches('0');
    exponent += (digits.len() - significant.len()) as i32;
    (significant.parse().unwrap_or(0), exponent)
}

pub(crate) fn number_to_string(number: f64) -> String {
    if number.is_nan() {
        return "NaN".into();
    }
    if number.is_infinite() {
        return if number.is_sign_positive() {
            "Infinity"
        } else {
            "-Infinity"
        }
        .into();
    }
    if number == 0.0 {
        return "0".into();
    }
    let (coefficient, exponent) = decimal(number);
    let digits = coefficient.to_string();
    let point = digits.len() as i32 + exponent;
    let mut result = if number.is_sign_negative() {
        "-".to_owned()
    } else {
        String::new()
    };
    if (1..=21).contains(&point) {
        let point = point as usize;
        if point < digits.len() {
            result.push_str(&digits[..point]);
            result.push('.');
            result.push_str(&digits[point..]);
        } else {
            result.push_str(&digits);
            result.extend(std::iter::repeat_n('0', point - digits.len()));
        }
    } else if (-5..=0).contains(&point) {
        result.push_str("0.");
        result.extend(std::iter::repeat_n('0', (-point) as usize));
        result.push_str(&digits);
    } else {
        result.push_str(&digits[..1]);
        if digits.len() > 1 {
            result.push('.');
            result.push_str(&digits[1..]);
        }
        result.push_str(&format!("e{:+}", point - 1));
    }
    result
}

pub(crate) fn is_multiple_number(value: f64, divisor: f64) -> bool {
    let quotient = value / divisor;
    if quotient.fract() == 0.0 {
        return true;
    }
    if !quotient.is_finite() {
        return value % divisor == 0.0;
    }
    let (mut value, value_exp) = decimal(value);
    let (mut divisor, divisor_exp) = decimal(divisor);
    if value_exp >= divisor_exp {
        value %= divisor;
        for _ in divisor_exp..value_exp {
            value = value * 10 % divisor;
        }
        value == 0
    } else {
        for _ in value_exp..divisor_exp {
            if divisor > value / 10 {
                return false;
            }
            divisor *= 10;
        }
        value.is_multiple_of(divisor)
    }
}
