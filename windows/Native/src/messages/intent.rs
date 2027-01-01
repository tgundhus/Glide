//! A message has exactly one destination, recipient and literal body. Parse
//! just the command prefix, never normalize, split or recursively run the body.
use super::{Channel, Request};
use regex::Regex;
use std::sync::LazyLock;

const HELP: &str = "Name one person and put the exact message after a colon. Nothing was sent.";
const UNCLEAR: &str =
    "I’m not sure what you want sent. Quote the exact message and name one recipient.";
const PRIVATE: &str = "That looks like private account information. Please write it yourself.";

macro_rules! pattern {
    ($($part:expr),+) => {{
        static RE:LazyLock<Regex> = LazyLock::new(||Regex::new(concat!(r"(?i)",$($part),+)).expect("fixed chat pattern"));
        &*RE
    }};
}

macro_rules! chat_app {
    () => { r"(?:battle[ .]?net|bnet|(?:(?:microsoft|ms) +)?teams|matter *most|slack|discord|whatsapp|signal|telegram)" };
}
macro_rules! app {
    () => {
        concat!(r"(?:", chat_app!(), r"|gmail|outlook|e-?(?:mail|post))")
    };
}
macro_rules! location {
    () => {
        r"(?:in|on|via|using|through|over|i|på|inne i|inne på|gjennom) +"
    };
}
// Use exactly the same channel suffix for identifying the address boundary
// and for binding the final, validated request.
macro_rules! destination {
    () => {
        concat!(
            r"[ ,]+(?:(?:one of the people|en av personene) +)?",
            location!(),
            r"(",
            app!(),
            r")"
        )
    };
}
macro_rules! message {
    () => {
        concat!(
            r"(?:(?:a|the|en|ei) +)?(?:(?:direct|private|direkte|privat) +)?",
            r"(?:(?P<service>",
            chat_app!(),
            r")(?: +|-))?",
            r"(?:message|dm|melding|direktemelding|beskjed)"
        )
    };
}
macro_rules! conversation {
    () => {
        r"(?:(?:the|my) +)?(?:chat(?:ten)?|conversation|samtalen?) +(?:with|med)"
    };
}

fn channel(name: &str) -> Channel {
    match name.replace([' ', '.'], "").to_lowercase().as_str() {
        "teams" | "msteams" | "microsoftteams" => Channel::Teams,
        "mattermost" => Channel::Mattermost,
        "battlenet" | "bnet" => Channel::Battle,
        _ => Channel::Other,
    }
}

pub(crate) fn courtesy(text: &str) -> &str {
    let lead = pattern!(
        r"^(?:(?:okay|ok|greit|um+|uh+|eh+|øh+)[, ]+)?",
        r"(?:(?:(?:hey|hei|hello) +)?glide[,.! ]+)?(?:(?:please|vennligst),? +)?",
        r"(?:(?:can|could|would|will) +you +|(?:kan|kunne|vil) +du +|",
        r"i(?:'d|’d| would) like you to |i (?:want|need) you to |jeg vil at du skal |har du mulighet til å )?",
        r"(?:(?:please|vennligst|vær(?:e)? så snill(?: å)?),? +)?(?:(?:just|bare) +)?"
    );
    text[lead.find(text).unwrap().end()..].trim_start()
}

fn prefix(text: &str) -> (Option<Channel>, &str) {
    // Mail continuations accept a leading conjunction. Use this same
    // envelope for routing, address detection and the eventual chat parse.
    let text = pattern!(r"^(?:and|og) +")
        .find(text)
        .map_or(text, |lead| &text[lead.end()..]);
    let text = courtesy(text);
    if let Some(c) = pattern!(
        r"^(?:i have|jeg har) +(",
        chat_app!(),
        r") +(?:open|åpen|åpent)[,.!]+ +"
    )
    .captures(text)
    {
        return (
            Some(channel(&c[1])),
            courtesy(&text[c.get(0).unwrap().end()..]),
        );
    }
    if let Some(c) = pattern!(
        r"^(?:(?:open|launch|switch to|go to|in|on|start|åpne|gå til|bytt til|i|på) +)?(",
        app!(),
        r")\b(?: +for (?:meg|me)\b)?[ ,.:]*(?:(?:and then|and|then|og så|og deretter|og|så|deretter),? +)?"
    )
    .captures(text)
    {
        (
            Some(channel(&c[1])),
            courtesy(&text[c.get(0).unwrap().end()..]),
        )
    } else {
        (None, text)
    }
}

pub(super) fn matches(text: &str) -> bool {
    let text = text.trim().trim_start_matches(['"', '«', '“']);
    let (app, command) = prefix(text);
    // "Open Gmail and read my latest message" belongs to the local mail
    // handler, even though "message" follows a recognized app name.
    if app.is_some()
        && pattern!(r"^(?:read|les(?:e)?) ").is_match(command)
        && crate::mail::message_read(text)
    {
        return false;
    }
    // Keep mail compose, generic dictation, local help and button presses
    // under their own handlers, even with a chat in the foreground.
    if pattern!(
        r"^(?:ask|spør(?:re)?|tell) (?:me|meg|chatgpt|glide|luna|claude)\b|",
        r"^(?:send|sende|write|skrive?|draft|compose) +(?:(?:an?|en|ei|et) +)?(?:(?:new|ny|nytt) +)?(?:e-?mail|e-?post|mail)\b"
    ).is_match(command) {
        return false;
    }
    pattern!(r"^(?:(?:ikke|aldri|do not|don['’]?t|never) +)?(?:sende?|(?:direct +)?message|dm|text|tell|ask|spør(?:re)?|reply|",
        r"(?:write|skrive?|draft|compose) +(?:(?:to|til)\b|", message!(),r"\b)|(?:open|show|find|go to|åpne|vis|finn|gå til) +",conversation!(),r")\b").is_match(command)
        // Recognize incomplete and unsupported addressing locally as well.
        // The stricter parser below is the only path to a write.
        || pattern!(
            r"\b(?:message|dm|melding|direktemelding|beskjed|tekstmelding) +(?:til|to)\b|",
            r"\b(?:write|draft|compose|skrive?|sende?) +[^\r\n:]{1,100}?\b(?:message|dm|melding|direktemelding|beskjed)\b|",
            r"^(?:svar(?:e)? +(?:til|på (?:melding(?:en)?|chatten))|respond to|si til)\b|",
            r"^(?:svar(?:e)?|reply|respond) +[^:\r\n]+(?::| (?:på|i|on|in) ",chat_app!(),r"\b)|",
            r"\b(?:sende? +(?:to|til)|skriv(?:e)? til|write to)\b[^:\r\n]*[:«“]"
        ).is_match(command)
        || app.is_some() && pattern!(r"\b(?:find|finn|sende?|message|melding|dm|skrive?|write|compose|draft|",conversation!(),r")\b").is_match(command)
}

// Keep explicit draft phrasing separate from the verbs that can send. Require
// a chat noun so "write a draft of an email" stays with mail.
fn draft_message(command: &str) -> Option<regex::Captures<'_>> {
    pattern!(
        r"^(?:(?:prepare|make|create|write|compose) +(?:a +)?draft +(?:of +)?|",
        r"(?:lage?|skrive?|forberede?) +(?:(?:et|en) +)?(?:utkast|kladd) +(?:til +)?)",
        message!(),
        r" +(?:to|til) +"
    )
    .captures(command)
}

// A pending mail draft may accept "write hello". A newly addressed chat
// owns its text even if its body still needs clarification.
pub(crate) fn addressed(text: &str) -> bool {
    if !matches(text) {
        return false;
    }
    let (_, command) = prefix(text.trim());
    if pattern!(
        r"^(?:write|skrive?|draft|compose) +(?:",
        message!(),
        r" +)?(?:to|til)\b"
    )
    .is_match(command)
    {
        return true;
    }
    draft_message(command).is_some()
        || head(text).is_ok_and(|h| h.app.is_some() || !h.body.is_empty())
}

fn valid_name(name: &str) -> bool {
    if name.encode_utf16().count()>80 || pattern!(
        r"\b(?:and|or|both|all|everyone|channel|here|me|him|her|them|no|not|never|stop|cancel|except|unless|instead|avoid|without|then|also|",
        r"to|for|in|on|send|write|message|say|delete|open|click|team|group|it|the|you|this|that|chat|can|could|would|please|wait|but|if|",
        r"when|later|tomorrow|tonight|at|after|before|only|og|eller|både|alle|meg|ham|han|henne|dem|ikke|aldri|stopp|avbryt|uten|så|",
        r"deretter|også|til|på|i|via|using|skriv|melding|si|slett|åpne|klikk|hvis|når|senere|om|kanal|kanalen|du|dere|ingen|noen|",
        r"da|den|det|dette|sende|skrive|med|fra|men|vent|chatgpt|glide|claude|luna|", app!(), r")\b"
    ).is_match(name) {return false;}
    pattern!(r"^(?:@[a-z0-9][a-z0-9._-]{0,63}|[\pL\pN][\pL\pN\pM.'’_-]*(?: [\pL\pN][\pL\pN\pM.'’_-]*){0,4})$").is_match(name)
}

// A period inside a handle is part of the address. A spoken greeting can
// also be a surname, so never let it swallow an explicit destination.
fn parts(text: &str) -> Result<(&str, &str, bool), &'static str> {
    let split = pattern!(
        r"(?P<dash> +[-–—] +)|: *|[ ,]+(?P<cue>(?:(?:and|og) +)?(?:say(?:ing)?|that says|with the text|si(?: at)?|med teksten|som sier|",
        r"(?P<ask>ask(?:ing)?|(?:der du )?spør(?:re)?|høre?)(?: +(?:ham|han|henne|him|her|them))?))\b[ ,:]*|",
        r#"[ ,]+(?P<quote>["“«‘'])|(?:, *|\. +| +)(?P<word>if|whether|om|hei|hallo|kommer du|kan du|er du|blir du|hva|hvordan|takk|hi|hello|hey|can you|are you|will you|what|how|thanks)\b"#
    );
    let Some(mut found) = split.captures(text) else {
        return Ok((text, "", false));
    };
    if let Some(hint) = found.name("word").or_else(|| {
        found
            .name("cue")
            .filter(|m| pattern!(r"^(?:say|ask|si|spør|hør)$").is_match(m.as_str()))
    }) {
        // A stronger service suffix must not disappear into a guessed body.
        // Do not constrain the intervening name here. The address validator
        // must see all of it, including invalid punctuation and extra names.
        let tail = &text[hint.start()..];
        let boundary = found.get(0).unwrap();
        let bound = pattern!(destination!(), r"$").is_match(&text[..boundary.start()]);
        // Only a quote at the start of the literal ends the address scan.
        // An apostrophe inside O'Connor must not hide a service suffix.
        let address = if found.name("cue").is_some() && text[boundary.end()..].starts_with('\'') {
            hint.as_str()
        } else {
            tail.split(['«', '“', '"', '‘']).next().unwrap_or_default()
        };
        if let Some(suffix) = pattern!(destination!(), r"\b").find(address) {
            if bound {
                return Err(UNCLEAR);
            }
            let end = hint.start() + suffix.end();
            found = split
                .captures_at(text, end)
                .filter(|c| c.get(0).unwrap().start() == end)
                .ok_or(UNCLEAR)?;
        } else if !bound {
            // The app can also precede the name or be implied. In that
            // case an apparent greeting before a colon is ambiguous.
            if pattern!(
                r"\b",
                app!(),
                r#"\b|[\p{Pd}\p{Pi}"：﹕]|[ ,]'|[^\pN]:|:(?:[^\pN]|$)"#
            )
            .is_match(tail)
            {
                return Err(UNCLEAR);
            }
            // After "Johan, Hi" the greeting is explicitly in the body.
            // A later "say" or "si" belongs to the message itself.
            if found.name("word").is_some() && !boundary.as_str().starts_with([',', '.']) {
                let next = split.captures_at(text, hint.end());
                if next.as_ref().is_some_and(|c| c.name("cue").is_some()) {
                    return Err(UNCLEAR);
                }
                // "How, meet me outside" could end the name at the
                // comma. The rest need not start with a known greeting.
                // Keep uninterrupted questions like "How are you?" intact.
                let rest = text[hint.end()..].trim_start();
                let second = next.and_then(|c| c.name("word")).is_some_and(|word| {
                    text[hint.end()..word.start()].trim().is_empty()
                        && !(pattern!(r"^(?:how|what|hvordan|hva)$").is_match(hint.as_str())
                            && word.as_str().contains(' '))
                });
                if !hint.as_str().contains(' ')
                    && (rest.is_empty() || pattern!(r"^\p{P}").is_match(rest) || second)
                    && !pattern!(r"^(?:how|what)['’]s +[\pL\pN].*\?$").is_match(tail)
                    && valid_name(
                        &text[..hint.end()]
                            .split_whitespace()
                            .collect::<Vec<_>>()
                            .join(" "),
                    )
                {
                    return Err(UNCLEAR);
                }
            }
        }
    }
    let whole = found.get(0).unwrap();
    // A spaced dash can separate a body, an app suffix or two parts of
    // a name. Never discard a second addressing cue. Timestamps are fine.
    if found.name("dash").is_some() {
        let after = text[whole.end()..].trim();
        if !after.starts_with(['«', '“', '"', '‘', '\''])
            && (pattern!(r"\b", app!(), r"\b|[：﹕]|(?:^|[^\pN]):|:(?:[^\pN]|$)").is_match(after)
                || pattern!(r" +[-–—] +").is_match(after))
        {
            return Err(UNCLEAR);
        }
    }
    let body = found
        .name("word")
        .or_else(|| found.name("quote"))
        .map_or(whole.end(), |m| m.start());
    Ok((
        text[..whole.start()].trim_end_matches([' ', ',']),
        text[body..].trim(),
        found.name("ask").is_some(),
    ))
}

// A draft instruction may be separated from the noun by a whole clause.
// Treat the combination as a conflict regardless of order or punctuation.
// Keep clear statements about an existing draft usable without quotes.
fn withhold_send(body: &str) -> bool {
    // Consume only complete Norwegian idioms and durations before checking
    // each routing cue. “Av og til Kari” still leaves “og til Kari” ambiguous.
    if pattern!(
        r"\bav +og +til(?:$|[,;.!?]| +(?:er|har|kan|skal|vil|må|blir)\b)|",
        r"\b(?:time|timer|minutt|minutter) +og +to +(?:minutter|sekunder)\b|",
        r"(?P<extra>\b(?:also|and|actually|rather|også|og|egentlig|heller)[\p{P}\s]+(?:to|til|",
        location!(),
        app!(),
        r")\b)"
    )
    .captures_iter(body)
    .any(|cue| cue.name("extra").is_some())
    {
        return true;
    }
    if pattern!(
        r"\b(?:un[\s-]?sent|usendte?|sending(?:en)?|avsendelse(?:n)?|avvent|utsett|postpone|defer)\b|",
        r"\b(?:schedule|delay|queue|planlegg|tidsinnstill|forsink)\s+(?:it|this|that|for|until|at|den|det|denne|til|klokka|klokken|",
        r"(?:the\s+)?(?:delivery|submission|dispatch|posting)|levering(?:en)?|utsendelse(?:n)?)\b|",
        // An adversative can change delivery or cancel the original request.
        // Quoted literal bodies bypass this check. Never guess which clause to send.
        r"\b(?:but|however|except|men|likevel|unntatt)\b|",
        // A second destination or correction can follow the literal in
        // speech. Do not send the routing instruction to the first person.
        r"\b(?:change|switch|replace|correct|update)\s+(?:the\s+)?(?:recipients?|addressees?)\b|",
        r"\b(?:bytt|endre|skift|erstatt)(?:\s+ut)?\s+motta[kg][ae]r(?:en|e|ne|ar|ane)?\b|",
        r"\b(?:correction|rettelse|korrigering)\s*[:,–—-]|",
        // Recognition can omit the pause between a greeting and an edit.
        r"(?:^|[,;:.!?–—]\s*|\b(?:hi|hey|hello|hei|hallo)\s+)(?:correction|rettelse|korrigering|",
        r"(?:change|switch)\s+(?:it|that)\s+to|(?:endre|bytt)\s+(?:den|det)\s+til)\b|",
        r"\b(?:cc|bcc|(?:blind)?kopi\s+til|copy\s+to)\b|",
        r"\b(?:copy|kopier)\s+[^,;:.!?]{1,80}\s+(?:as well|too|også)\b|",
        r"[,;:.!?]\s*(?:to|til)\s+[^,;:.!?]{1,80}\s+(?:as well|too|også)\b|",
        r"\b(?:only\s+(?:after|when|once|at|in|tomorrow)|(?:bare|kun|først)\s+(?:om|etter|når|dersom|klokka|klokken|i morgen))\b|",
        r"\b(?:once|when|after)\s+i\s+(?:say|ask|tell|give|approve|confirm)\b|",
        r"\b(?:når|etter at)\s+jeg\s+(?:sier|ber|gir|godkjenner|bekrefter)\b|",
        r"\b(?:hold|pause|pre[\s-]?view(?:s|ing)?|approv(?:e|al|ing)|confirm(?:ation)?|",
        r"forhåndsvis(?:e|ning(?:en|a)?)?|godkjenn(?:e|ing(?:en|a)?)?|bekreft(?:e|else(?:n)?)?)\b|",
        r"\b(?:without|skip|avoid|cancel|delay)\b.*\b(?:delivery|submission|posting|dispatch)\b|",
        r"\b(?:uten|dropp|hopp over|utsett)\b.*\b(?:innsending|levering|publisering)\b|",
        r"\b(?:save|keep|leave|store|schedule|park|lagre|behold|spar|sett|la)\b.*",
        r"\b(?:later|until|till|tomorrow|for\s+now|senere|seinere|etterpå|i\s+morgen|foreløpig|ligge|stå)\b|",
        r"\b(?:just|only|bare|kun)\s+(?:save|write|type|compose|lagre|skriv|forbered)\b"
    ).is_match(body) {
        return true;
    }
    // Spoken edits can put the correction before or after the new cue,
    // with a pause or a name in between. Neither word alone is an edit.
    let correction =
        pattern!(r"\b(?:actually|rather|correction|egentlig|heller|rettelse)\b").is_match(body);
    if correction
        && pattern!(
            r"\b(?:ask(?:ing)?|say(?:ing)?|tell|write|reply|change|replace|",
            r"spør(?:re)?|høre?|si|sier|fortell(?:e)?|skriv(?:e)?|svar(?:e)?|endre|bytt|rett)\b"
        )
        .is_match(body)
    {
        return true;
    }
    // “I can actually make it” describes availability. A separate “make
    // it 4 pm” in the same message must still stop the send.
    if pattern!(r"\bmake\s+(it|that)\b")
        .captures_iter(body)
        .any(|cue| {
            (correction || cue[1].eq_ignore_ascii_case("that"))
                && !pattern!(
                    r"\b(?:i|we|can|could|will|would|should|might|may|must|i['’]ll|we['’]ll)",
                    r"(?:\s+(?:actually|still|really|probably|just|also|finally))*\s+$"
                )
                .is_match(&body[..cue.get(0).unwrap().start()])
        })
    {
        return true;
    }
    // Approval can be implied by a request to see or read the text first.
    // A statement such as "The draft is ready for review" has no such cue.
    if pattern!(
        r"\b(?:review|proofread|read|look|see|check|show|inspect|gjennomgang|korrektur|",
        r"lese?|se|sjekke?|vise?|kontrollere?|gjennomgå)\b"
    ).is_match(body) && pattern!(
        r"\b(?:first|before|only|just|let me|show me|for my|i (?:want|need|must)|",
        r"først|før|bare|kun|la meg|vis meg|jeg (?:vil|må|skal)|til min)\b|",
        r"(?:^|[,;:.!?]\s*)(?:please\s+)?(?:(?:for|til)\s+)?(?:review|proofread|gjennomgå|gjennomgang|korrektur|les gjennom)\b"
    ).is_match(body) {
        return true;
    }
    let mut drafts =
        pattern!(r"\b(?:drafts?|drafting|utkast(?:et|ene|a)?|kladd(?:en|er|ene|a)?)\b")
            .find_iter(body);
    let Some(noun) = drafts.next() else {
        return false;
    };
    if drafts.next().is_some() {
        return true;
    }
    let before = body[..noun.start()].trim();
    let after = body[noun.end()..].trim_start();
    let subject = before.is_empty() || pattern!(r"^(?:the|this|your|our|my)$").is_match(before);
    !(subject && pattern!(r"^(?:is|was|looks|seems|has|er|var|ser|har)\b").is_match(after))
}

fn literal(body: &str, send: bool) -> Result<&str, &'static str> {
    let Some(first) = body.chars().next() else {
        return Err(HELP);
    };
    let close = match first {
        '«' => Some('»'),
        '“' => Some('”'),
        '‘' => Some('’'),
        '\'' | '"' => Some(first),
        _ => None,
    };
    let body = if let Some(close) = close {
        let tail = &body[first.len_utf8()..];
        let end = tail.rfind(close).ok_or(UNCLEAR)?;
        let inside = &tail[..end];
        if !matches!(&tail[end + close.len_utf8()..], "" | "?" | "." | "!")
            || inside.contains(['«', '»', '“', '”', '"'])
            || (matches!(first, '\'' | '‘') && inside.contains(close))
        {
            return Err(UNCLEAR);
        }
        inside.trim()
    } else {
        if body.contains(['«','»','“','”','"']) ||
            pattern!(r"^(?:om|if|whether|hvis|ask|tell|spør(?:re)?|si til)\b").is_match(body) ||
            // A correction can arrive inside the same utterance as the send.
            // Reject the whole request without guessing a new recipient or body.
            send && (withhold_send(body) || pattern!(
                r"\b(?:cancel|never\s*mind|hold\s+(?:on|off)|wait|stop|not|no|don['’]?t|never|instead|unless|only if|if he|if she|if they|",
                r"(?:forget|disregard|scratch|ignore|withdraw|retract|undo|drop)\s+(?:it|that|this)|changed\s+my\s+mind|",
                r"ombestem(?:te|t|mer)\s+meg|(?:trekk|ta)\s+(?:det|den|dette|denne)\s+tilbake|",
                r"ikke|ikkje|nei|aldri|vent|avbryt|stopp|angre|(?:glem|dropp|stryk)\s+(?:det|den)|la\s+(?:det\s+)?være|i stedet|isteden|bare hvis|hvis han|hvis hun|hvis de|",
                r"i\s+meant?|actually\s+to|wrong\s+(?:person|recipient|contact|chat)|",
                r"jeg\s+(?:mente|mener)|eg\s+(?:meinte|meiner)|feil\s+(?:person|mottaker|kontakt|chat)|",
                r"sende?|message|dm|forward|submit|videresend)\b|\b(?:and|then|og|så|deretter),? +(?:open|click|delete|press|share|write|tell|ask|text|reply|call|skriv|åpne|klikk|slett|trykk|del|spør(?:re)?|svar|ring)\b|",
                r"[ ,]+", location!(),app!(),r"[.!?]*$"
            ).is_match(body)) {return Err(UNCLEAR)}
        body
    };
    if body.is_empty()
        || body.encode_utf16().count() > 500
        || body.starts_with('/')
        || pattern!(r"@(?:channel|all|here|everyone)\b").is_match(body)
    {
        return Err(HELP);
    }
    if pattern!(r"\b(?:passwords?|passcode|passord\w*|hemmelig\w*|secrets?|tokens?|bankid|otp|pin(?:kode)?|api[ _-]?(?:key|nøkkel)|private key|credit card|clipboard)\b|(?:sk-|bearer )\S+|@").is_match(body) {
        return Err(PRIVATE)
    }
    Ok(body)
}

struct Head<'a> {
    app: Option<Channel>,
    recipient: String,
    send: bool,
    open: bool,
    ask: bool,
    body: &'a str,
}

fn head(text: &str) -> Result<Head<'_>, &'static str> {
    if text.encode_utf16().take(601).count() > 600
        || pattern!(r"[\p{Cc}\p{Cf}\x{2028}\x{2029}\x{fffc}]").is_match(text)
    {
        return Err(HELP);
    }
    let (mut app, text) = prefix(text.trim());
    let named_app = app.is_some();
    let mut bind = |name: &str| {
        let value = channel(name);
        if app.is_some_and(|old| old != value || old == Channel::Other) {
            return Err(UNCLEAR);
        }
        app = Some(value);
        Ok(())
    };
    let mut open = false;
    let mut send = false;
    let mut ask = false;
    let mut person_first = false;
    let open_chat = pattern!(
        r"^(?:open|show|find|go to|åpne|vis|finn|gå til) +",
        conversation!(),
        r" +"
    );
    let addressed = pattern!(
        r"^(?:(?P<verb>sende?|draft|compose|write|skrive?) +(?:",
        message!(),
        r" +)?(?:",
        location!(),
        r"(?P<app>",
        app!(),
        r") +)?(?:to|til)|(?:direct +)?(?:message|dm|text)(?: +to)?|",
        r"(?P<first>sende?|write|skrive?)) +"
    );
    let mut find = false;
    let chat = open_chat.find(text).or_else(|| {
        // "Open Teams chat with ..." has already consumed "Open Teams".
        if named_app {
            pattern!(r"^", conversation!(), r" +").find(text)
        } else {
            None
        }
    });
    let rest = if let Some(c) = chat {
        open = true;
        &text[c.end()..]
    } else if let Some(c) = pattern!(r"^(?:ask|spør(?:re)?) +").find(text) {
        ask = true;
        &text[c.end()..]
    } else if let Some(c) = draft_message(text).or_else(|| addressed.captures(text)) {
        if let Some(x) = c.name("service") {
            bind(x.as_str())?;
        }
        if let Some(x) = c.name("app") {
            bind(x.as_str())?;
        }
        person_first = c.name("first").is_some();
        send = c
            .name("verb")
            .or_else(|| c.name("first"))
            .is_some_and(|m| m.as_str().to_lowercase().starts_with("send"));
        &text[c.get(0).unwrap().end()..]
    } else if let Some(c) = pattern!(r"^(?:find|finn) +").find(text) {
        find = true;
        &text[c.end()..]
    } else {
        return Err(HELP);
    };
    let (target, body, asked) = if open {
        (rest.trim_end_matches(['.', '!', '?']), "", false)
    } else {
        parts(rest)?
    };
    let mut target = target.trim();
    if body.is_empty() && !target.starts_with('@') {
        target = target.trim_end_matches(['.', '!', '?']);
    }
    // “Find Lars, then send a message” describes a single addressee.
    // A search alone never means send.
    if find {
        let compose = pattern!(
            r"[ ,]+(?:(?:and then|and|then|og så|og|så|deretter),? +)?",
            r"(?P<verb>sende?|write|skrive?|draft|compose) +",
            message!(),
            r"$"
        )
        .captures(target)
        .ok_or(HELP)?;
        if let Some(x) = compose.name("service") {
            bind(x.as_str())?;
        }
        send = compose["verb"].to_lowercase().starts_with("send");
        target = target[..compose.get(0).unwrap().start()].trim_end();
    }
    let destination = pattern!(destination!(), r"$");
    // The service can come either before or after the message noun in
    // "send Alex on Teams a message". Never discard conflicting destinations.
    let mut destination_seen = false;
    if let Some(c) = destination.captures(target) {
        bind(&c[1])?;
        target = target[..c.get(0).unwrap().start()].trim_end();
        destination_seen = true;
    }
    if person_first {
        let suffix = pattern!(r" +", message!(), r"$")
            .captures(target)
            .ok_or(HELP)?;
        if let Some(x) = suffix.name("service") {
            bind(x.as_str())?;
        }
        target = target[..suffix.get(0).unwrap().start()].trim_end();
        if !destination_seen && let Some(c) = destination.captures(target) {
            bind(&c[1])?;
            target = target[..c.get(0).unwrap().start()].trim_end();
        }
    }
    if find && app.is_none() {
        return Err(HELP);
    }
    let recipient = target.split_whitespace().collect::<Vec<_>>().join(" ");
    if !valid_name(&recipient) {
        return Err(HELP);
    }
    Ok(Head {
        app,
        recipient,
        send,
        open,
        ask: ask || asked,
        body,
    })
}

// A speech model can split a product name or miss one letter. Only offer
// an editable correction for the current app and an otherwise valid draft.
// This is deliberately outside parse(): it can never authorize a send.
pub(crate) fn review_spoken_app(text: &str, process: &str) -> Option<String> {
    let active = Channel::active(process)?;
    let product = match active {
        Channel::Teams => "Teams",
        Channel::Mattermost => "Mattermost",
        Channel::Battle => "Battle.net",
        Channel::Other => return None,
    };
    if text.len() > 1200 || !matches(text) || head(text).is_ok() {
        return None;
    }
    // Only the product in an explicit app slot can be replaced. A split
    // Teams name can start with a single spoken letter ("T hams").
    let candidate = pattern!(
        r" +",
        location!(),
        r"(?:(?:microsoft|ms) +)?",
        r"((?:t|te|tea)[ .‐‑–—-]+[a-z]{2,5}|[a-z][a-z.‐‑–—-]{2,14})\b"
    );
    let token = candidate.captures(text)?.get(1)?;
    let key = |word: &str| {
        word.replace([' ', '-', '.', '‐', '‑', '–', '—'], "")
            .to_ascii_lowercase()
    };
    let heard = key(token.as_str());
    let wanted = key(product);
    // A single spoken initial followed by a vowel and "ms" can lose the
    // vowel pair. Never match an unsplit name such as "Toms".
    let split_vowel =
        active == Channel::Teams && pattern!(r"^t[ .‐‑–—-]+[aeiou]ms$").is_match(token.as_str());
    if !heard.is_ascii()
        || !split_vowel && heard != wanted && !one_letter_apart(heard.as_bytes(), wanted.as_bytes())
    {
        return None;
    }
    let mut edit = text.to_owned();
    edit.replace_range(token.range(), product);
    let draft = head(&edit).ok()?;
    if draft.app != Some(active)
        || draft.ask
        || draft.open
        || draft.send
        || token.start() + product.len() > edit.trim_end().len().checked_sub(draft.body.len())?
    {
        return None;
    }
    literal(draft.body, false).ok()?;
    Some(edit)
}

fn one_letter_apart(left: &[u8], right: &[u8]) -> bool {
    let (short, long) = if left.len() < right.len() {
        (left, right)
    } else {
        (right, left)
    };
    let common = short.iter().zip(long).take_while(|(a, b)| a == b).count();
    match long.len() - short.len() {
        0 => common < long.len() && short[common + 1..] == long[common + 1..],
        1 => short[common..] == long[common + 1..],
        _ => false,
    }
}

pub(super) fn parse(text: &str) -> Result<Request, &'static str> {
    let Head {
        app,
        recipient,
        send,
        open,
        ask,
        body,
    } = head(text)?;
    // Only a verbatim question can enter the direct path. In particular,
    // "ask him whether..." must never send those third-person words.
    if ask && !body.starts_with(['«','“','"','‘','\'']) && (!pattern!(
        r"^(?:hva|hvem|når|hvordan|hvor|hvorfor|hvilke[ntr]?|(?:er|har|kan|vil|kommer|blir|skal) du|",
        r"how|what|why|when|where|who|which|(?:are|will|would|have|do|could|can) you)\b"
    ).is_match(body) || !pattern!(r"\b(?:du|deg|you|your)\b").is_match(body)) {
        return Err(UNCLEAR);
    }
    let body = if open {
        None
    } else {
        Some(literal(body, send)?.to_owned())
    };
    Ok(Request {
        app,
        recipient,
        body,
        send,
    })
}

// Indirect speech is only ever used to fill the editable command bar. The
// sender requires a separate submission of the actual words, including the
// destination. Ambiguous changes of subject or intent get no rewrite.
fn question(body: &str) -> Option<String> {
    let words=pattern!(
        r"^(?:om +(?:han|hun|ho|hen|de|du) +(?P<no>har|er|kan|vil|skal|blir|kommer|ønsker|trenger|får|rekker|må|hadde|kunne)|",
        r"(?:if|whether) +(?:he|she|they|you) +(?P<en>has|have|is|are|can|will|would|should|could|does|do|plans?|wants?|needs?)) +(?P<tail>.+)$"
    ).captures(body.trim_end_matches(['?','.','!',' ']))?;
    let tail = &words["tail"];
    let ambiguous = if words.name("no").is_some() {
        pattern!(r"\b(?:han|hun|henne|ham|de|jeg|meg|du|ikke|aldri|eller|og|deretter|hvis)\b")
            .is_match(tail)
    } else {
        pattern!(r"\b(?:he|she|they|him|her|them|me|i|you|not|never|or|and|then|unless|if)\b")
            .is_match(tail)
    };
    if ambiguous || tail.contains(['.', '!', '?', ';', ':']) {
        return None;
    }
    let start = if let Some(no) = words.name("no") {
        format!("{} du", no.as_str().to_lowercase())
    } else {
        match words["en"].to_lowercase().as_str() {
            "has" | "have" => "do you have".into(),
            "is" | "are" => "are you".into(),
            "do" | "does" => "do you".into(),
            "wants" | "want" => "do you want".into(),
            "needs" | "need" => "do you need".into(),
            "plans" | "plan" => "do you plan".into(),
            verb => format!("{verb} you"),
        }
    };
    let mut letters = start.chars();
    let result = format!(
        "{}{} {tail}?",
        letters.next()?.to_uppercase(),
        letters.as_str()
    );
    literal(&result, true).ok()?;
    Some(result)
}

pub(super) fn suggest(
    text: &str,
    active: Option<Channel>,
    detached: impl FnOnce(&str) -> Option<String>,
) -> Option<String> {
    let Head {
        app,
        mut recipient,
        send,
        open,
        ask,
        body,
    } = head(text).ok()?;
    if open || app == Some(Channel::Other) {
        return None;
    }
    let mut destination = app.or(active);
    let words = if body.is_empty() {
        if ask {
            return None;
        }
        String::new()
    } else if ask && pattern!(r"^(?:om|if|whether)\b").is_match(body) {
        question(body)?
    } else if destination.is_none() {
        // The user supplied a literal, but an unrequested app switch still
        // needs a fresh submission with an explicit destination.
        parse(text).ok()?.body?
    } else {
        return None;
    };
    if destination.is_none() && !recipient.starts_with('@') {
        let full = detached(&recipient)?;
        if !super::person(&full) || !super::same_person(&full, &recipient) {
            return None;
        }
        recipient = full;
        destination = Some(Channel::Battle);
    }
    let channel = destination?;
    if !valid_name(&recipient) || recipient.starts_with('@') && channel != Channel::Mattermost {
        return None;
    }
    let label = match channel {
        Channel::Teams => "Teams",
        Channel::Mattermost => "Mattermost",
        Channel::Battle => "Battle.net",
        Channel::Other => return None,
    };
    let norwegian =
        pattern!(r"\b(?:til|spør(?:re)?|skriv(?:e)?|melding|beskjed|høre?)\b").is_match(text);
    let verb = match (norwegian, send) {
        (true, true) => "send til",
        (true, false) => "skriv til",
        (false, true) => "send to",
        (false, false) => "write to",
    };
    let mut edit = format!("{label}, {verb} {recipient}: ");
    if !words.is_empty() {
        edit.push_str(&format!("«{words}»"));
        // The canonical request must preserve all fields exactly. This also
        // rules out ambiguous body boundaries and accidental extra clauses.
        let check = parse(&edit).ok()?;
        if check.send != send
            || check.app != destination
            || check.recipient != recipient
            || check.body.as_deref() != Some(words.as_str())
        {
            return None;
        }
    }
    (edit.encode_utf16().count() <= 600 && edit.trim() != text.trim()).then_some(edit)
}
