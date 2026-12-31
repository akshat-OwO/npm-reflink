const MS_PER_DAY: i64 = 86_400_000;

pub(crate) fn is_iso_time(time: &[u8]) -> bool {
    let matches_shape = |shape: &[u8]| {
        time.len() == shape.len()
            && time
                .iter()
                .zip(shape)
                .all(|(byte, expected)| match expected {
                    b'0' => byte.is_ascii_digit(),
                    expected => byte == expected,
                })
    };
    let has_shape =
        matches_shape(b"0000-00-00T00:00:00.000Z") || matches_shape(b"0000-00-00T00:00:00Z");
    has_shape
        && (b"01"..=b"12").contains(&&[time[5], time[6]])
        && (b"01"..=b"31").contains(&&[time[8], time[9]])
        && (b"00"..=b"23").contains(&&[time[11], time[12]])
        && (b"00"..=b"59").contains(&&[time[14], time[15]])
        && (b"00"..=b"59").contains(&&[time[17], time[18]])
}

pub(crate) fn iso_time_ms(time: &str) -> Option<i64> {
    if !is_iso_time(time.as_bytes()) {
        return None;
    }
    let number = |from: usize, to: usize| time.get(from..to)?.parse::<i64>().ok();
    let (year, month, day) = (number(0, 4)?, number(5, 7)?, number(8, 10)?);
    let (next_year, next_month) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    let days = days_since_epoch(year, month, day);
    if days >= days_since_epoch(next_year, next_month, 1) {
        return None;
    }
    let seconds = (number(11, 13)? * 60 + number(14, 16)?) * 60 + number(17, 19)?;
    let millis = if time.len() == 24 { number(20, 23)? } else { 0 };
    Some(days * MS_PER_DAY + seconds * 1000 + millis)
}

fn days_since_epoch(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let leap_days = year.div_euclid(4) - year.div_euclid(100) + year.div_euclid(400);
    year * 365 + leap_days + day_of_year - 719_468
}

#[cfg(test)]
mod tests {
    use super::iso_time_ms;

    #[test]
    fn iso_times_convert_as_date_parse_does() {
        for (time, ms) in [
            ("1970-01-01T00:00:00.000Z", Some(0)),
            ("1969-12-31T23:59:59Z", Some(-1000)),
            ("2000-02-29T12:34:56.789Z", Some(951_827_696_789)),
            ("2024-03-01T00:00:00.000Z", Some(1_709_251_200_000)),
            ("2100-12-31T23:59:59.999Z", Some(4_133_980_799_999)),
            ("2023-02-29T00:00:00.000Z", None),
            ("2024-04-31T00:00:00.000Z", None),
            ("2024-04-30T00:00:00.000+02:00", None),
            ("2024-04-30", None),
            ("", None),
        ] {
            assert_eq!(iso_time_ms(time), ms, "{time}");
        }
    }
}
