//! Separate from unattended sharing. The caller grants one reviewed question
//! for a specific foreground HWND, PID, process and caption fingerprint.
use regex::Regex;
use std::sync::LazyLock;

pub(super) fn eligible(process: &str) -> bool {
    static RESTRICTED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
        r"(?i)^(?:logonui|credentialuibroker|consent|lockapp|windowssecurity|sechealthui|systemsettings|",
        r"keepass.*|1password.*|bitwarden.*|dashlane.*|lastpass.*|nordpass.*|protonpass.*|keeper.*|",
        r"cmd|powershell.*|pwsh|windowsterminal|conhost|regedit|mmc|glide.*|codex.*|chatgpt.*|claude.*|",
        r"explorer|applicationframehost|shellexperiencehost|startmenuexperiencehost|msedgewebview2|",
        r"ms-teams.*|msteams.*|teams|microsoft teams|mattermost|slack|discord.*|battle\.net|whatsapp|",
        r"telegram|signal|skype|zoom.*|phoneexperiencehost|messenger|outlook|olk|thunderbird|hxoutlook|",
        r"winword|excel|onenote|msrdc|mstsc|anydesk|teamviewer.*|torbrowser|tor|rdclient.*)(?:\.exe)?$"
    )).unwrap()
    });
    !process.is_empty() && process.len() <= 96 && !RESTRICTED.is_match(process)
}

// Keep reviewed browser windows and tab verification in sync. This is
// deliberately separate from permission to send a browser shortcut.
pub(super) fn browser_class(process: &str) -> Option<&'static str> {
    match process {
        "chrome" | "brave" | "msedge" | "chromium" | "opera" | "vivaldi" | "arc" => {
            Some("Chrome_WidgetWin_1")
        }
        "firefox" | "librewolf" | "waterfox" | "zen" | "floorp" => Some("MozillaWindowClass"),
        _ => None,
    }
}

pub(super) fn surface(process: &str, class: &str, title: &str) -> bool {
    static PRIVATE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
        r"(?i)inc[oó]gnito|inkognito|inprivate|privat|privée?|guest|gjest|tor window|",
        r"\b(?:passwords?|passord\w*|passkeys?|credentials?|legitimasjonsbehandling\w*|windows[ -](?:security|sikkerhet)|",
        r"keepass\w*|1password|bitwarden|dashlane|lastpass|nordpass|proton pass|keeper security|bankid|",
        r"sign[ -]?in|log[ -]?in|logg[ -]?inn|innlogging\w*|p[åa]logging\w*|verification code|engangskode\w*|security code|passphrase|recovery (?:phrase|code)|",
        r"private key|api key|authentication|two.factor|wallet|credit card|sikkerhetskode|otp|",
        r"google mail|gmail|outlook|inbox|innboks|mattermost|teams|slack|discord|whatsapp|telegram|",
        r"messenger|direct messages?|chatgpt|claude|codex|remote desktop|screen sharing)\b|",
        r"(?:^|[\\/\s])\.env(?:[.\s]|$)"
    )).unwrap()
    });
    if !eligible(process)
        || class.is_empty()
        || class.len() >= 255
        || matches!(
            class,
            "Progman"
                | "WorkerW"
                | "Shell_TrayWnd"
                | "Shell_SecondaryTrayWnd"
                | "#32770"
                | "#32769"
                | "ConsoleWindowClass"
                | "Credential Dialog Xaml Host"
                | "GxWindowClass"
        )
        || title.trim().is_empty() || title.chars().any(|c| {
        c.is_control()
            || matches!(c,
                '\u{200b}'..='\u{200f}'|'\u{2028}'..='\u{202e}'|'\u{2060}'..='\u{2069}'|'\u{feff}'
            )
    }) || PRIVATE.is_match(title)
    {
        return false;
    }
    browser_class(process).is_none_or(|expected| class == expected)
}

// Only an app identifier is forwarded. An unknown or unusually long filename
// cannot become a path, title or arbitrary instruction in the provider prompt.
pub(super) fn metadata(process: &str, build: Option<&str>) -> String {
    let name = if process.len() <= 48
        && process
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        process
    } else {
        "Windows app"
    };
    let mut text = format!("Windows foreground app (untrusted): {name}. Current window only.");
    if let Some(number) = build {
        text.push_str(&format!(" Executable version {number}."));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reviewed_windows_exclude_messages_credentials_and_private_profiles() {
        for name in [
            "ms-teams",
            "Slack",
            "discordcanary",
            "Mattermost",
            "Outlook",
            "WindowsTerminal",
            "cmd",
            "mstsc",
            "1password",
            "KeePassXC",
            "explorer",
            "glide-native",
            "powershell_ise",
            "credentialuibroker",
        ] {
            assert!(!eligible(name), "{name}");
        }
        for title in [
            "",
            "Manual – InPrivate",
            "Inkognito",
            "Logg inn",
            "Innlogging - Microsoft",
            "Pålogging",
            "Pass\u{200b}ord",
            "Logg-inn",
            "Engangskoden",
            "Bruk passordet",
            "Login",
            "Personal - Gmail",
            "Discord",
            "Windows Security",
            "Private browsing",
            "Gjestevindu",
            "BankID",
            "Project .env.local",
        ] {
            assert!(!surface("msedge", "Chrome_WidgetWin_1", title), "{title}");
        }
        assert!(!surface("chrome", "other", "Manual"));
        assert!(!surface("other", "WorkerW", "Manual"));
        assert!(surface(
            "msedge",
            "Chrome_WidgetWin_1",
            "Manual - Microsoft Edge"
        ));
        assert!(surface("notepad", "Notepad", "Notes"));
        assert_eq!(
            metadata("unsafe name!", None),
            "Windows foreground app (untrusted): Windows app. Current window only."
        );
    }
}
