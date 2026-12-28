use crate::workspace::empty;
use anyhow::{bail, ensure, Context, Result};
use chrono::{Datelike, Days, Local, NaiveDateTime, TimeZone};
use croner::Cron;
use serde_json::Value;

const DAYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];
const GRACE: f64 = 60.0;
const INVALID_TIME: &str = "Schedule time must use HH:MM between 00:00 and 23:59.";

enum Trigger {
    Interval(u64),
    Calendar { hh: u32, mm: u32, days: u8 },
    Cron(Box<Cron>),
    Webhook,
}

pub(super) fn policy(value: &Value) -> &'static str {
    match value.as_str() {
        Some(s) if s.trim().eq_ignore_ascii_case("skip") => "skip",
        _ => "latest",
    }
}

fn seconds(value: Option<&Value>) -> Option<u64> {
    let seconds = match value {
        None => 3600,
        Some(Value::String(s)) => s.trim().parse().ok()?,
        Some(Value::Number(n)) => match n.as_u64() {
            Some(value) => value,
            None => {
                let f = n.as_f64()?;
                if f.fract() != 0.0 || f <= 0.0 || f >= u64::MAX as f64 {
                    return None;
                }
                f as u64
            }
        },
        _ => return None,
    };
    (seconds > 0).then_some(seconds.max(60))
}

fn cron(expr: &str) -> Result<Cron> {
    let expr = expr.trim();
    ensure!(!expr.is_empty(), "A nonempty cron expression is required.");
    let expr = match expr.to_ascii_lowercase().as_str() {
        "@yearly" | "@annually" => "0 0 1 1 *",
        "@monthly" => "0 0 1 * *",
        "@weekly" => "0 0 * * 0",
        "@daily" | "@midnight" => "0 0 * * *",
        "@hourly" => "0 * * * *",
        _ => expr,
    };
    ensure!(
        expr.len() <= 1024 && expr.is_ascii() && !expr.contains('+'),
        "Invalid cron expression."
    );
    let mut parts = expr.split_whitespace().collect::<Vec<_>>();
    ensure!(
        (5..=7).contains(&parts.len()),
        "Invalid cron expression: expected five to seven fields."
    );
    if parts.len() >= 6 {
        parts[..6].rotate_right(1);
    }
    let pattern: Cron = parts
        .join(" ")
        .parse()
        .context("Invalid cron expression.")?;
    Ok(pattern)
}

fn parse(tr: &Value) -> Result<Trigger> {
    ensure!(tr.is_object(), "A schedule must be an object.");
    match tr["type"].as_str() {
        Some("interval") => Ok(Trigger::Interval(
            seconds(tr.get("seconds"))
                .context("Interval seconds must be a positive whole number.")?,
        )),
        Some(kind @ ("daily" | "weekdays" | "weekly")) => {
            let time = tr
                .get("time")
                .map_or(Some("09:00"), Value::as_str)
                .context(INVALID_TIME)?;
            let bytes = time.as_bytes();
            ensure!(
                bytes.len() == 5
                    && bytes[2] == b':'
                    && bytes[..2].iter().all(u8::is_ascii_digit)
                    && bytes[3..].iter().all(u8::is_ascii_digit),
                INVALID_TIME
            );
            let hh = time[..2].parse::<u32>()?;
            let mm = time[3..].parse::<u32>()?;
            ensure!(hh < 24 && mm < 60, INVALID_TIME);
            let days = match kind {
                "weekly" => {
                    let day = tr
                        .get("day")
                        .map_or(Some("mon"), Value::as_str)
                        .unwrap_or_default();
                    let position = DAYS
                        .iter()
                        .position(|d| d.eq_ignore_ascii_case(day))
                        .context("Choose a valid weekday from mon through sun.")?;
                    1 << position
                }
                "weekdays" => 0b0011111,
                _ => 0b1111111,
            };
            Ok(Trigger::Calendar { hh, mm, days })
        }
        Some("cron") => Ok(Trigger::Cron(Box::new(cron(
            tr["expr"].as_str().unwrap_or_default(),
        )?))),
        Some("webhook") => Ok(Trigger::Webhook),
        _ => bail!("Choose a supported automation trigger."),
    }
}

pub(super) fn describe(tr: &Value) -> Result<String> {
    let kind = match parse(tr)? {
        Trigger::Interval(s) if s % 3600 == 0 => format!("every {}h", s / 3600),
        Trigger::Interval(s) if s % 60 == 0 => format!("every {} min", s / 60),
        Trigger::Interval(s) => format!("every {s} sec"),
        Trigger::Calendar { hh, mm, .. } => {
            let label = if tr["type"] == "weekly" {
                tr["day"].as_str().unwrap_or("mon")
            } else {
                tr["type"].as_str().unwrap_or_default()
            };
            format!("{label} at {hh:02}:{mm:02}")
        }
        Trigger::Cron(pattern) => {
            pattern
                .find_next_occurrence(&Local::now(), false)
                .context("Invalid cron expression: no future occurrence.")?;
            format!(
                "cron: {}",
                tr["expr"].as_str().unwrap_or_default().trim_end()
            )
        }
        Trigger::Webhook => "on webhook".to_owned(),
    };
    Ok(kind)
}

// One instant per local calendar date, independent of which side of a
// repeated hour the scheduler happens to poll. Keep the pre-gap offset for
// a skipped hour (02:30 becomes 03:30 on a one-hour spring transition).
fn wall_time(occurrence: NaiveDateTime) -> Option<i64> {
    match Local.from_local_datetime(&occurrence) {
        chrono::LocalResult::Single(moment) => Some(moment.timestamp()),
        // Some system zones return the offsets in reverse chronological order.
        chrono::LocalResult::Ambiguous(a, b) => Some(a.timestamp().min(b.timestamp())),
        chrono::LocalResult::None => {
            let prior = occurrence.checked_sub_days(Days::new(1))?;
            let offset = Local.from_local_datetime(&prior).earliest()?;
            Some(occurrence.and_utc().timestamp() - i64::from(offset.offset().local_minus_utc()))
        }
    }
}

fn timestamp(value: &Value) -> Option<f64> {
    let val = match value {
        Value::Null => 0.0,
        Value::String(s) => s.parse().ok()?,
        _ => value.as_f64()?,
    };
    val.is_finite().then_some(val)
}

fn due(task: &Value, at: f64) -> Option<bool> {
    let trigger = parse(&task["trigger"]).ok()?;
    let started = timestamp(&task["schedule_started_at"])?;
    let last = timestamp(&task["last_run"])?.max(started);
    let skip = policy(&task["misfire_policy"]) == "skip";
    let scheduled = match trigger {
        Trigger::Webhook => return Some(false),
        Trigger::Interval(seconds) => {
            let sec = seconds as f64;
            if !skip {
                return Some(at - last >= sec);
            }
            let anchor = if task["schedule_started_at"].is_null() {
                last
            } else {
                started
            };
            anchor + ((at - anchor) / sec).floor() * sec
        }
        Trigger::Calendar { hh, mm, days } => {
            let now = Local.timestamp_opt(at.floor() as i64, 0).single()?;
            let mut occurrence = now.date_naive().and_hms_opt(hh, mm, 0)?;
            loop {
                if days & (1 << occurrence.weekday().num_days_from_monday()) != 0 {
                    let instant = wall_time(occurrence)?;
                    if instant <= now.timestamp() {
                        break instant as f64;
                    }
                }
                occurrence = occurrence.checked_sub_days(Days::new(1))?;
            }
        }
        Trigger::Cron(pattern) => {
            let now = Local.timestamp_opt(at.floor() as i64, 0).single()?;
            pattern
                .find_previous_occurrence(&now, true)
                .ok()?
                .timestamp() as f64
        }
    };
    Some(last < scheduled && scheduled <= at && (!skip || at - scheduled <= GRACE))
}

pub fn is_due(task: &Value, at: f64) -> bool {
    at.is_finite() && !empty(&task["enabled"]) && due(task, at) == Some(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    #[test]
    fn stored_cron_uses_minutes_first_seconds_sixth_and_year_last() {
        let start = Utc.with_ymd_and_hms(2027, 1, 1, 0, 0, 0).unwrap();
        for (expr, day, hour, second) in [
            ("0 12 * * *", 1, 12, 0),
            ("0 12 * * * 30", 1, 12, 30),
            ("0 0 12 * * *", 12, 0, 0),
            ("0 0 12 * * 15 2027", 12, 0, 15),
        ] {
            let actual = cron(expr)
                .unwrap()
                .find_next_occurrence(&start, false)
                .unwrap();
            assert_eq!(
                actual,
                Utc.with_ymd_and_hms(2027, 1, day, hour, 0, second).unwrap(),
                "{expr}"
            );
        }
    }
}
