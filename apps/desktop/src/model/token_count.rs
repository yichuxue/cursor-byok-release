//! Parses Cursor token-count strings such as `200k` or `1m`.

pub(crate) fn parse_token_count(value: &str) -> Option<u64> {
    let value = value.trim().to_ascii_lowercase();
    let (number, multiplier) = if let Some(number) = value.strip_suffix('k') {
        (number, 1_000)
    } else if let Some(number) = value.strip_suffix('m') {
        (number, 1_000_000)
    } else {
        (value.as_str(), 1)
    };
    number.parse::<u64>().ok()?.checked_mul(multiplier)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_compact_token_counts() {
        assert_eq!(parse_token_count("200k"), Some(200_000));
        assert_eq!(parse_token_count("1m"), Some(1_000_000));
        assert_eq!(parse_token_count("128000"), Some(128_000));
        assert_eq!(parse_token_count("huge"), None);
    }

    #[test]
    fn accepts_uppercase_suffixes_and_trims_surrounding_whitespace() {
        assert_eq!(parse_token_count(" 42K\t"), Some(42_000));
        assert_eq!(parse_token_count("\n2M "), Some(2_000_000));
        assert_eq!(parse_token_count(" 4096 "), Some(4_096));
    }

    #[test]
    fn parses_plain_counts_through_u64_max() {
        let overflow = u128::from(u64::MAX) + 1;
        assert_eq!(parse_token_count(&u64::MAX.to_string()), Some(u64::MAX));
        assert_eq!(parse_token_count(&overflow.to_string()), None);
    }

    #[test]
    fn checks_multiplication_overflow_for_each_suffix() {
        for (suffix, multiplier) in [('k', 1_000), ('m', 1_000_000)] {
            let largest = u64::MAX / multiplier;
            let valid = format!("{largest}{suffix}");
            let overflow = format!("{}{suffix}", largest + 1);
            let expected = largest * multiplier;
            assert_eq!(parse_token_count(&valid), Some(expected), "{valid}");
            assert_eq!(parse_token_count(&overflow), None, "{overflow}");
        }
    }

    #[test]
    fn rejects_unsupported_token_count_formats() {
        for input in ["  ", "k", "-1", "1.5m", "1_000", "2 k", "3kk", "4g"] {
            assert_eq!(parse_token_count(input), None, "{input:?}");
        }
    }
}
