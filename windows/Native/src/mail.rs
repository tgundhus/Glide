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
    re!(r"\b(?:jeg|kan du|åpne|vis|sjekk|min|innboksen|dagens|kalender(?:en)?|i dag|i morgen|skriv|e-?post(?:en)?|til|søk|finn|spill|ja|avbryt)\b").is_match(text)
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

impl Run<'_> {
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
            self.website(&url)?;
            if let Some(calendar) = next {
                self.origin = browser::await_inbox(self, &url)?;
                self.website(&calendar)?;
                return Ok(if self.no {
                    "Innboksen er åpen. Åpner kalenderen. Kontroller kontoen og avtalene i nettleseren."
                } else {
                    "Inbox open. Opening the calendar. Check the account and events in your browser."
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

pub fn run(
    text: &str,
    origin: Origin,
    apps: &Catalog,
    helper: &mut Executor,
    prefs: &Prefs,
    stop: &AtomicBool,
) -> Result<String, String> {
    if !matches(text) || stop.load(Ordering::Acquire) {
        return Err("Stopped.".into());
    }
    let profile = Profile::read()?;
    if profile.key() != prefs.profile_key {
        clear();
        return Err(CHANGED.into());
    }
    let mut run = Run {
        origin,
        apps,
        helper,
        prefs,
        profile,
        stop,
        no: norsk(text),
    };
    let phrase = polite(text);
    if continuing(text) || compose::starts(phrase) {
        return compose::handle(&mut run, text);
    }
    clear();
    if let Some(search) = browser::search(phrase) {
        return browser::open_search(&mut run, search);
    }
    let Some(request) = navigation::parse(phrase) else {
        return Err(if run.no {
            "Jeg kunne ikke bekrefte hele forespørselen. Ingenting ble åpnet."
        } else {
            "I couldn’t verify the whole mail or calendar request. Nothing was opened."
        }
        .into());
    };
    run.navigation(request)
}
