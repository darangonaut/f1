//! Small PHP-compatible helpers (casts, date formatting) and number formatting.

use chrono::{DateTime, Datelike, TimeZone, Timelike, Utc};
use chrono_tz::Tz;

/// The site's display timezone (the PHP app ran with Europe/Bratislava).
pub const LOCAL_TZ: Tz = chrono_tz::Europe::Bratislava;

/// PHP DATE_ATOM for a UTC instant, e.g. `2026-12-06T13:00:00+00:00`.
pub fn atom(dt: DateTime<Utc>) -> String {
    dt.format("%Y-%m-%dT%H:%M:%S+00:00").to_string()
}

fn numeric_prefix(s: &str, allow_fraction: bool) -> &str {
    let s = s.trim_start();
    let b = s.as_bytes();
    let mut i = 0;
    if i < b.len() && (b[i] == b'-' || b[i] == b'+') {
        i += 1;
    }
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    if allow_fraction && i < b.len() && b[i] == b'.' {
        i += 1;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
    }
    &s[..i]
}

/// `(int) $string` semantics: leading integer, 0 when there is none.
pub fn php_int(s: &str) -> i64 {
    let p = numeric_prefix(s, true);
    p.parse::<i64>()
        .ok()
        .or_else(|| p.parse::<f64>().ok().map(|f| f as i64))
        .unwrap_or(0)
}

/// `(float) $string` semantics.
pub fn php_float(s: &str) -> f64 {
    numeric_prefix(s, true).parse::<f64>().unwrap_or(0.0)
}

/// Championship points: whole numbers without decimals, half points (shortened races,
/// shared drives) kept — `12.5` → `12{sep}5`. Rounded to two decimals against float noise.
pub fn points(n: f64, decimal_sep: char) -> String {
    let r = (n * 100.0).round() / 100.0;
    if r.fract() == 0.0 {
        format!("{}", r as i64)
    } else {
        r.to_string().replace('.', &decimal_sep.to_string())
    }
}

/// Parse a stored timestamp: DATE_ATOM / RFC 3339, or local `Y-m-d H:i:s`.
pub fn parse_ts(s: &str) -> Option<DateTime<Utc>> {
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Some(dt.with_timezone(&Utc));
    }
    let naive = chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S").ok()?;
    LOCAL_TZ
        .from_local_datetime(&naive)
        .earliest()
        .map(|d| d.with_timezone(&Utc))
}

/// Subset of PHP's `date()` format characters used by the templates.
pub fn php_date<T: TimeZone>(dt: &DateTime<T>, fmt: &str) -> String
where
    T::Offset: std::fmt::Display,
{
    let mut out = String::new();
    let mut chars = fmt.chars();
    while let Some(c) = chars.next() {
        match c {
            'j' => out.push_str(&dt.day().to_string()),
            'd' => out.push_str(&format!("{:02}", dt.day())),
            'n' => out.push_str(&dt.month().to_string()),
            'm' => out.push_str(&format!("{:02}", dt.month())),
            'Y' => out.push_str(&dt.year().to_string()),
            'H' => out.push_str(&format!("{:02}", dt.hour())),
            'G' => out.push_str(&dt.hour().to_string()),
            'i' => out.push_str(&format!("{:02}", dt.minute())),
            's' => out.push_str(&format!("{:02}", dt.second())),
            'c' => out.push_str(&dt.format("%Y-%m-%dT%H:%M:%S%:z").to_string()),
            '\\' => {
                if let Some(n) = chars.next() {
                    out.push(n);
                }
            }
            other => out.push(other),
        }
    }
    out
}

/// Format a stored timestamp in local time (the `|date` filter of the old BasePresenter).
pub fn local_date(s: &str, fmt: &str) -> Option<String> {
    parse_ts(s).map(|dt| php_date(&dt.with_timezone(&LOCAL_TZ), fmt))
}

/// Slovak plural form.
pub fn plural<'a>(n: i64, one: &'a str, few: &'a str, many: &'a str) -> &'a str {
    if n == 1 {
        one
    } else if (2..=4).contains(&n) {
        few
    } else {
        many
    }
}

/// Compact Slovak relative time to a future target, e.g. "o 2 dni 4 h"; `None` = already started.
pub fn countdown_text(target: DateTime<Utc>, now: DateTime<Utc>) -> Option<String> {
    if target <= now {
        return None;
    }
    let secs = (target - now).num_seconds();
    let d = secs / 86_400;
    let h = (secs % 86_400) / 3600;
    let i = (secs % 3600) / 60;
    Some(if d >= 1 {
        let hours = if h > 0 {
            format!(" {h} h")
        } else {
            String::new()
        };
        format!("o {d} {}{hours}", plural(d, "deň", "dni", "dní"))
    } else if h >= 1 {
        let mins = if i > 0 {
            format!(" {i} min")
        } else {
            String::new()
        };
        format!("o {h} h{mins}")
    } else {
        format!("o {i} min")
    })
}
