//! Exact decimal arithmetic for a single local question. Requests to open
//! Calculator stay with the route that verifies the application's display.
use super::{LazyLock, Regex};

fn number(text: &str) -> Option<(i128, i128)> {
    let named = match text {
        "zero" | "null" => 0,
        "one" | "en" => 1,
        "two" | "to" => 2,
        "three" | "tre" => 3,
        "four" | "fire" => 4,
        "five" | "fem" => 5,
        "six" | "seks" => 6,
        "seven" | "sju" | "syv" => 7,
        "eight" | "åtte" => 8,
        "nine" | "ni" => 9,
        "ten" | "ti" => 10,
        "eleven" | "elleve" => 11,
        "twelve" | "tolv" => 12,
        "twenty" | "tjue" => 20,
        "fifty" | "femti" => 50,
        "hundred" | "hundre" => 100,
        _ => {
            if !re!(r"^[0-9]{1,12}(?:[.,][0-9]{1,6})?$").is_match(text) {
                return None;
            }
            let places = text
                .split_once(['.', ','])
                .map_or(0, |(_, fraction)| fraction.len());
            let value = text.replace(['.', ','], "").parse().ok()?;
            return Some((value, 10_i128.pow(places as u32)));
        }
    };
    Some((named, 1))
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
    Some(calculate(text, false)?.to_string())
}

pub(crate) fn calculate(text: &str, explicit: bool) -> Option<Calculation> {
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
        if !explicit && ask.is_empty() && matches!(&m[2], "-" | "/" | "x") {
            return None;
        }
        let left = number(&m[1])?;
        let right = number(&m[3])?;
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
        let left = number(&m[2])?;
        let right = number(&m[4])?;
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
