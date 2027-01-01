//! The command host and executor must agree on the account-bearing title.
/// Organization, account, and the current Chat item. None denotes a recognized
/// non-chat tab. Chat can have no selected row.
pub(super) fn parse(title: &str) -> Option<(&str, &str, Option<&str>)> {
    if title.len() > 2048 || title.chars().any(char::is_control) {
        return None;
    }
    let fields = title.split(" | ").collect::<Vec<_>>();
    let (tab, item, org, account) = match fields.as_slice() {
        [tab, org, account, "Microsoft Teams"] => (*tab, "", *org, *account),
        [tab, item, org, account, "Microsoft Teams"] => (*tab, *item, *org, *account),
        _ => return None,
    };
    if org.trim().is_empty() || account.trim().is_empty() {
        return None;
    }
    let chat = match tab {
        "Chat" => Some(item),
        "Calendar" | "Kalender" | "Activity" | "Aktivitet" | "Teams" | "Calls" | "Anrop"
        | "OneDrive" | "Files" | "Filer" => None,
        _ => return None,
    };
    Some((org, account, chat))
}

#[test]
fn only_account_scoped_shells_support_chat_navigation() {
    for section in [
        "Calendar",
        "Kalender",
        "Activity",
        "Aktivitet",
        "Calls",
        "Anrop",
    ] {
        let title = format!("{section} | Org | work | Microsoft Teams");
        let view = parse(&title).unwrap();
        assert_eq!(view, ("Org", "work", None));
    }
    assert_eq!(
        parse("Chat | Org | work | Microsoft Teams").unwrap().2,
        Some("")
    );
    for title in [
        "Calendar | Microsoft Teams",
        "Calendar |  | work | Microsoft Teams",
        "Meeting | Alex | Org | work | Microsoft Teams",
        "Calendar | Org | work | Other app",
        "Chat | Alex | Smith | Org | work | Microsoft Teams",
    ] {
        assert!(parse(title).is_none());
    }
}
