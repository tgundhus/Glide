use super::{chrome::Service, encode, valid_address};
use serde_json::Value;
use sha2::{Digest, Sha256};

#[derive(Debug, Default)]
pub(super) struct Plan {
    pub(super) views: Vec<&'static str>,
    provider: Option<&'static str>,
    named: Option<String>,
}

fn provider(name: &str) -> &'static str {
    if matches!(name, "google" | "gmail") {
        "Gmail"
    } else {
        "Outlook"
    }
}

fn verb(s: &str) -> Option<&str> {
    re!(r"^(?:open(?: up)?|launch|start|switch to|go to|take me to|bring me to|get me to|pull up|bring up|show(?: me)?|",
        r"display|check|look at|let me see|[åo]pne(?: opp)?|bytt til|gå (?:til|inn på)|ta meg til|hent (?:opp|fram|frem)|",
        r"vis(?:e)?(?: meg)?|sjekk(?:e)?|se(?: på)?) ").find(s).map(|m|&s[m.end()..])
}

fn day(date: &str) -> &'static str {
    match date.to_ascii_lowercase().as_str() {
        "today" | "today's" | "today’s" | "i dag" | "idag" | "dagens" => "today",
        _ => "tomorrow",
    }
}

fn schedule(phrase: &str) -> Option<&'static str> {
    let lead = re!(
        r"^(?:show me|tell me|check|see|find out|vis(?:e)? meg|sjekk(?:e)?|se|finn ut|fortell meg) "
    );
    let question = match lead.find(phrase) {
        Some(prefix) => &phrase[prefix.end()..],
        None if re!(r"^(?:if|whether|om) ").is_match(phrase) => return None,
        None => phrase,
    };
    if let Some(m) = re!(
        r"^(?:what(?:['’]s| is| do i have| have i got| i have) (?:on|in)|hva (?:(?:som )?står|har jeg|jeg har) (?:i|på)) ",
        r"(today['’]s|tomorrow['’]s|dagens|morgendagens) (?:calendar|schedule|agenda|kalender(?:en)?|planen|agendaen)$"
    ).captures(question) {
        return Some(day(&m[1]));
    }
    let m = re!(
        r"^(?:what (?:do i have|have i got|i have|am i doing)(?: on| planned| scheduled| (?:on|in) (?:my |the )?(?:calendar|schedule|agenda))?",
        r"|what(?:['’]s| is) (?:(?:(?:on|in) (?:my |the )?|my )(?:calendar|schedule|agenda)|planned|scheduled)",
        r"|what (?:meetings|appointments|plans) (?:do i have|have i got|i have)",
        r"|what (?:does my (?:day|schedule|calendar) look|my (?:day|schedule|calendar) looks) like",
        r"|how (?:does my day look|my day looks)|how(?:['’]s| is) my day looking",
        r"|(?:do i have|(?:if|whether) i have) (?:anything|(?:any )?(?:plans|meetings|appointments))(?: on my calendar| planned| scheduled)?",
        r"|hvilke (?:møter|avtaler|planer) (?:har jeg|jeg har)",
        r"|(?:har jeg|om jeg har) (?:noe|(?:noen )?(?:møter|avtaler|planer))(?: i kalenderen(?: min)?| planlagt| på (?:agendaen|planen))?",
        r"|hva (?:har jeg|jeg har|skal jeg|jeg skal)(?: planlagt| (?:i|på) (?:kalenderen|agendaen|planen)(?: min)?)?",
        r"|hva (?:som )?står (?:i|på) (?:kalenderen|agendaen|planen|programmet)(?: min)?",
        r"|hvordan (?:ser (?:(?:dagen|kalenderen|timeplanen)(?: min)?|min dag)|(?:dagen|kalenderen|timeplanen)(?: min)? ser) ut)",
        r" (?:for )?(today|tomorrow|i ?dag|i ?(?:morgen|morra|morgon))$"
    ).captures(question)?;
    Some(day(&m[1]))
}

pub(super) fn message_read(phrase: &str) -> bool {
    // A message in a chat is not an inbox request. Require a mailbox cue
    // as well as an explicit request to read message contents.
    re!(r"(?:^|[.,;] | (?:and|then|og|så|deretter) )(?:read(?: out)?|les(?:e)?(?: opp)?) ",
        r"(?:[\p{L}-]+ ){0,6}(?:messages?|melding(?:en|er|ene)?|mail(?:en)?|e[ -]?mails?|e[ -]?post(?:en|er|ene)?)\b").is_match(phrase)
        && re!(r"\b(?:inbox(?:en)?|innboks(?:en|a)?|mail(?:box|en)?|e[ -]?mails?|e[ -]?post(?:en|er|ene)?|postkass(?:a|en|e)|outlook|gmail)\b").is_match(phrase)
}

// A wake word can include a comma that would otherwise split a single
// calendar question into two steps. Leave compose and search text untouched.
fn without_wake(phrase: &str) -> &str {
    let rest = crate::natural::without_wake(phrase);
    if rest.len() == phrase.len() {
        phrase
    } else {
        super::polite(rest)
    }
}

pub(super) fn mentions(phrase: &str) -> bool {
    let phrase = without_wake(phrase);
    let Some(rest) = verb(phrase) else {
        return schedule(phrase).is_some() || message_read(phrase);
    };
    re!(r"@|\b(?:mail|mailbox|inbox(?:en)?|e[ -]?mails?|e[ -]?post(?:en)?|mailen|(?:e-?post[ -]?)?innboks(?:en|a)?|postkass(?:a|en|e)|gmail|outlook|",
        r"calendar|kalender(?:en)?|correspondence|agenda(?:en)?|timeplan(?:en)?|appointments|meetings|schedule|avtal(?:er|ene)|møt(?:er|ene))\b| (?:at|krøllalfa|alfakrøll) .+ (?:dot|punktum) ").is_match(rest)
        || schedule(phrase).is_some()
}

fn named(phrase: &str) -> Option<Plan> {
    let reference = re!(
        r"^(?:(?P<before>.+?) )?(?:(?P<app>gmail|outlook)(?:[ -](?:inbox(?:en)?|account|mail|innboks(?:en)?|konto(?:en)?))?",
        r"|inbox(?:en)?|mailbox|email|mail|innboks(?:en)?|postkass(?:e|en|a)|e-?post(?:en)?)(?: (?:for|til) (?P<after>.+))?$"
    );
    let (app, name) = if let Some(m) = reference.captures(phrase) {
        if m.name("before").is_some() && m.name("after").is_some() {
            return None;
        }
        (
            m.name("app").map(|s| provider(s.as_str())),
            m.name("before")
                .or_else(|| m.name("after"))
                .map_or("", |s| s.as_str()),
        )
    } else {
        (None, phrase)
    };
    let name = super::compose::spoken_name(name);
    if !reference.is_match(phrase) && !valid_address(&name) {
        return None;
    }
    if !name.is_empty() && !valid_address(&name) && (!re!(r"^[a-z0-9_+' -]+(?:\.[a-z0-9_+'-]+)*$").is_match(&name)
        || re!(r"\b(?:no|not|never|don't|and|then|instead|ikke|aldri|og|så|deretter|or|eller|for|in|på|til|calendar|kalender|outlook|gmail|google|today|tomorrow)\b").is_match(&name)) { return None; }
    Some(Plan {
        views: vec!["mail"],
        provider: app,
        named: (!name.is_empty()).then_some(name),
    })
}

// Direct calendar requests use the same approved account resolution as
// inboxes. After “for”, require a full address so a day isn't read as a name.
fn named_calendar(phrase: &str) -> Option<Plan> {
    let (phrase, view) = match re!(r" (?:for )?(today|tomorrow|i ?dag|i ?(?:morgen|morra|morgon))$")
        .captures(phrase)
    {
        Some(date) => (&phrase[..date.get(0)?.start()], day(&date[1])),
        None => (phrase, "calendar"),
    };
    let (name, source) = if let Some(m) = re!(
        r"^(?:(google|outlook|gmail|microsoft outlook)[ -])?(?:calendar|kalender(?:en)?) (?:for|til) (.+)$"
    ).captures(phrase) {
        let name = super::compose::spoken_name(&m[2]);
        if !valid_address(&name) {
            return None;
        }
        (name, m.get(1))
    } else {
        let m = re!(r"^(\S+) (?:(google|outlook|gmail|microsoft outlook)[ -])?(?:calendar|kalender(?:en)?)$").captures(phrase)?;
        let name = &m[1];
        if !valid_address(name) && (!re!(r"^[a-z0-9_+-]+(?:\.[a-z0-9_+-]+)*$").is_match(name)
            || re!(r"^(?:my|the|min|mine|not|ikke|never|aldri|other|andre|google|gmail|outlook|today|tomorrow|dagens|morgendagens|idag|imorgen|next|last|previous|neste|forrige|shared|delt)$").is_match(name)) {
            return None;
        }
        (name.to_owned(), m.get(2))
    };
    Some(Plan {
        views: vec![view],
        provider: source.map(|s| provider(s.as_str())),
        named: Some(name),
    })
}

pub(super) fn parse(phrase: &str) -> Option<Plan> {
    if phrase.encode_utf16().count() > 600 || phrase.chars().any(char::is_control) {
        return None;
    }
    let s = without_wake(phrase).to_lowercase();
    let mut plan = Plan::default();
    let parts: Vec<_> = re!(r"(?:[,.;]?\s+(?:and then|and after that|and|then|og så|og deretter|og etterpå|og|deretter|så|etterpå)\s+|[,.;]\s+)")
        .split(&s)
        .collect();
    for (i, part) in parts.iter().enumerate() {
        if let Some(view) = schedule(part) {
            plan.views.push(view);
            continue;
        }
        let rest = match verb(part) {
            Some(rest) => rest,
            None if i > 0 => part,
            _ => return None,
        };
        let rest = rest
            .strip_prefix("my ")
            .or_else(|| rest.strip_prefix("the "))
            .or_else(|| rest.strip_prefix("min "))
            .or_else(|| rest.strip_prefix("mine "))
            .unwrap_or(rest);
        let pattern = re!(
            r"^(?:(google|outlook|gmail|microsoft outlook)[ -])?",
            r"(?:(today['’]s|dagens|tomorrow['’]s|morgendagens) )?",
            r"(mail(?:box)?|e[ -]?mail(?:s)?|(?:e-?mail )?inbox(?:en)?|gmail|(?:microsoft )?outlook|e[ -]?post(?:en)?|mailen|(?:e-?post[ -]?)?innboks(?:en|a)?|postkass(?:a|en|e)|",
            r"calendar|kalender(?:en)?|agenda(?:en)?|timeplan(?:en)?|meetings|appointments|schedule|avtal(?:er|ene)|møt(?:er|ene))",
            r"(?: min| mi| mine)?(?: (?:in|on|i|på) (outlook|google|gmail|microsoft outlook))?",
            r"(?: (?:for )?(today|i ?dag|tomorrow|i ?(?:morgen|morra|morgon)))?$"
        );
        let Some(m) = pattern.captures(rest) else {
            if i != 0 || parts.len() > 2 {
                return None;
            }
            // Keep the exact account on a following calendar step. Resolution
            // must still find a single approved mailbox before either launch.
            plan = named_calendar(rest)
                .or_else(|| named(rest.strip_suffix(" min").unwrap_or(rest)))?;
            continue;
        };
        let noun = &m[3];
        let mut sources = [
            m.get(1),
            m.get(4),
            m.get(3)
                .filter(|_| matches!(noun, "outlook" | "microsoft outlook" | "gmail")),
        ]
        .into_iter()
        .flatten();
        if let Some(src) = sources.next() {
            let value = provider(src.as_str());
            if sources.next().is_some() || plan.provider.is_some_and(|prior| prior != value) {
                return None;
            }
            plan.provider = Some(value);
        }
        if m.get(2).is_some() && m.get(5).is_some() {
            return None;
        }
        let date = m.get(2).or_else(|| m.get(5)).map(|s| s.as_str());
        let calendar = matches!(
            noun,
            "calendar"
                | "kalender"
                | "kalenderen"
                | "agenda"
                | "agendaen"
                | "timeplan"
                | "timeplanen"
                | "meetings"
                | "appointments"
                | "schedule"
                | "avtaler"
                | "avtalene"
                | "møter"
                | "møtene"
        );
        let view = match (calendar, date) {
            (false, None) => "mail",
            (false, Some(_)) => return None,
            (true, None) => "calendar",
            (true, Some(date)) => day(date),
        };
        plan.views.push(view);
    }
    if plan.named.is_some()
        && !matches!(
            plan.views.as_slice(),
            [_] | ["mail", "calendar" | "today" | "tomorrow"] | ["calendar", "today" | "tomorrow"]
        )
    {
        return None;
    }
    // The dated view already opens the calendar. Only fold the two steps
    // after checking both clauses against the same account and provider.
    let views = plan.views.strip_prefix(&["mail"]).unwrap_or(&plan.views);
    if matches!(views, ["calendar", "today" | "tomorrow"]) {
        plan.views.remove(plan.views.len() - 2);
    }
    (!plan.views.is_empty()).then_some(plan)
}

pub fn key(provider: &str, address: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(provider.as_bytes());
    digest.update([0]);
    digest.update(address.to_ascii_lowercase());
    format!("{:X}", digest.finalize())
}

#[derive(Debug, PartialEq)]
pub(super) enum Target<'a> {
    Desktop,
    Google(Option<&'a str>),
    Outlook(Option<&'a str>),
}

fn personal(address: &str) -> bool {
    address.split_once('@').is_some_and(|(_, domain)| {
        matches!(
            domain.to_ascii_lowercase().as_str(),
            "outlook.com" | "hotmail.com" | "msn.com" | "live.com"
        )
    })
}

impl Target<'_> {
    pub(super) fn desktop(&self) -> bool {
        matches!(self, Self::Desktop)
    }

    // Resolve every destination before opening anything. Only a direct
    // inbox → calendar transition has browser evidence for the first step.
    pub(super) fn web_views(
        &self,
        views: &[&str],
        date: (u16, u16, u16),
    ) -> Option<(String, Option<String>)> {
        if self.desktop() {
            return None;
        }
        match views {
            [view @ ("mail" | "calendar" | "today" | "tomorrow")] => {
                Some((self.address(view, date), None))
            }
            ["mail", view @ ("calendar" | "today" | "tomorrow")] => {
                Some((self.address("mail", date), Some(self.address(view, date))))
            }
            _ => None,
        }
    }

    fn host(&self) -> &'static str {
        match self {
            Self::Outlook(Some(address)) if personal(address) => "outlook.live.com",
            _ => "outlook.office.com",
        }
    }
    pub(super) fn address(&self, view: &str, date: (u16, u16, u16)) -> String {
        if view == "mail" {
            return match self {
                Self::Google(None) => "https://mail.google.com/".into(),
                Self::Google(Some(address)) => {
                    format!("https://mail.google.com/mail/?authuser={}", encode(address))
                }
                Self::Outlook(Some(address)) if personal(address) => format!(
                    "https://outlook.live.com/mail/?login_hint={}",
                    encode(address)
                ),
                Self::Outlook(Some(address)) => format!(
                    "https://outlook.office.com/owa/?path=/mail&login_hint={}",
                    encode(address)
                ),
                _ => "https://outlook.office.com/mail/".into(),
            };
        }
        let (host, path, hint) = match self {
            Self::Google(a) => (
                "calendar.google.com",
                "r/day",
                a.map(|v| format!("?authuser={}", encode(v))),
            ),
            Self::Outlook(a) => (
                self.host(),
                "view/day",
                a.map(|v| format!("?login_hint={}", encode(v))),
            ),
            Self::Desktop => unreachable!(),
        };
        let dated = if matches!(view, "today" | "tomorrow") {
            let (y, m, d) = if view == "tomorrow" { next(date) } else { date };
            format!("{path}/{y}/{m}/{d}")
        } else {
            String::new()
        };
        format!(
            "https://{host}/calendar/{dated}{}",
            hint.unwrap_or_default()
        )
    }

    pub(super) fn sender(&self) -> Option<(Service, &str)> {
        match self {
            Self::Google(Some(address)) => Some((Service::Google, address)),
            Self::Outlook(Some(address)) => Some((
                if personal(address) {
                    Service::Live
                } else {
                    Service::Office
                },
                address,
            )),
            Self::Google(None) | Self::Outlook(None) | Self::Desktop => None,
        }
    }
}

fn next((y, m, d): (u16, u16, u16)) -> (u16, u16, u16) {
    let days = match m {
        2 if y.is_multiple_of(400) || (y.is_multiple_of(4) && !y.is_multiple_of(100)) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    if d < days {
        (y, m, d + 1)
    } else if m == 12 {
        (y + 1, 1, 1)
    } else {
        (y, m + 1, 1)
    }
}

fn named_match(address: &str, name: &str) -> bool {
    let address = address.to_ascii_lowercase();
    let Some((local, domain)) = address.split_once('@') else {
        return false;
    };
    let base = local.split('+').next().unwrap_or_default();
    name == address
        || name == local
        || name == base
        || name == base.replace(['-', '.', '_'], " ")
        || name == base.split(['-', '.', '_']).next().unwrap_or_default()
        || name == domain
        || name == domain.split('.').next().unwrap_or_default()
}

const CHOOSE: &str = "Choose a default mail account in Settings or name a saved inbox.";
pub(super) fn resolve<'a>(
    settings: &'a Value,
    anonymous: bool,
    plan: &Plan,
    desktop: bool,
) -> Result<Target<'a>, String> {
    if settings.get("MailDefault").is_some_and(|v| !v.is_string())
        || !anonymous && !settings["Mail"].is_null() && !settings["Mail"].is_array()
    {
        return Err(CHOOSE.into());
    }
    let mut default = settings["MailDefault"].as_str().unwrap_or("");
    if anonymous && default.len() == 64 {
        default = "";
    }
    let mut accounts = Vec::new();
    let mut seen = std::collections::HashSet::new();
    if !anonymous {
        for entry in settings["Mail"].as_array().into_iter().flatten() {
            let p = entry["Provider"].as_str().ok_or(CHOOSE)?;
            let address = entry["Address"].as_str().ok_or(CHOOSE)?;
            if !matches!(p, "Gmail" | "Outlook") || !valid_address(address) {
                return Err(CHOOSE.into());
            }
            if plan.provider.is_some_and(|selected| selected != p)
                || plan
                    .named
                    .as_ref()
                    .is_some_and(|name| !named_match(address, name))
            {
                continue;
            }
            if seen.insert((p, address.to_ascii_lowercase())) {
                accounts.push((p, address));
            }
        }
    }
    let saved = |(p, a)| {
        if p == "Gmail" {
            Target::Google(Some(a))
        } else {
            Target::Outlook(Some(a))
        }
    };
    if let Some(name) = &plan.named {
        if let [item @ (_, address)] = accounts.as_slice() {
            let local = address
                .split('@')
                .next()
                .unwrap_or_default()
                .to_ascii_lowercase();
            if address.eq_ignore_ascii_case(name)
                || name == &local
                || name == &local.replace(['-', '.', '_'], " ")
            {
                return Ok(saved(*item));
            }
        }
        return Err("Name one saved inbox using its full email address.".into());
    }
    if let Some(&item) = accounts
        .iter()
        .find(|(p, a)| default.len() == 64 && key(p, a) == default)
    {
        return Ok(saved(item));
    }
    match (plan.provider, default) {
        (None | Some("Gmail"), "Google") => return Ok(Target::Google(None)),
        (None | Some("Outlook"), "OutlookWeb") => return Ok(Target::Outlook(None)),
        (None | Some("Outlook"), "Outlook") => {
            return desktop.then_some(Target::Desktop).ok_or(CHOOSE.into());
        }
        (None, key) if !key.is_empty() => return Err(CHOOSE.into()),
        _ => {}
    }
    match accounts.as_slice() {
        [item] => Ok(saved(*item)),
        [] if plan.provider == Some("Gmail") => Ok(Target::Google(None)),
        [] if desktop => Ok(Target::Desktop),
        [] if plan.provider == Some("Outlook") => Ok(Target::Outlook(None)),
        _ => Err(CHOOSE.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn explicit_outlook_calendar_queries_keep_the_local_destination() {
        for phrase in ["Sjekk kalenderen i Outlook", "Check my calendar in Outlook"] {
            let plan = parse(phrase).unwrap();
            assert_eq!(plan.provider, Some("Outlook"));
            assert_eq!(plan.views, ["calendar"]);
            assert!(plan.named.is_none());
        }
    }

    #[test]
    fn browser_views_bind_the_same_account_and_date_before_launch() {
        let plan = parse("Open my email and check my calendar for today").unwrap();
        let date = (2026, 12, 31);
        assert_eq!(
            Target::Google(Some("me+test@example.org")).web_views(&plan.views, date),
            Some((
                "https://mail.google.com/mail/?authuser=me%2Btest%40example.org".into(),
                Some("https://calendar.google.com/calendar/r/day/2026/12/31?authuser=me%2Btest%40example.org".into())
            ))
        );
        let mixed = parse("Åpne Inboxen og sjekk kalenderen i morgen").unwrap();
        let tomorrow = parse("Åpne innboksen og sjekk kalenderen i morgen").unwrap();
        assert_eq!(mixed.views, tomorrow.views);
        assert!(mixed.named.is_none());
        let target = Target::Outlook(Some("test@live.com"));
        assert_eq!(
            target.web_views(&tomorrow.views, date),
            Some((
                "https://outlook.live.com/mail/?login_hint=test%40live.com".into(),
                Some("https://outlook.live.com/calendar/view/day/2027/1/1?login_hint=test%40live.com".into())
            ))
        );
        assert!(target.web_views(&["mail"], date).unwrap().1.is_none());
        assert!(Target::Desktop.web_views(&plan.views, date).is_none());
        for unsupported in [
            vec!["mail", "mail"],
            vec!["calendar", "mail"],
            vec!["mail", "today", "tomorrow"],
            vec!["mail", "compose"],
            vec![],
        ] {
            assert!(target.web_views(&unsupported, date).is_none());
        }
    }

    #[test]
    fn a_dated_calendar_opens_once_without_losing_the_provider_or_other_dates() {
        let date = (2026, 12, 31);
        let target = Target::Google(Some("work@example.org"));
        for (phrase, view, provider) in [
            (
                "Open my calendar and show me today’s meetings",
                "today",
                None,
            ),
            (
                "Åpne kalenderen og vis meg møtene mine i morgen",
                "tomorrow",
                None,
            ),
            (
                "Open Google Calendar and show me tomorrow’s meetings",
                "tomorrow",
                Some("Gmail"),
            ),
            (
                "Open my calendar and check my Google calendar today",
                "today",
                Some("Gmail"),
            ),
        ] {
            let plan = parse(phrase).unwrap_or_else(|| panic!("{phrase}"));
            assert_eq!(plan.views, [view], "{phrase}");
            assert_eq!(plan.provider, provider, "{phrase}");
            assert_eq!(
                target.web_views(&plan.views, date),
                Some((target.address(view, date), None))
            );
        }
        let days = parse("Check my meetings today and show my meetings tomorrow").unwrap();
        assert_eq!(days.views, ["today", "tomorrow"]);
        assert!(target.web_views(&days.views, date).is_none());
        let days = parse("What do I have today and what do I have tomorrow").unwrap();
        assert_eq!(days.views, ["today", "tomorrow"]);
        assert!(parse("Open Google Calendar and check my Outlook calendar today").is_none());
        assert!(parse("Open my work inbox and check my other calendar today").is_none());
    }

    #[test]
    fn inbox_and_dated_calendar_preserve_provider_without_an_extra_navigation() {
        for (text, provider) in [
            (
                "Open Gmail, open my calendar and show me tomorrow's meetings",
                "Gmail",
            ),
            (
                "Åpne Outlook, gå til kalenderen og vis meg avtalene mine i morgen",
                "Outlook",
            ),
        ] {
            let request = parse(text).unwrap_or_else(|| panic!("{text}"));
            assert_eq!(request.provider, Some(provider));
            assert_eq!(request.views, ["mail", "tomorrow"]);
            let target = resolve(&Value::Null, false, &request, false).unwrap();
            let (_, calendar) = target.web_views(&request.views, (2026, 12, 31)).unwrap();
            assert!(calendar.unwrap().ends_with("/day/2027/1/1"));
        }
        assert!(parse("Open Gmail, open Outlook calendar and show tomorrow's meetings").is_none());
    }

    #[test]
    fn plans_all_views_or_none_and_rejects_partial_private_tasks() {
        for (text, expected) in [
            (
                "Open my email and check my calendar for today",
                vec!["mail", "today"],
            ),
            (
                "Åpne e-posten min og sjekk kalenderen min for i dag",
                vec!["mail", "today"],
            ),
            ("Open my email. Go to calendar", vec!["mail", "calendar"]),
            ("Vis dagens kalender", vec!["today"]),
            ("Gå til kalenderen i morgen", vec!["tomorrow"]),
            ("Hva har jeg i morgen", vec!["tomorrow"]),
            ("What do I have tomorrow", vec!["tomorrow"]),
            ("What's on my calendar today", vec!["today"]),
            ("Check my meetings for tomorrow", vec!["tomorrow"]),
            (
                "Open Gmail and show tomorrow's calendar",
                vec!["mail", "tomorrow"],
            ),
        ] {
            assert!(mentions(text));
            assert_eq!(parse(text).unwrap().views, expected, "{text}");
        }
        for s in [
            "Open my calendar and invite a friend",
            "Check my mail tomorrow",
            "Open Google Calendar and check Outlook mail",
            "Open my inbox or calendar",
            "Open my email and then launch calculator",
            "Check calendar in two days",
            "Go to calendar in Teams",
            "Don't open my calendar",
            "Ikke åpne innboksen",
        ] {
            assert!(parse(s).is_none(), "{s}");
        }
    }

    #[test]
    fn spoken_agenda_clauses_keep_the_date_and_provider() {
        for (phrase, provider) in [
            (
                "Gå inn på innboksa mi og vis meg agendaen min i morra",
                None,
            ),
            (
                "Åpne opp mailen min og sjekk om jeg har noen møter i morgen",
                None,
            ),
            (
                "Åpne Microsoft Outlook og deretter vis meg møtene mine imorgen",
                Some("Outlook"),
            ),
            (
                "Open my Gmail inbox. What does my day look like tomorrow",
                Some("Gmail"),
            ),
            (
                "Open Outlook and check whether I have any appointments tomorrow",
                Some("Outlook"),
            ),
            (
                "Open my email inbox, then show me what’s on my schedule tomorrow",
                None,
            ),
            (
                "Open my email and tell me what appointments I have tomorrow",
                None,
            ),
            (
                "Open Gmail and tell me if I have meetings on my calendar tomorrow",
                Some("Gmail"),
            ),
            (
                "Åpne Outlook og finn ut om jeg har noen avtaler i kalenderen min i morgen",
                Some("Outlook"),
            ),
        ] {
            assert!(mentions(phrase), "{phrase}");
            let plan = parse(phrase).unwrap_or_else(|| panic!("{phrase}"));
            assert_eq!(plan.views, ["mail", "tomorrow"], "{phrase}");
            assert_eq!(plan.provider, provider, "{phrase}");
            assert!(plan.named.is_none());
        }
        for phrase in [
            "Vis meg hva som står på agendaen i dag",
            "Sjekk avtalene mine idag",
            "What appointments do I have today",
        ] {
            assert!(mentions(phrase), "{phrase}");
            assert_eq!(parse(phrase).unwrap().views, ["today"], "{phrase}");
        }
        for phrase in [
            "Open my email and check my colleague's agenda tomorrow",
            "Open my inbox and check today's calendar tomorrow",
            "Åpne innboksa mi og sjekk møtene til Johan i morra",
            "Sjekk om jeg har møter i morgen og send melding",
            "Open my inbox and check whether I have any meetings next week",
            "If I have a meeting tomorrow open Outlook",
            "Open my email and tell Alex what appointments I have tomorrow",
            "Open my email and tell me what appointments I have tomorrow and invite Alex",
            "Glide, ikke sjekk kalenderen i morgen",
            "Open Gmail and tell me if I have meetings on my colleague's calendar tomorrow",
            "Fortell meg hva jeg skal i morgen og send en e-post",
            "Tell me what's on today's agenda tomorrow",
            "If I have anything on my calendar tomorrow",
            "Om jeg har noen møter i kalenderen min i morgen",
            "Tell me what appointments I have on Friday",
            "What is tomorrow",
        ] {
            assert!(parse(phrase).is_none(), "{phrase}");
        }
    }

    #[test]
    fn schedule_questions_keep_the_explicit_day_in_both_languages() {
        for text in [
            "Do I have anything on my calendar tomorrow?",
            "What do I have planned for tomorrow?",
            "What have I got on tomorrow?",
            "How’s my day looking tomorrow?",
            "Tell me what’s on tomorrow’s agenda.",
            "Hey Glide: tell me what appointments I have tomorrow.",
            "Glide, hva skal jeg i morgen?",
            "Hei, Glide — kan du sjekke om jeg har møter i morgen?",
            "Hva skal jeg i morgen?",
            "Har jeg noen møter i kalenderen min i morgen?",
            "Fortell meg hvilke planer jeg har i morra.",
            "Hva står på programmet imorgen?",
        ] {
            assert!(!crate::messages::matches(text), "{text}");
            let normalized = crate::natural::normalize(text);
            assert!(!crate::messages::matches(&normalized), "{text}");
            assert!(super::super::matches(&normalized), "{text}");
            let plan = parse(super::super::polite(&normalized)).unwrap_or_else(|| panic!("{text}"));
            assert_eq!(plan.views, ["tomorrow"], "{text}");
            assert!(plan.provider.is_none() && plan.named.is_none(), "{text}");
        }
    }

    #[test]
    fn named_calendar_uses_the_requested_account_and_day_or_stops() {
        let mut profile = json!({"Mail": [
            {"Provider":"Gmail", "Address":"work@example.org"},
            {"Provider":"Outlook", "Address":"home@example.net"}
        ], "MailDefault":key("Outlook", "home@example.net")});
        for phrase in [
            "Open my work calendar for tomorrow",
            "Vis kalenderen for work@example.org i morgen",
            "Åpne Google-kalenderen til work krøllalfa example punktum org i morgen",
            "Check my work Gmail calendar tomorrow",
            "Open my work calendar and show me tomorrow’s meetings",
            "Open my work Google calendar and tell me what appointments I have tomorrow",
            "Åpne kalenderen for work@example.org og sjekk Google-kalenderen i morgen",
        ] {
            assert!(super::super::matches(phrase), "{phrase}");
            assert!(crate::plan::parse(phrase).is_none(), "{phrase}");
            let plan = parse(phrase).unwrap_or_else(|| panic!("{phrase}"));
            let target = resolve(&profile, false, &plan, true).unwrap();
            assert_eq!(target, Target::Google(Some("work@example.org")));
            assert_eq!(
                target.web_views(&plan.views, (2026, 12, 31)).unwrap(),
                ("https://calendar.google.com/calendar/r/day/2027/1/1?authuser=work%40example.org".into(), None)
            );
            assert!(resolve(&profile, true, &plan, true).is_err());
        }
        let today = parse("Åpne kalenderen for work@example.org og vis meg dagens møter").unwrap();
        assert_eq!(today.views, ["today"]);
        assert_eq!(
            resolve(&profile, false, &today, true).unwrap(),
            Target::Google(Some("work@example.org"))
        );
        let wrong = parse("Open Outlook calendar for work@example.org today").unwrap();
        assert!(resolve(&profile, false, &wrong, true).is_err());
        let wrong = parse("Open my work calendar and check my Outlook calendar tomorrow").unwrap();
        assert!(resolve(&profile, false, &wrong, true).is_err());
        profile["Mail"]
            .as_array_mut()
            .unwrap()
            .push(json!({"Provider":"Outlook", "Address":"work@example.net"}));
        let ambiguous = parse("Open my work calendar today").unwrap();
        assert!(resolve(&profile, false, &ambiguous, true).is_err());
        let ambiguous = parse("Open my work calendar and check tomorrow's agenda").unwrap();
        assert!(resolve(&profile, false, &ambiguous, true).is_err());
        let gmail = parse("Open my work Gmail calendar and check tomorrow's agenda").unwrap();
        assert_eq!(
            resolve(&profile, false, &gmail, true).unwrap(),
            Target::Google(Some("work@example.org"))
        );
        for phrase in [
            "Open calendar for Friday",
            "Open calendar for work@example.org tomorrow and send an email",
            "Open my work calendar tomorrow and show my other calendar",
            "Open my work calendar today tomorrow",
            "Check my Outlook Google calendar today",
            "Open my work calendar for today at noon",
            "Open my work calendar and check my home calendar tomorrow",
            "Open my work Google calendar and check my Outlook calendar tomorrow",
            "Open my work calendar and open mail",
            "Open my work calendar and show me my schedule",
            "Open my work calendar today and check tomorrow's agenda",
            "Open my work calendar and show me today's meetings and send them",
        ] {
            assert!(parse(phrase).is_none(), "{phrase}");
        }
    }

    #[test]
    fn named_inbox_and_calendar_share_one_verified_account() {
        let mut profile = json!({"Mail": [
            {"Provider":"Gmail", "Address":"work@example.org"},
            {"Provider":"Outlook", "Address":"other@example.org"}
        ]});
        for phrase in [
            "Open my work inbox and check tomorrow’s agenda",
            "Åpne innboksen for work krøllalfa example punktum org og vis kalenderen i morgen",
        ] {
            let plan = parse(phrase).unwrap();
            assert_eq!(plan.views, ["mail", "tomorrow"]);
            assert_eq!(
                resolve(&profile, false, &plan, true).unwrap(),
                Target::Google(Some("work@example.org"))
            );
            assert!(resolve(&profile, true, &plan, true).is_err());
        }
        let plan = parse("Open my work inbox and show my schedule tomorrow").unwrap();
        profile["Mail"]
            .as_array_mut()
            .unwrap()
            .push(json!({"Provider":"Outlook", "Address":"work@example.net"}));
        assert!(resolve(&profile, false, &plan, true).is_err());
        for phrase in [
            "Open my work inbox and read the last message",
            "Open my work inbox and open the other inbox",
            "Open my work Gmail inbox and check my Outlook calendar",
            "Open my work inbox and check tomorrow's agenda and send the details",
        ] {
            assert!(parse(phrase).is_none(), "{phrase}");
        }
    }

    #[test]
    fn accounts_must_be_approved_unambiguous_and_enabled() {
        let mut p = json!({"Mail":[{"Provider":"Gmail","Address":"work@example.com"},
                              {"Provider":"Outlook","Address":"alex.smith@hotmail.com"}]});
        let plan = parse("open email").unwrap();
        assert!(resolve(&p, false, &plan, true).is_err());
        p["MailDefault"] = key("Gmail", "WORK@EXAMPLE.COM").into();
        assert_eq!(
            resolve(&p, false, &plan, true).unwrap(),
            Target::Google(Some("work@example.com"))
        );
        assert_eq!(resolve(&p, true, &plan, true).unwrap(), Target::Desktop);
        for phrase in [
            "open my work inbox",
            "åpne work krøllalfa example punktum com",
            "åpne innboksen for work",
        ] {
            let named = parse(phrase).unwrap();
            assert!(resolve(&p, true, &named, true).is_err());
            assert_eq!(
                resolve(&p, false, &named, true).unwrap(),
                Target::Google(Some("work@example.com"))
            );
        }
        for s in [
            "open my unknown inbox",
            "open alex inbox",
            "open my inbox for hotmail",
        ] {
            assert!(resolve(&p, false, &parse(s).unwrap(), true).is_err());
        }
        let named = parse("show alex smith inbox").unwrap();
        let target = resolve(&p, false, &named, true).unwrap();
        assert_eq!(
            target.address("mail", (2024, 1, 1)),
            "https://outlook.live.com/mail/?login_hint=alex.smith%40hotmail.com"
        );
        assert_eq!(
            target.address("tomorrow", (2024, 12, 31)),
            "https://outlook.live.com/calendar/view/day/2025/1/1?login_hint=alex.smith%40hotmail.com"
        );
        assert_eq!(next((2024, 2, 28)), (2024, 2, 29));
        assert_eq!(next((2025, 2, 28)), (2025, 3, 1));
    }

    #[test]
    fn only_saved_web_accounts_can_open_empty_composers() {
        let compose = |account: Target<'_>| {
            account
                .sender()
                .map(|(service, address)| service.compose(address))
        };
        for target in [Target::Desktop, Target::Google(None), Target::Outlook(None)] {
            assert_eq!(compose(target), None);
        }
        for (a, b) in [
            ("work@example.org", "other@example.org"),
            ("me@live.com", "other@live.com"),
        ] {
            let first = compose(Target::Outlook(Some(a))).unwrap();
            let second = compose(Target::Outlook(Some(b))).unwrap();
            assert_ne!(first, second);
            assert!(first.ends_with(&format!("?login_hint={}", encode(a))));
            assert!(!first.contains("/mail/0/"));
        }
        assert_eq!(
            compose(Target::Google(Some("work+demo@example.org"))).unwrap(),
            "https://mail.google.com/mail/?view=cm&fs=1&authuser=work%2Bdemo%40example.org"
        );
    }
}
