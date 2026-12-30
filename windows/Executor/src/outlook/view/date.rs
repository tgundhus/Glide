//! Shared read-only Outlook date evidence. The executor and the agenda reader
//! independently sample the local clock and the live date controls.
use windows::Win32::System::SystemInformation::GetLocalTime;

pub(super) type Date = (u16, u16, u16);

pub(super) fn local() -> Date {
    // SAFETY: GetLocalTime has no arguments or preconditions.
    let t = unsafe { GetLocalTime() };
    (t.wYear, t.wMonth, t.wDay)
}

fn days(year: u16, month: u16) -> Option<u16> {
    match month {
        2 if year.is_multiple_of(400) || (year.is_multiple_of(4) && !year.is_multiple_of(100)) => {
            Some(29)
        }
        2 => Some(28),
        4 | 6 | 9 | 11 => Some(30),
        1..=12 => Some(31),
        _ => None,
    }
}

pub(super) fn target((year, month, day): Date, tomorrow: bool) -> Option<Date> {
    let last = days(year, month)?;
    if !(1..=last).contains(&day) || year == 0 {
        return None;
    }
    Some(if !tomorrow {
        (year, month, day)
    } else if day < last {
        (year, month, day + 1)
    } else if month == 12 {
        (year.checked_add(1)?, 1, 1)
    } else {
        (year, month + 1, 1)
    })
}

fn previous((year, month, day): Date) -> Option<Date> {
    if day > 1 {
        return Some((year, month, day - 1));
    }
    let (y, m) = if month == 1 {
        (year.checked_sub(1)?, 12)
    } else {
        (year, month - 1)
    };
    Some((y, m, days(y, m)?))
}

pub(super) fn month(date: Date, norwegian: bool) -> &'static str {
    const MONTHS: [[&str; 2]; 12] = [
        ["January", "januar"],
        ["February", "februar"],
        ["March", "mars"],
        ["April", "april"],
        ["May", "mai"],
        ["June", "juni"],
        ["July", "juli"],
        ["August", "august"],
        ["September", "september"],
        ["October", "oktober"],
        ["November", "november"],
        ["December", "desember"],
    ];
    MONTHS[date.1 as usize - 1][norwegian as usize]
}

pub(super) fn label(date: Date, norwegian: bool) -> String {
    let (year, _, day) = date;
    let name = month(date, norwegian);
    if norwegian {
        format!("{day}. {name} {year}")
    } else {
        format!("{name} {day}, {year}")
    }
}

// Require the calendar's and OS's local day to agree before selecting a
// date. A different time zone or a midnight rollover can invalidate a request.
pub(super) fn selected(local: Date, tomorrow: bool, picker: &str, command: &str) -> Option<bool> {
    let wanted = target(local, tomorrow)?;
    let norwegian = command.starts_with("Gå til i dag ");
    let (selection, current, prefix) = if norwegian {
        (", Valgt dato ", ", Dagens dato ", "Gå til i dag ")
    } else {
        (", Selected date ", ", Today's date ", "Go to today ")
    };
    let (_, dates) = picker.split_once(selection)?;
    let (active, today) = dates.split_once(current)?;
    if command.strip_prefix(prefix)? != today
        || today != label(local, norwegian)
        || !(8..=48).contains(&active.len())
        || active.chars().filter(|c| c.is_ascii_digit()).count() < 5
        || !active
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, ' ' | ',' | '.'))
    {
        return None;
    }
    Some(active == label(wanted, norwegian))
}

// Only accept a complete, consecutive one-to-seven-day toolbar interval.
// Generate the small set of possible spans containing the requested day to
// avoid guessing years or interpreting ambiguous numeric dates.
fn matches_span(span: &str, first: Date, last: Date, norwegian: bool) -> bool {
    let (year, start_month, start) = first;
    let (end_year, end_month, end) = last;
    let left = month(first, norwegian);
    let right = month(last, norwegian);
    if start_month == end_month {
        let numbers = if start == end {
            start.to_string()
        } else {
            format!("{start}–{end}")
        };
        if span == format!("{year}, {left} {numbers}") {
            return true;
        }
        return norwegian
            && if start == end {
                span == format!("{year}, {start}. {left}")
            } else {
                span == format!("{year}, {start}.–{end}. {left}")
                    || span == format!("{year}, {start}–{end}. {left}")
            };
    }
    let (from, to) = if norwegian {
        (format!("{start}. {left}"), format!("{end}. {right}"))
    } else {
        (format!("{left} {start}"), format!("{right} {end}"))
    };
    // A December–January interval can also show just the starting year.
    // Both months and the selected date (including year) are still explicit.
    if span == format!("{year}, {from}–{to}") {
        return true;
    }
    if year == end_year {
        return false;
    }
    span == format!("{year}–{end_year}, {from}–{to}")
        || span == format!("{year}, {from}–{end_year}, {to}")
        || span == format!("{year}, {from}–{}", label(last, norwegian))
        || span == format!("{}–{}", label(first, norwegian), label(last, norwegian))
}

pub(super) fn locate(
    local: Date,
    tomorrow: bool,
    picker: &str,
    command: &str,
    range: &str,
) -> Option<(usize, usize)> {
    if !selected(local, tomorrow, picker, command)? {
        return None;
    }
    let norwegian = command.starts_with("Gå til i dag ");
    let (span, hint) = range.rsplit_once(", ")?;
    if norwegian {
        if !hint.starts_with("Gå til ")
            || !hint.contains("dato")
            || !hint
                .chars()
                .all(|c| c.is_alphabetic() || matches!(c, ' ' | '.'))
        {
            return None;
        }
    } else if hint != "Jump to a specific date or date range." {
        return None;
    }
    let span = span.replace(" –", "–").replace("– ", "–");
    let requested = target(local, tomorrow)?;
    let mut first = requested;
    for index in 0..7 {
        let mut last = requested;
        for count in index + 1..=7 {
            if matches_span(&span, first, last, norwegian) {
                return Some((index, count));
            }
            last = target(last, true)?;
        }
        first = previous(first)?;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_dates_roll_over_without_adding_seconds() {
        for (today, expected) in [
            ((2024, 2, 28), (2024, 2, 29)),
            ((2024, 2, 29), (2024, 3, 1)),
            ((2025, 2, 28), (2025, 3, 1)),
            ((2100, 2, 28), (2100, 3, 1)),
            ((2026, 4, 30), (2026, 5, 1)),
            ((2026, 12, 31), (2027, 1, 1)),
        ] {
            assert_eq!(target(today, true), Some(expected));
            assert_eq!(previous(expected), Some(today));
        }
        assert_eq!(target((2026, 2, 29), true), None);
        assert_eq!(target((2026, 13, 1), false), None);
    }

    #[test]
    fn tomorrow_requires_exact_selection_and_a_range_containing_it() {
        let local = (2026, 12, 31);
        let picker = "2027 January, Selected date January 1, 2027, Today's date December 31, 2026";
        let command = "Go to today December 31, 2026";
        let read = |picker: &str, span: &str| {
            locate(
                local,
                true,
                picker,
                command,
                &format!("{span}, Jump to a specific date or date range."),
            )
        };
        assert_eq!(read(picker, "2027, January 1"), Some((0, 1)));
        assert_eq!(read(picker, "2027, January 1–7"), Some((0, 7)));
        assert_eq!(read(picker, "2026, December 28 – January 3"), Some((4, 7)));
        assert_eq!(
            read(picker, "2026–2027, December 28 – January 3"),
            Some((4, 7))
        );
        assert_eq!(
            read(picker, "2026, December 28 – January 3, 2027"),
            Some((4, 7))
        );
        for stale in [
            "2026, December 31",
            "2026, January 1",
            "2027, January 2–8",
            "2026, December 28 – January 4, 2027",
        ] {
            assert_eq!(read(picker, stale), None);
        }
        let stale = picker.replace("January 1, 2027", "December 31, 2026");
        assert_eq!(read(&stale, "2026–2027, December 28 – January 3"), None);
        assert_eq!(selected((2027, 1, 1), true, picker, command), None);
    }

    #[test]
    fn a_neighboring_column_does_not_prove_tomorrow_was_selected() {
        let local = (2026, 12, 17);
        let command = "Go to today December 17, 2026";
        let today =
            "2026 December, Selected date December 17, 2026, Today's date December 17, 2026";
        let tomorrow = today.replacen("17", "18", 1);
        let week = "2026, December 14–18, Jump to a specific date or date range.";
        assert_eq!(locate(local, false, today, command, week), Some((3, 5)));
        assert_eq!(locate(local, true, today, command, week), None);
        assert_eq!(locate(local, true, &tomorrow, command, week), Some((4, 5)));
        assert_eq!(locate(local, false, &tomorrow, command, week), None);
        assert_eq!(
            selected(local, false, today, "Go to today December 17, 2025"),
            None
        );
        assert_eq!(selected(local, false, "", command), None);
    }

    #[test]
    fn norwegian_day_and_week_views_use_the_selected_day() {
        let selected = "mars 2024, Valgt dato 1. mars 2024, Dagens dato 29. februar 2024";
        let read = |span: &str| {
            locate(
                (2024, 2, 29),
                true,
                selected,
                "Gå til i dag 29. februar 2024",
                &format!("2024, {span}, Gå til en bestemt dato eller et datointervall."),
            )
        };
        assert_eq!(read("1. mars"), Some((0, 1)));
        assert_eq!(read("26. februar – 3. mars"), Some((4, 7)));
        assert_eq!(read("1.–5. mars"), Some((0, 5)));
        assert_eq!(read("26.–29. februar"), None);
    }
}
