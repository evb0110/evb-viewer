//! User-facing dates. Persisted timestamps remain instants, including in PDF output.
use jiff::{Timestamp, civil::DateTime, tz::TimeZone};

pub fn local_datetime(ms: i64) -> Option<DateTime> {
    datetime_in(ms, &TimeZone::system())
}

fn datetime_in(ms: i64, zone: &TimeZone) -> Option<DateTime> {
    Some(zone.to_datetime(Timestamp::from_millisecond(ms).ok()?))
}

/// The instant at which a clock here shows what `clock` shows in UTC: how a date that names no
/// time zone is read, so that it is shown as it was written.
pub fn as_written(clock: i64) -> Option<i64> {
    as_written_in(clock, TimeZone::system())
}

fn as_written_in(clock: i64, zone: TimeZone) -> Option<i64> {
    let written = datetime_in(clock, &TimeZone::UTC)?;
    Some(written.to_zoned(zone).ok()?.timestamp().as_millisecond())
}

/// Stable's medium date and short time in the current interface language.
pub fn format(time: DateTime, language: usize) -> String {
    let (year, day) = (time.year(), time.day());
    let month_index = time.month() as usize - 1;
    let (hour, minute) = (time.hour(), time.minute());
    include!(concat!(env!("OUT_DIR"), "/local_time.rs"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::catalog::{LANGUAGES, language};

    #[test]
    fn a_time_without_a_zone_is_shown_as_it_was_written() {
        for zone in ["<+04>-4", "EST5EDT,M3.2.0,M11.1.0", "UTC0"] {
            let zone = TimeZone::posix(zone).unwrap();
            for written in ["2026-06-15T14:00:00Z", "2026-01-15T00:00:00Z"] {
                let clock = written.parse::<Timestamp>().unwrap().as_millisecond();
                let instant = as_written_in(clock, zone.clone()).unwrap();
                assert_eq!(
                    datetime_in(instant, &zone),
                    datetime_in(clock, &TimeZone::UTC),
                    "{written}"
                );
            }
        }
    }

    #[test]
    fn annotation_time_observes_midnight_and_daylight_saving_in_the_same_zone() {
        let zone = TimeZone::posix("EST5EDT,M3.2.0,M11.1.0").unwrap();
        let local = |utc: &str| {
            let ms = utc.parse::<Timestamp>().unwrap().as_millisecond();
            datetime_in(ms, &zone).unwrap()
        };
        let evening = local("2026-03-08T04:59:00Z");
        assert_eq!(format(evening, language("en")), "Mar 7, 2026, 11:59 PM");
        assert_eq!(format(evening, language("de")), "07.03.2026, 23:59");
        assert_eq!(
            format(local("2026-03-08T05:00:00Z"), language("en")),
            "Mar 8, 2026, 12:00 AM"
        );
        assert_eq!(
            format(local("2026-03-08T06:59:00Z"), language("en")),
            "Mar 8, 2026, 1:59 AM"
        );
        assert_eq!(
            format(local("2026-03-08T07:00:00Z"), language("en")),
            "Mar 8, 2026, 3:00 AM"
        );
        for i in 0..LANGUAGES.len() {
            let date = format(evening, i);
            assert!(date.contains("2026") && date.contains(":59"), "{date}");
        }
    }
}
