//! Amounts as text. Every amount is a whole number of cents.

/// `-1234.56 EUR`
pub fn format_money(minor: i64, currency: &str) -> String {
    format!("{} {currency}", format_money_input(minor))
        .trim_end()
        .to_string()
}

/// `-1234.56`, which `parse_money` reads back.
pub fn format_money_input(minor: i64) -> String {
    let sign = if minor < 0 { "-" } else { "" };
    let abs = minor.unsigned_abs();
    format!("{sign}{}.{:02}", abs / 100, abs % 100)
}

fn is_group_of_three(group: &str) -> bool {
    group.len() == 3
}

/// Reads `1234.56`, `1234,56`, `1,234.56`, `1.234,56` and `1 234,56`. A lone
/// separator in front of three digits could mean either, so it is refused.
pub fn parse_money(input: &str) -> Result<i64, String> {
    let invalid = || {
        format!(
            "\"{}\" is not an amount. Write it like 1234.56",
            input.trim()
        )
    };
    let text: String = input
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '\'')
        .collect();
    if text.is_empty() {
        return Err("Enter an amount".into());
    }
    let (sign, body) = match text.chars().next() {
        Some('-' | '\u{2212}') => (-1, text.trim_start_matches(['-', '\u{2212}'])),
        Some('+') => (1, &text[1..]),
        _ => (1, text.as_str()),
    };
    if text.chars().count() > body.chars().count() + 1
        || !body
            .chars()
            .all(|c| c.is_ascii_digit() || c == '.' || c == ',')
        || !body.contains(|c: char| c.is_ascii_digit())
    {
        return Err(invalid());
    }

    let last = body.rfind(['.', ',']);
    let (units, cents) = match last {
        None => (body, ""),
        Some(at) => {
            let separator = &body[at..=at];
            let (units, cents) = (&body[..at], &body[at + 1..]);
            let repeated = units.contains(separator);
            if repeated {
                (body, "")
            } else if units.contains(['.', ',']) || cents.len() < 3 {
                (units, cents)
            } else {
                return Err(format!(
                    "\"{}\" can be read in two ways. Write the amount like 1234.56",
                    input.trim()
                ));
            }
        }
    };
    if cents.len() > 2 {
        return Err(invalid());
    }
    let mut groups = units.split(['.', ',']);
    let first = groups.next().unwrap_or_default();
    let grouped = units.contains(['.', ',']);
    if grouped
        && (units.contains('.') && units.contains(',')
            || !(1..=3).contains(&first.len())
            || !groups.all(is_group_of_three))
    {
        return Err(invalid());
    }

    let digits: String = units.chars().filter(char::is_ascii_digit).collect();
    let too_large = || "The amount is too large".to_string();
    let units: i64 = if digits.is_empty() {
        0
    } else {
        digits.parse().map_err(|_| too_large())?
    };
    let cents: i64 = format!("{cents:0<2}").parse().map_err(|_| invalid())?;
    units
        .checked_mul(100)
        .and_then(|minor| minor.checked_add(cents))
        .map(|minor| sign * minor)
        .ok_or_else(too_large)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_both_ways_of_writing_an_amount() {
        for (text, minor) in [
            ("1234.56", 123456),
            ("1234,56", 123456),
            ("1,234.56", 123456),
            ("1.234,56", 123456),
            ("1 234,56", 123456),
            ("1'234.5", 123450),
            ("1.234.567", 123456700),
            ("1,234,567.89", 123456789),
            ("-12", -1200),
            ("\u{2212}0,05", -5),
            ("+3.", 300),
            (".5", 50),
            ("0", 0),
        ] {
            assert_eq!(parse_money(text), Ok(minor), "{text}");
        }
    }

    #[test]
    fn refuses_what_it_would_have_to_guess() {
        for text in [
            "",
            " ",
            "abc",
            "1.234",
            "1,234",
            "12.345",
            "1.-5",
            "--5",
            "-",
            ".",
            "12,34.56",
            "1.2.3",
            "1,234.567",
            "1.234,567,8",
            "5 EUR",
            "1\u{20ac}",
            "\u{0665}",
            "99999999999999999999",
            "99999999999999999",
        ] {
            assert!(
                parse_money(text).is_err(),
                "{text}: {:?}",
                parse_money(text)
            );
        }
    }

    #[test]
    fn formatted_amounts_can_be_read_back() {
        for minor in [0, 5, -5, 123456, -123456, 100] {
            assert_eq!(parse_money(&format_money_input(minor)), Ok(minor));
        }
        assert_eq!(format_money(-5, "EUR"), "-0.05 EUR");
    }
}
