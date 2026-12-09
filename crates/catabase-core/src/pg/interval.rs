use std::fmt;

use postgres_protocol::types::{int4_from_sql, int8_from_sql};
use tokio_postgres::types::{FromSql, Type};

pub(super) struct PgInterval {
    months: i32,
    days: i32,
    microseconds: i64,
}

impl FromSql<'_> for PgInterval {
    fn from_sql(_: &Type, raw: &[u8]) -> Result<Self, Box<dyn std::error::Error + Sync + Send>> {
        if raw.len() != 16 {
            return Err("Invalid PostgreSQL interval value".into());
        }
        Ok(Self {
            microseconds: int8_from_sql(&raw[..8])?,
            days: int4_from_sql(&raw[8..12])?,
            months: int4_from_sql(&raw[12..])?,
        })
    }

    fn accepts(ty: &Type) -> bool {
        *ty == Type::INTERVAL
    }
}

impl fmt::Display for PgInterval {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.months, self.days, self.microseconds) {
            (i32::MIN, i32::MIN, i64::MIN) => return output.write_str("-infinity"),
            (i32::MAX, i32::MAX, i64::MAX) => return output.write_str("infinity"),
            _ => {}
        }

        // Match PostgreSQL's default IntervalStyle and keep days separate from hours.
        let mut separator = "";
        let mut previous_negative = false;
        for (value, unit) in [
            (self.months / 12, "year"),
            (self.months % 12, "mon"),
            (self.days, "day"),
        ] {
            if value == 0 {
                continue;
            }
            let sign = if previous_negative && value > 0 {
                "+"
            } else {
                ""
            };
            let plural = if value == 1 { "" } else { "s" };
            write!(output, "{separator}{sign}{value} {unit}{plural}")?;
            separator = " ";
            previous_negative = value < 0;
        }

        if self.microseconds == 0 && !separator.is_empty() {
            return Ok(());
        }
        let sign = if self.microseconds < 0 {
            "-"
        } else if previous_negative {
            "+"
        } else {
            ""
        };
        let microseconds = self.microseconds.unsigned_abs();
        let whole_seconds = microseconds / 1_000_000;
        let hours = whole_seconds / 3600;
        let minutes = whole_seconds / 60 % 60;
        let seconds = whole_seconds % 60;
        write!(
            output,
            "{separator}{sign}{hours:02}:{minutes:02}:{seconds:02}"
        )?;

        let fraction = microseconds % 1_000_000;
        if fraction != 0 {
            let digits = format!("{fraction:06}");
            write!(output, ".{}", digits.trim_end_matches('0'))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interval_wire_format_distinguishes_infinity_from_extreme_finite_values() {
        for (microseconds, days, months, expected) in [
            (i64::MAX, i32::MAX, i32::MAX, "infinity"),
            (i64::MIN, i32::MIN, i32::MIN, "-infinity"),
            (i64::MIN, 0, 0, "-2562047788:00:54.775808"),
        ] {
            let mut raw = [0; 16];
            raw[..8].copy_from_slice(&microseconds.to_be_bytes());
            raw[8..12].copy_from_slice(&days.to_be_bytes());
            raw[12..].copy_from_slice(&months.to_be_bytes());
            assert_eq!(
                PgInterval::from_sql(&Type::INTERVAL, &raw)
                    .unwrap()
                    .to_string(),
                expected
            );
        }
        assert!(PgInterval::from_sql(&Type::INTERVAL, &[0; 15]).is_err());
    }
}
