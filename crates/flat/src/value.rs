//! What a text in a file can mean.

use std::fmt::Write as _;

/// Which comes first in `03/04/2024`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum DateOrder {
    /// Nobody can tell, so such texts are no dates.
    #[default]
    Unknown,
    Day,
    Month,
}

/// How numbers and dates of a file are to be read.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Reading {
    /// `1,5` is one and a half.
    pub decimal_comma: bool,
    pub dates: DateOrder,
}

/// A number as it is written.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Number<'a> {
    pub negative: bool,
    /// Without zeros in front.
    pub whole: &'a str,
    pub fraction: &'a str,
    /// `.` or `,`, if there is one.
    pub point: Option<u8>,
    pub exponent: Option<i32>,
    /// Begins with a zero that means something, as in `007`.
    pub padded: bool,
}

pub fn number(text: &str) -> Option<Number<'_>> {
    let (negative, t) = match text.as_bytes().first()? {
        b'-' => (true, &text[1..]),
        b'+' => (false, &text[1..]),
        _ => (false, text),
    };
    let digits = |t: &str| t.bytes().take_while(u8::is_ascii_digit).count();
    let n = digits(t);
    let (whole, mut rest) = t.split_at(n);
    let (mut fraction, mut point) = ("", None);
    if let Some(p @ (b'.' | b',')) = rest.as_bytes().first() {
        let f = digits(&rest[1..]);
        (fraction, point) = (&rest[1..=f], Some(*p));
        rest = &rest[f + 1..];
    }
    if whole.is_empty() && fraction.is_empty() {
        return None;
    }
    let exponent = match rest.as_bytes().first() {
        None => None,
        Some(b'e' | b'E') => {
            let e = rest[1..].strip_prefix('+').unwrap_or(&rest[1..]);
            let d = e.strip_prefix('-').unwrap_or(e);
            if d.is_empty() || d.len() > 4 || digits(d) != d.len() {
                return None;
            }
            Some(e.parse().ok()?)
        }
        Some(_) => return None,
    };
    let padded = whole.len() > 1 && whole.starts_with('0');
    Some(Number { negative, whole: whole.trim_start_matches('0'), fraction, point, exponent, padded })
}

/// The order of the parts of a date.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Written {
    /// `2024-01-31`
    YearFirst,
    /// `31.01.2024`, which is written with the day first everywhere.
    Dots,
    /// `03/04/2024`: the first and second number.
    Open(u32, u32),
}

/// A date, a time or both.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Moment {
    /// Year, month and day. For `Open` the month and day are not known yet.
    pub date: Option<(u32, u32, u32, Option<Written>)>,
    /// Hours, minutes and seconds.
    pub time: Option<(u32, u32, u32)>,
    /// The digits after the seconds as a number, and how many they are.
    pub part: (u32, u8),
    /// Minutes east of Greenwich.
    pub offset: Option<i32>,
}

pub fn moment(text: &str) -> Option<Moment> {
    // Most texts are no dates, and this says so quickly.
    if !text.is_ascii() || !text.as_bytes().first()?.is_ascii_digit() || text.len() > 40 {
        return None;
    }
    let mut m = Moment::default();
    let mut rest = text;
    if text.bytes().take(5).any(|b| matches!(b, b'-' | b'/' | b'.')) {
        let end = text.find([' ', 'T', 't']).unwrap_or(text.len());
        m.date = Some(date(&text[..end])?);
        rest = &text[end..];
        if rest.is_empty() {
            return Some(m);
        }
        rest = rest[1..].trim_start();
    }
    let mut numbers = [0u32; 3];
    let mut count = 0;
    loop {
        let n = rest.bytes().take_while(u8::is_ascii_digit).count();
        if n == 0 || n > 2 || count > 0 && n != 2 {
            return None;
        }
        numbers[count] = rest[..n].parse().ok()?;
        count += 1;
        rest = &rest[n..];
        if count == 3 || !rest.starts_with(':') {
            break;
        }
        rest = &rest[1..];
    }
    if count < 2 {
        return None;
    }
    if count == 3 && rest.starts_with(['.', ',']) {
        let n = rest[1..].bytes().take_while(u8::is_ascii_digit).count();
        if n == 0 || n > 9 {
            return None;
        }
        // Zeros at the end say nothing, and servers keep seven places.
        let digits = rest[1..=n].trim_end_matches('0');
        m.part = (digits.parse().unwrap_or(0), digits.len() as u8);
        rest = &rest[n + 1..];
    }
    let half = rest.trim_start();
    if half.len() >= 2 && matches!(half.as_bytes()[..2].to_ascii_uppercase().as_slice(), b"AM" | b"PM") {
        if !(1..=12).contains(&numbers[0]) {
            return None;
        }
        let evening = half.as_bytes()[0].eq_ignore_ascii_case(&b'p');
        numbers[0] = numbers[0] % 12 + if evening { 12 } else { 0 };
        rest = &half[2..];
    }
    let zone = rest.trim_start();
    if zone.eq_ignore_ascii_case("z") {
        m.offset = Some(0);
    } else if let Some(sign @ (b'+' | b'-')) = zone.as_bytes().first() {
        let digits: String = zone[1..].chars().filter(|c| *c != ':').collect();
        let shape = matches!((zone.len(), zone.as_bytes().get(3)), (6, Some(b':')) | (5, Some(b'0'..=b'9')) | (3, None));
        if !shape || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let hours: i32 = digits[..2].parse().ok()?;
        let minutes: i32 = digits.get(2..4).map_or(Some(0), |m| m.parse().ok())?;
        if hours > 14 || minutes > 59 || hours == 14 && minutes > 0 {
            return None;
        }
        m.offset = Some((hours * 60 + minutes) * if *sign == b'-' { -1 } else { 1 });
    } else if !zone.is_empty() {
        return None;
    }
    if numbers[0] > 23 || numbers[1] > 59 || numbers[2] > 59 || m.offset.is_some() && m.date.is_none() {
        return None;
    }
    m.time = Some((numbers[0], numbers[1], numbers[2]));
    Some(m)
}

fn date(t: &str) -> Option<(u32, u32, u32, Option<Written>)> {
    let separator = t.bytes().find(|b| !b.is_ascii_digit())? as char;
    let mut parts = t.split(separator);
    let (a, b, c) = (parts.next()?, parts.next()?, parts.next()?);
    let good = |p: &str, n: std::ops::RangeInclusive<usize>| n.contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit());
    if parts.next().is_some() {
        return None;
    }
    let read = |p: &str| p.parse::<u32>().ok();
    if good(a, 4..=4) && good(b, 1..=2) && good(c, 1..=2) {
        let (y, m, d) = (read(a)?, read(b)?, read(c)?);
        return is_day(y, m, d).then_some((y, m, d, Some(Written::YearFirst)));
    }
    if !(good(a, 1..=2) && good(b, 1..=2) && good(c, 4..=4)) {
        return None;
    }
    let (a, b, y) = (read(a)?, read(b)?, read(c)?);
    if separator == '.' {
        return is_day(y, b, a).then_some((y, b, a, Some(Written::Dots)));
    }
    (is_day(y, a, b) || is_day(y, b, a)).then_some((y, 0, 0, Some(Written::Open(a, b))))
}

pub fn is_day(y: u32, m: u32, d: u32) -> bool {
    let leap = y.is_multiple_of(4) && (!y.is_multiple_of(100) || y.is_multiple_of(400));
    let days = match m {
        2 => 28 + u32::from(leap),
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        _ => return false,
    };
    (1..=9999).contains(&y) && (1..=days).contains(&d)
}

impl Moment {
    /// The date, once it is known which number is the day.
    pub fn day(&self, order: DateOrder) -> Option<(u32, u32, u32)> {
        let (y, m, d, written) = self.date?;
        let (m, d) = match (written, order) {
            (Some(Written::Open(a, b)), DateOrder::Month) => (a, b),
            (Some(Written::Open(a, b)), DateOrder::Day) => (b, a),
            (Some(Written::Open(..)), DateOrder::Unknown) => return None,
            _ => (m, d),
        };
        is_day(y, m, d).then_some((y, m, d))
    }

    pub fn write_time(&self, out: &mut String) {
        let (h, m, s) = self.time.unwrap_or_default();
        let _ = write!(out, "{h:02}:{m:02}:{s:02}");
        let (part, digits) = self.part;
        if digits > 0 {
            let _ = write!(out, ".{part:0width$}", width = digits.into());
        }
    }
}

pub fn is_guid(t: &str) -> bool {
    let t = t.strip_prefix('{').and_then(|t| t.strip_suffix('}')).unwrap_or(t);
    t.len() == 36 && t.bytes().enumerate().all(|(i, b)| if matches!(i, 8 | 13 | 18 | 23) { b == b'-' } else { b.is_ascii_hexdigit() })
}

pub fn yes_or_no(t: &str) -> Option<bool> {
    if t.eq_ignore_ascii_case("true") {
        Some(true)
    } else if t.eq_ignore_ascii_case("false") {
        Some(false)
    } else {
        None
    }
}

/// Whether a text is more than text. Such a one is no name of a column.
pub fn is_typed(t: &str) -> bool {
    number(t).is_some() || moment(t).is_some() || is_guid(t) || yes_or_no(t).is_some()
}

/// Whether there is no value. The word is what other programs write for it;
/// in quotes it is a text.
pub fn is_nothing(text: &str, quoted: bool) -> bool {
    !quoted && (text.is_empty() || text == "NULL")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers() {
        let n = |t| number(t).map(|n| (n.negative, n.whole.to_string(), n.fraction.to_string(), n.exponent, n.padded));
        assert_eq!(n("-12.50"), Some((true, "12".into(), "50".into(), None, false)));
        assert_eq!(n("+0,5"), Some((false, "".into(), "5".into(), None, false)));
        assert_eq!(n(".5e-3"), Some((false, "".into(), "5".into(), Some(-3), false)));
        assert_eq!(n("007"), Some((false, "7".into(), "".into(), None, true)));
        assert_eq!(n("0").map(|n| n.4), Some(false));
        for bad in ["", "-", ".", "1.2.3", "1 2", "1e", "1e+", "0x10", "1,234.5", "abc", "e5", "\u{0663}"] {
            assert_eq!(n(bad), None, "{bad}");
        }
    }

    #[test]
    fn dates_and_times() {
        let show = |t: &str, order| {
            let m = moment(t)?;
            let mut out = if m.date.is_some() { format!("{:?} ", m.day(order)?) } else { String::new() };
            if m.time.is_some() {
                m.write_time(&mut out);
            }
            if let Some(o) = m.offset {
                out += &format!(" {o}");
            }
            Some(out.trim().to_string())
        };
        let u = DateOrder::Unknown;
        assert_eq!(show("2024-01-31", u).unwrap(), "(2024, 1, 31)");
        assert_eq!(show("31.1.2024 7:05", u).unwrap(), "(2024, 1, 31) 07:05:00");
        assert_eq!(show("03/04/2024", u), None);
        assert_eq!(show("03/04/2024", DateOrder::Day).unwrap(), "(2024, 4, 3)");
        assert_eq!(show("03/04/2024", DateOrder::Month).unwrap(), "(2024, 3, 4)");
        assert_eq!(show("13/04/2024", DateOrder::Month), None);
        assert_eq!(show("1/31/2024 12:04:09 AM", DateOrder::Month).unwrap(), "(2024, 1, 31) 00:04:09");
        assert_eq!(show("12:30 pm", u).unwrap(), "12:30:00");
        assert_eq!(show("2024-01-31T13:14:15.1230000Z", u).unwrap(), "(2024, 1, 31) 13:14:15.123 0");
        assert_eq!(show("2024-01-31 13:14:15.0070 -03:30", u).unwrap(), "(2024, 1, 31) 13:14:15.007 -210");
        assert_eq!(show("2024-01-31 13:14:15+0200", u).unwrap(), "(2024, 1, 31) 13:14:15 120");
        for bad in [
            "2024-02-30",
            "2024-13-01",
            "24-01-31",
            "1.2",
            "1.2.3",
            "192.168.1.1",
            "25:00",
            "12:60",
            "2024-01-31T",
            "13:00 PM",
            "12",
            "1:2",
            "2024-01-31 10:00 +2",
            "10:00Z",
            "2024-01-31 10:00 UTC",
            "2024-01-31 10:00:00.",
            "12:30:00 x",
            "1/2/3/2024",
            "0000-01-01",
        ] {
            assert_eq!(moment(bad), None, "{bad}");
        }
        assert!(is_day(2024, 2, 29) && !is_day(2023, 2, 29) && !is_day(1900, 2, 29) && is_day(2000, 2, 29));
    }

    #[test]
    fn other_values() {
        assert!(is_guid("6F9619FF-8B86-D011-B42D-00C04FC964FF") && is_guid("{6f9619ff-8b86-d011-b42d-00c04fc964ff}"));
        assert!(!is_guid("6F9619FF-8B86-D011-B42D-00C04FC964F") && !is_guid("6F9619FFx8B86-D011-B42D-00C04FC964FF"));
        assert!(
            is_nothing("", false)
                && is_nothing("NULL", false)
                && !is_nothing("", true)
                && !is_nothing("NULL", true)
                && !is_nothing("null", false)
        );
    }
}
