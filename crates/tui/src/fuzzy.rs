use crate::js::whitespace;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FuzzyMatch {
    pub matches: bool,
    pub score: f64,
}

fn score_positions(text: &[u16], positions: impl IntoIterator<Item = usize>) -> f64 {
    let mut score = 0.0;
    let mut next_index = 0;
    let mut consecutive = 0.0;
    for index in positions {
        if next_index == index {
            consecutive += 1.0;
            score -= consecutive * 5.0;
        } else {
            consecutive = 0.0;
            if next_index > 0 {
                score += (index - next_index) as f64 * 2.0;
            }
        }
        if index == 0
            || char::from_u32(u32::from(text[index - 1]))
                .is_some_and(|ch| whitespace(ch) || "-_./:".contains(ch))
        {
            score -= 10.0;
        }
        score += index as f64 * 0.1;
        next_index = index + 1;
    }
    score
}

fn match_query(query: &[u16], text: &[u16]) -> FuzzyMatch {
    if query.is_empty() {
        return FuzzyMatch {
            matches: true,
            score: 0.0,
        };
    }
    if query.len() > text.len() {
        return FuzzyMatch::default();
    }

    let mut positions = Vec::with_capacity(query.len());
    let mut next_index = 0;
    for unit in query {
        let Some(offset) = text[next_index..].iter().position(|ch| ch == unit) else {
            return FuzzyMatch::default();
        };
        let index = next_index + offset;
        positions.push(index);
        next_index = index + 1;
    }

    let mut score = score_positions(text, positions);
    for (start, window) in text.windows(query.len()).enumerate() {
        if window == query {
            score = score.min(score_positions(text, start..start + query.len()));
        }
    }
    if query == text {
        score -= 100.0;
    }
    FuzzyMatch {
        matches: true,
        score,
    }
}

pub fn fuzzy_match(query: &str, text: &str) -> FuzzyMatch {
    let query: Vec<u16> = query.to_lowercase().encode_utf16().collect();
    let text: Vec<u16> = text.to_lowercase().encode_utf16().collect();
    let primary = match_query(&query, &text);
    if primary.matches || query.is_empty() {
        return primary;
    }

    let is_letter = |unit| (u16::from(b'a')..=u16::from(b'z')).contains(&unit);
    let is_digit = |unit| (u16::from(b'0')..=u16::from(b'9')).contains(&unit);
    let letters_first = is_letter(query[0]);
    let split = query
        .iter()
        .take_while(|&&unit| {
            if letters_first {
                is_letter(unit)
            } else {
                is_digit(unit)
            }
        })
        .count();
    if split == 0
        || split == query.len()
        || !query[split..].iter().all(|&unit| {
            if letters_first {
                is_digit(unit)
            } else {
                is_letter(unit)
            }
        })
    {
        return primary;
    }

    let swapped: Vec<_> = query[split..]
        .iter()
        .chain(&query[..split])
        .copied()
        .collect();
    let mut result = match_query(&swapped, &text);
    if result.matches {
        result.score += 5.0;
    }
    result
}

/// Filter and stably sort items by fuzzy match quality. Every whitespace- or slash-separated token must match.
pub fn fuzzy_filter<T>(items: Vec<T>, query: &str, get_text: impl Fn(&T) -> &str) -> Vec<T> {
    let tokens: Vec<_> = query
        .split(|ch| whitespace(ch) || ch == '/')
        .filter(|token| !token.is_empty())
        .collect();
    if tokens.is_empty() {
        return items;
    }
    let mut results: Vec<_> = items
        .into_iter()
        .filter_map(|item| {
            let text = get_text(&item);
            let total = tokens.iter().try_fold(0.0, |sum, token| {
                let result = fuzzy_match(token, text);
                result.matches.then_some(sum + result.score)
            })?;
            Some((total, item))
        })
        .collect();
    results.sort_by(|(a, _), (b, _)| a.total_cmp(b));
    results.into_iter().map(|(_, item)| item).collect()
}
