fn base36(mut value: u32) -> String {
    let digits = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut result = Vec::new();
    loop {
        result.push(char::from(digits[(value % 36) as usize]));
        value /= 36;
        if value == 0 {
            break;
        }
    }
    result.into_iter().rev().collect()
}

pub(crate) fn short_hash(text: &str) -> String {
    let mut first = 0xdeadbeef_u32;
    let mut second = 0x41c6ce57_u32;
    for ch in text.encode_utf16().map(u32::from) {
        first = (first ^ ch).wrapping_mul(2654435761);
        second = (second ^ ch).wrapping_mul(1597334677);
    }
    first = (first ^ (first >> 16)).wrapping_mul(2246822507)
        ^ (second ^ (second >> 13)).wrapping_mul(3266489909);
    second = (second ^ (second >> 16)).wrapping_mul(2246822507)
        ^ (first ^ (first >> 13)).wrapping_mul(3266489909);
    base36(second) + &base36(first)
}
