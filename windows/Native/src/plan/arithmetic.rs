//! Exact decimal arithmetic for a single local question. Requests to open
//! Calculator stay with the route that verifies the application's display.
use super::{LazyLock, Regex};

// Keep the number and its language together. In "add 1,200 to five"
// the preposition is English, while "to" as an operand means two.
fn named_number(text: &str) -> Option<(i128, bool)> {
    const NAMES: &[(&str, &str, i128)] = &[
        ("zero", "null", 0),
        ("one", "en", 1),
        ("two", "to", 2),
        ("three", "tre", 3),
        ("four", "fire", 4),
        ("five", "fem", 5),
        ("six", "seks", 6),
        ("seven", "sju", 7),
        ("seven", "syv", 7),
        ("eight", "åtte", 8),
        ("nine", "ni", 9),
        ("ten", "ti", 10),
        ("eleven", "elleve", 11),
        ("twelve", "tolv", 12),
        ("twenty", "tjue", 20),
        ("fifty", "femti", 50),
        ("hundred", "hundre", 100),
    ];
    NAMES
        .iter()
        .find_map(|&(en, no, value)| (text == en || text == no).then_some((value, text == en)))
}

fn number(text: &str) -> Option<(i128, i128)> {
    if !text.as_bytes().first()?.is_ascii_digit() {
        return Some((named_number(text)?.0, 1));
    }
    if !re!(r"^[0-9]{1,12}(?:[.,][0-9]{1,6})?$").is_match(text) {
        return None;
    }
    let places = text
        .split_once(['.', ','])
        .map_or(0, |(_, fraction)| fraction.len());
    let value = text.replace(['.', ','], "").parse().ok()?;
    Some((value, 10_i128.pow(places as u32)))
}

// “1,200” can mean 1200 in English or 1.2 in Norwegian. Require language
// evidence from the complete request before accepting a grouped amount.
fn operands(left: &str, right: &str, cues: &[&str]) -> Option<[(i128, i128); 2]> {
    let grouped = |s: &str| {
        s.contains(',') && re!(r"^[1-9][0-9]{0,2}(?:,[0-9]{3})+(?:\.[0-9]{1,6})?$").is_match(s)
    };
    if grouped(left) || grouped(right) {
        // Scan only the non-operand parts so "to" as a number cannot
        // be mistaken for the English connector in "add ... to ...".
        let language = named_number(left)
            .or_else(|| named_number(right))
            .map(|(_, english)| english);
        let english = language == Some(true) || cues.iter().any(|s| re!(
            r"\b(?:calculator|calculate|compute|work out|what|whats|how|plus|times|by|of|per ?cent|add|sum|subtract|multiply|divide|and|to|from|with)\b"
        ).is_match(s));
        let norwegian = language == Some(false) || cues.iter().any(|s| re!(
            r"\b(?:kalkulator(?:en)?|regne? ut|beregn|kalkuler|hva|hvor|pluss|ganger?|delt|dividert|av|prosent|legg|trekk|gang|del|og|fra|med|på)\b"
        ).is_match(s));
        if english == norwegian {
            return None;
        }
        if english {
            let parse = |s: &str| {
                if !s.contains(',') {
                    number(s)
                } else if grouped(s) {
                    number(&s.replace(',', ""))
                } else {
                    None
                }
            };
            return Some([parse(left)?, parse(right)?]);
        }
    }
    Some([number(left)?, number(right)?])
}

// Generate at most ten decimals without scaling the entire numerator.
fn decimal(value: i128, unit: i128) -> String {
    let mut whole = value.abs() / unit;
    let mut rest = value.abs() % unit;
    let mut frac = 0;
    for _ in 0..10 {
        rest *= 10;
        frac = frac * 10 + rest / unit;
        rest %= unit;
    }
    if rest * 2 > unit || (rest * 2 == unit && frac % 2 == 1) {
        frac += 1;
        if frac == 10_000_000_000 {
            whole += 1;
            frac = 0;
        }
    }
    let sign = if value < 0 && (whole != 0 || frac != 0) {
        "-"
    } else {
        ""
    };
    format!("{sign}{whole}.{frac:010}")
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_owned()
}

pub(crate) struct Calculation {
    left: String,
    operator: char,
    right: String,
    pub(crate) result: String,
}

impl Calculation {
    pub(crate) fn keys(&self) -> String {
        format!("{}{}{}=", self.left, self.operator, self.right)
    }
}

impl std::fmt::Display for Calculation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let symbol = match self.operator {
            '*' => '×',
            '/' => '÷',
            '-' => '−',
            symbol => symbol,
        };
        write!(f, "{} {symbol} {} = {}", self.left, self.right, self.result)
    }
}

pub(super) fn answer(text: &str) -> Option<String> {
    Some(calculate(text, None)?.to_string())
}

pub(crate) fn calculate(text: &str, lead: Option<&str>) -> Option<Calculation> {
    if text.len() > 160 {
        return None;
    }
    let lower = text.to_lowercase();
    let ask = re!(
        r"^(?:what is |what['’]s |whats |how much is |how many is |hva er |hva blir |hvor mye er )?"
    )
    .find(&lower)?;
    let body = &lower[ask.end()..];
    let (left, operator, right) = if let Some(m) = re!(
        r"^([a-zå]+|[0-9.,]+) *(plus|\+|pluss|minus|-|−|times|multiplied by|x|\*|×|ganger|gange|divided by|over|/|÷|delt på|dividert med|(?:%|percent|per cent|prosent) (?:of|av)) *([a-zå]+|[0-9.,]+)$"
    ).captures(body) {
        // A bare ratio, score or dimension isn't an instruction to calculate.
        if lead.is_none() && ask.is_empty() && matches!(&m[2], "-" | "/" | "x") {
            return None;
        }
        let cues = [lead.unwrap_or_default(), ask.as_str(), &m[2]];
        let [left, right] = operands(&m[1], &m[3], &cues)?;
        match &m[2] {
            "plus" | "+" | "pluss" => (left, '+', right),
            "minus" | "-" | "−" => (left, '-', right),
            "divided by" | "over" | "/" | "÷" | "delt på" | "dividert med" => (left, '/', right),
            "times" | "multiplied by" | "x" | "*" | "×" | "ganger" | "gange" => (left, '*', right),
            _ => (right, '*', (left.0, left.1 * 100)),
        }
    } else {
        let m = re!(
            r"^(add|sum|subtract|multiply|divide|legg sammen|trekk|gang|del) ([a-zå]+|[0-9.,]+) (and|to|plus|from|by|with|og|fra|med|på) ([a-zå]+|[0-9.,]+)$"
        ).captures(body)?;
        let cues = [lead.unwrap_or_default(), ask.as_str(), &m[1], &m[3]];
        let [left, right] = operands(&m[2], &m[4], &cues)?;
        match (&m[1], &m[3]) {
            ("add" | "sum" | "legg sammen", "and" | "to" | "plus" | "og") => (left, '+', right),
            ("subtract" | "trekk", "from" | "fra") => (right, '-', left),
            ("multiply" | "gang", "by" | "with" | "and" | "med" | "og") => (left, '*', right),
            ("divide" | "del", "by" | "på" | "med") => (left, '/', right),
            _ => return None,
        }
    };
    let ((a, u), (b, v)) = (left, right);
    let result = match operator {
        '+' => decimal(a * v + b * u, u * v),
        '-' => decimal(a * v - b * u, u * v),
        '/' if b != 0 => decimal(a * v, b * u),
        '*' => decimal(a * b, u * v),
        _ => return None,
    };
    Some(Calculation {
        left: decimal(a, u),
        operator,
        right: decimal(b, v),
        result,
    })
}
