//! Mail settings and search requests stay local. Only the executor may open
//! a validated destination. A desktop observation never authorizes a mailbox.
use crate::{
    Prefs,
    catalog::{self, Catalog},
    executor::Executor,
    profile::Profile,
    screen,
    workflow::{self, Action},
};
use serde_json::json;
use std::sync::atomic::{AtomicBool, Ordering};

macro_rules! re {
    ($($pattern:literal),+ $(,)?) => {{
        static PATTERN: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(||
            regex::Regex::new(concat!("(?i)", $($pattern),+)).expect("fixed mail expression"));
        &*PATTERN
    }}
}

mod browser;
#[path = "../../Executor/src/mail/chrome.rs"]
mod chrome;
mod compose;
mod discovery;
mod navigation;

pub use compose::{clear, continuing, expires_in};
pub use discovery::discover;
pub use navigation::key;

type Origin = (isize, u32);
const CHANGED: &str = "The active window or mail settings changed. Ask again.";

pub fn valid_address(value: &str) -> bool {
    value.len() <= 254
        && matches!(value.find('@'), Some(1..=64))
        && re!(
            r"\A[a-z0-9_+'-]+(?:\.[a-z0-9_+'-]+)*@",
            r"(?:[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,63}\z"
        )
        .is_match(value)
        && value.is_ascii()
}

fn encode(text: &str) -> String {
    use std::fmt::Write;
    let mut result = String::with_capacity(text.len());
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            result.push(char::from(b));
        } else {
            write!(result, "%{b:02X}").unwrap();
        }
    }
    result
}

fn without_lead(text: &str) -> &str {
    let text = text.trim();
    let lead = re!(
        r"^(?:(?:okay|ok|now|then|så|nå|hei glide|hey glide)[, ]+)?",
        r"(?:(?:can|could|would|will) you |(?:kan|kunne|vil) du |i (?:want|need|would like|have) to |",
        r"i['’]d like to |i wanna |let['’]s |let me |jeg vil |jeg må )?(?:(?:please|vennligst),? )?"
    );
    &text[lead.find(text).map_or(0, |m| m.end())..]
}

fn polite(text: &str) -> &str {
    let text = without_lead(text).trim_end_matches(['?', '.', '!', ' ']);
    re!(r" (?:please|vennligst)$")
        .find(text)
        .map_or(text, |m| &text[..m.start()])
}

fn norsk(text: &str) -> bool {
    re!(r"\b(?:jeg|kan du|[åo]pne|vis(?:e)?|sjekk(?:e)?|min|inboxen|innboks(?:en|a)?|mailen|postkass(?:a|en?)|dagens|kalender(?:en)?|",
        r"agendaen|timeplanen|i ?dag|i ?(?:morgen|morra|morgon)|les(?:e)?|skriv|e-?post(?:en)?|til|søk|finn|spill|ja|avbryt)\b").is_match(text)
}

pub(crate) fn message_read(text: &str) -> bool {
    navigation::message_read(polite(text))
}

pub fn matches(text: &str) -> bool {
    if text.is_empty() || text.encode_utf16().count() > 4096 || text.chars().any(char::is_control) {
        return false;
    }
    let phrase = polite(text);
    continuing(text)
        || compose::starts(phrase)
        || navigation::mentions(phrase)
        || browser::search(phrase).is_some()
}

struct Run<'a> {
    origin: Origin,
    apps: &'a Catalog,
    helper: &'a mut Executor,
    prefs: &'a Prefs,
    profile: Profile,
    stop: &'a AtomicBool,
    no: bool,
}

impl<'a> Run<'a> {
    fn new(
        text: &str,
        origin: Origin,
        apps: &'a Catalog,
        helper: &'a mut Executor,
        prefs: &'a Prefs,
        stop: &'a AtomicBool,
    ) -> Result<Self, String> {
        if stop.load(Ordering::Acquire) {
            return Err("Stopped.".into());
        }
        let profile = Profile::read()?;
        if profile.key() != prefs.profile_key {
            clear();
            return Err(CHANGED.into());
        }
        Ok(Self {
            origin,
            apps,
            helper,
            prefs,
            profile,
            stop,
            no: norsk(text),
        })
    }

    fn check(&self) -> Result<(), String> {
        if self.stop.load(Ordering::Acquire) {
            return Err("Stopped.".into());
        }
        if !(self.profile.guard())()
            || (self.origin != (0, 0)
                && !catalog::foreground().is_some_and(|t| (t.window, t.pid) == self.origin))
        {
            return Err(CHANGED.into());
        }
        Ok(())
    }

    fn website(&mut self, address: &str) -> Result<(), String> {
        if address.len() > 2048 {
            return Err(if self.no {
                "Teksten er for lang for nettleseren. Forkort den."
            } else {
                "That address is too long. Shorten the text."
            }
            .into());
        }
        self.check()?;
        self.helper
            .execute(json!({"website":{"address":address}}), self.stop)?;
        Ok(())
    }

    fn destination(&self, request: &navigation::Plan) -> Result<navigation::Target<'_>, String> {
        navigation::resolve(
            &self.profile.value,
            self.prefs.anonymous,
            request,
            self.apps.outlook().is_some(),
        ).map_err(|reason| if self.no {
            "Oppgi hele e-postadressen til en lagret konto, eller velg standardkonto i innstillingene.".into()
        } else { reason })
    }

    fn navigation(&mut self, request: navigation::Plan) -> Result<String, String> {
        let target = self.destination(&request)?;
        if !target.desktop() {
            let Some((url, next)) = target.web_views(&request.views, screen::current_date()) else {
                return Err(if self.no {
                    "Velg én visning, eller åpne innboksen og deretter kalenderen."
                } else {
                    "Choose one view, or open your inbox followed by your calendar."
                }
                .into());
            };
            if next.is_some() && !self.prefs.context {
                return Err(if self.no {
                    "Jeg kan ikke bekrefte innboksen. Åpne én visning om gangen."
                } else {
                    "I can’t verify the inbox. Open one browser view at a time."
                }
                .into());
            }
            let owner = target.sender().map(|(_, address)| address.to_owned());
            let verify = self.prefs.context && (owner.is_some() || next.is_some());
            if verify {
                self.origin = browser::open_mailbox(self, &url, owner.as_deref())?;
            } else {
                self.website(&url)?;
            }
            if let Some(calendar) = next {
                // A newly verified inbox is the starting page for the second transition.
                self.origin = browser::open_mailbox(self, &calendar, owner.as_deref())?;
                return Ok(if self.no {
                    "Innboksen og kalenderen er åpne. Kontroller avtalene i nettleseren."
                } else {
                    "Inbox and calendar open. Check events in your browser."
                }
                .into());
            }
            return Ok(if self.no {
                "Åpner i nettleseren. Kontroller kontoen der."
            } else {
                "Opening in the browser. Check the account there."
            }
            .into());
        }
        if !self.prefs.context {
            return Err(if self.no {
                "Slå på vindusgjenkjenning for å bekrefte Outlook-visningen."
            } else {
                "Enable active window recognition to verify Outlook."
            }
            .into());
        }
        let app = self
            .apps
            .outlook()
            .ok_or("Choose a mail app in Settings.")?;
        let actions = request
            .views
            .into_iter()
            .map(|view| Action::View(app.clone(), view))
            .collect();
        self.check()?;
        workflow::run(actions, self.origin, self.apps, self.helper, self.stop)
    }
}

// An account-neutral plan can use the configured web mailbox too. Never
// discard a step or reinterpret named/provider-specific mailbox requests.
pub(crate) struct Views(navigation::Plan);

impl Views {
    pub fn from_steps(steps: &[crate::plan::Step]) -> Option<Self> {
        let mut request = navigation::Plan::default();
        for step in steps {
            request.views.push(step.mail_view()?);
        }
        (!request.views.is_empty()).then_some(Self(request))
    }

    pub fn run(
        self,
        text: &str,
        origin: Origin,
        apps: &Catalog,
        helper: &mut Executor,
        prefs: &Prefs,
        stop: &AtomicBool,
    ) -> Result<String, String> {
        let mut run = Run::new(text, origin, apps, helper, prefs, stop)?;
        clear();
        run.navigation(self.0)
    }
}

pub fn run(
    text: &str,
    origin: Origin,
    apps: &Catalog,
    helper: &mut Executor,
    prefs: &Prefs,
    stop: &AtomicBool,
) -> Result<String, String> {
    if !matches(text) {
        return Err("Stopped.".into());
    }
    let mut run = Run::new(text, origin, apps, helper, prefs, stop)?;
    let phrase = polite(text);
    if continuing(text) || compose::starts(phrase) {
        return compose::handle(&mut run, text);
    }
    clear();
    if let Some(search) = browser::search(phrase) {
        return browser::open_search(&mut run, search);
    }
    let request = navigation::parse(phrase).ok_or_else(|| unsupported(phrase, run.no))?;
    run.navigation(request)
}

fn unsupported(phrase: &str, no: bool) -> &'static str {
    match (navigation::message_read(phrase), no) {
        (true, true) => "Jeg kan åpne innboksen, men kan ikke lese e-poster. Ingenting ble åpnet.",
        (true, false) => "I can open your inbox, but I can’t read emails. Nothing was opened.",
        (false, true) => "Jeg kunne ikke bekrefte hele forespørselen. Ingenting ble åpnet.",
        (false, false) => {
            "I couldn’t verify the whole mail or calendar request. Nothing was opened."
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn local_mailbox_variants_keep_norwegian_replies() {
        for text in ["Gå inn på mailen", "Se postkassa mi", "Opne innboksa"] {
            assert!(super::norsk(text));
        }
        assert!(!super::norsk("Open my inbox"));
    }

    use super::*;
    use crate::{natural, plan};

    #[test]
    fn reading_private_mail_is_explained_locally_without_a_partial_launch() {
        for (text, reason) in [
            (
                "Åpne Inboxen og les den siste meldingen.",
                "kan ikke lese e-poster",
            ),
            (
                "Kan du lese opp den siste e-posten min?",
                "kan ikke lese e-poster",
            ),
            (
                "Open my inbox, then read the last message.",
                "can’t read emails",
            ),
            ("Read my latest email.", "can’t read emails"),
            (
                "Open Gmail and read my latest message.",
                "can’t read emails",
            ),
            (
                "Open Outlook and read the last message.",
                "can’t read emails",
            ),
            (
                "Åpne Outlook og les den siste meldingen.",
                "kan ikke lese e-poster",
            ),
        ] {
            let text = natural::normalize(text);
            let phrase = polite(&text);
            assert!(plan::parse(&text).is_none(), "{text}");
            assert!(!crate::messages::matches(&text), "{text}");
            assert!(matches(&text), "{text}");
            assert!(!compose::starts(phrase));
            assert!(browser::search(phrase).is_none());
            assert!(navigation::parse(phrase).is_none(), "{text}");
            assert!(unsupported(phrase, norsk(&text)).contains(reason), "{text}");
        }
        for phrase in [
            "Read the last message in Teams",
            "Les den siste meldingen",
            "How can I read an email",
        ] {
            assert!(!navigation::message_read(phrase), "{phrase}");
        }
    }

    #[test]
    fn spoken_views_reach_the_selected_account_without_reparsing() {
        let address = "test@example.org";
        let profile = json!({
            "Mail": [
                {"Provider":"Outlook", "Address":"other@example.org"},
                {"Provider":"Gmail", "Address":address}
            ],
            "MailDefault": key("Gmail", address)
        });
        for text in [
            "I want to see my email, then check my calendar for today",
            "Open my email and tell me what appointments I have today.",
            "Kan du åpne e-posten min og sjekke hvilke møter jeg har i dag?",
        ] {
            let steps = plan::parse(&natural::normalize(text)).unwrap();
            let Views(request) = Views::from_steps(&steps).unwrap();
            assert_eq!(request.views, ["mail", "today"], "{text}");
            let target = navigation::resolve(&profile, false, &request, true).unwrap();
            assert_eq!(target, navigation::Target::Google(Some(address)));
            let (mail, calendar) = target.web_views(&request.views, (2026, 2, 3)).unwrap();
            assert!(mail.ends_with("authuser=test%40example.org"));
            assert!(
                calendar
                    .unwrap()
                    .ends_with("/day/2026/2/3?authuser=test%40example.org")
            );
        }
    }

    #[test]
    fn web_fallback_never_runs_a_subset() {
        use plan::Step::{Calendar, Launch, Mail};
        assert!(Views::from_steps(&[]).is_none());
        assert!(Views::from_steps(&[Mail, Launch("calculator".into())]).is_none());
        let Views(request) = Views::from_steps(&[Mail, Calendar { today: true }, Mail]).unwrap();
        assert!(
            navigation::Target::Google(None)
                .web_views(&request.views, (2026, 2, 3))
                .is_none()
        );
    }
}
