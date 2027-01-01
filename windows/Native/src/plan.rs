//! Compile only complete, unambiguous user requests. No observations, provider
//! answers or note bodies may be interpreted as another user command here.
//! The caller must bind *every* app, account and capability before dispatch.

use regex::Regex;
use std::sync::LazyLock;

#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    Launch(String),
    Purpose(String),
    Website(String),
    Browser(String),
    Note(String),
    Mail,
    Calendar { today: bool },
    Answer(String),
    Focus(String),
    Click(String),
    Point(String),
}

impl Step {
    pub fn mail_view(&self) -> Option<&'static str> {
        match self {
            Self::Mail => Some("mail"),
            Self::Calendar { today: true } => Some("today"),
            Self::Calendar { today: false } => Some("calendar"),
            _ => None,
        }
    }
}

macro_rules! re {
    ($($pattern:literal),+ $(,)?) => {{
        static RE: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(concat!("(?i)", $($pattern),+)).expect("fixed command pattern"));
        &*RE
    }};
}

pub(crate) mod arithmetic;
#[cfg(test)]
mod tests;

fn without_prefix<'a>(text: &'a str, pattern: &Regex) -> &'a str {
    pattern.find(text).map_or(text, |m| &text[m.end()..])
}

fn without_suffix<'a>(text: &'a str, pattern: &Regex) -> &'a str {
    pattern.find(text).map_or(text, |m| &text[..m.start()])
}

fn lead(text: &str) -> &str {
    let text = without_prefix(
        text,
        re!(
            r"^(?:(?:(?:hey |hei )?glide|okay|ok|alright|so|well|now|just|um+|uh+|nå|greit|please|vennligst|go ahead and)[,.!]* +)+"
        ),
    );
    without_prefix(
        text,
        re!(
            r"^(?:(?:can|could|would|will) you |(?:kan|kunne|vil) du |vær så snill (?:å )?|i (?:want|need|wish|would like) (?:you )?to |i['’]d like (?:you )?to |jeg vil |jeg ønsker å |jeg må )?(?:(?:please|vennligst),? )?"
        ),
    )
}

// Only discard an explicit spoken reason. Do not rescue a following
// command from a negated request or a sentence about sending a message.
fn reason(text: &str) -> &str {
    let Some((first, rest)) = text.split_once(',') else {
        return text;
    };
    if re!(r"^(?:i (?:want|need|would like) to read (?:the )?(?:news|newspaper)|i['’]m done here|i think i need some music|jeg vil lese (?:nyheter|avisen))$").is_match(first) {
        without_prefix(rest.trim_start(), re!(r"^(?:so|så|then) +"))
    } else {
        text
    }
}

fn shortcut(phrase: &str) -> Option<&'static str> {
    Some(match phrase {
        "scroll up"
        | "scroll the page up"
        | "scroll up a bit"
        | "scroll up a little"
        | "scroll up a little bit"
        | "rull opp"
        | "rull litt opp"
        | "skroll opp"
        | "bla opp" => "scroll_up",
        "scroll down"
        | "scroll the page down"
        | "scroll down a bit"
        | "scroll down a little"
        | "scroll down a little bit"
        | "rull ned"
        | "rull litt ned"
        | "skroll ned"
        | "bla ned" => "scroll_down",
        "next tab"
        | "switch tabs"
        | "next browser tab"
        | "switch to the next tab"
        | "switch to next tab"
        | "go to the next tab"
        | "take me to the next tab"
        | "neste fane"
        | "neste fanne"
        | "gå til neste fane"
        | "gå til neste fanen"
        | "bytt til neste fane"
        | "gå til den neste fanen" => "next_tab",
        "previous tab"
        | "previous browser tab"
        | "switch to the previous tab"
        | "switch to previous tab"
        | "go to the previous tab"
        | "take me to the previous tab"
        | "forrige fane"
        | "forrige fanne"
        | "gå til forrige fane"
        | "gå til forrige fanen"
        | "bytt til forrige fane"
        | "gå til den forrige fanen" => "previous_tab",
        "zoom in"
        | "zoom in a bit"
        | "zoom in a little"
        | "zoom in a little bit"
        | "zoom inn"
        | "zoom litt inn"
        | "gjør siden større"
        | "make the text bigger"
        | "make the page bigger"
        | "increase the browser zoom" => "zoom_in",
        "zoom out"
        | "zoom out a bit"
        | "zoom out a little"
        | "zoom out a little bit"
        | "zoom ut"
        | "zoom litt ut"
        | "gjør siden mindre"
        | "make the text smaller"
        | "make the page smaller"
        | "decrease the browser zoom" => "zoom_out",
        "back"
        | "go back"
        | "go back one page"
        | "take me back"
        | "go back to the previous page"
        | "go to the previous page"
        | "gå tilbake"
        | "tilbake"
        | "gå tilbake én side"
        | "gå tilbake en side" => "back",
        "forward"
        | "go forward"
        | "go forward one page"
        | "gå frem"
        | "gå fram"
        | "gå frem en side"
        | "gå fram en side" => "forward",
        "new tab"
        | "open new tab"
        | "open a new tab"
        | "new browser tab"
        | "open a new browser tab"
        | "open another tab"
        | "create a new tab"
        | "ny fane"
        | "åpne ny fane"
        | "åpne en ny fane"
        | "lag en ny fane" => "new_tab",
        "find"
        | "find on page"
        | "find on this page"
        | "search this page"
        | "open find"
        | "open the find bar"
        | "søk på siden"
        | "søk på denne siden" => "find",
        "reload"
        | "refresh"
        | "reload page"
        | "reload the page"
        | "reload this page"
        | "refresh the page"
        | "refresh page"
        | "refresh this tab"
        | "oppdater siden"
        | "oppdater nettsiden"
        | "last siden på nytt" => "reload",
        _ => return None,
    })
}

// These common requests can be resolved before compiling any regular expressions.
// Consume complete clauses only. No account, person, date or content may be dropped.
fn polite_request(phrase: &str) -> &str {
    let phrase = [
        "could you ",
        "can you ",
        "would you ",
        "kan du bare ",
        "kan du være så snill å ",
        "kan du ",
        "kunne du ",
        "vil du ",
    ]
    .iter()
    .find_map(|p| phrase.strip_prefix(p))
    .unwrap_or(phrase);
    phrase
        .strip_prefix("please ")
        .or_else(|| phrase.strip_prefix("vennligst "))
        .unwrap_or(phrase)
}

fn quick_view(phrase: &str, continuation: bool) -> Option<Step> {
    let phrase = polite_request(phrase);
    let question = [
        "tell me ",
        "show me ",
        "check ",
        "see ",
        "fortell meg ",
        "vis meg ",
        "vise meg ",
        "sjekk ",
        "se ",
    ]
    .iter()
    .find_map(|p| phrase.strip_prefix(p))
    .unwrap_or(phrase);
    fn today(text: &str) -> Option<&str> {
        [" for today", " today", " for i dag", " i dag", " idag"]
            .iter()
            .find_map(|s| text.strip_suffix(s))
    }
    let dated = today(question);
    let question = dated.unwrap_or(question);
    if matches!(
        question,
        "what does my day look like"
            | "what my day looks like"
            | "how my day looks"
            | "how does my day look"
            | "how's my day looking"
            | "how’s my day looking"
            | "how is my day looking"
            | "hvordan ser dagen min ut"
            | "hvordan ser dagen ut"
            | "hvordan dagen min ser ut"
            | "hvordan dagen ser ut"
            | "hvordan ser min dag ut"
    ) || dated.is_some()
        && matches!(
            question,
            "what have i got on"
                | "what do i have on"
                | "what's planned"
                | "what's scheduled"
                | "what do i have scheduled"
                | "what's on my schedule"
                | "what’s on my schedule"
                | "what's on my calendar"
                | "what’s on my calendar"
                | "what's on my agenda"
                | "what’s on my agenda"
                | "what meetings do i have"
                | "what appointments do i have"
                | "what do i have"
                | "what's my schedule"
                | "what’s my schedule"
                | "what's my agenda"
                | "what’s my agenda"
                | "hva har jeg på planen"
                | "hva har jeg på agendaen"
                | "hva står på programmet"
                | "hva står på planen"
                | "hva står på agendaen"
                | "hva har jeg i kalenderen"
                | "hvordan ser kalenderen min ut"
                | "hvordan ser timeplanen min ut"
                | "har jeg noe på agendaen"
                | "har jeg noe på planen"
                | "hvilke møter har jeg"
        )
    {
        return Some(Step::Calendar { today: true });
    }
    let noun = [
        "open up ",
        "open ",
        "check ",
        "go to ",
        "show me ",
        "show ",
        "pull up ",
        "bring up ",
        "take me to ",
        "let me check ",
        "take a look at ",
        "switch to ",
        "look at ",
        "åpne opp ",
        "åpne ",
        "opne ",
        "sjekk ",
        "sjekke ",
        "gå til ",
        "gå inn på ",
        "se på ",
        "vis meg ",
        "vise meg ",
        "vis ",
        "hent opp ",
        "få opp ",
        "bytt til ",
    ]
    .iter()
    .find_map(|p| phrase.strip_prefix(p))
    .or(continuation.then_some(phrase))?;
    let noun = ["my ", "the ", "min ", "mine "]
        .iter()
        .find_map(|p| noun.strip_prefix(p))
        .unwrap_or(noun);
    if matches!(
        noun,
        "email"
            | "e-mail"
            | "e mail"
            | "emails"
            | "mail"
            | "inbox"
            | "inboxen"
            | "inboxen min"
            | "mailbox"
            | "email inbox"
            | "e-post"
            | "epost"
            | "e post"
            | "e posten"
            | "e posten min"
            | "e-posten"
            | "eposten"
            | "e-posten min"
            | "eposten min"
            | "mailen"
            | "mailen min"
            | "innboksen"
            | "innboksen min"
            | "innboksa"
            | "innboksa mi"
            | "postkassa mi"
    ) {
        return Some(Step::Mail);
    }
    let day = today(noun).or_else(|| {
        ["today’s ", "today's ", "dagens "]
            .iter()
            .find_map(|p| noun.strip_prefix(p))
    });
    match day.unwrap_or(noun) {
        "calendar" | "schedule" | "agenda" | "kalender" | "kalenderen" | "kalenderen min"
        | "timeplanen" | "timeplanen min" => Some(Step::Calendar {
            today: day.is_some(),
        }),
        "meetings" | "appointments" | "møter" | "avtaler" | "møtene mine" | "avtalene mine"
            if day.is_some() =>
        {
            Some(Step::Calendar { today: true })
        }
        _ => None,
    }
}

/// Same whole-phrase input as `quick`. Only account-neutral mail/calendar plans.
pub(crate) fn quick_views(text: &str) -> Option<Vec<Step>> {
    if text.len() > 256 {
        return None;
    }
    if let Some(step) = quick_view(text, false) {
        return Some(vec![step]);
    }
    for join in [
        " and then ",
        " og så ",
        " and ",
        " og ",
        " then ",
        " deretter ",
        " så ",
        ", ",
        ". ",
        "; ",
    ] {
        if let Some((first, last)) = text.split_once(join)
            && let Some(calendar @ Step::Calendar { .. }) = quick_view(last, true)
        {
            let first = first.trim_end_matches([',', '.', ';']);
            let initial = quick_view(first, false);
            if initial == Some(Step::Calendar { today: false })
                && calendar == (Step::Calendar { today: true })
            {
                // The dated destination already satisfies the first clause.
                return Some(vec![calendar]);
            }
            // Norwegian ASR can drop the "e" in e-posten. Only a complete
            // calendar clause disambiguates this from the postal service.
            if initial == Some(Step::Mail)
                || matches!(
                    first,
                    "åpne posten" | "åpne posten min" | "sjekk posten min" | "gå til posten min"
                )
            {
                return Some(vec![Step::Mail, calendar]);
            }
        }
    }
    None
}

fn view(phrase: &str, continuation: bool) -> Option<Step> {
    if let Some(step) = quick_view(phrase, continuation) {
        return Some(step);
    }
    let noun = without_prefix(
        phrase,
        re!(
            r"^(?:open(?: up)?|launch|start|switch to|go to|take me to|bring me to|get me to|pull up|bring up|show(?: me)?|display|check|look at|let me see|see|find|",
            r"åpne(?: opp)?|opne|bytt til|gå (?:til|inn på)|ta meg til|hent opp|vis(?:e)?(?: meg)?|sjekk(?:e)?|(?:la meg )?se(?: på)?|finn) +"
        ),
    );
    if noun.len() != phrase.len() || continuation {
        let noun = without_prefix(noun, re!(r"^(?:my|the|min|mine) +"));
        if re!(r"^(?:mail(?:box)?|e[ -]?mail(?:s)?|(?:e[ -]?mail |mail )?inbox(?:en)?|e[ -]?post(?:en)?|mailen|(?:e-?post[ -]?)?innboks(?:en|a)?|postkass(?:a|en|e))(?: min| mi)?$").is_match(noun) {
            return Some(Step::Mail);
        }
        if let Some(m) = re!(r"^(?:(today['’]s|dagens) )?(calendar|kalender(?:en)?|schedule|agenda|meetings|appointments|møter|avtaler)(?: min| mine)?(?: (?:for )?(today|i dag|idag))?$").captures(noun) {
            let dated = m.get(1).is_some() || m.get(3).is_some();
            if dated || matches!(&m[2], "calendar" | "kalender" | "kalenderen" | "schedule" | "agenda") {
                return Some(Step::Calendar { today: dated });
            }
        }
    }
    // Match the whole question, including embedded speech after an earlier
    // step. Never infer a date, a different account, or a meeting action.
    let question = without_prefix(
        phrase,
        re!(
            r"^(?:show me|tell me|check|see|find out|vis(?:e)? meg|sjekk(?:e)?|se|finn ut|fortell meg) +"
        ),
    );
    if question == phrase && re!(r"^(?:if|whether|om) ").is_match(question) {
        return None;
    }
    if re!(
        r"^(?:what (?:do i have|have i got|i have|am i doing)|what(?:['’]s| is) (?:planned|scheduled)|",
        r"what (?:meetings|appointments|plans) (?:do i have|have i got|i have)|",
        r"(?:do i have|(?:if|whether) i have) (?:anything|(?:any )?(?:plans|meetings|appointments))(?: on my calendar)?|",
        r"hva (?:har jeg|jeg har|skal jeg|jeg skal)|hvilke (?:møter|avtaler|planer) (?:har jeg|jeg har)|",
        r"(?:har jeg|om jeg har) (?:noe|(?:noen )?(?:møter|avtaler|planer))(?: i kalenderen(?: min)?)?)",
        r"(?: (?:planned|scheduled|planlagt|på (?:planen|agendaen)))? (?:for )?(?:today|i dag|idag)$"
    ).is_match(question) {
        return Some(Step::Calendar { today: true });
    }
    let m = re!(
        r"^(?:what['’]s|what is|what do i have|what have i got|what i have|what does|hva har jeg|hva jeg har|hva (?:som )?står)",
        r" (?:on |in |i |på )?(?:my |the |min )?(?:(today['’]s|dagens) )?(?:calendar|schedule|agenda|day|kalender(?:en)?|planen|agendaen)",
        r"(?: min)?(?: look like)?(?: (?:for )?(today|i dag|idag))?$"
    ).captures(question)?;
    Some(Step::Calendar {
        today: m.get(1).is_some() || m.get(2).is_some(),
    })
}

// Use the same interpretation of dictated dots when checking an app label
// and a URL. An explicit launch must never become a web visit by spelling it.
fn spoken_dots(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.contains(' ') {
        return text.into();
    }
    re!(r" (?:dot|punktum) ").replace_all(text, ".")
}

fn dotted_label(label: &str) -> bool {
    re!(r"^[a-z0-9][a-z0-9-]*(?:\.[a-z0-9][a-z0-9-]*)+$").is_match(label)
}

// Match the helper's accepted ASCII URL grammar. Preserve path/query case and
// require a real host, even when speech omitted the scheme or said "dot".
fn website(address: &str) -> Option<String> {
    let address = without_suffix(
        address,
        re!(r" (?:in (?:(?:my|the) )?(?:default )?browser|i (?:standard)?nettleseren(?: min)?)$"),
    );
    let spoken = spoken_dots(address);
    let (scheme, rest) = spoken
        .split_once("://")
        .unwrap_or(("https", spoken.as_ref()));
    let (prefix, port) = match scheme.to_ascii_lowercase().as_str() {
        "https" => ("https://", ":443"),
        "http" => ("http://", ":80"),
        _ => return None,
    };
    let (authority, path) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
    let host = authority
        .strip_suffix(port)
        .unwrap_or(authority)
        .to_ascii_lowercase();
    if host.len() > 253
        || host.ends_with(".localhost")
        || !re!(r"^(?-i:(?:[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,63})$").is_match(&host)
        || !path.bytes().all(|b| b.is_ascii_graphic())
        || path.contains(['\\', '"', '<', '>', '@'])
        || !path.split('%').skip(1).all(|s| {
            s.get(..2)
                .and_then(|pair| u8::from_str_radix(pair, 16).ok())
                .is_some_and(|c| !c.is_ascii_control() && !matches!(c, b'\\' | b'"'))
        })
    {
        return None;
    }
    let slash = if path.starts_with('/') { "" } else { "/" };
    let url = format!("{prefix}{host}{slash}{path}");
    (url.len() <= 2048).then_some(url)
}

// The user must name the search site. A generic search needs the active
// browser's context and belongs with the context-aware handler.
fn search(text: &str) -> Option<Step> {
    use std::fmt::Write;
    let m = re!(
        r"^(?:search|søk)(?: on| på)? (google|bing|youtube|duckduckgo|wikipedia) ",
        r"(?:for|etter) (.{1,200})$"
    )
    .captures(text)?;
    let mut address = match m[1].to_ascii_lowercase().as_str() {
        "google" => "https://www.google.com/search?q=",
        "bing" => "https://www.bing.com/search?q=",
        "youtube" => "https://www.youtube.com/results?search_query=",
        "duckduckgo" => "https://duckduckgo.com/?q=",
        "wikipedia" => "https://en.wikipedia.org/w/index.php?search=",
        _ => return None,
    }
    .to_owned();
    let query = m[2].trim();
    if query.is_empty() || re!(
        r"@|\S{48,}|[<>\\]|(?:sk-|bearer )\S+|[0-9][0-9 -]{6,}[0-9]|",
        r"\b(?:it|this|that|my|our|min|mitt|mine|dette|den|det|then|etterpå|deretter|",
        r"paste|clipboard|private|passwords?|passord(?:et)?|passcode|token|secret|credential|",
        r"key|nøkkel|hemmelig|credit card|mail|e-?mail|e-?post|messages?|melding|chat|send|skjerm|screen)\b",
    ).is_match(query) {
        return None;
    }
    for byte in query.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
            address.push(char::from(byte));
        } else {
            write!(address, "%{byte:02X}").ok()?;
        }
    }
    Some(Step::Website(address))
}

// A requested tab count is part of the plan, never a hint. Require each
// item to be a complete site and do not take extra commands as addresses.
fn tabs(text: &str) -> Option<Vec<Step>> {
    let m = re!(
        r"^(?:open|åpne)(?: up)? (?:(two|three|four|five|six|to|tre|fire|fem|seks|[1-9][0-9]?) )?",
        r"(?:new |nye )?(?:tabs|faner) (?:with|for|med) (.+)$",
    )
    .captures(text)?;
    let count = m.get(1).map(|v| match v.as_str().to_lowercase().as_str() {
        "two" | "to" => 2,
        "three" | "tre" => 3,
        "four" | "fire" => 4,
        "five" | "fem" => 5,
        "six" | "seks" => 6,
        digits => digits.parse::<usize>().unwrap_or(0),
    });
    let steps = re!(r", *(?:(?:and|og) +)?| +(?:and|og) +")
        .split(&m[2])
        .map(|item| website(item).map(Step::Website))
        .collect::<Option<Vec<_>>>()?;
    (steps.len() >= 2 && count.is_none_or(|n| steps.len() == n)).then_some(steps)
}

// Keep the review policy at least as strict as Commands.AsksFirst. An
// unrecognized/privileged control stays on the reviewed navigation route.
pub fn review(label: &str) -> bool {
    re!(
        r"\b(?:send|sende|sent|reply|svar|post|publish|publiser|share|del|submit|delete|remove|erase|discard|clear|empty|reset|format|",
        r"archive|arkiver|forward|videresend|move|flytt|mark as|merk som|junk|spam|søppelpost|decline|tentative|avslå|foreløpig|",
        r"slett|fjern|forkast|tøm|tilbakestill|pay|buy|purchase|order|checkout|check out|book|donate|subscribe|unsubscribe|transfer|",
        r"betal|kjøp|bestill|overfør|install|uninstall|update|upgrade|installer|avinstaller|oppdater|sign out|log out|sign in|log in|",
        r"logg ut|logg inn|yes|no|ok|okay|confirm|accept|agree|allow|approve|continue|proceed|apply|save|overwrite|replace|run|execute|",
        r"ja|nei|bekreft|godta|tillat|godkjenn|fortsett|bruk|lagre|erstatt|kjør|close|exit|quit|end|leave|hang up|lukk|avslutt|forlat|legg på|",
        r"block|report|unfriend|unfollow|merge|deploy|shut down|restart|sleep|slå av|start på nytt|cancel|avbryt|dismiss|join|logg av|",
        r"refund|withdraw|withdrawal|bid|unblock|deactivate|revoke|disconnect|charge|",
        r"refunder|refusjon|uttak|ta ut|bud|opphev blokkering|fjern blokkering|deaktiver|trekk tilbake|koble fra|belast|",
        r"avvis|resend|invite|last ned|download|unlock|sign|connect|authorize|godkjenne|stop|stopp|login|logout|reject|deny|abonner)\b",
    ).is_match(label)
}

// Only familiar navigation labels can take the direct press path. A novel
// label might commit a transaction even when it has no known action verb.
// Other single presses go through the normal, single-use reviewed preview.
pub(crate) fn direct_press(label: &str) -> bool {
    re!(
        r"^(?:(?:project |product |customer |file |document )?search|find|help|settings|preferences|options|",
        r"home|menu|downloads|history|bookmarks|favorites|details|overview|about|support|more options|",
        r"sidebar|filter|filters|sort|view|tools|files|folders|projects|documents|notifications|news|sport|sports|",
        r"(?:prosjekt|produkt|kunde|fil|dokument)?søk|finn|hjelp|innstillinger|alternativer|hjem|meny|nedlastinger|",
        r"logg|historikk|bokmerker|favoritter|detaljer|oversikt|om|brukerstøtte|flere alternativer|",
        r"sidepanel|filtre|sorter|visning|verktøy|filer|mapper|prosjekter|dokumenter|varsler|nyheter)$"
    ).is_match(label)
}

fn control(text: &str) -> Option<Step> {
    let m = re!(r"^(?:(click(?: on)?|press(?: on)?|tap(?: on)?|hit|push|klikk(?: på)?|trykk(?: på)?)|point to|show me|where is|where['’]s|pek på|vis meg|hvor er) (?:the )?(.+?)(?:[ -](?:button|link|menu item|menu|option|icon|knapp(?:en)?|lenk[ea]n?|meny(?:en)?))?$").captures(text)?;
    let label = m[2].trim();
    if label.is_empty() || label.chars().count() > 100 || label.split_whitespace().count() > 5 ||
        re!(r"^(?:it|that|this|den|det|denne|dette|my .+|the news|news|nyhetene)$|\b(?:instead|then|in|on|i|på|screen|skjermen|tab|fane|password|passord|passcode|secret|token|key|card|clipboard|calendar|kalender(?:en)?|mail|email|inbox(?:en)?|today|tomorrow|morgen)\b").is_match(label)
        || !re!(r"^[\p{L}\p{N}][\p{L}\p{N} _+-]*$").is_match(label) {
        return None;
    }
    // "Show me my latest messages" asks for content. Keep explicit requests
    // to point to a control, including a button named Messages.
    if re!(r"^(?:show me|vis meg) ").is_match(text)
        && !re!(r"(?:button|link|menu item|menu|option|icon|knapp(?:en)?|lenk[ea]n?|meny(?:en)?)$")
            .is_match(text)
        && re!(
            r"\b(?:unread|latest|last|messages?|subjects?|emails?|e-post(?:er|ene)?|",
            r"ulest[ea]?|nyeste|siste|melding(?:en|er|ene)?|emne(?:t)?)\b"
        )
        .is_match(label)
    {
        return None;
    }
    if m.get(1).is_some() {
        direct_press(label).then(|| Step::Click(label.to_owned()))
    } else {
        Some(Step::Point(label.to_owned()))
    }
}

fn builtin(name: &str) -> Option<&'static str> {
    match name {
        "notepad" | "notisblokk" | "notisblokken" => Some("notepad"),
        "calculator" | "kalkulator" | "kalkulatoren" | "calc" => Some("calculator"),
        "file explorer" | "filutforsker" | "filutforskeren" | "explorer" | "files" | "filer" => {
            Some("file explorer")
        }
        _ => None,
    }
}

fn without_app_suffix(name: &str) -> &str {
    // Keep literal names like Lappen intact. Only a separate word or a
    // hyphen marks the suffix as a description of the requested app.
    without_suffix(
        name,
        re!(r"(?: (?:app|application|window|program)|[ -](?:appen|vinduet|programmet))$"),
    )
    .trim_end()
}

fn app_label<'a>(name: &'a str, installed: &mut impl FnMut(&str) -> bool) -> &'a str {
    let name = without_prefix(name, re!(r"^(?:my|the|min|mitt|den|det) +"));
    let stripped = without_app_suffix(name);
    if stripped != name {
        return stripped;
    }
    // A compound like Teamsappen is useful when the base is known, but a
    // literal Start entry (including a blocked one) always takes precedence.
    let stem = without_suffix(name, re!(r"(?:appen|vinduet|programmet)$"));
    if stem != name && crate::catalog::Catalog::known_subject(stem) && !installed(name) {
        return stem;
    }
    name
}

fn app(name: &str) -> Option<String> {
    if name.eq_ignore_ascii_case("zoom") || name.eq_ignore_ascii_case("zoom workplace") {
        return Some(name.to_owned());
    }
    if !re!(r"^[\p{L}\p{N}][\p{L}\p{N} _+-]{0,59}$").is_match(name)
        || re!(
            r"\b(?:and|then|sjekk|or|og|deretter|så|eller|instead|not|no|if|unless|never|without|ikke|unntatt|hvis|aldri|",
            r"stop|stopp|avbryt|cancel|again|twice|delete|slett|send|skriv|write|type|compose|draft|message|melding|pay|buy|",
            r"kjøp|betal|passord|password|token|secret|search|søk|menu|tab|pane|list|panel|button|page|fane|fanen|meny|knapp|",
            r"today|tomorrow|morgen|idag|i dag|dagens|address|account|konto|inbox(?:en)?|mail|mailen|mailbox|e-?mails?|e-?post(?:en)?|(?:e-?post)?innboks(?:en|a)?|postkass(?:a|en|e)|",
            r"calendar|kalender(?:en)?|schedule|agenda|meetings|appointments|møter|avtaler|but|men|for|from|to|in|with|med|til|på|via)\b",
        ).is_match(name)
        || re!(
            r"^(?:open|go|åpne|gå|find|show|vis|finn|read|les|start|launch|switch|bytt|check|wait|trykk|klikk|click|press|",
            r"scroll|rull|zoom|close|play|make|create|add|lag|choose|point|pek|look|run|tell|ask|spør|describe|new|next|previous|",
            r"ny|neste|forrige|calculate|regn|lukk|velg|it|that|this|den|det|denne|dette|something|nothing|unknown|",
            r"why|what|which|where|who|when|how|is|do|does|did|are|can|could|would|explain|hvorfor|hva|hvilken|hvor|hvem|",
            r"når|hvordan|er|kan|vil|forklar)\b",
        ).is_match(name) {
        return None;
    }
    if name.eq_ignore_ascii_case("matter most") {
        return Some("Mattermost".into());
    }
    Some(builtin(&name.to_lowercase()).unwrap_or(name).to_owned())
}

fn focus(text: &str, installed: &mut impl FnMut(&str) -> bool) -> Option<Step> {
    let captures = re!(r"^(?:(?:focus(?: on)?|activate|switch(?: back)? to|go back to|return to|bring forward|bring back|fokuser(?: på)?|bytt til|sett fokus på|aktiver|gå tilbake til|ta frem|hent fram) (.+)|(?:take|bring|get|put|move|set) (.+?) (?:into focus|in focus|to the front|to the foreground|back up|in front of me|forward)|(?:ta|få|hent|sett) (.+?) (?:frem|fram|i fokus|i forgrunnen))$").captures(text)?;
    let name = captures.iter().skip(1).flatten().next()?.as_str();
    if re!(r"\b(?:søkefelt(?:et)?|søkeboks(?:en)?|søkelinje[n]?)$").is_match(name) {
        // Leave a request to focus a visible search field to navigation.
        return None;
    }
    let name = app_label(name, installed);
    let label = spoken_dots(name);
    if label.contains('.') {
        return (dotted_label(&label) && installed(&label))
            .then(|| Step::Focus(label.into_owned()));
    }
    app(name).map(Step::Focus)
}

fn clean_line(body: &str) -> Option<String> {
    let body = body.trim();
    let (first, rest) = body.split_at(body.chars().next()?.len_utf8());
    let close = match first {
        "\"" => "\"",
        "'" => "'",
        "“" => "”",
        "‘" => "’",
        "«" => "»",
        _ => "",
    };
    let line = if close.is_empty() {
        if body.contains(['"', '“', '”', '«', '»']) || re!(r"(?:[,;.] +| +(?:then|and|og|deretter|så) +)(?:then |så )?(?:open|launch|go to|click|press|scroll|write|send|delete|åpne|gå til|klikk|skriv|slett|trykk)\b").is_match(body) {
            return None;
        }
        body
    } else {
        let (line, suffix) = rest.rsplit_once(close)?;
        if !matches!(suffix, "" | "." | "!" | "?") || (close != "'" && line.contains(close)) {
            return None;
        }
        line
    };
    (!line.trim().is_empty() && line.encode_utf16().count() <= 400).then(|| line.to_owned())
}

// Called before looking for separators. A note consumes the entire remainder,
// including commas and any other apparent instructions inside quoted text.
fn note(text: &str, in_notepad: bool) -> Option<String> {
    if let Some(m) = re!(r"^(?:write|make|create|start|lag|skriv)(?: me)? (?:a |an |en |ei |et )?(?:new |ny )?(shopping list|grocery list|to-?do list|packing list|list|handleliste|huskeliste|pakkeliste|liste)(?: in notepad| i notisblokk)?(?: ?:|,| with| of| med) +(.+)$").captures(text) {
        let kind = &m[1];
        let items = clean_line(&m[2])?;
        let mut chars = kind.chars();
        let label = format!("{}{}", chars.next()?.to_uppercase(), chars.as_str().to_lowercase());
        let line = format!("{label}: {items}");
        return (line.encode_utf16().count() <= 400).then_some(line);
    }
    let body = if let Some(m) = re!(r"^(?:(?:write|take|make|create|skriv|ta|lag)(?: down)? (?:a |an |en |et )?(?:quick |new |short |kort )?(?:note|notat)(?: in notepad| i notisblokk)?(?: that says| saying| that| om at)?|note to self|jot (?:this |that )?down|notat til meg selv|(?:type|write|skriv)(?: a note)? (?:in notepad|i notisblokk))[ :,]+(.+)$").captures(text) {
        m.get(1)?.as_str()
    } else if in_notepad {
        re!(r"^(?:write|type|skriv)(?: saying| that says| the text)?[ :,]+(.+)$").captures(text)?.get(1)?.as_str()
    } else {
        return None;
    };
    if re!(r"^(?:to|til|for|in|on|i|på|a message|en melding|an email|a mail|en e-post|an e-mail)\b")
        .is_match(body)
    {
        return None;
    }
    clean_line(body)
}

fn opening(text: &str) -> Option<&str> {
    re!(r"^(?:open(?: up)?|launch|start(?: up)?|fire up|pull up|bring up|take me (?:over )?to|bring me to|get me to|head (?:over )?to|jump (?:over )?to|navigate to|go to|åpne|opne|gå til|hent opp) +(.+)$")
        .captures(text)?.get(1).map(|m| m.as_str())
}

fn clause(
    text: &str,
    previous: Option<&Step>,
    list_item: bool,
    installed: &mut impl FnMut(&str) -> bool,
) -> Option<Step> {
    let phrase = text.to_lowercase();
    if let Some(action) = shortcut(&phrase) {
        return Some(Step::Browser(action.to_owned()));
    }
    if let Some(action) = view(&phrase, list_item || matches!(previous, Some(Step::Mail))) {
        // "Open Teams then go to calendar" can mean an in-app tab. Leave the
        // entire plan with the app-aware route rather than guessing an account.
        if matches!(
            previous,
            Some(Step::Launch(_) | Step::Purpose(_) | Step::Focus(_))
        ) {
            return None;
        }
        return Some(action);
    }
    match phrase.as_str() {
        "show me my files" | "vis meg filene mine" => {
            return Some(Step::Launch("file explorer".into()));
        }
        "open something to write in" | "åpne noe å skrive i" => {
            return Some(Step::Launch("notepad".into()));
        }
        // A common transcription joins these words. Never split an arbitrary
        // host beginning with the letters "open" (e.g. openai.com).
        "openvg.no" | "åpnevg.no" => return Some(Step::Website("https://vg.no/".into())),
        _ => {}
    }
    let open = opening(text);
    if let Some(value) = open
        && re!(r"^(?:open|launch|start|fire up|pull up|bring up|åpne|opne|hent opp) ")
            .is_match(text)
    {
        let bare = without_app_suffix(value);
        let label = spoken_dots(bare);
        // Explicit URLs, browser phrases and tab lists never use this path.
        if dotted_label(&label)
            && (value != bare
                || re!(r"^(?:launch|start|fire up) ").is_match(text)
                || installed(&label))
        {
            return Some(Step::Launch(label.into_owned()));
        }
    }
    let site = open.or_else(|| {
        re!(r"^(?:visit|browse(?: to)?|besøk|show me|vis meg|read|check out|look at) +(.+)$")
            .captures(text)?
            .get(1)
            .map(|m| m.as_str())
    });
    if let Some(url) = site.and_then(website) {
        return Some(Step::Website(url));
    }
    if let Some(name) = open {
        if crate::catalog::Catalog::describes_app(&phrase) {
            return Some(Step::Purpose(phrase));
        }
        return app(app_label(name, installed)).map(Step::Launch);
    }
    if let Some(target) = focus(text, installed) {
        return Some(target);
    }
    if let Some(button) = control(text) {
        return Some(button);
    }
    // Sequential shorthand is safe for a complete built-in or an explicit
    // site after another site. Never guess an unqualified control or app.
    match previous? {
        Step::Launch(_) if list_item => app(app_label(text, installed)).map(Step::Launch),
        Step::Launch(_) => builtin(&phrase).map(|name| Step::Launch(name.into())),
        Step::Website(_) => website(text).map(Step::Website),
        _ => None,
    }
}

/// Whole command after lowercasing and removing final sentence punctuation.
pub(crate) fn quick(phrase: &str) -> Option<Step> {
    if let Some(key) = shortcut(phrase) {
        return Some(Step::Browser(key.to_owned()));
    }
    let ("open" | "åpne" | "opne" | "start" | "launch", name) = phrase.split_once(' ')? else {
        return None;
    };
    builtin(name).map(|app| Step::Launch(app.to_owned()))
}

/// Resolve complete commands only. A bare domain still needs the installed-app
/// check, and URL paths must retain their original case in the full parser.
pub(crate) fn direct_plan(phrase: &str) -> Option<Vec<Step>> {
    if let Some(step) = quick(phrase) {
        return Some(vec![step]);
    }
    if phrase.len() > 320 {
        return None;
    }
    let command = polite_request(phrase);
    if command.len() != phrase.len()
        && let Some(step) = quick(command)
    {
        return Some(vec![step]);
    }
    if let Some((first, last)) = command
        .split_once(" then ")
        .or_else(|| command.split_once(" deretter "))
        && let (Some(first), Some(last)) = (quick(first), quick(last))
    {
        return Some(vec![first, last]);
    }
    // Both halves must be exact browser shortcuts. Never split app names
    // or treat quoted text as a second instruction.
    if let Some((first, last)) = [" and then ", " og så ", " and ", " og "]
        .iter()
        .find_map(|join| command.split_once(join))
        && let (Some(a), Some(b)) = (shortcut(first.trim_end_matches(',')), shortcut(last))
    {
        return Some(vec![Step::Browser(a.into()), Step::Browser(b.into())]);
    }
    if let Some(("open" | "åpne" | "opne", address)) = command.split_once(' ')
        && let Some((
            host,
            "in my browser" | "in the browser" | "in browser" | "i nettleseren"
            | "i nettleseren min",
        )) = address.split_once(' ')
        && host.contains('.')
        && host
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-'))
        && let Some(url) = website(host)
    {
        return Some(vec![Step::Website(url)]);
    }
    quick_views(phrase)
}

pub fn parse(text: &str) -> Option<Vec<Step>> {
    parse_with_catalog(text, |_| false)
}

pub(crate) fn parse_with_catalog(
    text: &str,
    mut installed: impl FnMut(&str) -> bool,
) -> Option<Vec<Step>> {
    if text.is_empty()
        || text.len() > 16_384
        || text.encode_utf16().count() > 4096
        || text.chars().any(char::is_control)
    {
        return None;
    }
    // The common single-utterance commands need no regex initialization or
    // model. Only exact whole phrases qualify, never the start of a workflow.
    let exact = text
        .trim_matches(' ')
        .trim_end_matches(['.', '!', '?'])
        .to_lowercase();
    if let Some(steps) = direct_plan(&exact) {
        return Some(steps);
    }
    if re!(r"[\p{Cf}\p{Zl}\p{Zp}]").is_match(text) {
        return None;
    }
    let text = lead(reason(text.trim()));
    let spoken = text.trim_end_matches(['.', '?', '!']);
    if let Some(steps) = tabs(spoken) {
        return Some(steps);
    }
    if let Some(answer) = arithmetic::answer(spoken) {
        return Some(vec![Step::Answer(answer)]);
    }
    let answer = match spoken.to_lowercase().as_str() {
        "hei" | "hei glide" | "heisann" | "hallo" | "god morgen" => {
            "Hei! Hva kan jeg hjelpe deg med?"
        }
        "hi" | "hello" | "hello glide" => "Hi! What can I help you with?",
        "takk" | "tusen takk" => "Bare hyggelig!",
        "thanks" | "thank you" => "You’re welcome!",
        "hvem er du" | "hva heter du" => "Jeg heter Glide og er skrivebordsassistenten din.",
        "who are you" | "what is your name" => "I’m Glide, your desktop companion.",
        _ => "",
    };
    if !answer.is_empty() {
        return Some(vec![Step::Answer(answer.to_owned())]);
    }

    let mut remaining = text;
    let mut steps = Vec::new();
    let mut list_item = false;
    loop {
        let in_notepad = matches!(steps.last(), Some(Step::Launch(name)) if name == "notepad");
        if let Some(line) = note(remaining, in_notepad) {
            if !in_notepad {
                steps.push(Step::Launch("notepad".to_owned()));
            }
            steps.push(Step::Note(line));
            break;
        }
        if re!(r"^(?:write|type|skriv|send|message|dm|compose|draft|reply|paste|dikter|lim inn|ta notat|take a note|note to self|jot)\b").is_match(remaining) {
            return None;
        }
        let command = without_suffix(
            remaining.trim_end_matches(['.', '!', '?']),
            re!(
                r"(?:,? (?:please|for me|thanks|thank you|quickly|if you can|takk|for meg|er du snill))+$"
            ),
        );
        let split = re!(r"(?:[,;.]? +(?:and then|then|and after that|after that|og så|og deretter|og etterpå|deretter|så|and also|as well as|and|og)\b[ ,]*|[,;.] +(?:(?:and|og) +)?)").find(command);
        let piece = split.map_or(command, |m| &command[..m.start()]).trim();
        if piece.is_empty() || piece.contains('@') {
            return None;
        }
        // "Tell me what's on my calendar" is a local question only when
        // the entire remaining text matches. Never split a message body.
        if re!(r"^(?:tell|fortell)\b").is_match(piece)
            && (split.is_some() || !matches!(view(piece, false), Some(Step::Calendar { .. })))
        {
            return None;
        }
        // A search query must be a standalone instruction, never split
        // around "and" into a query and an unrelated desktop action.
        if re!(r"^(?:search|søk) ").is_match(piece) && shortcut(&piece.to_lowercase()).is_none() {
            if split.is_some() || !steps.is_empty() {
                return None;
            }
            return Some(vec![search(piece)?]);
        }
        let target = without_suffix(
            piece,
            re!(r" (?:in (?:separate|different|new) tabs|i (?:egne|nye) faner)$"),
        );
        let step = clause(target, steps.last(), list_item, &mut |label| {
            target == piece && installed(label)
        })?;
        if matches!(step, Step::Purpose(_)) && text.ends_with('?') {
            return None;
        }
        if target != piece && !matches!(step, Step::Website(_)) {
            return None;
        }
        steps.push(step);
        let Some(split) = split else { break };
        let join = split
            .as_str()
            .trim()
            .trim_start_matches(',')
            .trim()
            .to_ascii_lowercase();
        list_item = matches!(join.as_str(), "" | "and" | "og" | "and also" | "as well as");
        remaining = lead(remaining[split.end()..].trim_start());
    }
    // A dated calendar already opens that view. The full parser can reach
    // this pair after an inbox or via a longer phrase outside quick_views.
    let views = steps.strip_prefix(&[Step::Mail]).unwrap_or(&steps);
    if matches!(
        views,
        [
            Step::Calendar { today: false },
            Step::Calendar { today: true }
        ]
    ) {
        steps.remove(steps.len() - 2);
    }
    Some(steps)
}
