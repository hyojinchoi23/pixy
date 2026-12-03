pub fn sanitize_surrogates(units: &[u16]) -> String {
    let mut kept = Vec::with_capacity(units.len());
    let mut index = 0;
    while index < units.len() {
        let unit = units[index];
        match unit {
            0xD800..=0xDBFF => {
                if matches!(units.get(index + 1), Some(0xDC00..=0xDFFF)) {
                    kept.push(unit);
                    kept.push(units[index + 1]);
                    index += 1;
                }
            }
            0xDC00..=0xDFFF => {}
            _ => kept.push(unit),
        }
        index += 1;
    }
    String::from_utf16_lossy(&kept)
}
