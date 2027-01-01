//! Answer narrowly scoped desktop questions without sending device data anywhere.
use super::{Prefs, Profile, catalog};
use crate::{questions, visual};
use std::time::{Duration, Instant};
use windows::Win32::{Foundation::SYSTEMTIME, System::SystemInformation::GetLocalTime};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Fact {
    Clock,
    Date,
    DateTime,
    App,
    Version,
    FollowUp,
}

impl Fact {
    pub(super) fn needs_catalog(&self, previous: &Subject, prefs: &Prefs) -> bool {
        match self {
            // Only naming the current app uses the Start index. File versions
            // are read from a fresh binding independently of the catalog.
            Self::App => prefs.context,
            // An unbound question continues through the normal routers.
            Self::FollowUp => matches!(previous, Subject::None),
            Self::Version | Self::Clock | Self::Date | Self::DateTime => false,
        }
    }
}

pub(super) fn request(phrase: &str) -> Option<(Fact, bool)> {
    // A complete question needs no wake-word or punctuation processing.
    if let Some(answer) = clause(phrase) {
        return Some(answer);
    }
    let original = phrase;
    // Limit normalization to this read-only grammar. Leave the command and
    // any literal message body unchanged for the other routers.
    let spaced;
    let phrase = if phrase.contains("  ") || phrase.contains(['\u{a0}', '\u{202f}']) {
        spaced = phrase.split_whitespace().collect::<Vec<_>>().join(" ");
        &spaced
    } else {
        phrase.trim()
    };
    let phrase = crate::natural::without_wake(phrase);
    let phrase = phrase
        .strip_prefix("please ")
        .or_else(|| phrase.strip_prefix("please, "))
        .or_else(|| phrase.strip_prefix("vennligst "))
        .or_else(|| phrase.strip_prefix("vennligst, "))
        .unwrap_or(phrase);
    let phrase = phrase
        .strip_suffix(" please")
        .or_else(|| phrase.strip_suffix(" takk"))
        .unwrap_or(phrase)
        .trim_end_matches([',', '?', '!', '.', ' ']);
    // Typed text and speech can use different apostrophes in the same question.
    let normalized;
    let phrase = if phrase.contains('’') {
        normalized = phrase.replace('’', "'");
        &normalized
    } else {
        phrase
    };
    let words = phrase
        .strip_prefix("can you tell me ")
        .or_else(|| phrase.strip_prefix("could you tell me "))
        .or_else(|| phrase.strip_prefix("tell me "))
        .or_else(|| phrase.strip_prefix("kan du si meg "))
        .or_else(|| phrase.strip_prefix("kan du fortelle meg "))
        .or_else(|| phrase.strip_prefix("fortell meg "))
        .unwrap_or(phrase);
    if words != original
        && let Some(answer) = clause(words)
    {
        return Some(answer);
    }
    // Combine only two complete local calendar questions in one language.
    // An action, time zone or meeting qualifier must survive intact.
    let (left, right, no) = words
        .split_once(" and ")
        .map(|(a, b)| (a, b, false))
        .or_else(|| words.split_once(" og ").map(|(a, b)| (a, b, true)))?;
    let (first, first_no) = clause(left.trim_end_matches([',', '?']))?;
    let (second, second_no) = clause(right)?;
    if first_no == no
        && second_no == no
        && matches!(
            (first, second),
            (Fact::Clock, Fact::Date) | (Fact::Date, Fact::Clock)
        )
    {
        return Some((Fact::DateTime, no));
    }
    None
}

fn clause(words: &str) -> Option<(Fact, bool)> {
    Some(match words {
        "what's the date and time"
        | "what is the date and time"
        | "what's the time and date"
        | "what is the time and date"
        | "what date and time is it"
        | "what time and date is it"
        | "what the date and time are"
        | "what the time and date are"
        | "the time and date"
        | "the date and time" => (Fact::DateTime, false),
        "hva er datoen og klokka"
        | "hva er datoen og klokken"
        | "hva er datoen og klokkeslettet"
        | "hva er klokka og datoen"
        | "hva er klokken og datoen" => (Fact::DateTime, true),
        "what time is it"
        | "what's the time"
        | "what time it is"
        | "what is the time"
        | "what time is it now"
        | "the time" => (Fact::Clock, false),
        "hva er klokken"
        | "hva er klokka"
        | "hva er klokka nå"
        | "hva klokka er"
        | "hva klokken er"
        | "hvor mye er klokken"
        | "hvor mye er klokka"
        | "hva er klokken nå"
        | "kva er klokka" => (Fact::Clock, true),
        "what day is it"
        | "what day is it today"
        | "what day it is"
        | "what day it is today"
        | "what date it is"
        | "what's today's date"
        | "what is today's date"
        | "what is the date"
        | "what the date is"
        | "what date is it"
        | "what is the date today"
        | "what's the date today"
        | "what's the date"
        | "today's date" => (Fact::Date, false),
        "hva er datoen"
        | "hva er datoen i dag"
        | "hva datoen er"
        | "hva datoen er i dag"
        | "hvilken dag det er"
        | "hvilken dag det er i dag"
        | "hvilken dag er det"
        | "hvilken dag er det i dag"
        | "hvilken dato er det"
        | "hvilken dato det er"
        | "hvilken dato det er i dag"
        | "hvilken dato er det i dag"
        | "dagens dato" => (Fact::Date, true),
        "which app am i in"
        | "what app am i in"
        | "which application am i in"
        | "what application am i in"
        | "what app am i using"
        | "which app am i using"
        | "what application am i using"
        | "which application am i using"
        | "what program am i using"
        | "which program am i using"
        | "what app i'm using"
        | "which app i'm using"
        | "what app i am using"
        | "which app i am using"
        | "what app i'm in"
        | "which app i'm in"
        | "what app i am in"
        | "which app i am in"
        | "which application is active"
        | "which app is active"
        | "what is the active app"
        | "what is the active application"
        | "what's the active application"
        | "what's the active app" => (Fact::App, false),
        "hvilken app bruker jeg"
        | "hvilken app jeg bruker"
        | "hvilken app jeg er i"
        | "hvilken app er jeg i"
        // Only accept this spoken vowel substitution in a complete
        // read-only question. Leave “opp” untouched everywhere else.
        | "hvilken opp er jeg i"
        | "hvilket program bruker jeg"
        | "hvilket program jeg bruker"
        | "hvilket program er aktivt"
        | "hvilket program er i bruk"
        | "hvilken app er i bruk"
        | "hvilken app er aktiv" => (Fact::App, true),
        "what version of this app am i using"
        | "which version of this app am i using"
        | "what version is this app"
        | "what is the version of this app"
        | "what version is the active app" => (Fact::Version, false),
        "hvilken versjon av denne appen bruker jeg"
        | "hvilken versjon har denne appen"
        | "hvilken versjon er denne appen"
        | "hvilken versjon av dette programmet bruker jeg" => (Fact::Version, true),
        _ if matches!(
            words.strip_prefix("and ").unwrap_or(words),
            "what version"
                | "which version"
                | "what version is it"
                | "which version is it"
                | "what version is it running"
                | "which version is it running"
                | "what version is it on"
                | "which version is it on"
                | "what version am i using"
                | "which version am i using"
        ) => (Fact::FollowUp, false),
        _ if matches!(
            words.strip_prefix("og ").unwrap_or(words),
            "hvilken versjon"
                | "hvilken versjon er det"
                | "hvilken versjon er det jeg bruker"
                | "hvilken versjon bruker jeg"
                | "hvilken versjon har den"
                | "hvilken versjon kjører den"
        ) => (Fact::FollowUp, true),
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

// Only the next submitted question can refer back to the active app. An
// unavailable subject still consumes a follow-up locally, with no app data.
#[derive(Default)]
pub(super) enum Subject {
    #[default]
    None,
    Unavailable,
    App {
        stamp: [u8; 32],
        profile: String,
        until: Instant,
    },
}

impl Subject {
    fn remember(stamp: [u8; 32], prefs: &Prefs) -> Self {
        if !prefs.context || prefs.anonymous || !prefs.recent_chat {
            return Self::Unavailable;
        }
        Self::App {
            stamp,
            profile: prefs.profile_key.clone(),
            until: Instant::now() + Duration::from_secs(60),
        }
    }

    pub fn expires_in(&self) -> Option<Duration> {
        match self {
            Self::App { until, .. } => Some(until.saturating_duration_since(Instant::now())),
            _ => None,
        }
    }

    fn matches(&self, current: [u8; 32], prefs: &Prefs) -> bool {
        prefs.context
            && !prefs.anonymous
            && prefs.recent_chat
            && matches!(self, Self::App { stamp, profile, until }
                if *stamp == current && *profile == prefs.profile_key && Instant::now() < *until)
    }
}

fn version_answer(version: Option<String>, no: bool) -> String {
    match (version, no) {
        (Some(v), true) => format!("Programfilen har versjon {v}."),
        (Some(v), false) => format!("The executable file version is {v}."),
        (None, true) => "Jeg kunne ikke bekrefte versjonen av programfilen.".into(),
        (None, false) => "I couldn’t verify the executable file version.".into(),
    }
}

pub(super) fn answer(
    requested: Option<(Fact, bool)>,
    origin: (isize, u32),
    apps: &catalog::Catalog,
    prefs: &Prefs,
    subject: &mut Subject,
) -> Option<String> {
    let previous = std::mem::take(subject);
    let (fact, no) = requested?;
    if matches!(fact, Fact::FollowUp) && matches!(previous, Subject::None) {
        // Without a local antecedent, leave game and provider threads intact.
        return None;
    }
    if matches!(fact, Fact::App | Fact::Version | Fact::FollowUp) {
        if matches!(fact, Fact::App) {
            *subject = Subject::Unavailable;
        }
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
        let unavailable = || {
            Some(if no {
                "Jeg kunne ikke bekrefte den aktive appen.".into()
            } else {
                "I couldn’t verify the active app.".into()
            })
        };
        if matches!(fact, Fact::FollowUp) && matches!(previous, Subject::Unavailable) {
            return unavailable();
        }
        let Ok(profile) = Profile::read() else {
            return unavailable();
        };
        if profile.key() != prefs.profile_key {
            return unavailable();
        }
        let Some(target) = catalog::foreground().filter(|t| (t.window, t.pid) == origin) else {
            return unavailable();
        };
        let unchanged = profile.guard();
        // Identifying the foreground app locally doesn't require permission
        // to inspect its content or retain a subject for the next question.
        let app = (!questions::reviewed_window(&target)
            && (!matches!(fact, Fact::App) || (!prefs.anonymous && prefs.recent_chat)))
            .then(|| visual::LocalApp::bind(&target))
            .flatten();
        let Some(app) = app else {
            if matches!(fact, Fact::App) {
                let name = app_name(apps, &target, no);
                if unchanged() && catalog::foreground().as_ref() == Some(&target) {
                    return Some(name);
                }
            }
            return unavailable();
        };
        if matches!(fact, Fact::FollowUp) && !previous.matches(app.stamp, prefs) {
            return unavailable();
        }
        let response = if matches!(fact, Fact::App) {
            app_name(apps, &target, no)
        } else {
            version_answer(app.file_version(), no)
        };
        if !unchanged() || !app.current() {
            return unavailable();
        }
        if matches!(fact, Fact::App) {
            *subject = Subject::remember(app.stamp, prefs);
        }
        return Some(response);
    }
    // SAFETY: GetLocalTime returns a complete Windows local calendar value by value.
    let now = unsafe { GetLocalTime() };
    if matches!(fact, Fact::Date) {
        return Some(date(now, no));
    }
    let clock = if no {
        format!("Klokka er {:02}:{:02}.", now.wHour, now.wMinute)
    } else {
        format!("It’s {:02}:{:02}.", now.wHour, now.wMinute)
    };
    // One reading keeps the two answers consistent across midnight.
    Some(if matches!(fact, Fact::DateTime) {
        format!("{} {clock}", date(now, no))
    } else {
        clock
    })
}

fn app_name(apps: &catalog::Catalog, target: &catalog::Target, no: bool) -> String {
    match (apps.memory_index().display_name(target), no) {
        (Some(name), true) => format!("Du bruker {name}."),
        (Some(name), false) => format!("You’re using {name}."),
        (None, true) => format!("Det aktive vinduet tilhører {}.", target.process),
        (None, false) => format!("The active window belongs to {}.", target.process),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn everyday_local_questions_do_not_fall_through_to_a_provider() {
        for (text, fact, norwegian) in [
            ("what is the date", Fact::Date, false),
            ("what's today’s date", Fact::Date, false),
            ("can you tell me what time it is", Fact::Clock, false),
            ("hvilken dato er det", Fact::Date, true),
            ("kan du si meg hva klokken er", Fact::Clock, true),
            ("hvilket program er i bruk", Fact::App, true),
        ] {
            assert_eq!(request(text), Some((fact, norwegian)), "{text}");
        }
        for text in [
            "what is the date of my next appointment",
            "hvilken dato er det i tokyo",
            "hvilket program er i bruk og lukk det",
        ] {
            assert!(request(text).is_none(), "{text}");
        }
    }

    #[test]
    fn only_combine_a_local_clock_and_calendar_question() {
        for (question, no) in [
            ("what time is it, and what's the date", false),
            ("what day is it today and what time is it now", false),
            ("hvilken dato er det og hvor mye er klokka", true),
        ] {
            assert_eq!(request(question), Some((Fact::DateTime, no)), "{question}");
        }
        for question in [
            "what time is it and what's the date in tokyo",
            "what is the date and time of my meeting",
            "hva er klokka og hvilken app bruker jeg",
            "hva er datoen og klokka og åpne teams",
            "what is the date and what time is it and send it",
        ] {
            assert_eq!(request(question), None, "{question}");
        }
    }

    #[test]
    fn question_spacing_and_spoken_punctuation_do_not_change_local_scope() {
        for (text, fact, no) in [
            ("please, what  time is it", Fact::Clock, false),
            ("hei, glide! hva\u{a0}er  klokka ", Fact::Clock, true),
            ("glide, what’s the date? please", Fact::Date, false),
            ("hvilken app bruker jeg? takk", Fact::App, true),
        ] {
            assert_eq!(request(text), Some((fact, no)), "{text}");
        }
        for text in [
            "please, do not tell me the time",
            "hva er klokka? åpne e-posten",
            "what time is it? please ask claude",
            "what is the date in  tokyo",
        ] {
            assert!(request(text).is_none(), "{text}");
        }
    }

    #[test]
    fn indirect_local_questions_keep_the_whole_clause() {
        for (text, fact, no) in [
            ("could you tell me what day it is", Fact::Date, false),
            ("kan du si meg hvilken dag det er i dag", Fact::Date, true),
            ("kan du fortelle meg hva datoen er", Fact::Date, true),
            ("tell me which app i am using", Fact::App, false),
            ("kan du si meg hvilken app jeg er i", Fact::App, true),
        ] {
            assert_eq!(request(text), Some((fact, no)), "{text}");
        }
        for text in [
            "tell me what day it is in australia",
            "fortell meg hva datoen er for neste møte",
            "which app i am using for notes",
        ] {
            assert!(request(text).is_none(), "{text}");
        }
    }

    #[test]
    fn local_app_phrases_are_exact_and_leave_game_questions_to_chat() {
        for phrase in [
            "which application am i using",
            "can you tell me which app i'm using",
            "what application am i in",
        ] {
            assert!(
                matches!(request(phrase), Some((Fact::App, false))),
                "{phrase}"
            );
        }
        assert!(matches!(
            request("kan du fortelle meg hvilken app jeg bruker"),
            Some((Fact::App, true))
        ));
        assert!(matches!(
            request("hvilken opp er jeg i"),
            Some((Fact::App, true))
        ));
        assert!(request("hvilken opp er jeg i og åpne den").is_none());
        assert!(matches!(
            request("what version of this app am i using"),
            Some((Fact::Version, false))
        ));
        assert!(matches!(
            request("hvilken versjon har denne appen"),
            Some((Fact::Version, true))
        ));
        for phrase in [
            "what game version do you think i'm playing",
            "which version am i playing",
            "hvilken versjon spiller jeg",
            "what version of rust do i need",
            "what version is it and open outlook",
            "hvilken versjon er det og send den",
            "ask claude which application am i using",
        ] {
            assert!(request(phrase).is_none(), "{phrase}");
        }
    }

    #[test]
    fn version_followup_needs_the_same_live_window_profile_and_permissions() {
        let mut prefs = Prefs::from_settings(Some(&json!({})));
        prefs.profile_key = "first".into();
        let mut saved = Subject::remember([1; 32], &prefs);
        assert!(saved.matches([1; 32], &prefs));
        assert!(!saved.matches([2; 32], &prefs));
        prefs.profile_key = "second".into();
        assert!(!saved.matches([1; 32], &prefs));
        prefs.profile_key = "first".into();
        for disabled in [
            json!({"Context":false}),
            json!({"AnonymousMode":true}),
            json!({"RecentChat":false}),
        ] {
            let mut off = Prefs::from_settings(Some(&disabled));
            off.profile_key = prefs.profile_key.clone();
            assert!(!saved.matches([1; 32], &off));
            assert!(matches!(
                Subject::remember([1; 32], &off),
                Subject::Unavailable
            ));
        }
        let Subject::App { until, .. } = &mut saved else {
            panic!()
        };
        *until = Instant::now();
        assert_eq!(saved.expires_in(), Some(Duration::ZERO));
        assert!(!saved.matches([1; 32], &prefs));
        assert_eq!(
            version_answer(None, false),
            "I couldn’t verify the executable file version."
        );
        assert_eq!(
            version_answer(Some("1.2.3".into()), true),
            "Programfilen har versjon 1.2.3."
        );
    }

    #[test]
    fn an_unavailable_app_followup_stays_local_and_is_consumed_once() {
        let apps = catalog::Catalog::builtins();
        let prefs = Prefs::from_settings(Some(&json!({})));
        for phrase in [
            "what version is it",
            "hvilken versjon er det",
            "and which version is it running",
            "og hvilken versjon kjører den",
        ] {
            let mut subject = Subject::Unavailable;
            let (fact, _) = request(phrase).unwrap();
            assert!(!fact.needs_catalog(&subject, &prefs));
            assert!(answer(request(phrase), (0, 0), &apps, &prefs, &mut subject).is_some());
            assert!(fact.needs_catalog(&subject, &prefs));
            assert!(answer(request(phrase), (0, 0), &apps, &prefs, &mut subject).is_none());
        }
        let mut subject = Subject::remember([1; 32], &prefs);
        assert!(
            answer(
                request("open calculator"),
                (0, 0),
                &apps,
                &prefs,
                &mut subject
            )
            .is_none()
        );
        assert!(matches!(subject, Subject::None));
    }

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
            "glide, what time is it in paris, please",
            "hei glide, hva er klokka og åpne teams",
            "glide, ikke si meg hva klokken er",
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
                request("which app am i in"),
                (0, 0),
                &catalog::Catalog::builtins(),
                &prefs,
                &mut Subject::default()
            )
            .as_deref(),
            Some("Active window recognition is off.")
        );
    }
}
