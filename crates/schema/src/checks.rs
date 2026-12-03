use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::HashSet;
use std::sync::{Arc, OnceLock, Weak};

use crate::number::is_multiple_number;
use crate::{BigInt, StringValue, Value};

#[derive(Default)]
pub struct Scope {
    uris: Vec<String>,
}

impl Scope {
    pub fn uris(&self) -> &[String] {
        &self.uris
    }

    pub(crate) fn with_uri<T>(&mut self, uri: &str, run: impl FnOnce(&mut Self) -> T) -> T {
        self.uris.push(uri.to_owned());
        let result = run(self);
        self.uris.pop();
        result
    }
}

#[derive(Clone)]
pub struct Regex(Arc<RegexInner>);

struct RegexInner {
    inner: regress::Regex,
    unicode: bool,
}

pub(crate) struct WeakRegex(Weak<RegexInner>);

impl WeakRegex {
    pub(crate) fn upgrade(&self) -> Option<Regex> {
        self.0.upgrade().map(Regex)
    }
}

impl Regex {
    pub fn new(pattern: &str, flags: &str) -> Result<Self, regress::Error> {
        let unicode = flags.contains(['u', 'v']);
        let inner = if unicode {
            regress::Regex::with_flags(pattern, flags)?
        } else {
            regress::Regex::from_unicode(pattern.encode_utf16().map(u32::from), flags)?
        };
        Ok(Self(Arc::new(RegexInner { inner, unicode })))
    }

    pub(crate) fn from_string(pattern: &StringValue, flags: &str) -> Result<Self, regress::Error> {
        if let Some(text) = pattern.as_str() {
            return Self::new(text, flags);
        }
        let units = pattern.units();
        let unicode = flags.contains(['u', 'v']);
        let inner = if unicode {
            let code_points = char::decode_utf16(units.iter().copied()).map(|point| {
                point.map_or_else(|error| u32::from(error.unpaired_surrogate()), u32::from)
            });
            regress::Regex::from_unicode(code_points, flags)?
        } else {
            regress::Regex::from_unicode(units.iter().copied().map(u32::from), flags)?
        };
        Ok(Self(Arc::new(RegexInner { inner, unicode })))
    }

    pub(crate) fn downgrade(&self) -> WeakRegex {
        WeakRegex(Arc::downgrade(&self.0))
    }

    pub fn shares_pattern_with(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    pub fn test(&self, value: &StringValue) -> bool {
        match value.as_str() {
            Some(text) => self.test_str(text),
            None => self.test_units(&value.units()),
        }
    }

    pub fn test_str(&self, value: &str) -> bool {
        if value.is_ascii() {
            return self.0.inner.find(value).is_some();
        }
        self.test_units(&value.encode_utf16().collect::<Vec<_>>())
    }

    fn test_units(&self, units: &[u16]) -> bool {
        if self.0.unicode {
            self.0.inner.find_from_utf16(units, 0).next().is_some()
        } else {
            self.0.inner.find_from_ucs2(units, 0).next().is_some()
        }
    }
}

type Predicate = dyn Fn(&Value, &mut Scope) -> bool + Send + Sync;

#[derive(Clone)]
pub struct Check(CheckKind);

#[derive(Clone)]
enum CheckKind {
    Leaf(Leaf),
    Custom(Arc<Predicate>),
}

#[derive(Clone)]
pub enum Leaf {
    Always,
    Never,
    Types(u16),
    Const(Arc<Value>),
    Enum(Arc<[Value]>),
    Number { integer: bool, bounds: Bounds<f64> },
    Length { min: f64, max: f64 },
    Pattern(Regex),
}

impl Check {
    pub fn new(predicate: impl Fn(&Value, &mut Scope) -> bool + Send + Sync + 'static) -> Self {
        Self(CheckKind::Custom(Arc::new(predicate)))
    }

    pub fn test(&self, value: &Value) -> bool {
        self.run(value, &mut Scope::default())
    }

    pub fn run(&self, value: &Value, scope: &mut Scope) -> bool {
        match &self.0 {
            CheckKind::Leaf(leaf) => leaf.test(value),
            CheckKind::Custom(predicate) => predicate(value, scope),
        }
    }
}

impl Leaf {
    pub fn test(&self, value: &Value) -> bool {
        match self {
            Self::Always => true,
            Self::Never => false,
            Self::Types(mask) => type_bits(value) & mask != 0,
            Self::Const(constant) => strict_equal(value, constant),
            Self::Enum(values) => values.iter().any(|item| strict_equal(value, item)),
            Self::Number { integer, bounds } => matches!(
                value,
                Value::Number(number) if number.is_finite()
                    && (!integer || number.fract() == 0.0)
                    && *number >= bounds.min && *number <= bounds.max
                    && *number > bounds.exclusive_min && *number < bounds.exclusive_max
            ),
            Self::Length { min, max } => {
                value.as_string().is_some_and(|v| length_ok(v, *min, *max))
            }
            Self::Pattern(regex) => value.as_string().is_some_and(|v| regex.test(v)),
        }
    }
}

pub const ALWAYS: Check = Check(CheckKind::Leaf(Leaf::Always));
pub const NEVER: Check = Check(CheckKind::Leaf(Leaf::Never));
pub const IS_ARRAY: Check = mask_check(ARRAY);
pub const IS_OBJECT: Check = mask_check(OBJECT);

pub fn leaf_of(check: &Check) -> Option<&Leaf> {
    match &check.0 {
        CheckKind::Leaf(leaf) => Some(leaf),
        CheckKind::Custom(_) => None,
    }
}

pub fn is_array(value: &Value) -> bool {
    matches!(value, Value::Array(_))
}

pub fn is_object(value: &Value) -> bool {
    matches!(
        value,
        Value::Object(_) | Value::Date(_) | Value::Map(_) | Value::Set(_)
    )
}

pub fn and(parts: Vec<Check>) -> Check {
    let mut parts = parts;
    match parts.len() {
        0 => ALWAYS,
        1 => parts.remove(0),
        _ => Check::new(move |v, scope| parts.iter().all(|check| check.run(v, scope))),
    }
}

pub type CheckSlot = Arc<OnceLock<Check>>;

pub fn indirect(slot: &CheckSlot) -> Check {
    let slot = Arc::downgrade(slot);
    Check::new(move |v, scope| {
        // INFALLIBLE: the compiled schema owns every slot and installs its target before evaluation.
        let slot = slot.upgrade().expect("compiled check slot");
        // INFALLIBLE: the compiler installs the target before evaluation.
        slot.get().expect("installed check").run(v, scope)
    })
}

pub fn scoped_check(uri: String, check: Check) -> Check {
    Check::new(move |v, scope| scope.with_uri(&uri, |scope| check.run(v, scope)))
}

const STRING: u16 = 1;
const NUMBER: u16 = 2;
const INTEGER: u16 = 4;
const BOOLEAN: u16 = 8;
const NULL: u16 = 16;
const ARRAY: u16 = 32;
const OBJECT: u16 = 64;
const BYTES: u16 = 128;
const BIGINT: u16 = 256;
const UNDEFINED: u16 = 512;

pub fn type_bit(name: &str) -> u16 {
    match name {
        "string" => STRING,
        "number" => NUMBER,
        "integer" => INTEGER,
        "boolean" => BOOLEAN,
        "null" => NULL,
        "array" => ARRAY,
        "object" => OBJECT,
        "bytes" => BYTES,
        "bigint" => BIGINT,
        "undefined" => UNDEFINED,
        _ => 0,
    }
}

pub fn type_mask(value: &Value) -> Result<u16, String> {
    match value {
        Value::Array(types) => Ok(types
            .iter()
            .filter_map(Value::as_str)
            .fold(0, |mask, name| mask | type_bit(name))),
        Value::String(_) | Value::Bytes(_) | Value::Map(_) => Ok(0),
        Value::Set(types) => Ok(types
            .iter()
            .filter_map(Value::as_str)
            .fold(0, |mask, name| mask | type_bit(name))),
        _ => Err("TypeError: types is not iterable".into()),
    }
}

pub fn type_check<'a>(types: impl IntoIterator<Item = &'a str>) -> Check {
    mask_check(
        types
            .into_iter()
            .fold(0, |mask, name| mask | type_bit(name)),
    )
}

fn type_bits(value: &Value) -> u16 {
    match value {
        Value::String(_) => STRING,
        Value::Number(n) if n.fract() == 0.0 => NUMBER | INTEGER,
        Value::Number(n) if n.is_finite() => NUMBER,
        Value::Number(_) => 0,
        Value::Bool(_) => BOOLEAN,
        Value::Null => NULL,
        Value::Array(_) => ARRAY,
        Value::Bytes(_) => BYTES,
        Value::BigInt(_) => BIGINT,
        Value::Undefined => UNDEFINED,
        _ => OBJECT,
    }
}

const fn mask_check(mask: u16) -> Check {
    Check(CheckKind::Leaf(Leaf::Types(mask)))
}

pub fn masked_any_check(mask: u16, checks: Vec<Check>) -> Check {
    if checks.is_empty() {
        return mask_check(mask);
    }
    let rest = any_check(checks);
    Check::new(move |v, scope| type_bits(v) & mask != 0 || rest.run(v, scope))
}

pub fn bytes_check(min: f64, max: f64) -> Check {
    Check::new(move |v, _| matches!(v, Value::Bytes(bytes) if in_length(bytes.len(), min, max)))
}

pub fn code_points(units: &[u16]) -> usize {
    char::decode_utf16(units.iter().copied()).count()
}

pub fn code_points_value(value: &Value) -> Result<usize, String> {
    match value {
        Value::String(text) => Ok(text.code_points()),
        Value::Null | Value::Undefined => Err(format!(
            "TypeError: Cannot read properties of {} (reading 'length')",
            value.js_string()?
        )),
        Value::Array(items) if !items.is_empty() => {
            Err("TypeError: s.charCodeAt is not a function".into())
        }
        Value::Bytes(bytes) if !bytes.is_empty() => {
            Err("TypeError: s.charCodeAt is not a function".into())
        }
        Value::Object(props)
            if props.get("length").unwrap_or(&Value::Undefined).numeric()? > 0.0 =>
        {
            Err("TypeError: s.charCodeAt is not a function".into())
        }
        _ => Ok(0),
    }
}

fn length_ok(value: &StringValue, min: f64, max: f64) -> bool {
    let units = value.len_utf16() as f64;
    if units < min {
        return false;
    }
    if units < 2.0 * min && (value.code_points() as f64) < min {
        return false;
    }
    units <= max || (value.code_points() as f64) <= max
}

pub type FormatCheck = Arc<dyn Fn(&StringValue) -> bool + Send + Sync>;

pub fn string_check(
    strict: bool,
    min: f64,
    max: f64,
    regex: Option<Regex>,
    format: Option<FormatCheck>,
) -> Check {
    if format.is_none() && strict {
        match &regex {
            None => return Check(CheckKind::Leaf(Leaf::Length { min, max })),
            Some(regex) if min == 0.0 && max == f64::INFINITY => {
                return Check(CheckKind::Leaf(Leaf::Pattern(regex.clone())));
            }
            _ => {}
        }
    }
    if !strict
        && min == 0.0
        && max == f64::INFINITY
        && format.is_none()
        && let Some(regex) = regex
    {
        return Check::new(move |v, _| v.as_string().is_none_or(|v| regex.test(v)));
    }
    Check::new(move |v, _| {
        let Some(v) = v.as_string() else {
            return !strict;
        };
        length_ok(v, min, max)
            && regex.as_ref().is_none_or(|regex| regex.test(v))
            && format.as_ref().is_none_or(|format| format(v))
    })
}

#[derive(Clone)]
pub enum Bound {
    Number(f64),
    BigInt(BigInt),
}

impl Bound {
    fn as_numeric(&self) -> Numeric<'_> {
        match self {
            Self::Number(n) => Numeric::Number(*n),
            Self::BigInt(n) => Numeric::BigInt(n),
        }
    }

    pub(crate) fn compare(&self, other: &Self) -> Option<Ordering> {
        self.as_numeric().compare(other.as_numeric())
    }

    pub fn is_multiple_of(&self, divisor: &Self) -> bool {
        self.as_numeric().is_multiple_of(divisor.as_numeric())
    }
}

#[derive(Clone, Copy)]
enum Numeric<'a> {
    Number(f64),
    BigInt(&'a BigInt),
}

impl Numeric<'_> {
    fn compare(self, other: Self) -> Option<Ordering> {
        match (self, other) {
            (Self::Number(a), Self::Number(b)) => a.partial_cmp(&b),
            (Self::BigInt(a), Self::BigInt(b)) => Some(a.cmp(b)),
            (Self::BigInt(a), Self::Number(b)) => a.cmp_number(b),
            (Self::Number(a), Self::BigInt(b)) => b.cmp_number(a).map(Ordering::reverse),
        }
    }

    fn is_multiple_of(self, divisor: Self) -> bool {
        match (self, divisor) {
            (Self::Number(a), Self::Number(b)) => is_multiple_number(a, b),
            (Self::BigInt(a), Self::BigInt(b)) => a.is_multiple_of(b),
            (Self::Number(a), Self::BigInt(b)) => {
                BigInt::from_integer(a).is_some_and(|a| a.is_multiple_of(b))
            }
            (Self::BigInt(a), Self::Number(b)) => {
                BigInt::from_integer(b).is_some_and(|b| a.is_multiple_of(&b))
            }
        }
    }
}

#[derive(Clone, Copy)]
pub struct Bounds<T = Bound> {
    pub min: T,
    pub max: T,
    pub exclusive_min: T,
    pub exclusive_max: T,
}

impl Default for Bounds {
    fn default() -> Self {
        Self {
            min: Bound::Number(f64::NEG_INFINITY),
            max: Bound::Number(f64::INFINITY),
            exclusive_min: Bound::Number(f64::NEG_INFINITY),
            exclusive_max: Bound::Number(f64::INFINITY),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum NumberMode {
    Loose,
    Number,
    Integer,
    BigInt,
}

pub fn number_check(mode: NumberMode, bounds: Bounds, divisor: Option<Bound>) -> Check {
    if matches!(mode, NumberMode::Number | NumberMode::Integer)
        && divisor.is_none()
        && let (
            Bound::Number(min),
            Bound::Number(max),
            Bound::Number(exclusive_min),
            Bound::Number(exclusive_max),
        ) = (
            &bounds.min,
            &bounds.max,
            &bounds.exclusive_min,
            &bounds.exclusive_max,
        )
    {
        return Check(CheckKind::Leaf(Leaf::Number {
            integer: mode == NumberMode::Integer,
            bounds: Bounds {
                min: *min,
                max: *max,
                exclusive_min: *exclusive_min,
                exclusive_max: *exclusive_max,
            },
        }));
    }
    Check::new(move |value, _| {
        let bound = match value {
            Value::Number(n) => {
                if mode == NumberMode::BigInt
                    || (mode != NumberMode::Loose && !n.is_finite())
                    || (mode == NumberMode::Integer && n.fract() != 0.0)
                {
                    return false;
                }
                Numeric::Number(*n)
            }
            Value::BigInt(n) if matches!(mode, NumberMode::BigInt | NumberMode::Loose) => {
                Numeric::BigInt(n)
            }
            Value::BigInt(_) => return false,
            _ => return mode == NumberMode::Loose,
        };
        bound
            .compare(bounds.min.as_numeric())
            .is_some_and(|order| !order.is_lt())
            && bound
                .compare(bounds.max.as_numeric())
                .is_some_and(|order| !order.is_gt())
            && bound
                .compare(bounds.exclusive_min.as_numeric())
                .is_some_and(Ordering::is_gt)
            && bound
                .compare(bounds.exclusive_max.as_numeric())
                .is_some_and(Ordering::is_lt)
            && divisor
                .as_ref()
                .is_none_or(|divisor| bound.is_multiple_of(divisor.as_numeric()))
    })
}

pub fn is_multiple(value: &Value, divisor: &Value) -> Result<bool, String> {
    if matches!(value, Value::BigInt(_)) || matches!(divisor, Value::BigInt(_)) {
        if [value, divisor]
            .iter()
            .any(|v| matches!(v, Value::Number(n) if n.fract() != 0.0))
        {
            return Ok(false);
        }
        let divisor = coerce_bigint(divisor)?;
        if divisor.is_zero() {
            return Ok(false);
        }
        return Ok(coerce_bigint(value)?.is_multiple_of(&divisor));
    }
    Ok(is_multiple_number(value.numeric()?, divisor.numeric()?))
}

fn coerce_bigint(value: &Value) -> Result<Cow<'_, BigInt>, String> {
    let integer = match value {
        Value::BigInt(n) => return Ok(Cow::Borrowed(n)),
        Value::Number(n) => BigInt::from_integer(*n),
        Value::Bool(n) => BigInt::parse(if *n { "1" } else { "0" }),
        Value::Null | Value::Undefined => {
            return Err(format!(
                "TypeError: Cannot convert {} to a BigInt",
                value.js_string()?
            ));
        }
        Value::Date(_) => BigInt::from_integer(value.numeric()?),
        value => {
            let text = value.js_string()?;
            return BigInt::parse(&text)
                .map(Cow::Owned)
                .ok_or_else(|| format!("SyntaxError: Cannot convert {text} to a BigInt"));
        }
    };
    integer.map(Cow::Owned).ok_or_else(|| {
        "RangeError: The number NaN cannot be converted to a BigInt because it is not an integer".into()
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Guard {
    None,
    Strict,
    Loose,
}

pub fn guard_object(inner: Check, strict: bool) -> Check {
    Check::new(move |v, scope| {
        if is_object(v) {
            inner.run(v, scope)
        } else {
            !strict
        }
    })
}

pub fn guard_array(inner: Check, strict: bool) -> Check {
    Check::new(move |v, scope| {
        if is_array(v) {
            inner.run(v, scope)
        } else {
            !strict
        }
    })
}

pub struct Property {
    pub key: String,
    pub check: Check,
    pub required: bool,
}

pub fn declared_object(
    entries: Vec<Property>,
    required_count: usize,
    closed: bool,
    guard: Guard,
) -> Check {
    let entries: indexmap::IndexMap<_, _> = entries
        .into_iter()
        .map(|p| (p.key, (p.check, p.required)))
        .collect();
    Check::new(move |v, scope| {
        if guard != Guard::None && !is_object(v) {
            return guard == Guard::Loose;
        }
        let mut required = 0;
        for (key, value) in v.as_object().into_iter().flatten() {
            let Some((check, needed)) = entries.get(key) else {
                if closed {
                    return false;
                }
                continue;
            };
            if matches!(value, Value::Undefined) && !needed {
                continue;
            }
            if !check.run(value, scope) {
                return false;
            }
            required += usize::from(*needed);
        }
        required == required_count
    })
}

pub type PropertyPattern = (Regex, Check);

pub fn open_object(
    entries: Vec<Property>,
    keys: Vec<String>,
    extra_required: Vec<String>,
    patterns: Vec<PropertyPattern>,
    additional: Option<Check>,
    guard: Guard,
) -> Check {
    let known: HashSet<_> = keys.into_iter().collect();
    Check::new(move |v, scope| {
        if guard != Guard::None && !is_object(v) {
            return guard == Guard::Loose;
        }
        for property in &entries {
            match v.own(&property.key) {
                None if property.required => return false,
                Some(Value::Undefined) if !property.required => {}
                Some(value) if !property.check.run(value, scope) => return false,
                _ => {}
            }
        }
        if extra_required.iter().any(|key| v.own(key).is_none()) {
            return false;
        }
        if patterns.is_empty() && additional.is_none() {
            return true;
        }
        v.as_object().into_iter().flatten().all(|(key, value)| {
            let mut matched = known.contains(key);
            for (pattern, check) in &patterns {
                if pattern.test_str(key) {
                    matched = true;
                    if !check.run(value, scope) {
                        return false;
                    }
                }
            }
            matched
                || additional
                    .as_ref()
                    .is_none_or(|check| check.run(value, scope))
        })
    })
}

pub fn property_names_check(check: Check) -> Check {
    Check::new(move |v, scope| {
        v.as_object()
            .into_iter()
            .flatten()
            .all(|(key, _)| check.run(&Value::from(key.as_str()), scope))
    })
}

pub fn property_count_check(min: f64, max: f64) -> Check {
    Check::new(move |v, _| in_length(v.as_object().map_or(0, |v| v.len()), min, max))
}

pub fn dependent_required_check(entries: Vec<(String, Vec<String>)>) -> Check {
    Check::new(move |v, _| {
        entries.iter().all(|(key, deps)| {
            v.own(key).is_none() || deps.iter().all(|needed| v.own(needed).is_some())
        })
    })
}

pub fn dependent_schemas_check(entries: Vec<(String, Check)>) -> Check {
    Check::new(move |v, scope| {
        entries
            .iter()
            .all(|(key, check)| v.own(key).is_none() || check.run(v, scope))
    })
}

fn in_length(count: usize, min: f64, max: f64) -> bool {
    let count = count as f64;
    count >= min && count <= max
}

pub fn list_check(
    guard: Guard,
    min: f64,
    max: f64,
    prefix: Vec<Check>,
    rest: Option<Check>,
) -> Check {
    Check::new(move |v, scope| {
        let Some(items) = v.as_array() else {
            return guard == Guard::Loose;
        };
        let length = items.len() as f64;
        if length < min
            || length > max
            || !prefix
                .iter()
                .zip(items)
                .all(|(check, item)| check.run(item, scope))
        {
            return false;
        }
        let suffix = items.get(prefix.len()..).unwrap_or_default();
        match rest.as_ref() {
            Some(check) => match leaf_of(check) {
                Some(leaf) => suffix.iter().all(|item| leaf.test(item)),
                None => suffix.iter().all(|item| check.run(item, scope)),
            },
            None => true,
        }
    })
}

pub fn items_check(prefix: Vec<Check>, rest: Option<Check>) -> Check {
    list_check(Guard::None, 0.0, f64::INFINITY, prefix, rest)
}

pub fn length_check(min: f64, max: f64) -> Check {
    Check::new(move |v, _| {
        v.as_array()
            .is_some_and(|items| in_length(items.len(), min, max))
    })
}

pub fn contains_check(check: Check, min: f64, max: f64) -> Check {
    Check::new(move |v, scope| {
        let mut count = 0.0;
        for item in v.as_array().into_iter().flatten() {
            if check.run(item, scope) {
                count += 1.0;
                if count > max {
                    return false;
                }
            }
        }
        count >= min
    })
}

pub fn unique_check(value: &Value) -> Result<bool, String> {
    fn distinct(items: &[Value]) -> bool {
        !items
            .iter()
            .enumerate()
            .any(|(i, value)| items[..i].iter().any(|other| deep_equal(value, other)))
    }
    match value {
        Value::Null => Err("TypeError: Cannot read properties of null (reading 'length')".into()),
        Value::Undefined => {
            Err("TypeError: Cannot read properties of undefined (reading 'length')".into())
        }
        Value::Array(items) => Ok(distinct(items)),
        Value::String(text) => {
            let mut seen = HashSet::new();
            Ok(text.units().iter().all(|&unit| seen.insert(unit)))
        }
        Value::Bytes(bytes) => {
            let mut seen = HashSet::new();
            Ok(bytes.iter().all(|&byte| seen.insert(byte)))
        }
        Value::Object(object) => {
            let length = object
                .get("length")
                .unwrap_or(&Value::Undefined)
                .numeric()?
                .ceil() as usize;
            if length.saturating_sub(1) > object.len() {
                return Ok(false);
            }
            for i in 1..length {
                for j in 0..i {
                    if deep_equal(&value.indexed(i), &value.indexed(j)) {
                        return Ok(false);
                    }
                }
            }
            Ok(true)
        }
        _ => Ok(true),
    }
}

pub fn enum_check(values: Vec<Value>) -> Check {
    if values.len() <= 8 && values.iter().all(|v| !is_object_like(v)) {
        return Check(CheckKind::Leaf(Leaf::Enum(values.into())));
    }
    let (objects, primitives): (Vec<_>, Vec<_>) = values.into_iter().partition(is_object_like);
    let primitives: HashSet<_> = primitives
        .iter()
        .filter_map(Primitive::from_value)
        .map(Primitive::into_owned)
        .collect();
    Check::new(move |v, _| {
        Primitive::from_value(v).is_some_and(|key| primitives.contains(&key))
            || (matches!(v, Value::Null) || is_object_like(v))
                && objects.iter().any(|o| deep_equal(v, o))
    })
}

#[derive(PartialEq, Eq, Hash)]
enum Primitive<'a> {
    Undefined,
    Null,
    Bool(bool),
    Number(u64),
    String(Cow<'a, StringValue>),
    BigInt(Cow<'a, BigInt>),
}

impl Primitive<'_> {
    fn from_value(value: &Value) -> Option<Primitive<'_>> {
        Some(match value {
            Value::Undefined => Primitive::Undefined,
            Value::Null => Primitive::Null,
            Value::Bool(value) => Primitive::Bool(*value),
            Value::Number(value) => Primitive::Number(if *value == 0.0 {
                0
            } else if value.is_nan() {
                f64::NAN.to_bits()
            } else {
                value.to_bits()
            }),
            Value::String(value) => Primitive::String(Cow::Borrowed(value)),
            Value::BigInt(value) => Primitive::BigInt(Cow::Borrowed(value)),
            _ => return None,
        })
    }

    fn into_owned(self) -> Primitive<'static> {
        match self {
            Primitive::Undefined => Primitive::Undefined,
            Primitive::Null => Primitive::Null,
            Primitive::Bool(value) => Primitive::Bool(value),
            Primitive::Number(value) => Primitive::Number(value),
            Primitive::String(value) => Primitive::String(Cow::Owned(value.into_owned())),
            Primitive::BigInt(value) => Primitive::BigInt(Cow::Owned(value.into_owned())),
        }
    }
}

pub fn const_check(value: Value) -> Check {
    if is_object_like(&value) {
        Check::new(move |v, _| deep_equal(v, &value))
    } else {
        Check(CheckKind::Leaf(Leaf::Const(Arc::new(value))))
    }
}

pub fn any_check(checks: Vec<Check>) -> Check {
    Check::new(move |v, scope| checks.iter().any(|check| check.run(v, scope)))
}

pub fn one_check(checks: Vec<Check>) -> Check {
    Check::new(move |v, scope| {
        checks
            .iter()
            .filter(|check| check.run(v, scope))
            .take(2)
            .count()
            == 1
    })
}

pub fn not_check(check: Check) -> Check {
    Check::new(move |v, scope| !check.run(v, scope))
}

pub fn if_check(cond: Check, then: Check, otherwise: Check) -> Check {
    Check::new(move |v, scope| {
        if cond.run(v, scope) {
            then.run(v, scope)
        } else {
            otherwise.run(v, scope)
        }
    })
}

pub fn tagged_check(key: String, tags: Vec<Value>, checks: Vec<Check>) -> Check {
    Check::new(move |v, scope| {
        if !is_object(v) {
            return false;
        }
        let tag = v.own(&key).unwrap_or(&Value::Undefined);
        tags.iter()
            .zip(&checks)
            .find(|(candidate, _)| strict_equal(candidate, tag))
            .is_some_and(|(_, check)| check.run(v, scope))
    })
}

fn is_object_like(value: &Value) -> bool {
    is_object(value) || is_array(value) || matches!(value, Value::Bytes(_))
}

fn strict_equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Undefined, Value::Undefined) | (Value::Null, Value::Null) => true,
        (Value::Bool(a), Value::Bool(b)) => a == b,
        (Value::Number(a), Value::Number(b)) => a == b,
        (Value::String(a), Value::String(b)) => a == b,
        (Value::BigInt(a), Value::BigInt(b)) => a == b,
        _ => is_object_like(a) && std::ptr::eq(a, b),
    }
}

pub fn deep_equal(a: &Value, b: &Value) -> bool {
    if strict_equal(a, b) {
        return true;
    }
    match (a, b) {
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b.iter()).all(|(a, b)| deep_equal(a, b))
        }
        (Value::Array(_), _) | (_, Value::Array(_)) => false,
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len() && a.iter().all(|(key, a)| b.get(key).is_some_and(|b| deep_equal(a, b)))
        }
        (Value::Bytes(a), Value::Bytes(b)) => a == b,
        (Value::Bytes(bytes), Value::Object(object)) | (Value::Object(object), Value::Bytes(bytes)) => {
            bytes.len() == object.len() && bytes.iter().enumerate().all(|(i, &byte)| {
                matches!(object.get(&i.to_string()), Some(Value::Number(n)) if *n == f64::from(byte))
            })
        }
        _ if is_object_like(a) && is_object_like(b) => own_count(a) == 0 && own_count(b) == 0,
        _ => false,
    }
}

fn own_count(value: &Value) -> usize {
    match value {
        Value::Object(object) => object.len(),
        Value::Bytes(bytes) => bytes.len(),
        _ => 0,
    }
}
