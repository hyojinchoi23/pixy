use super::{date::is_date, time::is_time};

pub fn is_date_time(value: &str) -> bool {
    value
        .split_once(['T', 't'])
        .is_some_and(|(date, time)| is_date(date) && is_time(time, None))
}
