//! Turns the driver's typed values into stored columns.

use mssql_tds::datatypes::column_values::{
    SqlDate, SqlDateTime, SqlDateTime2, SqlDateTimeOffset, SqlMoney, SqlSmallDateTime, SqlSmallMoney, SqlTime, SqlXml,
};
use mssql_tds::datatypes::decoder::DecimalParts;
use mssql_tds::datatypes::row_writer::RowWriter;
use mssql_tds::datatypes::sql_json::SqlJson;
use mssql_tds::datatypes::sql_string::EncodingType;
use mssql_tds::datatypes::sql_vector::{SqlVector, VectorData};
use mssql_tds::datatypes::sqldatatypes::TdsDataType as T;
use mssql_tds::query::metadata::ColumnMetadata;
use results::{Column, Type, Writer};
use std::borrow::Cow;
use std::fmt::Write as _;
use std::io;

const TICKS_PER_DAY: i64 = 864_000_000_000;

pub(crate) struct Sink {
    out: Writer,
    error: Option<io::Error>,
    text: String,
}

impl Sink {
    pub fn new(out: Writer) -> Self {
        Self { out, error: None, text: String::new() }
    }
    pub fn publish(&mut self) -> io::Result<()> {
        self.out.publish()
    }
    /// The driver's callbacks cannot fail, so disk errors wait here.
    pub fn take_error(&mut self) -> Option<io::Error> {
        self.error.take()
    }

    fn i64(&mut self, col: usize, ty: Type, v: i64) {
        if self.out.column_type(col) == Type::Variant {
            self.text.clear();
            ty.write_i64(v, &mut self.text);
            self.out.str(col, &self.text);
        } else {
            self.out.i64(col, v);
        }
    }
    fn f64(&mut self, col: usize, ty: Type, v: f64) {
        if self.out.column_type(col) == Type::Variant {
            self.text.clear();
            ty.write_f64(v, &mut self.text);
            self.out.str(col, &self.text);
        } else {
            self.out.f64(col, v);
        }
    }
    fn i128(&mut self, col: usize, ty: Type, v: i128) {
        if self.out.column_type(col) == Type::Variant {
            self.text.clear();
            ty.write_i128(v, &mut self.text);
            self.out.str(col, &self.text);
        } else {
            self.out.i128(col, v);
        }
    }
    fn utf16(&mut self, col: usize, b: &[u8]) {
        self.text.clear();
        // Broken surrogates are legal in nvarchar; show them as U+FFFD.
        let units = b.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c));
        self.text.extend(char::decode_utf16(units).map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER)));
        self.out.str(col, &self.text);
    }
}

fn ticks(v: &SqlDateTime2) -> i64 {
    // The field is named nanoseconds but holds 100 ns units.
    i64::from(v.days) * TICKS_PER_DAY + v.time.time_nanoseconds as i64
}

impl RowWriter for Sink {
    fn write_null(&mut self, c: usize) {
        self.out.null(c);
    }
    fn write_bool(&mut self, c: usize, v: bool) {
        self.i64(c, Type::Bit, v.into());
    }
    fn write_u8(&mut self, c: usize, v: u8) {
        self.i64(c, Type::Integer, v.into());
    }
    fn write_i16(&mut self, c: usize, v: i16) {
        self.i64(c, Type::Integer, v.into());
    }
    fn write_i32(&mut self, c: usize, v: i32) {
        self.i64(c, Type::Integer, v.into());
    }
    fn write_i64(&mut self, c: usize, v: i64) {
        self.i64(c, Type::Integer, v);
    }
    fn write_f32(&mut self, c: usize, v: f32) {
        self.f64(c, Type::Real, v.into());
    }
    fn write_f64(&mut self, c: usize, v: f64) {
        self.f64(c, Type::Float, v);
    }
    fn write_string(&mut self, c: usize, b: Cow<'_, [u8]>, encoding: EncodingType) {
        match encoding {
            EncodingType::Utf16 => self.utf16(c, &b),
            // ASCII is the same in every code page.
            _ if b.is_ascii() => self.out.bytes(c, &b),
            e => match e.resolved_encoding() {
                Some(e) => self.out.str(c, &e.decode_without_bom_handling(&b).0),
                None => self.out.str(c, &String::from_utf8_lossy(&b)),
            },
        }
    }
    fn write_bytes(&mut self, c: usize, b: Cow<'_, [u8]>) {
        if self.out.column_type(c) == Type::Variant {
            self.text.clear();
            self.text.push_str("0x");
            for x in b.iter() {
                let _ = write!(self.text, "{x:02X}");
            }
            self.out.str(c, &self.text);
        } else {
            self.out.bytes(c, &b);
        }
    }
    fn write_decimal(&mut self, c: usize, v: DecimalParts) {
        // At most 38 digits, which fit in 127 bits.
        let n = v.magnitude() as i128;
        self.i128(c, Type::Decimal { scale: v.scale }, if v.is_positive { n } else { -n });
    }
    fn write_numeric(&mut self, c: usize, v: DecimalParts) {
        self.write_decimal(c, v);
    }
    fn write_date(&mut self, c: usize, v: SqlDate) {
        self.i64(c, Type::Date, v.get_days().into());
    }
    fn write_time(&mut self, c: usize, v: SqlTime) {
        self.i64(c, Type::Time { scale: v.scale }, v.time_nanoseconds as i64);
    }
    fn write_datetime(&mut self, c: usize, v: SqlDateTime) {
        self.i64(c, Type::DateTime, (i64::from(v.days) << 32) | i64::from(v.time));
    }
    fn write_smalldatetime(&mut self, c: usize, v: SqlSmallDateTime) {
        self.i64(c, Type::SmallDateTime, i64::from(v.days) * 1440 + i64::from(v.time));
    }
    fn write_datetime2(&mut self, c: usize, v: SqlDateTime2) {
        self.i64(c, Type::DateTime2 { scale: v.time.scale }, ticks(&v));
    }
    fn write_datetimeoffset(&mut self, c: usize, v: SqlDateTimeOffset) {
        let packed = (i128::from(ticks(&v.datetime2)) << 16) | i128::from(v.offset as u16);
        self.i128(c, Type::DateTimeOffset { scale: v.datetime2.time.scale }, packed);
    }
    fn write_money(&mut self, c: usize, v: SqlMoney) {
        self.i64(c, Type::Money, (i64::from(v.msb_part) << 32) | i64::from(v.lsb_part as u32));
    }
    fn write_smallmoney(&mut self, c: usize, v: SqlSmallMoney) {
        self.i64(c, Type::Money, v.int_val.into());
    }
    fn write_uuid(&mut self, c: usize, v: uuid::Uuid) {
        self.i128(c, Type::Guid, v.as_u128() as i128);
    }
    fn write_xml(&mut self, c: usize, v: SqlXml) {
        self.utf16(c, v.bytes.strip_prefix(&[0xFF, 0xFE]).unwrap_or(&v.bytes));
    }
    fn write_json(&mut self, c: usize, v: SqlJson) {
        self.out.str(c, &String::from_utf8_lossy(&v.bytes));
    }
    fn write_vector(&mut self, c: usize, v: SqlVector) {
        let (VectorData::Float32(v) | VectorData::Float16(v)) = v.data;
        self.text.clear();
        self.text.push('[');
        for (i, x) in v.iter().enumerate() {
            let _ = write!(self.text, "{}{x}", if i == 0 { "" } else { ", " });
        }
        self.text.push(']');
        self.out.str(c, &self.text);
    }
    fn end_row(&mut self) {
        if let Err(e) = self.out.end_row() {
            self.error.get_or_insert(e);
        }
    }
}

/// Maps driver metadata to a stored column and a readable type name.
pub(crate) fn column(m: &ColumnMetadata) -> Column {
    let scale = m.get_scale().unwrap_or(0);
    let len = m.type_info.length;
    let size = |unit: usize| if m.is_plp() || len >= 0xFFFF { "max".into() } else { (len / unit).to_string() };
    let (ty, type_name) = match m.data_type {
        T::Bit | T::BitN => (Type::Bit, "bit".into()),
        T::Int1 => (Type::Integer, "tinyint".into()),
        T::Int2 => (Type::Integer, "smallint".into()),
        T::Int4 => (Type::Integer, "int".into()),
        T::Int8 => (Type::Integer, "bigint".into()),
        T::IntN => (Type::Integer, ["tinyint", "smallint", "int", "bigint"][len.max(1).ilog2().min(3) as usize].into()),
        T::Flt4 => (Type::Real, "real".into()),
        T::Flt8 => (Type::Float, "float".into()),
        T::FltN if len == 4 => (Type::Real, "real".into()),
        T::FltN => (Type::Float, "float".into()),
        T::Decimal | T::DecimalN | T::Numeric | T::NumericN => {
            (Type::Decimal { scale }, format!("decimal({},{scale})", m.get_precision().unwrap_or(38)))
        }
        T::Money => (Type::Money, "money".into()),
        T::Money4 => (Type::Money, "smallmoney".into()),
        T::MoneyN => (Type::Money, if len == 4 { "smallmoney" } else { "money" }.into()),
        T::DateN => (Type::Date, "date".into()),
        T::TimeN => (Type::Time { scale }, format!("time({scale})")),
        T::DateTime2N => (Type::DateTime2 { scale }, format!("datetime2({scale})")),
        T::DateTimeOffsetN => (Type::DateTimeOffset { scale }, format!("datetimeoffset({scale})")),
        T::DateTime => (Type::DateTime, "datetime".into()),
        T::DateTim4 => (Type::SmallDateTime, "smalldatetime".into()),
        T::DateTimeN if len == 4 => (Type::SmallDateTime, "smalldatetime".into()),
        T::DateTimeN => (Type::DateTime, "datetime".into()),
        T::Guid => (Type::Guid, "uniqueidentifier".into()),
        T::SsVariant => (Type::Variant, "sql_variant".into()),
        T::Xml => (Type::Xml, "xml".into()),
        T::Json => (Type::Json, "json".into()),
        T::Vector => (Type::Text, "vector".into()),
        T::Udt => (Type::Binary, m.type_info.udt_info().map_or("CLR type".into(), |u| u.type_name().to_string())),
        T::VarBinary | T::BigVarBinary => (Type::Binary, format!("varbinary({})", size(1))),
        T::Binary | T::BigBinary => (Type::Binary, format!("binary({})", size(1))),
        T::Image => (Type::Binary, "image".into()),
        T::NVarChar => (Type::Text, format!("nvarchar({})", size(2))),
        T::NChar => (Type::Text, format!("nchar({})", size(2))),
        T::NText => (Type::Text, "ntext".into()),
        T::VarChar | T::BigVarChar => (Type::Text, format!("varchar({})", size(1))),
        T::Char | T::BigChar => (Type::Text, format!("char({})", size(1))),
        T::Text => (Type::Text, "text".into()),
        _ => (Type::Text, "unknown".into()),
    };
    Column { name: m.column_name.clone(), type_name, ty, nullable: m.is_nullable() }
}
