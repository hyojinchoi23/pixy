use super::super::pattern;
use super::puny;

#[derive(Clone, Copy, PartialEq, Eq)]
enum BidiClass {
    En,
    An,
    Nsm,
    R,
    Al,
    L,
    On,
}

fn get_bidi_class(ch: char) -> BidiClass {
    if pattern::is_european_number(ch) {
        BidiClass::En
    } else if pattern::is_arabic_indic_digit(ch) {
        BidiClass::An
    } else if pattern::matches(&pattern::NONSPACING_MARK, ch) {
        BidiClass::Nsm
    } else if pattern::matches(&pattern::HEBREW, ch) {
        BidiClass::R
    } else if pattern::matches(&pattern::ARABIC_LETTER, ch) {
        BidiClass::Al
    } else if pattern::matches(&pattern::LETTER, ch) {
        BidiClass::L
    } else {
        BidiClass::On
    }
}

fn rtl_allowed(class: BidiClass) -> bool {
    !matches!(class, BidiClass::L)
}

fn ltr_allowed(class: BidiClass) -> bool {
    !matches!(class, BidiClass::R | BidiClass::Al | BidiClass::An)
}

fn is_rtl_class(class: BidiClass) -> bool {
    matches!(class, BidiClass::R | BidiClass::Al | BidiClass::An)
}

pub fn has_bidi_chars(value: &str) -> bool {
    if puny::is_ace_prefixed(value) {
        let rest: String = value.chars().skip(4).collect();
        return match puny::decode(&rest.to_lowercase()) {
            Ok(decoded) => has_right_to_left_characters(&decoded),
            Err(_) => false,
        };
    }
    has_right_to_left_characters(value)
}

pub fn has_right_to_left_characters(value: &str) -> bool {
    value.chars().any(|ch| is_rtl_class(get_bidi_class(ch)))
}

pub fn satisfies_bidi_rule(value: &str) -> bool {
    let mut is_rtl = false;
    let mut saw_en = false;
    let mut saw_an = false;
    let mut is_first = true;
    for ch in value.chars() {
        let class = get_bidi_class(ch);
        if is_first {
            if !matches!(class, BidiClass::L | BidiClass::R | BidiClass::Al) {
                return false;
            }
            is_rtl = matches!(class, BidiClass::R | BidiClass::Al);
            is_first = false;
        }
        let allowed = if is_rtl {
            rtl_allowed(class)
        } else {
            ltr_allowed(class)
        };
        if !allowed {
            return false;
        }
        if class == BidiClass::En {
            saw_en = true;
        } else if class == BidiClass::An {
            saw_an = true;
        }
    }
    !(is_rtl && saw_en && saw_an)
}
