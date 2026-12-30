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

macro_rules! app {
    () => { r"(?:battle[ .]?net|bnet|(?:(?:microsoft|ms) +)?teams|matter *most|slack|discord|whatsapp|signal|telegram|gmail|outlook|e-?(?:mail|post))" };
}
macro_rules! location {
    () => {
        r"(?:in|on|via|using|i|på) +"
    };
}
macro_rules! message {
    () => { r"(?:(?:a|the|en|ei) +)?(?:(?:direct|private|direkte|privat) +)?(?:message|dm|melding|direktemelding|beskjed)" };
}

fn channel(name: &str) -> Channel {
    match name.replace([' ', '.'], "").to_lowercase().as_str() {
        "teams" | "msteams" | "microsoftteams" => Channel::Teams,
        "mattermost" => Channel::Mattermost,
        "battlenet" | "bnet" => Channel::Battle,
        _ => Channel::Other,
    }
}

fn courtesy(text: &str) -> &str {
    let lead = pattern!(
        r"^(?:(?:hey|hei|hello) +glide[,!]? +)?(?:(?:please|vennligst),? +)?(?:(?:can|could|would|will) +you +|(?:kan|kunne|vil) +du +)?(?:(?:please|vennligst|vær så snill(?: å)?),? +)?"
    );
    text[lead.find(text).unwrap().end()..].trim_start()
}

fn prefix(text: &str) -> (Option<Channel>, &str) {
    let text = courtesy(text);
    if let Some(c) = pattern!(
        r"^(?:(?:open|launch|switch to|go to|in|on|start|åpne|gå til|bytt til|i|på) +)?(",
        app!(),
        r")\b[ ,.:]*(?:(?:and then|and|then|og så|og deretter|og|så|deretter),? +)?"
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
    // Keep mail compose, generic dictation, local help and button presses
    // under their own handlers, even with a chat in the foreground.
    if pattern!(
        r"^(?:ask|spør(?:re)?|tell) (?:me|meg|chatgpt|glide|luna|claude)\b|",
        r"^(?:send|sende|write|skrive?|draft|compose) +(?:(?:an?|en|ei|et) +)?(?:(?:new|ny|nytt) +)?(?:e-?mail|e-?post|mail)\b"
    ).is_match(command) {
        return false;
    }
    pattern!(r"^(?:(?:ikke|aldri|do not|don['’]?t|never) +)?(?:sende?|(?:direct +)?message|dm|text|tell|ask|spør(?:re)?|reply|",
        r"(?:write|skrive?|draft|compose) +(?:(?:to|til)\b|", message!(),r"\b)|(?:open|show|find|åpne|vis|finn) +(?:the +)?(?:chat(?:ten)?|samtalen) +(?:with|med))\b").is_match(command)
        || pattern!(r"\b(?:message|dm|melding|direktemelding|beskjed) +(?:til|to)\b").is_match(text)
        || app.is_some() && pattern!(r"\b(?:find|finn|sende?|message|melding|dm|skrive?|write|compose|draft)\b").is_match(command)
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

// An unmarked comma or pause can separate two people. Only an unambiguous
// greeting, quotation or explicit separator can end an automatic send target.
fn parts(text: &str) -> (&str, &str, bool) {
    let split = pattern!(
        r" +[-–—] +|[–—]|: *|[ ,]+(?:(?:and|og) +)?(?:say(?:ing)?|that says|with the text|si(?: at)?|med teksten|som sier|",
        r"(?P<ask>ask(?:ing)?|spør(?:re)?|høre?)(?: +(?:ham|han|henne|him|her|them))?)\b[ ,:]*|",
        r#"[ ,]+(?P<quote>["“«‘'])|(?:[,.] *| +)(?P<word>if|whether|om|hei|hallo|kommer du|kan du|er du|blir du|hva|hvordan|takk|hi|hello|hey|can you|are you|will you|what|how|thanks)\b"#
    );
    let Some(found) = split.captures(text) else {
        return (text, "", false);
    };
    let whole = found.get(0).unwrap();
    let body = found
        .name("word")
        .or_else(|| found.name("quote"))
        .map_or(whole.end(), |m| m.start());
    (
        text[..whole.start()].trim_end_matches([' ', ',']),
        text[body..].trim(),
        found.name("ask").is_some(),
    )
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
            send && pattern!(
                r"\b(?:cancel|never mind|hold on|wait|stop|not|no|don['’]?t|never|instead|unless|only if|if he|if she|if they|",
                r"ikke|nei|aldri|vent|avbryt|stopp|glem det|i stedet|isteden|bare hvis|hvis han|hvis hun|hvis de|",
                r"sende?|message|dm|forward|submit|videresend)\b|\b(?:and|then|og|så|deretter),? +(?:open|click|delete|press|share|write|tell|ask|skriv|åpne|klikk|slett|trykk|del|spør(?:re)?)\b|",
                r"[ ,]+", location!(),app!(),r"[.!?]*$"
            ).is_match(body) {return Err(UNCLEAR)}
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
        r"^(?:open|show|find|åpne|vis|finn) +(?:the +)?(?:chat(?:ten)?|samtalen) +(?:with|med) +"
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
    let rest = if let Some(c) = open_chat.find(text) {
        open = true;
        &text[c.end()..]
    } else if let Some(c) = pattern!(r"^(?:ask|spør(?:re)?) +").find(text) {
        ask = true;
        &text[c.end()..]
    } else if let Some(c) = addressed.captures(text) {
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
        parts(rest)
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
        send = compose["verb"].to_lowercase().starts_with("send");
        target = target[..compose.get(0).unwrap().start()].trim_end();
    }
    let destination = pattern!(
        r"[ ,]+(?:(?:one of the people|en av personene) +)?",
        location!(),
        r"(",
        app!(),
        r")$"
    );
    if let Some(c) = destination.captures(target) {
        bind(&c[1])?;
        target = target[..c.get(0).unwrap().start()].trim_end();
    }
    if find && app.is_none() {
        return Err(HELP);
    }
    if person_first {
        let suffix = pattern!(r" +", message!(), r"$").find(target).ok_or(HELP)?;
        target = target[..suffix.start()].trim_end();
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
