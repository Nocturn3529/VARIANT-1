use super::{DAYS, Fields};
use chrono::{Datelike, Days, Local, NaiveDateTime, NaiveTime, TimeZone};

pub(crate) fn preview(fields: &Fields) -> Option<String> {
    let next = next_local(fields, Local::now().naive_local())?;
    Local
        .from_local_datetime(&next)
        .single()
        .map(|time| time.format("%a, %b %-d, %Y at %H:%M").to_string())
}

fn next_local(fields: &Fields, now: NaiveDateTime) -> Option<NaiveDateTime> {
    let frequency = fields.frequency.as_str();
    if !matches!(frequency, "daily" | "weekdays" | "weekly") {
        return None;
    }
    let trigger = fields.trigger().ok()?;
    let time = NaiveTime::parse_from_str(trigger["time"].as_str()?, "%H:%M").ok()?;
    for offset in 0..=7 {
        let date = now.date().checked_add_days(Days::new(offset))?;
        let weekday = date.weekday().num_days_from_monday() as usize;
        if (frequency == "weekdays" && weekday >= 5)
            || (frequency == "weekly" && DAYS[weekday].0 != fields.day)
        {
            continue;
        }
        let candidate = date.and_time(time);
        if candidate > now {
            return Some(candidate);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn draft(kind: &str, time: &str, day: &str) -> Fields {
        Fields::read(&json!({"trigger":{"type":kind,"time":time,"day":day}}))
    }

    fn at(text: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S").unwrap()
    }

    #[test]
    fn daily_is_strictly_future_and_uses_the_editor_time() {
        let fields = draft("daily", "  08:05 ", "mon");
        let before = fields.clone();
        let due = at("2026-12-31 08:05:00");
        assert_eq!(next_local(&fields, at("2026-12-31 08:04:59")), Some(due));
        assert_eq!(next_local(&fields, due), Some(at("2027-01-01 08:05:00")));
        assert!(fields == before);
    }

    #[test]
    fn weekdays_skip_weekends_including_the_end_of_a_month() {
        let fields = draft("weekdays", "17:15", "mon");
        for now in [
            "2026-07-31 17:15:01",
            "2026-08-01 08:30:00",
            "2026-08-02 23:59:59",
        ] {
            assert_eq!(
                next_local(&fields, at(now)),
                Some(at("2026-08-03 17:15:00"))
            );
        }
    }

    #[test]
    fn weekly_includes_today_and_checks_all_seven_days() {
        let monday = at("2024-02-26 00:00:00");
        for (i, (day, _)) in DAYS.iter().enumerate() {
            let fields = draft("weekly", "00:01", day);
            let due = at("2024-02-26 00:01:00")
                .checked_add_days(Days::new(i as u64))
                .unwrap();
            assert_eq!(next_local(&fields, monday), Some(due));
            assert_eq!(next_local(&fields, due), due.checked_add_days(Days::new(7)));
        }
    }

    #[test]
    fn malformed_or_noncalendar_drafts_have_no_next_calendar_time() {
        let now = at("2026-12-16 11:04:10");
        for kind in ["interval", "cron", "webhook", "unknown"] {
            assert!(next_local(&draft(kind, "09:30", "sun"), now).is_none());
        }
        for time in ["", "8:00", "08:0", "24:00", "23:60", "nan", "00:10:00"] {
            assert!(next_local(&draft("daily", time, "mon"), now).is_none());
        }
        assert!(next_local(&draft("weekly", "08:00", "not-a-day"), now).is_none());
    }
}
