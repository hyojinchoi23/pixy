use std::collections::HashMap;

use crate::StringValue;
use crate::checks::{Regex, WeakRegex};

#[derive(Default)]
pub struct RegexCache {
    patterns: HashMap<StringValue, WeakRegex>,
}

impl RegexCache {
    pub fn get(&mut self, source: &str) -> Result<Regex, regress::Error> {
        self.get_for(&StringValue::from(source))
    }

    pub(crate) fn get_for(&mut self, source: &StringValue) -> Result<Regex, regress::Error> {
        if let Some(pattern) = self.patterns.get(source).and_then(WeakRegex::upgrade) {
            return Ok(pattern);
        }
        if self.patterns.len() >= 256 {
            self.patterns
                .retain(|_, pattern| pattern.upgrade().is_some());
        }
        let pattern =
            Regex::from_string(source, "u").or_else(|_| Regex::from_string(source, ""))?;
        self.patterns.insert(source.clone(), pattern.downgrade());
        Ok(pattern)
    }

    pub fn live_count(&mut self) -> usize {
        self.patterns
            .retain(|_, pattern| pattern.upgrade().is_some());
        self.patterns.len()
    }
}
