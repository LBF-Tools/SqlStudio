//! What a person types into a cell, checked and written as T-SQL.
//!
//! The server would accept much of this silently and store something else: it
//! rounds decimals, reads `03/04/2026` by the language of the login, and turns
//! letters a `varchar` cannot hold into question marks. So text is checked
//! here, and what is unclear is refused with a reason.

use results::{Column, Type};

/// Why a column cannot be edited, or nothing if it can.
pub(crate) fn read_only(c: &Column) -> Option<&'static str> {
    match c.ty {
        Type::Variant => Some("The exact type inside a sql_variant is not known here."),
        Type::Binary if !["binary", "varbinary", "image"].iter().any(|t| c.type_name.starts_with(t)) => {
            Some("Values of CLR types are changed with their own functions.")
        }
        Type::Text if c.type_name == "unknown" => Some("This type is not known."),
        _ => None,
    }
}

/// The numbers in `decimal(18,2)` or `nvarchar(50)`. Nothing for `max`.
fn sizes(type_name: &str) -> Vec<usize> {
    let inside = type_name.split_once('(').map_or("", |t| t.1.trim_end_matches(')'));
    inside.split(',').filter_map(|n| n.trim().parse().ok()).collect()
}

/// Checks a text for a column and returns it as the grid would show it.
///
/// # Errors
/// With a sentence for the user.
pub fn check(c: &Column, text: &str) -> Result<String, String> {
    if let Some(why) = read_only(c) {
        return Err(why.into());
    }
    let plain = text.trim();
    let is_text = matches!(c.ty, Type::Text | Type::Xml | Type::Json);
    if !is_text && plain.is_empty() {
        return Err("Type a value, or press Ctrl+0 for NULL.".into());
    }
    if !is_text && plain.eq_ignore_ascii_case("null") {
        return Err("Press Ctrl+0 for NULL.".into());
    }
    let sizes = sizes(&c.type_name);
    match c.ty {
        Type::Integer => integer(&c.type_name, plain),
        Type::Decimal { scale } => decimal(plain, sizes.first().copied().unwrap_or(38), usize::from(scale)),
        Type::Money => decimal(plain, if c.type_name == "smallmoney" { 10 } else { 19 }, 4),
        Type::Real | Type::Float => float(c.ty, plain),
        Type::Bit => match plain.to_lowercase().as_str() {
            "0" | "false" => Ok("0".into()),
            "1" | "true" => Ok("1".into()),
            _ => Err("Type 1 or 0.".into()),
        },
        Type::Date => date(plain),
        Type::Time { scale } => time(plain, usize::from(scale)),
        Type::DateTime => moment(plain, 3),
        Type::SmallDateTime => {
            let m = moment(plain, 0)?;
            if m.ends_with(":00") { Ok(m) } else { Err("A smalldatetime has no seconds.".into()) }
        }
        Type::DateTime2 { scale } => moment(plain, usize::from(scale)),
        Type::DateTimeOffset { scale } => with_offset(plain, usize::from(scale)),
        Type::Guid => guid(plain),
        Type::Binary => binary(plain, sizes.first().copied()),
        Type::Text => {
            let long = text.encode_utf16().count();
            match sizes.first() {
                // For a varchar with other letters the server counts bytes.
                Some(most) if long > *most && (text.is_ascii() || c.type_name.starts_with('n')) => {
                    Err(format!("This is {long} characters long, and only {most} fit."))
                }
                _ => Ok(text.into()),
            }
        }
        Type::Xml | Type::Json => Ok(text.into()),
        Type::Variant => Err("This cannot be edited.".into()),
    }
}

fn integer(type_name: &str, t: &str) -> Result<String, String> {
    let n: i128 = t.parse().map_err(|_| "Type a whole number.".to_string())?;
    let (least, most) = match type_name {
        "tinyint" => (0, 255),
        "smallint" => (i16::MIN.into(), i16::MAX.into()),
        "int" => (i32::MIN.into(), i32::MAX.into()),
        _ => (i128::from(i64::MIN), i128::from(i64::MAX)),
    };
    if (least..=most).contains(&n) { Ok(n.to_string()) } else { Err(format!("A {type_name} is between {least} and {most}.")) }
}

fn decimal(t: &str, precision: usize, scale: usize) -> Result<String, String> {
    let (negative, digits) = match t.strip_prefix('-') {
        Some(d) => (true, d),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    let (whole, part) = digits.split_once('.').unwrap_or((digits, ""));
    let number = |d: &str| d.bytes().all(|b| b.is_ascii_digit());
    if !number(whole) || !number(part) || whole.is_empty() && part.is_empty() {
        let hint = if t.contains(',') { " Use a point for decimals, and nothing between thousands." } else { "" };
        return Err(format!("Type a number such as 12.5.{hint}"));
    }
    let (whole, part) = (whole.trim_start_matches('0'), part.trim_end_matches('0'));
    if part.len() > scale {
        return Err(if scale == 0 {
            "This column has no decimals.".into()
        } else {
            format!("Only {scale} decimals fit. The server would round the rest.")
        });
    }
    if whole.len() > precision.saturating_sub(scale) {
        return Err(format!("Only {} digits fit before the point.", precision.saturating_sub(scale)));
    }
    let zero = whole.is_empty() && part.is_empty();
    let sign = if negative && !zero { "-" } else { "" };
    let whole = if whole.is_empty() { "0" } else { whole };
    Ok(if scale == 0 { format!("{sign}{whole}") } else { format!("{sign}{whole}.{part:0<scale$}") })
}

fn float(ty: Type, t: &str) -> Result<String, String> {
    let ok = t.bytes().all(|b| b.is_ascii_digit() || b"+-.eE".contains(&b));
    let n: f64 = t.parse().ok().filter(|n: &f64| ok && n.is_finite()).ok_or("Type a number such as 12.5 or 1.5E+20.")?;
    let n = if ty == Type::Real {
        let small = n as f32;
        if !small.is_finite() {
            return Err("This is too large for a real.".into());
        }
        f64::from(small)
    } else {
        n
    };
    let mut out = String::new();
    ty.write_f64(n, &mut out);
    Ok(out)
}

const DATE: &str = "Write a date as 2026-12-31. Other orders are read differently from server to server.";

fn date(t: &str) -> Result<String, String> {
    let parts: Vec<&str> = t.split('-').collect();
    let [y, m, d] = parts.as_slice() else { return Err(DATE.into()) };
    let number = |t: &str, len: usize| t.parse::<u32>().ok().filter(|_| t.len() <= len && t.bytes().all(|b| b.is_ascii_digit()));
    let (Some(year), Some(month), Some(day)) = (number(y, 4).filter(|_| y.len() == 4), number(m, 2), number(d, 2)) else {
        return Err(DATE.into());
    };
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        2 => 28 + u32::from(leap),
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        _ => return Err("There is no such month.".into()),
    };
    if year == 0 || day == 0 || day > days {
        return Err("There is no such day.".into());
    }
    Ok(format!("{year:04}-{month:02}-{day:02}"))
}

fn time(t: &str, scale: usize) -> Result<String, String> {
    const WRONG: &str = "Write a time as 14:05 or 14:05:30.";
    let (clock, part) = t.split_once('.').unwrap_or((t, ""));
    let numbers: Option<Vec<u32>> =
        clock.split(':').map(|n| n.parse().ok().filter(|_| (1..=2).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_digit()))).collect();
    let (h, m, s) = match numbers.as_deref() {
        Some([h, m]) if part.is_empty() => (*h, *m, 0),
        Some([h, m, s]) => (*h, *m, *s),
        _ => return Err(WRONG.into()),
    };
    if h > 23 || m > 59 || s > 59 || !part.bytes().all(|b| b.is_ascii_digit()) {
        return Err(WRONG.into());
    }
    let part = part.trim_end_matches('0');
    if part.len() > scale {
        return Err(if scale == 0 {
            "This column has no parts of a second.".into()
        } else {
            format!("Only {scale} digits fit after the second.")
        });
    }
    Ok(if scale == 0 { format!("{h:02}:{m:02}:{s:02}") } else { format!("{h:02}:{m:02}:{s:02}.{part:0<scale$}") })
}

fn moment(t: &str, scale: usize) -> Result<String, String> {
    let (day, clock) = t.split_once([' ', 'T']).unwrap_or((t, "00:00"));
    Ok(format!("{} {}", date(day)?, time(clock.trim(), scale)?))
}

fn with_offset(t: &str, scale: usize) -> Result<String, String> {
    const WRONG: &str = "Write it with its offset, such as 2026-12-31 14:05 +01:00.";
    let (rest, offset) = match t.strip_suffix(['Z', 'z']) {
        Some(r) => (r, "+00:00"),
        // Behind the date, whose dashes are not signs.
        None => {
            let at = t.get(10..).and_then(|r| r.rfind(['+', '-'])).ok_or(WRONG)? + 10;
            t.split_at(at)
        }
    };
    let (h, m) = offset[1..].split_once(':').ok_or(WRONG)?;
    let number = |t: &str| t.parse::<u32>().ok().filter(|_| t.len() == 2);
    let (Some(h), Some(m)) = (number(h), number(m)) else { return Err(WRONG.into()) };
    if h * 60 + m > 14 * 60 || m > 59 {
        return Err("An offset is at most 14 hours.".into());
    }
    Ok(format!("{} {}{h:02}:{m:02}", moment(rest.trim(), scale)?, &offset[..1]))
}

fn guid(t: &str) -> Result<String, String> {
    let inner = t.strip_prefix('{').and_then(|t| t.strip_suffix('}')).unwrap_or(t);
    let ok = inner.len() == 36
        && inner.bytes().enumerate().all(|(i, b)| if matches!(i, 8 | 13 | 18 | 23) { b == b'-' } else { b.is_ascii_hexdigit() });
    if ok { Ok(inner.to_uppercase()) } else { Err("Write it as 01234567-89AB-CDEF-0123-456789ABCDEF.".into()) }
}

fn binary(t: &str, most: Option<usize>) -> Result<String, String> {
    let hex = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")).ok_or("Write bytes as 0x01FF.")?;
    if hex.len() % 2 != 0 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Write bytes as 0x01FF, two digits for each.".into());
    }
    match most {
        Some(m) if hex.len() / 2 > m => Err(format!("This is {} bytes long, and only {m} fit.", hex.len() / 2)),
        _ => Ok(format!("0x{}", hex.to_uppercase())),
    }
}

/// A checked value as T-SQL that means the same on every server.
pub(crate) fn literal(c: &Column, value: Option<&str>) -> String {
    let Some(v) = value else { return "NULL".into() };
    let quoted = |t: &str| format!("'{}'", t.replace('\'', "''"));
    match c.ty {
        Type::Integer | Type::Decimal { .. } | Type::Money | Type::Bit => v.into(),
        // Without an exponent it would be a decimal, which is not always the same
        // number. A real is compared as a float, so it has to say what it is.
        Type::Float | Type::Real => {
            let v = if v.contains('E') { v.to_string() } else { format!("{v}E0") };
            if c.ty == Type::Real { format!("CAST({v} AS real)") } else { v }
        }
        Type::Binary if read_only(c).is_some() => format!("CAST({v} AS {})", c.type_name.rsplit('.').next().unwrap_or(&c.type_name)),
        Type::Binary => v.into(),
        // With a T no language setting changes the order of day and month.
        Type::DateTime | Type::SmallDateTime | Type::DateTime2 { .. } => quoted(&v.replacen(' ', "T", 1)),
        Type::Date | Type::Time { .. } | Type::DateTimeOffset { .. } | Type::Guid => quoted(v),
        Type::Text | Type::Xml | Type::Json | Type::Variant => {
            // An N on a varchar key can keep the server from using its index.
            let national = !v.is_ascii() || c.type_name.starts_with('n') || c.ty != Type::Text;
            format!("{}{}", if national { "N" } else { "" }, quoted(v))
        }
    }
}

/// Whether the column stores its letters in a code page that may lack some.
pub(crate) fn has_code_page(c: &Column) -> bool {
    c.ty == Type::Text && ["varchar", "char", "text"].iter().any(|t| c.type_name.starts_with(t))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn column(type_name: &str, ty: Type) -> Column {
        Column { name: "c".into(), type_name: type_name.into(), ty, nullable: true }
    }

    #[test]
    fn clear_values_are_taken() {
        let two = Type::Decimal { scale: 2 };
        for (type_name, ty, text, shown, sql) in [
            ("int", Type::Integer, " +5 ", "5", "5"),
            ("bigint", Type::Integer, "-9223372036854775808", "-9223372036854775808", "-9223372036854775808"),
            ("decimal(5,2)", two, "012.5", "12.50", "12.50"),
            ("decimal(5,2)", two, "-.5", "-0.50", "-0.50"),
            ("decimal(5,2)", two, "-0", "0.00", "0.00"),
            ("decimal(5,2)", two, "1.500", "1.50", "1.50"),
            ("money", Type::Money, "3", "3.0000", "3.0000"),
            ("float", Type::Float, "0.1", "0.1", "0.1E0"),
            ("float", Type::Float, "1e20", "1E+20", "1E+20"),
            ("real", Type::Real, "0.1", "0.1", "CAST(0.1E0 AS real)"),
            ("bit", Type::Bit, "True", "1", "1"),
            ("date", Type::Date, "2024-2-29", "2024-02-29", "'2024-02-29'"),
            ("time(3)", Type::Time { scale: 3 }, "9:05", "09:05:00.000", "'09:05:00.000'"),
            ("datetime", Type::DateTime, "2026-12-31", "2026-12-31 00:00:00.000", "'2026-12-31T00:00:00.000'"),
            ("smalldatetime", Type::SmallDateTime, "2026-12-31T14:05", "2026-12-31 14:05:00", "'2026-12-31T14:05:00'"),
            (
                "datetime2(7)",
                Type::DateTime2 { scale: 7 },
                "2026-12-31 14:05:30.1234567",
                "2026-12-31 14:05:30.1234567",
                "'2026-12-31T14:05:30.1234567'",
            ),
            (
                "datetimeoffset(0)",
                Type::DateTimeOffset { scale: 0 },
                "2026-12-31 14:05-03:30",
                "2026-12-31 14:05:00 -03:30",
                "'2026-12-31 14:05:00 -03:30'",
            ),
            (
                "datetimeoffset(0)",
                Type::DateTimeOffset { scale: 0 },
                "2026-12-31T14:05Z",
                "2026-12-31 14:05:00 +00:00",
                "'2026-12-31 14:05:00 +00:00'",
            ),
            (
                "uniqueidentifier",
                Type::Guid,
                "{01234567-89ab-cdef-0123-456789abcdef}",
                "01234567-89AB-CDEF-0123-456789ABCDEF",
                "'01234567-89AB-CDEF-0123-456789ABCDEF'",
            ),
            ("varbinary(2)", Type::Binary, "0x01ff", "0x01FF", "0x01FF"),
            ("varbinary(max)", Type::Binary, "0x", "0x", "0x"),
            ("nvarchar(3)", Type::Text, "a'b", "a'b", "N'a''b'"),
            ("varchar(3)", Type::Text, " a ", " a ", "' a '"),
            ("varchar(3)", Type::Text, "é", "é", "N'é'"),
            ("nvarchar(max)", Type::Text, "", "", "N''"),
            ("nvarchar(10)", Type::Text, "null", "null", "N'null'"),
        ] {
            let c = column(type_name, ty);
            assert_eq!(check(&c, text).as_deref(), Ok(shown), "{type_name} {text}");
            assert_eq!(literal(&c, Some(shown)), sql, "{type_name} {text}");
            assert_eq!(check(&c, shown).as_deref(), Ok(shown), "what is shown can be typed again: {type_name} {shown}");
        }
        assert_eq!(literal(&column("int", Type::Integer), None), "NULL");
    }

    #[test]
    fn unclear_values_are_refused() {
        for (type_name, ty, texts) in [
            ("tinyint", Type::Integer, &["256", "-1", "1.5", "", "null", "0x1", "1 000", "1; DROP TABLE x"][..]),
            ("int", Type::Integer, &["2147483648"]),
            ("decimal(5,2)", Type::Decimal { scale: 2 }, &["1.234", "1234", "1,5", "1e2", ".", "-", "--1", "abc"]),
            ("decimal(5,0)", Type::Decimal { scale: 0 }, &["1.5"]),
            ("float", Type::Float, &["NaN", "inf", "infinity", "1e999", "0x10", "1f"]),
            ("real", Type::Real, &["1e39"]),
            ("bit", Type::Bit, &["2", "yes"]),
            (
                "date",
                Type::Date,
                &["03/04/2026", "2026-13-01", "2026-02-29", "26-01-01", "20260101", "2026-1-0", "0000-01-01", "2026-+1-01"],
            ),
            ("time(0)", Type::Time { scale: 0 }, &["24:00", "12", "12:60", "1:2:3.5", "5 pm", "12:5:"]),
            ("datetime", Type::DateTime, &["2026-01-01 10:00:00.1234", "10:00"]),
            ("smalldatetime", Type::SmallDateTime, &["2026-01-01 10:00:01"]),
            (
                "datetimeoffset(0)",
                Type::DateTimeOffset { scale: 0 },
                &["2026-01-01 10:00", "2026-01-01 10:00 +15:00", "2026-01-01 10:00 +1:00", "2026-01-01"],
            ),
            ("uniqueidentifier", Type::Guid, &["123", "01234567-89AB-CDEF-0123-456789ABCDEG"]),
            ("varbinary(2)", Type::Binary, &["0x1", "01FF", "0x010203", "0xZZ"]),
            ("nvarchar(3)", Type::Text, &["abcd"]),
            ("geometry", Type::Binary, &["0x01"]),
            ("sql_variant", Type::Variant, &["1"]),
        ] {
            for t in texts {
                assert!(check(&column(type_name, ty), t).is_err(), "{type_name} took {t:?}");
            }
        }
    }
}
