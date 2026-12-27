//! Data types as they are written in scripts.

/// `nvarchar(50)`, `decimal(18, 2)`, `int`. `length` is in bytes, -1 is `max`.
pub fn type_name(name: &str, length: i64, precision: i64, scale: i64) -> String {
    match name {
        "nvarchar" | "nchar" => format!("{name}({})", if length < 0 { "max".into() } else { (length / 2).to_string() }),
        "varchar" | "char" | "varbinary" | "binary" => {
            format!("{name}({})", if length < 0 { "max".into() } else { length.to_string() })
        }
        "decimal" | "numeric" => format!("{name}({precision}, {scale})"),
        "datetime2" | "datetimeoffset" | "time" => format!("{name}({scale})"),
        // 53 is what `float` alone means.
        "float" if precision != 53 => format!("float({precision})"),
        _ => name.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn types_are_written_in_full() {
        assert_eq!(type_name("nvarchar", 100, 0, 0), "nvarchar(50)");
        assert_eq!(type_name("varbinary", -1, 0, 0), "varbinary(max)");
        assert_eq!(type_name("decimal", 9, 18, 2), "decimal(18, 2)");
        assert_eq!(type_name("float", 8, 53, 0), "float");
        assert_eq!(type_name("time", 5, 16, 7), "time(7)");
        assert_eq!(type_name("int", 4, 10, 0), "int");
    }
}
