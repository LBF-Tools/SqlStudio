//! Column types and exact text for their values.

use std::fmt::Write;

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Column {
    pub name: String,
    /// As shown to the user, for example `nvarchar(50)`.
    pub type_name: String,
    pub ty: Type,
    pub nullable: bool,
}

/// How a column is stored and shown.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Type {
    Bit,
    Integer,
    Real,
    Float,
    /// Signed magnitude, scaled by `10^scale`.
    Decimal {
        scale: u8,
    },
    /// Scaled by 10,000. Never goes through a float.
    Money,
    /// Days since 0001-01-01.
    Date,
    /// 100 ns ticks since midnight.
    Time {
        scale: u8,
    },
    /// Days since 1900 in the high half, 1/300 s ticks in the low half.
    DateTime,
    /// Minutes since 1900.
    SmallDateTime,
    /// 100 ns ticks since 0001-01-01.
    DateTime2 {
        scale: u8,
    },
    /// UTC ticks shifted left 16, plus the offset in minutes.
    DateTimeOffset {
        scale: u8,
    },
    Guid,
    Text,
    Xml,
    Json,
    Binary,
    /// `sql_variant`, formatted when it is read because each value has its own type.
    Variant,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Layout {
    I64,
    F64,
    I128,
    Bytes,
}

impl Type {
    pub(crate) fn layout(self) -> Layout {
        match self {
            Type::Bit
            | Type::Integer
            | Type::Money
            | Type::Date
            | Type::Time { .. }
            | Type::DateTime
            | Type::SmallDateTime
            | Type::DateTime2 { .. } => Layout::I64,
            Type::Real | Type::Float => Layout::F64,
            Type::Decimal { .. } | Type::DateTimeOffset { .. } | Type::Guid => Layout::I128,
            Type::Text | Type::Xml | Type::Json | Type::Binary | Type::Variant => Layout::Bytes,
        }
    }

    /// Numbers line up on the right.
    pub fn is_number(self) -> bool {
        matches!(self, Type::Integer | Type::Real | Type::Float | Type::Decimal { .. } | Type::Money)
    }

    /// Writes a value held as `i64`.
    pub fn write_i64(self, v: i64, out: &mut String) {
        match self {
            Type::Money => write_scaled(i128::from(v), 4, out),
            Type::Date => write_date(v, out),
            Type::Time { scale } => write_time(v, scale, out),
            Type::DateTime => {
                write_date((v >> 32) + DAYS_TO_1900, out);
                let ticks = v & 0xFFFF_FFFF;
                // 1/300 s, shown as .000, .003 or .007 like the server does.
                let ms = (ticks * 10 + 1) / 3;
                out.push(' ');
                write_time(ms * 10_000, 3, out);
            }
            Type::SmallDateTime => {
                write_date(v.div_euclid(1440) + DAYS_TO_1900, out);
                out.push(' ');
                write_time(v.rem_euclid(1440) * 600_000_000, 0, out);
            }
            Type::DateTime2 { scale } => write_ticks(v, scale, out),
            _ => {
                let _ = write!(out, "{v}");
            }
        }
    }

    /// Writes the shortest text that reads back as the same value.
    pub fn write_f64(self, v: f64, out: &mut String) {
        let at = out.len();
        let size = v.abs();
        let plain = size == 0.0 || (1e-5..1e15).contains(&size);
        let _ = match (self, plain) {
            // A real is stored widened; its shortest text comes from 32 bits.
            (Type::Real, true) => write!(out, "{}", v as f32),
            (Type::Real, false) => write!(out, "{:E}", v as f32),
            (_, true) => write!(out, "{v}"),
            (_, false) => write!(out, "{v:E}"),
        };
        if !plain && let Some(e) = out[at..].find('E') {
            // The server writes E+20, not E20.
            if out.as_bytes().get(at + e + 1) != Some(&b'-') {
                out.insert(at + e + 1, '+');
            }
        }
    }

    pub fn write_i128(self, v: i128, out: &mut String) {
        match self {
            Type::Decimal { scale } => write_scaled(v, scale, out),
            Type::DateTimeOffset { scale } => {
                let offset = v as i16;
                write_ticks((v >> 16) as i64 + i64::from(offset) * 600_000_000, scale, out);
                let (sign, m) = (if offset < 0 { '-' } else { '+' }, offset.unsigned_abs());
                let _ = write!(out, " {sign}{:02}:{:02}", m / 60, m % 60);
            }
            Type::Guid => {
                let v = v as u128;
                let _ = write!(
                    out,
                    "{:08X}-{:04X}-{:04X}-{:04X}-{:012X}",
                    v >> 96,
                    (v >> 80) & 0xFFFF,
                    (v >> 64) & 0xFFFF,
                    (v >> 48) & 0xFFFF,
                    v & 0xFFFF_FFFF_FFFF
                );
            }
            _ => {
                let _ = write!(out, "{v}");
            }
        }
    }
}

pub(crate) fn write_hex(bytes: &[u8], out: &mut String) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    out.reserve(2 + bytes.len() * 2);
    out.push_str("0x");
    for b in bytes {
        out.push(HEX[usize::from(b >> 4)].into());
        out.push(HEX[usize::from(b & 15)].into());
    }
}

const DAYS_TO_1900: i64 = 693_595;
const TICKS_PER_DAY: i64 = 864_000_000_000;

pub(crate) fn write_scaled(v: i128, scale: u8, out: &mut String) {
    if v < 0 {
        out.push('-');
    }
    let (v, scale) = (v.unsigned_abs(), usize::from(scale));
    if scale == 0 {
        let _ = write!(out, "{v}");
        return;
    }
    let unit = 10u128.pow(scale as u32);
    let _ = write!(out, "{}.{:0scale$}", v / unit, v % unit);
}

fn write_ticks(v: i64, scale: u8, out: &mut String) {
    write_date(v.div_euclid(TICKS_PER_DAY), out);
    out.push(' ');
    write_time(v.rem_euclid(TICKS_PER_DAY), scale, out);
}

/// `days` counts from 0001-01-01.
fn write_date(days: i64, out: &mut String) {
    // Howard Hinnant's civil-from-days, shifted so years start in March.
    let z = days + 306;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    let _ = write!(out, "{:04}-{m:02}-{d:02}", yoe + era * 400 + i64::from(m <= 2));
}

fn write_time(ticks: i64, scale: u8, out: &mut String) {
    let s = ticks / 10_000_000;
    let _ = write!(out, "{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60);
    if scale > 0 {
        let scale = usize::from(scale.min(7));
        let part = ticks % 10_000_000 / 10i64.pow(7 - scale as u32);
        let _ = write!(out, ".{part:0scale$}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn i(t: Type, v: i64) -> String {
        let mut s = String::new();
        t.write_i64(v, &mut s);
        s
    }
    fn f(t: Type, v: f64) -> String {
        let mut s = String::new();
        t.write_f64(v, &mut s);
        s
    }
    fn w(t: Type, v: i128) -> String {
        let mut s = String::new();
        t.write_i128(v, &mut s);
        s
    }

    #[test]
    fn dates() {
        assert_eq!(i(Type::Date, 0), "0001-01-01");
        assert_eq!(i(Type::Date, 3_652_058), "9999-12-31");
        assert_eq!(i(Type::Date, DAYS_TO_1900), "1900-01-01");
        assert_eq!(i(Type::DateTime, -53_690 << 32), "1753-01-01 00:00:00.000");
        for (ticks, ms) in [(0, "000"), (1, "003"), (2, "007"), (3, "010"), (299, "997")] {
            assert_eq!(i(Type::DateTime, ticks), format!("1900-01-01 00:00:00.{ms}"));
        }
        assert_eq!(i(Type::SmallDateTime, 1441), "1900-01-02 00:01:00");
        assert_eq!(i(Type::Time { scale: 7 }, TICKS_PER_DAY - 1), "23:59:59.9999999");
        assert_eq!(i(Type::DateTime2 { scale: 7 }, 3_652_059 * TICKS_PER_DAY - 1), "9999-12-31 23:59:59.9999999");
    }

    #[test]
    fn offsets_show_local_time() {
        let v = |ticks: i64, m: i16| (i128::from(ticks) << 16) | i128::from(m as u16);
        let t = Type::DateTimeOffset { scale: 0 };
        assert_eq!(w(t, v(TICKS_PER_DAY, 330)), "0001-01-02 05:30:00 +05:30");
        assert_eq!(w(t, v(TICKS_PER_DAY, -480)), "0001-01-01 16:00:00 -08:00");
    }

    #[test]
    fn numbers() {
        assert_eq!(i(Type::Money, i64::MIN), "-922337203685477.5808");
        assert_eq!(i(Type::Money, -5), "-0.0005");
        assert_eq!(w(Type::Decimal { scale: 3 }, 10i128.pow(38) - 1), "99999999999999999999999999999999999.999");
        assert_eq!(w(Type::Decimal { scale: 38 }, -1), format!("-0.{}1", "0".repeat(37)));
        assert_eq!(f(Type::Float, 1.1), "1.1");
        assert_eq!(f(Type::Real, f64::from(0.1f32)), "0.1");
        assert_eq!(f(Type::Float, 1.5e300), "1.5E+300");
        assert_eq!(f(Type::Float, -2e-10), "-2E-10");
        assert_eq!(f(Type::Float, 0.0), "0");
    }
}
