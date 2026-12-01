use crate::error::{OzflowError, Result};
use chrono::{DateTime, Datelike, Timelike, Utc};

#[derive(Debug, Clone, PartialEq, Eq)]
struct CronField {
    allowed: Vec<bool>,
    min: u32,
}

impl CronField {
    fn parse(spec: &str, min: u32, max: u32, allow_seven_as_zero: bool) -> Result<Self> {
        let len = (max - min + 1) as usize;
        let mut allowed = vec![false; len];

        for part in spec.split(',') {
            let part = part.trim();
            if part.is_empty() {
                return Err(OzflowError::Validation(format!(
                    "empty cron field segment in '{spec}'"
                )));
            }

            let (range_part, step) = match part.split_once('/') {
                Some((r, s)) => {
                    let step: u32 = s.parse().map_err(|_| {
                        OzflowError::Validation(format!("invalid cron step '{s}' in '{spec}'"))
                    })?;
                    if step == 0 {
                        return Err(OzflowError::Validation(format!(
                            "cron step cannot be 0 in '{spec}'"
                        )));
                    }
                    (r, step)
                }
                None => (part, 1),
            };

            let (start, end) = if range_part == "*" {
                (min, max)
            } else if let Some((a, b)) = range_part.split_once('-') {
                let start = Self::parse_num(a, min, max, allow_seven_as_zero, spec)?;
                let end = Self::parse_num(b, min, max, allow_seven_as_zero, spec)?;
                if start > end {
                    return Err(OzflowError::Validation(format!(
                        "invalid cron range '{range_part}' in '{spec}'"
                    )));
                }
                (start, end)
            } else {
                let val = Self::parse_num(range_part, min, max, allow_seven_as_zero, spec)?;
                if step == 1 {
                    (val, val)
                } else {
                    (val, max)
                }
            };

            let mut cur = start;
            while cur <= end {
                let normalized = if allow_seven_as_zero && cur == 7 {
                    0
                } else {
                    cur
                };
                if normalized >= min && normalized <= max {
                    allowed[(normalized - min) as usize] = true;
                }
                // Avoid overflowing when an otherwise valid step is larger
                // than the remaining range (for example `*/4294967295`).
                // Wrapping here could revisit earlier values indefinitely.
                if end - cur < step {
                    break;
                }
                cur += step;
            }
        }

        Ok(Self { allowed, min })
    }

    fn parse_num(
        s: &str,
        min: u32,
        max: u32,
        allow_seven_as_zero: bool,
        full_spec: &str,
    ) -> Result<u32> {
        let v: u32 = s.parse().map_err(|_| {
            OzflowError::Validation(format!("invalid cron number '{s}' in '{full_spec}'"))
        })?;
        let valid_max = if allow_seven_as_zero { 7 } else { max };
        if v < min || v > valid_max {
            return Err(OzflowError::Validation(format!(
                "cron value {v} out of range [{min}..={valid_max}] in '{full_spec}'"
            )));
        }
        Ok(if allow_seven_as_zero && v == 7 { 0 } else { v })
    }

    fn matches(&self, value: u32) -> bool {
        if value < self.min {
            return false;
        }
        let idx = (value - self.min) as usize;
        self.allowed.get(idx).copied().unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversized_step_stops_at_the_end_of_the_field() {
        let cron = CronExpr::parse("*/4294967295 * * * *").expect("valid cron");
        assert!(cron.matches_parts(0, 0, 1, 1, 0));
        assert!(!cron.matches_parts(1, 0, 1, 1, 0));
    }
}

/// Pure-Rust 5-field cron expression (`minute hour dom month dow`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronExpr {
    raw: String,
    minute: CronField,
    hour: CronField,
    dom: CronField,
    month: CronField,
    dow: CronField,
}

impl CronExpr {
    /// Parse a standard 5-field cron expression.
    pub fn parse(expr: &str) -> Result<Self> {
        let fields: Vec<&str> = expr.split_whitespace().collect();
        if fields.len() != 5 {
            return Err(OzflowError::Validation(format!(
                "cron expression must have 5 fields, got {}: '{expr}'",
                fields.len()
            )));
        }
        Ok(Self {
            raw: expr.to_string(),
            minute: CronField::parse(fields[0], 0, 59, false)?,
            hour: CronField::parse(fields[1], 0, 23, false)?,
            dom: CronField::parse(fields[2], 1, 31, false)?,
            month: CronField::parse(fields[3], 1, 12, false)?,
            dow: CronField::parse(fields[4], 0, 6, true)?,
        })
    }

    /// Raw cron expression string.
    pub fn as_str(&self) -> &str {
        &self.raw
    }

    /// Match against explicit date/time components (dow: 0=Sunday..=6=Saturday).
    pub fn matches_parts(&self, minute: u32, hour: u32, dom: u32, month: u32, dow: u32) -> bool {
        self.minute.matches(minute)
            && self.hour.matches(hour)
            && self.dom.matches(dom)
            && self.month.matches(month)
            && self.dow.matches(dow % 7)
    }

    /// Match against a UTC `DateTime`.
    pub fn matches(&self, dt: DateTime<Utc>) -> bool {
        let dow = dt.weekday().num_days_from_sunday();
        self.matches_parts(dt.minute(), dt.hour(), dt.day(), dt.month(), dow)
    }
}
