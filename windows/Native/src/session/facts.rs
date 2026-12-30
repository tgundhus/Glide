//! Answer narrowly scoped desktop questions without sending device data anywhere.
use super::{Prefs, catalog};
use windows::Win32::{Foundation::SYSTEMTIME, System::SystemInformation::GetLocalTime};

enum Fact {
    Clock,
    Date,
    App,
}

fn request(phrase: &str) -> Option<(Fact, bool)> {
    let words = phrase
        .strip_prefix("can you tell me ")
        .or_else(|| phrase.strip_prefix("tell me "))
        .or_else(|| phrase.strip_prefix("kan du si meg "))
        .unwrap_or(phrase);
    Some(match words {
        "what time is it"
        | "what's the time"
        | "what’s the time"
        | "what is the time"
        | "what time is it now"
        | "the time" => (Fact::Clock, false),
        "hva er klokken"
        | "hva er klokka"
        | "hva er klokka nå"
        | "hvor mye er klokken"
        | "hvor mye er klokka"
        | "hva er klokken nå"
        | "kva er klokka" => (Fact::Clock, true),
        "what day is it"
        | "what day is it today"
        | "what's today's date"
        | "what is today's date"
        | "what’s today’s date"
        | "what date is it"
        | "what is the date today"
        | "what's the date"
        | "today's date" => (Fact::Date, false),
        "hva er datoen"
        | "hva er datoen i dag"
        | "hvilken dag er det"
        | "hvilken dag er det i dag"
        | "hvilken dato er det i dag"
        | "dagens dato" => (Fact::Date, true),
        "which app am i in"
        | "what app am i in"
        | "what app am i using"
        | "which app is active"
        | "what's the active app" => (Fact::App, false),
        "hvilken app bruker jeg"
        | "hvilken app er jeg i"
        | "hvilket program bruker jeg"
        | "hvilken app er aktiv" => (Fact::App, true),
        _ => return None,
    })
}

fn date(now: SYSTEMTIME, norwegian: bool) -> String {
    let days = if norwegian {
        [
            "søndag", "mandag", "tirsdag", "onsdag", "torsdag", "fredag", "lørdag",
        ]
    } else {
        [
            "Sunday",
            "Monday",
            "Tuesday",
            "Wednesday",
            "Thursday",
            "Friday",
            "Saturday",
        ]
    };
    let months = if norwegian {
        [
            "januar",
            "februar",
            "mars",
            "april",
            "mai",
            "juni",
            "juli",
            "august",
            "september",
            "oktober",
            "november",
            "desember",
        ]
    } else {
        [
            "January",
            "February",
            "March",
            "April",
            "May",
            "June",
            "July",
            "August",
            "September",
            "October",
            "November",
            "December",
        ]
    };
    let day = days[now.wDayOfWeek as usize];
    let month = months[usize::from(now.wMonth) - 1];
    if norwegian {
        format!("Det er {day} {}. {month} {}.", now.wDay, now.wYear)
    } else {
        format!("{day}, {month} {}, {}.", now.wDay, now.wYear)
    }
}

pub(super) fn answer(
    phrase: &str,
    origin: (isize, u32),
    apps: &catalog::Catalog,
    prefs: &Prefs,
) -> Option<String> {
    let (fact, no) = request(phrase)?;
    if matches!(fact, Fact::App) {
        if !prefs.context {
            return Some(
                if no {
                    "Gjenkjenning av aktivt vindu er av."
                } else {
                    "Active window recognition is off."
                }
                .into(),
            );
        }
        let Some(target) = catalog::foreground().filter(|t| (t.window, t.pid) == origin) else {
            return Some(
                if no {
                    "Det aktive vinduet ble endret."
                } else {
                    "The active window changed."
                }
                .into(),
            );
        };
        let name = apps.memory_index().display_name(&target);
        return Some(match (name, no) {
            (Some(name), true) => format!("Du bruker {name}."),
            (Some(name), false) => format!("You’re using {name}."),
            (None, true) => format!("Det aktive vinduet tilhører {}.", target.process),
            (None, false) => format!("The active window belongs to {}.", target.process),
        });
    }
    // SAFETY: GetLocalTime returns a complete Windows local calendar value by value.
    let now = unsafe { GetLocalTime() };
    Some(if matches!(fact, Fact::Date) {
        date(now, no)
    } else if no {
        format!("Klokka er {:02}:{:02}.", now.wHour, now.wMinute)
    } else {
        format!("It’s {:02}:{:02}.", now.wHour, now.wMinute)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_questions_are_complete_and_keep_their_language() {
        assert!(matches!(
            request("kan du si meg hva er klokka"),
            Some((Fact::Clock, true))
        ));
        assert!(matches!(
            request("what day is it today"),
            Some((Fact::Date, false))
        ));
        for s in [
            "what time is it in paris",
            "what app am i using and why",
            "what time is my flight",
            "hva er klokka i tokyo",
            "ask claude what day is it",
        ] {
            assert!(request(s).is_none());
        }
        let day = SYSTEMTIME {
            wDayOfWeek: 4,
            wMonth: 2,
            wDay: 29,
            wYear: 2024,
            ..Default::default()
        };
        assert_eq!(date(day, true), "Det er torsdag 29. februar 2024.");
        assert_eq!(date(day, false), "Thursday, February 29, 2024.");
        let prefs = Prefs::from_settings(None);
        assert_eq!(
            answer(
                "which app am i in",
                (0, 0),
                &catalog::Catalog::builtins(),
                &prefs
            )
            .as_deref(),
            Some("Active window recognition is off.")
        );
    }
}
