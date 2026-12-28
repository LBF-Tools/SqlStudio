//! Checks a text for a column of a table and writes it as the server reads it,
//! whatever its language is. Nothing is rounded or cut without saying so.

use crate::value::{Moment, Number, Reading, is_guid, moment, number, yes_or_no};
use std::fmt::Write as _;

/// Why a text cannot be a value of a column.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Why(pub String);

/// The type of a column, as far as it matters for the text.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Target {
    Bit,
    Whole {
        least: i64,
        most: i64,
    },
    /// Digits before and after the point.
    Decimal {
        whole: usize,
        fraction: usize,
    },
    /// Kept as whole ten-thousandths.
    Money {
        most: i64,
    },
    Float,
    Real,
    Date,
    Time {
        digits: u8,
    },
    DateTime,
    SmallDateTime,
    DateTime2 {
        digits: u8,
    },
    Zoned {
        digits: u8,
    },
    Guid,
    /// Units of UTF-16, or bytes if `narrow`. `None` is `max`.
    Text {
        most: Option<usize>,
        narrow: bool,
    },
    /// XML, JSON and the like. The server knows whether they are right.
    Other {
        long: bool,
    },
}

impl Target {
    /// Reads a type such as `decimal(18, 2)`. `None` for one that is not known,
    /// or that a text cannot become, such as `varbinary`.
    pub fn parse(sql: &str) -> Option<Self> {
        let lower = sql.trim().to_lowercase().replace(['[', ']'], "");
        let (name, inside) = match lower.split_once('(') {
            Some((n, rest)) => (n.trim(), rest.trim_end().strip_suffix(')')?.split(',').map(str::trim).collect()),
            None => (lower.as_str(), vec![]),
        };
        let size = |i: usize, default: usize, range: std::ops::RangeInclusive<usize>| -> Option<usize> {
            inside.get(i).map_or(Some(default), |t| t.parse().ok()).filter(|n| range.contains(n))
        };
        let takes = |n: usize| inside.len() <= n;
        let places = |default| size(0, default, 0..=7).map(|n| n as u8);
        let text = |limit: usize, narrow: bool| {
            if inside.first() == Some(&"max") {
                return Some(Self::Text { most: None, narrow });
            }
            Some(Self::Text { most: Some(size(0, 1, 1..=limit)?), narrow })
        };
        let whole = |least, most| Some(Self::Whole { least, most });
        match name {
            _ if !takes(if matches!(name, "decimal" | "numeric") { 2 } else { 1 }) => None,
            "decimal" | "numeric" => {
                let digits = size(0, 18, 1..=38)?;
                let fraction = size(1, 0, 0..=digits)?;
                Some(Self::Decimal { whole: digits - fraction, fraction })
            }
            "time" => Some(Self::Time { digits: places(7)? }),
            "datetime2" => Some(Self::DateTime2 { digits: places(7)? }),
            "datetimeoffset" => Some(Self::Zoned { digits: places(7)? }),
            "nvarchar" => text(4000, false),
            "nchar" if inside.first() != Some(&"max") => text(4000, false),
            "varchar" => text(8000, true),
            "char" if inside.first() != Some(&"max") => text(8000, true),
            "float" => Some(if size(0, 53, 1..=53)? <= 24 { Self::Real } else { Self::Float }),
            _ if !takes(0) => None,
            "bit" => Some(Self::Bit),
            "tinyint" => whole(0, 255),
            "smallint" => whole(i16::MIN.into(), i16::MAX.into()),
            "int" => whole(i32::MIN.into(), i32::MAX.into()),
            "bigint" => whole(i64::MIN, i64::MAX),
            "money" => Some(Self::Money { most: i64::MAX }),
            "smallmoney" => Some(Self::Money { most: i32::MAX.into() }),
            "real" => Some(Self::Real),
            "date" => Some(Self::Date),
            "datetime" => Some(Self::DateTime),
            "smalldatetime" => Some(Self::SmallDateTime),
            "uniqueidentifier" => Some(Self::Guid),
            "text" => Some(Self::Text { most: None, narrow: true }),
            "ntext" => Some(Self::Text { most: None, narrow: false }),
            "sysname" => Some(Self::Text { most: Some(128), narrow: false }),
            "xml" | "json" => Some(Self::Other { long: true }),
            "hierarchyid" | "sql_variant" => Some(Self::Other { long: false }),
            _ => None,
        }
    }

    /// Whether a value can be longer than 4,000 letters.
    pub fn is_long(self) -> bool {
        matches!(self, Self::Text { most: None, .. } | Self::Text { most: Some(4001..), .. } | Self::Other { long: true })
    }

    /// Writes a value to the end of `out`. `Ok(false)` if there is none.
    pub fn write(self, text: &str, quoted: bool, reading: Reading, out: &mut String) -> Result<bool, Why> {
        if crate::value::is_nothing(text, quoted) {
            return Ok(false);
        }
        if let Self::Text { most, .. } = self {
            // Bytes are never fewer than this.
            let units = if text.is_ascii() { text.len() } else { text.encode_utf16().count() };
            if let Some(most) = most.filter(|m| units > *m) {
                return Err(Why(format!("{units} letters, and there is room for {most}")));
            }
            out.push_str(text);
            return Ok(true);
        }
        let t = text.trim();
        if t.is_empty() {
            return Ok(false);
        }
        let not = |what: &str| Why(format!("this is no {what}"));
        match self {
            Self::Bit => {
                let on = yes_or_no(t).or(match t {
                    "1" => Some(true),
                    "0" => Some(false),
                    _ => None,
                });
                out.push(if on.ok_or_else(|| not("true or false"))? { '1' } else { '0' });
            }
            Self::Whole { least, most } => {
                let (negative, whole, fraction) = digits(t, reading)?;
                if !fraction.is_empty() {
                    return Err(Why("it has digits after the point, which this type does not keep".into()));
                }
                let value: i128 = if whole.len() > 30 { i128::MAX } else { whole.parse().unwrap_or(0) };
                let value = if negative { -value } else { value };
                if value < least.into() || value > most.into() {
                    return Err(Why(format!("it must be from {least} to {most}")));
                }
                let _ = write!(out, "{value}");
            }
            Self::Decimal { whole: w, fraction: f } => {
                let (negative, whole, fraction) = digits(t, reading)?;
                if fraction.len() > f {
                    return Err(Why(format!("it has {} digits after the point, and {f} are kept", fraction.len())));
                }
                if whole.len() > w {
                    return Err(Why(format!("it has {} digits before the point, and there is room for {w}", whole.len())));
                }
                write_number(negative, &whole, &fraction, out);
            }
            Self::Money { most } => {
                let (negative, whole, fraction) = digits(t, reading)?;
                if fraction.len() > 4 {
                    return Err(Why(format!("it has {} digits after the point, and 4 are kept", fraction.len())));
                }
                let parts: i128 = if whole.len() > 30 { i128::MAX } else { format!("{whole}{fraction:0<4}").parse().unwrap_or(0) };
                if parts > i128::from(most) + i128::from(negative) {
                    return Err(Why("it is too large for this type".into()));
                }
                write_number(negative, &whole, &fraction, out);
            }
            Self::Float | Self::Real => {
                let n = checked(t, reading)?;
                let sign = if n.negative { "-" } else { "" };
                let start = out.len();
                let zero = |t: &str| if t.is_empty() { "0".to_string() } else { t.to_string() };
                let _ = write!(out, "{sign}{}.{}E{}", zero(n.whole), zero(n.fraction), n.exponent.unwrap_or(0));
                let written = &out[start..];
                let fits = if self == Self::Real {
                    written.parse::<f32>().is_ok_and(f32::is_finite)
                } else {
                    written.parse::<f64>().is_ok_and(f64::is_finite)
                };
                if !fits {
                    return Err(Why("it is too large for this type".into()));
                }
            }
            Self::Guid => {
                if !is_guid(t) {
                    return Err(not("uniqueidentifier"));
                }
                out.push_str(t.trim_start_matches('{').trim_end_matches('}'));
            }
            Self::Time { digits } => {
                let m = moment(t).filter(|m| m.date.is_none()).ok_or_else(|| not("time"))?;
                keeps(m, digits)?;
                m.write_time(out);
            }
            Self::Other { .. } => out.push_str(text),
            Self::Text { .. } => {}
            Self::Date | Self::DateTime | Self::SmallDateTime | Self::DateTime2 { .. } | Self::Zoned { .. } => {
                self.write_date(t, reading, out)?
            }
        }
        Ok(true)
    }

    fn write_date(self, t: &str, reading: Reading, out: &mut String) -> Result<(), Why> {
        let m = moment(t).filter(|m| m.date.is_some()).ok_or_else(|| Why("this is no date".into()))?;
        let Some((year, month, day)) = m.day(reading.dates) else {
            return Err(Why(if reading.dates == crate::DateOrder::Unknown {
                "this date can be read in two ways. Say whether the day or the month comes first".into()
            } else {
                "this is no date in that order of day and month".into()
            }));
        };
        let zoned = matches!(self, Self::Zoned { .. });
        if zoned != m.offset.is_some() {
            return Err(Why(if zoned { "it has no time zone" } else { "it has a time zone, which this type does not keep" }.into()));
        }
        let (h, min, s) = m.time.unwrap_or_default();
        match self {
            Self::Date if (h, min, s, m.part.1) != (0, 0, 0, 0) => return Err(Why("it has a time, which this type does not keep".into())),
            Self::DateTime if year < 1753 => return Err(Why("this type begins with the year 1753".into())),
            Self::DateTime => keeps(m, 3)?,
            Self::SmallDateTime => {
                if (year, month, day) > (2079, 6, 6) || year < 1900 {
                    return Err(Why("this type goes from 1900 to June 2079".into()));
                }
                if s != 0 || m.part.1 != 0 {
                    return Err(Why("it has seconds, which this type does not keep".into()));
                }
            }
            Self::DateTime2 { digits } | Self::Zoned { digits } => keeps(m, digits)?,
            _ => {}
        }
        // These two are read in the same way in every language.
        if m.time.is_none() || self == Self::Date {
            let _ = write!(out, "{year:04}{month:02}{day:02}");
            return Ok(());
        }
        let _ = write!(out, "{year:04}-{month:02}-{day:02}T");
        m.write_time(out);
        if let Some(o) = m.offset {
            let _ = write!(out, "{}{:02}:{:02}", if o < 0 { '-' } else { '+' }, o.abs() / 60, o.abs() % 60);
        }
        Ok(())
    }
}

fn keeps(m: Moment, digits: u8) -> Result<(), Why> {
    let has = m.part.1;
    if has > digits {
        return Err(Why(format!("its seconds have {has} digits after the point, and {digits} are kept")));
    }
    Ok(())
}

fn checked(t: &str, reading: Reading) -> Result<Number<'_>, Why> {
    let n = number(t).ok_or_else(|| Why("this is no number".into()))?;
    match (n.point, reading.decimal_comma) {
        (Some(b','), false) => Err(Why("its comma can be one for thousands. Say whether numbers have a decimal comma".into())),
        (Some(b'.'), true) => Err(Why("it has a point, and numbers in this file have a decimal comma".into())),
        _ => Ok(n),
    }
}

/// The digits before and after the point, without zeros that say nothing.
fn digits(t: &str, reading: Reading) -> Result<(bool, String, String), Why> {
    let n = checked(t, reading)?;
    let mut whole = n.whole.to_string();
    let mut fraction = n.fraction.to_string();
    if let Some(e) = n.exponent {
        if e.abs() > 100 {
            return Err(Why("it is too large or too small for this type".into()));
        }
        let by = e.unsigned_abs() as usize;
        if e > 0 {
            while fraction.len() < by {
                fraction.push('0');
            }
            let rest = fraction.split_off(by);
            whole += &fraction;
            fraction = rest;
        } else {
            let whole_text = format!("{whole:0>by$}");
            let (w, f) = whole_text.split_at(whole_text.len() - by);
            fraction = format!("{f}{fraction}");
            whole = w.to_string();
        }
    }
    let whole = whole.trim_start_matches('0').to_string();
    fraction.truncate(fraction.trim_end_matches('0').len());
    Ok((n.negative, whole, fraction))
}

fn write_number(negative: bool, whole: &str, fraction: &str, out: &mut String) {
    let sign = if negative { "-" } else { "" };
    let _ = write!(out, "{sign}{}", if whole.is_empty() { "0" } else { whole });
    if !fraction.is_empty() {
        let _ = write!(out, ".{fraction}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DateOrder;

    fn put(ty: &str, text: &str, reading: Reading) -> Result<String, String> {
        let mut out = String::new();
        match Target::parse(ty).unwrap_or_else(|| panic!("{ty}")).write(text, false, reading, &mut out) {
            Ok(true) => Ok(out),
            Ok(false) => Ok("nothing".into()),
            Err(Why(w)) => Err(w),
        }
    }
    fn good(ty: &str, text: &str, wanted: &str) {
        assert_eq!(put(ty, text, Reading { dates: DateOrder::Day, ..Default::default() }).as_deref(), Ok(wanted), "{ty} {text}");
    }
    fn bad(ty: &str, text: &str) {
        let r = put(ty, text, Reading::default());
        assert!(r.is_err(), "{ty} {text}: {r:?}");
    }

    #[test]
    fn types_are_read() {
        for no in [
            "varbinary(10)",
            "timestamp",
            "decimal(39)",
            "decimal(5,6)",
            "nvarchar(4001)",
            "int(4)",
            "time(8)",
            "Orders",
            "nvarchar(",
            "char(max)",
            "",
        ] {
            assert_eq!(Target::parse(no), None, "{no}");
        }
        assert_eq!(Target::parse(" [Decimal] ( 5 , 1 ) "), Some(Target::Decimal { whole: 4, fraction: 1 }));
        assert_eq!(Target::parse("nvarchar"), Some(Target::Text { most: Some(1), narrow: false }));
        assert!(Target::parse("varchar(8000)").unwrap().is_long() && Target::parse("nvarchar(max)").unwrap().is_long());
        assert!(!Target::parse("nvarchar(4000)").unwrap().is_long() && !Target::parse("int").unwrap().is_long());
    }

    #[test]
    fn numbers_keep_every_digit() {
        good("int", " -5 ", "-5");
        good("int", "5.00", "5");
        good("int", "1.2e3", "1200");
        good("tinyint", "255", "255");
        good("decimal(5,2)", "123.450", "123.45");
        good("decimal(5,5)", ".5e-3", "0.0005");
        good("decimal(38,0)", &"9".repeat(38), &"9".repeat(38));
        good("money", "-922337203685477.5808", "-922337203685477.5808");
        good("float", "-1.5e10", "-1.5E10");
        good("float", "3", "3.0E0");
        good("bit", "TRUE", "1");
        good("bit", "0", "0");
        for (ty, t) in [
            ("tinyint", "256"),
            ("tinyint", "-1"),
            ("int", "2147483648"),
            ("int", "1.5"),
            ("int", "1,5"),
            ("decimal(5,1)", "1.26"),
            ("decimal(3,1)", "123"),
            ("money", "922337203685477.5808"),
            ("smallmoney", "214748.3648"),
            ("money", "1.00001"),
            ("float", "1e400"),
            ("real", "1e39"),
            ("bit", "2"),
            ("int", "abc"),
        ] {
            bad(ty, t);
        }
        let comma = Reading { decimal_comma: true, ..Default::default() };
        assert_eq!(put("decimal(5,2)", "1,5", comma).unwrap(), "1.5");
        assert!(put("decimal(5,2)", "1.5", comma).is_err());
    }

    #[test]
    fn dates_mean_the_same_everywhere() {
        good("date", "03/04/2024", "20240403");
        good("date", "2024-04-03 00:00:00", "20240403");
        good("datetime", "2024-04-03", "20240403");
        good("datetime", "2024-04-03 5:06 PM", "2024-04-03T17:06:00");
        good("datetime2(3)", "2024-04-03 05:06:07.1200", "2024-04-03T05:06:07.12");
        good("datetimeoffset", "2024-04-03T05:06:07-03:30", "2024-04-03T05:06:07-03:30");
        good("time(0)", "5:06", "05:06:00");
        good("smalldatetime", "2024-04-03 05:06", "2024-04-03T05:06:00");
        for (ty, t) in [
            ("date", "03/04/2024"),
            ("date", "2024-04-03 05:00"),
            ("datetime", "1700-01-01"),
            ("datetime", "2024-01-01 00:00:00.1234"),
            ("smalldatetime", "2080-01-01"),
            ("smalldatetime", "2024-01-01 00:00:01"),
            ("datetime2(0)", "2024-01-01 00:00:00.5"),
            ("datetime2", "2024-01-01T00:00:00Z"),
            ("datetimeoffset", "2024-01-01"),
            ("time", "2024-01-01 05:00"),
            ("date", "05:00"),
            ("date", "soon"),
        ] {
            bad(ty, t);
        }
    }

    #[test]
    fn texts_are_never_cut() {
        good("nvarchar(3)", "abc", "abc");
        good("nvarchar(3)", " a ", " a ");
        bad("nvarchar(3)", "abcd");
        bad("nvarchar(1)", "\u{1f600}");
        good("uniqueidentifier", "{6F9619FF-8B86-D011-B42D-00C04FC964FF}", "6F9619FF-8B86-D011-B42D-00C04FC964FF");
        bad("uniqueidentifier", "6F9619FF");
        good("int", "NULL", "nothing");
        good("int", "  ", "nothing");
        good("nvarchar(5)", "", "nothing");
        let mut out = String::new();
        assert_eq!(Target::parse("nvarchar(5)").unwrap().write("", true, Reading::default(), &mut out), Ok(true));
        assert_eq!(Target::parse("int").unwrap().write("", true, Reading::default(), &mut out), Ok(false));
    }
}
