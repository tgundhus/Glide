//! Explicit Calculator requests use the same decimal arithmetic as local answers.
//! Only a canonical key sequence crosses the executor boundary, never dictation.
use crate::{
    catalog::{App, Catalog, Target, windows_live},
    executor::Executor,
    plan::arithmetic::{self, Calculation},
    screen::{self, View, require},
    workflow,
};
use regex::Regex;
use serde_json::json;
use std::{
    sync::{
        LazyLock,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{E_FAIL, HANDLE},
        Storage::Packaging::Appx::GetPackageFamilyName,
        UI::Accessibility::{TreeScope_Descendants, UIA_AutomationIdPropertyId},
    },
    core::{Owned, PWSTR, Result as Read},
};
use windows_sys::Win32::Globalization::{GetLocaleInfoEx, LOCALE_SDECIMAL, LOCALE_STHOUSAND};

const PACKAGE: &str = "Microsoft.WindowsCalculator_8wekyb3d8bbwe";
const STOPPED: &str = "Stopped.";
const CHANGED: &str = "Calculator is no longer in front.";

fn request(text: &str) -> Option<Calculation> {
    if text.len() > 320 || text.chars().any(char::is_control) {
        return None;
    }
    let text = text
        .trim()
        .trim_matches(['"', '“', '”'])
        .trim_end_matches(['?', '.', '!', ' '])
        .trim_matches(['"', '“', '”']);
    if !(3..=120).contains(&text.encode_utf16().count()) {
        return None;
    }
    static LEAD: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
        r"(?i)^(?:(?:(?:hey |hei )?glide|please|vennligst|(?:can|could|would|will) you|(?:kan|kunne|vil) du),? ){0,3}",
        r"(?:(?:open|start|use|bruk|åpne) (?:the )?(?:windows )?(?:calculator|kalkulator(?:en)?) (?:and|to|og|til å) ",
        r"(?:(?:calculate|compute|work out|regne? ut|beregn|kalkuler) )?|",
        r"(?:calculate|compute|work out|regne? ut|beregn|kalkuler) |",
        r"(?:in|on|with|i|på|med) (?:the )?(?:windows )?(?:calculator|kalkulator(?:en)?),? ",
        r"(?:(?:calculate|compute|regne? ut|beregn) )?)"
    )).unwrap()
    });
    let start = LEAD.find(text)?.end();
    arithmetic::calculate(&text[start..], Some(&text[..start]))
}

pub fn matches(text: &str) -> bool {
    request(text).is_some()
}

// Read the user's actual decimal separator. Matching digits alone would treat
// −1.23, 1.23 and 123 as identical.
fn separator(kind: u32) -> Option<char> {
    let mut value = [0u16; 4];
    // SAFETY: A null locale selects the current user's locale. The count is in UTF-16 units.
    let length = unsafe {
        GetLocaleInfoEx(
            std::ptr::null(),
            kind,
            value.as_mut_ptr(),
            value.len() as i32,
        )
    };
    if length != 2 {
        return None;
    }
    char::from_u32(value[0] as u32)
}

// Scale to the same ten decimal places as the local result, rounding ties to even.
// Use a bounded integer rather than floating-point or prefix equality.
fn scaled(text: &str, decimal: char, group: char) -> Option<i128> {
    if text.len() > 384 || decimal == group || !matches!(decimal, '.' | ',') {
        return None;
    }
    let first = text.find(|c: char| c.is_ascii_digit())?;
    let prefix = text[..first].trim_end();
    if prefix.ends_with(['.', ',']) {
        return None;
    }
    let negative = prefix.ends_with(['-', '−'])
        || prefix.split_whitespace().next_back().is_some_and(|word| {
            matches!(
                word.to_lowercase().as_str(),
                "minus" | "negative" | "negativ"
            )
        });
    let number = text[first..].trim_end();
    let (whole, fraction) = match number.split_once(decimal) {
        Some((_, "")) => return None,
        Some(parts) => parts,
        None => (number, ""),
    };
    let mut parts =
        whole.split(|c: char| c == group || (group.is_whitespace() && c.is_whitespace()));
    let leading = parts.next()?;
    if leading.is_empty() || leading.len() > 24 || !leading.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let mut digits = leading.to_owned();
    for part in parts {
        if leading.len() > 3 || part.len() != 3 || !part.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        digits.push_str(part);
    }
    if digits.len() > 24 || !fraction.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let mut value = digits.parse::<i128>().ok()?;
    let mut rest = fraction.bytes();
    for _ in 0..10 {
        value = value * 10 + i128::from(rest.next().unwrap_or(b'0') - b'0');
    }
    if let Some(next) = rest.next()
        && (next > b'5' || next == b'5' && (value % 2 != 0 || rest.any(|c| c != b'0')))
    {
        value += 1;
    }
    Some(if negative { -value } else { value })
}

fn pin(pid: u32) -> Option<Owned<HANDLE>> {
    let (handle, _) = windows_live::image(pid)?;
    let mut family = [0u16; 128];
    let mut size = family.len() as u32;
    // SAFETY: This process is pinned. The OS receives the capacity including the terminator.
    unsafe { GetPackageFamilyName(*handle, &mut size, Some(PWSTR(family.as_mut_ptr()))) }
        .ok()
        .ok()?;
    let name = family.get(..size as usize)?.strip_suffix(&[0])?;
    name.iter()
        .copied()
        .eq(PACKAGE.encode_utf16())
        .then_some(handle)
}

#[derive(Clone, Copy)]
struct Expected {
    owner: u32,
    value: i128,
    decimal: char,
    group: char,
}

// Calculator can live in ApplicationFrameHost. Its result must still be owned
// by the verified packaged Calculator process before and after the one action.
fn display(view: &View, expected: Option<Expected>) -> Read<u32> {
    // SAFETY: screen::observe owns this MTA and verifies the root before and after this read.
    unsafe {
        let filter = view
            .client
            .CreatePropertyCondition(UIA_AutomationIdPropertyId, &"CalculatorResults".into())?;
        let elements = view.root.FindAll(TreeScope_Descendants, &filter)?;
        require(elements.Length()? == 1)?;
        let result = elements.GetElement(0)?;
        let pid = result.CurrentProcessId()? as u32;
        require(
            pid != 0
                && !result.CurrentIsOffscreen()?.as_bool()
                && !result.CurrentIsPassword()?.as_bool(),
        )?;
        let _pin = pin(pid).ok_or(E_FAIL)?;
        if let Some(expected) = expected {
            require(pid == expected.owner)?;
            let label = result.CurrentName()?;
            require(label.len() <= 128)?;
            let name = String::from_utf16(&label).map_err(|_| E_FAIL)?;
            require(scaled(&name, expected.decimal, expected.group) == Some(expected.value))?;
        }
        Ok(pid)
    }
}

fn wait(
    app: &App,
    target: &Target,
    expected: Option<Expected>,
    stop: &AtomicBool,
) -> Result<u32, String> {
    let until = Instant::now() + Duration::from_millis(if expected.is_some() { 750 } else { 1800 });
    loop {
        if stop.load(Ordering::Acquire) {
            return Err(STOPPED.into());
        }
        if !app.matches(target) {
            return Err(CHANGED.into());
        }
        let remaining = until.saturating_duration_since(Instant::now()).as_millis() as u64;
        if remaining == 0 {
            return Err(if expected.is_some() {
                "I couldn’t verify Calculator’s result. Check its display."
            } else {
                "I couldn’t find the Calculator display. Switch to Standard mode."
            }
            .into());
        }
        if let Ok(pid) =
            screen::observe(target.window, target.pid, remaining.min(500), move |view| {
                display(view, expected)
            })
        {
            if stop.load(Ordering::Acquire) {
                return Err(STOPPED.into());
            }
            if !app.matches(target) {
                return Err(CHANGED.into());
            }
            return Ok(pid);
        }
        thread::sleep(Duration::from_millis(35));
    }
}

pub fn run(
    text: &str,
    origin: (isize, u32),
    apps: &Catalog,
    helper: &mut Executor,
    stop: &AtomicBool,
) -> Result<String, String> {
    let sum = request(text).ok_or("Ask for a single calculation.")?;
    let answer = sum.to_string();
    let mut perform = || -> Result<(), String> {
        if stop.load(Ordering::Acquire) {
            return Err(STOPPED.into());
        }
        let app = apps
            .resolve("calculator")
            .ok_or("I couldn’t find Calculator.")?;
        let value =
            scaled(&sum.result, '.', ',').ok_or("The result is outside Calculator’s range.")?;
        let decimal = separator(LOCALE_SDECIMAL)
            .filter(|c| matches!(*c, '.' | ','))
            .ok_or("I couldn’t verify the local decimal separator.")?;
        let group = separator(LOCALE_STHOUSAND).unwrap_or('\0');
        let target = workflow::open(&app, None, origin, apps, helper, stop)?;
        let owner = wait(&app, &target, None, stop)?;
        let _pin = pin(owner).ok_or(CHANGED)?;
        let expected = Expected {
            owner,
            value,
            decimal,
            group,
        };
        // Never retry an action after a partial result. Only re-read its display.
        helper.execute(
            json!({"calculate":{"window":target.window,"pid":target.pid,"keys":sum.keys()}}),
            stop,
        )?;
        wait(&app, &target, Some(expected), stop)?;
        Ok(())
    };
    match perform() {
        Ok(()) => Ok(answer),
        Err(_) if stop.load(Ordering::Acquire) => Err(STOPPED.into()),
        Err(reason) => Err(format!("{answer}\n{reason}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grouped_amounts_require_the_connectors_and_percent_units_to_agree() {
        for (lead, expression) in [
            ("Calculate", "Add 1,200 og 5"),
            ("Regn ut", "Trekk 5 from 1,200"),
            ("Regn ut", "Legg sammen to to 1,200"),
            ("Calculate", "Divide 1,200 på 5"),
            ("Regn ut", "Gang 1,200 with 5"),
            ("Calculate", "What is 5 prosent of 1,200?"),
            ("Regn ut", "Hva er 5 percent av 1,200?"),
            ("Regn ut", "Hva er 5 per cent av 1,200?"),
        ] {
            assert!(crate::plan::parse(expression).is_none(), "{expression}");
            assert!(
                request(&format!("{lead} {expression}")).is_none(),
                "{expression}"
            );
        }
        for (lead, expression, keys) in [
            ("Calculate", "Add 1,200 to five", "1200+5="),
            ("Regn ut", "Legg sammen 1,200 og to", "1.2+2="),
            ("Regn ut", "5 prosent av 1,200", "1.2*0.05="),
            ("Calculate", "5 per cent of 1,200", "1200*0.05="),
            ("Calculate", "Add 12 og 5", "12+5="),
        ] {
            let calculation = request(&format!("{lead} {expression}")).unwrap();
            assert_eq!(calculation.keys(), keys, "{expression}");
            assert_eq!(
                crate::plan::parse(expression),
                Some(vec![crate::plan::Step::Answer(calculation.to_string())]),
                "{expression}"
            );
        }
    }

    #[test]
    fn spelled_operands_disambiguate_grouped_amounts_without_confusing_prepositions() {
        for mixed in [
            "Calculate 1,200 + fem",
            "Regn ut 1,200 + five",
            "Compute 1,200 + to",
        ] {
            assert!(request(mixed).is_none(), "{mixed}");
        }
        assert_eq!(
            request("Calculate add 1,200 to five").unwrap().keys(),
            "1200+5="
        );
        assert_eq!(request("Regn ut 1,200 + to").unwrap().keys(), "1.2+2=");
        for (query, expected) in [
            ("1,200 minus five", "1200 − 5 = 1195"),
            ("1,200 minus fem", "1.2 − 5 = -3.8"),
        ] {
            assert_eq!(
                crate::plan::parse(query),
                Some(vec![crate::plan::Step::Answer(expected.into())])
            );
        }
        assert!(crate::plan::parse("1,200 minus 5").is_none());
    }

    #[test]
    fn grouped_amounts_keep_the_same_magnitude_in_local_answers_and_calculator_keys() {
        for (spoken, question, keys, answer) in [
            (
                "Calculate 1,200 + 5.",
                "What is 1,200 + 5?",
                "1200+5=",
                "1200 + 5 = 1205",
            ),
            (
                "Regn ut 1,200 + 5.",
                "Hva er 1,200 + 5?",
                "1.2+5=",
                "1.2 + 5 = 6.2",
            ),
            (
                "Calculate 5 percent of 1,234.50.",
                "What is 5 percent of 1,234.50?",
                "1234.5*0.05=",
                "1234.5 × 0.05 = 61.725",
            ),
            (
                "Calculate subtract 50 from 1,500.",
                "Subtract 50 from 1,500.",
                "1500-50=",
                "1500 − 50 = 1450",
            ),
        ] {
            let calculation = request(spoken).unwrap_or_else(|| panic!("{spoken}"));
            assert_eq!(calculation.keys(), keys);
            assert_eq!(calculation.to_string(), answer);
            assert_eq!(
                crate::plan::parse(question),
                Some(vec![crate::plan::Step::Answer(answer.into())])
            );
        }
        for ambiguous in [
            "Calculate 1,200 pluss 5",
            "Calculate 1,200 + 2,5",
            "Calculate 1,23,456 + 2",
        ] {
            assert!(request(ambiguous).is_none(), "{ambiguous}");
        }
        assert!(crate::plan::parse("1,200 + 5").is_none());
    }

    #[test]
    fn calculator_canonicalizes_explicit_requests_only() {
        for (text, sequence, answer) in [
            ("Calculate 12 times 8.", "12*8=", "12 × 8 = 96"),
            (
                "Use the calculator to add 45 and 55.",
                "45+55=",
                "45 + 55 = 100",
            ),
            (
                "Open the calculator and calculate 144 divided by 12.",
                "144/12=",
                "144 ÷ 12 = 12",
            ),
            ("Calculate 7 x 6.", "7*6=", "7 × 6 = 42"),
            (
                "Calculate 15 percent of 200.",
                "200*0.15=",
                "200 × 0.15 = 30",
            ),
            ("Calculate subtract 5 from 20.", "20-5=", "20 − 5 = 15"),
            ("Kan du regne ut 12 ganger åtte?", "12*8=", "12 × 8 = 96"),
            (
                "Åpne kalkulator og regn ut 2,5 pluss 1.",
                "2.5+1=",
                "2.5 + 1 = 3.5",
            ),
            (
                "I kalkulatoren, hva er 4 delt på 3?",
                "4/3=",
                "4 ÷ 3 = 1.3333333333",
            ),
        ] {
            let sum = request(text).unwrap_or_else(|| panic!("{text}"));
            assert_eq!(sum.keys(), sequence);
            assert_eq!(sum.to_string(), answer);
        }
        for text in [
            "What is 12 times 8?",
            "Open Calculator and Notepad",
            "3 - 2",
            "Calculate 4 / 0",
            "Calculate 5+7 then send",
            "Write to Jo: calculate 2+2",
            "Calculate 3=4",
            "Calculate 1+2\n",
        ] {
            assert!(!matches(text), "{text}");
        }
    }

    #[test]
    fn localized_readback_checks_scale_sign_and_rounding() {
        let us = |s| scaled(s, '.', ',');
        let no = |s| scaled(s, ',', '\u{a0}');
        assert_eq!(us("Display is 1,234.50"), Some(12345 * 1_000_000_000));
        assert_eq!(no("Visningen er 1\u{202f}234,50"), us("1234.5"));
        assert_eq!(us("Display is −2.5"), Some(-25_000_000_000));
        assert_ne!(us("Display is −2.5"), us("2.5"));
        assert_ne!(us("1.23"), us("123"));
        assert_ne!(us("1234567891"), us("1234567899"));
        assert_eq!(us("Display is 0.33333333333333333"), us("0.3333333333"));
        assert_eq!(us("0.00000000005"), Some(0));
        assert_eq!(us("0.00000000015"), Some(2));
        for text in [
            "Display is 1,23",
            "Display is 3e10",
            "1.2.3",
            "Error",
            "123 = 123",
        ] {
            assert_eq!(us(text), None);
        }
    }
}
