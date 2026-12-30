//! A fixed vocabulary filtered by the current Start catalog. No shortcut
//! captions, contact names, activity history, or microphone audio are cached.
use crate::{Prefs, catalog::Catalog};
use std::{ffi::CString, sync::Arc};

const PRODUCTS: &[(&str, &[&str])] = &[
    ("Mattermost", &["Mattermost"]),
    ("Teams", &["Microsoft Teams", "Teams"]),
    ("Slack", &["Slack"]),
    (
        "Outlook",
        &["Outlook", "Outlook (new)", "Outlook (classic)"],
    ),
    ("Gmail", &["Gmail"]),
    ("Duet", &["Duet"]),
    ("Dots", &["Dots"]),
    ("GrokBot", &["Grok Bot", "GrokBot"]),
    ("ChatGPT", &["ChatGPT"]),
    ("Claude", &["Claude"]),
    ("Copilot", &["Microsoft Copilot", "Copilot"]),
    ("Grok", &["Grok"]),
    ("Edge", &["Microsoft Edge"]),
];

#[derive(Default, Clone)]
pub(crate) struct Hints(Option<Arc<str>>);

impl Hints {
    pub(crate) fn for_catalog(apps: &Catalog, prefs: &Prefs) -> Self {
        Self::select(prefs.context && !prefs.anonymous, |name| {
            apps.resolve(name)
                .is_some_and(|app| app.name.eq_ignore_ascii_case(name))
        })
    }

    fn select(enabled: bool, installed: impl Fn(&str) -> bool) -> Self {
        if !enabled {
            return Self::default();
        }
        let mut terms = String::new();
        for &(product, aliases) in PRODUCTS {
            if terms.len() + product.len() + 2 > 200 || !aliases.iter().any(|name| installed(name))
            {
                continue;
            }
            if !terms.is_empty() {
                terms.push_str(", ");
            }
            terms.push_str(product);
        }
        Self((!terms.is_empty()).then(|| Arc::from(terms)))
    }

    pub(super) fn prompt(&self, mode: &str) -> Option<CString> {
        let words = self.0.as_deref()?;
        match mode.trim_start_matches("turbo-") {
            "en" => CString::new(format!("Vocabulary. {words}.")).ok(),
            "no" => CString::new(format!("Ordliste. {words}.")).ok(),
            // Keep auto detection independent of any English instruction.
            "auto" => CString::new(format!("{words}.")).ok(),
            _ => None,
        }
    }

    pub(super) fn echoed(&self, text: &str) -> bool {
        let Some(words) = self.0.as_deref() else {
            return false;
        };
        let text = text.trim().trim_end_matches(['.', '!', '?']);
        if text
            .get(..11)
            .is_some_and(|s| s.eq_ignore_ascii_case("vocabulary."))
            || text
                .get(..9)
                .is_some_and(|s| s.eq_ignore_ascii_case("ordliste."))
        {
            return true;
        }
        // Reject a glossary (including a partial echo) instead of dispatching
        // it as dictation or offering it to an AI provider.
        let tokens = text
            .split(|c: char| !c.is_alphanumeric())
            .filter(|s| !s.is_empty());
        let mut count = 0;
        for token in tokens {
            if !words
                .split(", ")
                .any(|word| word.eq_ignore_ascii_case(token))
            {
                return false;
            }
            count += 1;
        }
        count >= 2 || words.eq_ignore_ascii_case(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hints_use_only_fixed_spellings_and_opt_out_before_lookup() {
        let installed = [
            "Microsoft Teams",
            "Grok Bot",
            "Outlook (classic)",
            "Outlook (new)",
            "Private person",
            "Click Send",
        ];
        let hints = Hints::select(true, |name| installed.contains(&name));
        assert_eq!(
            hints.prompt("turbo-no").unwrap().to_str().unwrap(),
            "Ordliste. Teams, Outlook, GrokBot."
        );
        assert_eq!(
            hints.prompt("auto").unwrap().to_str().unwrap(),
            "Teams, Outlook, GrokBot."
        );
        assert!(hints.prompt("fast").is_none());
        assert!(
            Hints::select(false, |_| panic!("catalog accessed"))
                .prompt("en")
                .is_none()
        );
        assert!(Hints::select(true, |_| false).prompt("no").is_none());
        assert!(
            Hints::select(true, |_| true)
                .prompt("en")
                .unwrap()
                .as_bytes()
                .len()
                <= 212
        );
    }

    #[test]
    fn prompt_echoes_cannot_be_commands() {
        let hints = Hints::select(true, |_| true);
        for echo in [
            "Ordliste. Teams.",
            "Vocabulary. Outlook, Slack.",
            "Mattermost, Teams, Slack.",
        ] {
            assert!(hints.echoed(echo));
        }
        assert!(!hints.echoed("Åpne Teams."));
        assert!(!hints.echoed("Teams"));
        assert!(!hints.echoed("Open Slack and then Outlook."));
        assert!(!Hints::default().echoed("Teams"));
    }
}
