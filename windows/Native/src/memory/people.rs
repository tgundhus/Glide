//! Opt-in spelling hints from the current, verifiable direct chat only.
//! Window titles, account identifiers, routes and handles stay inside the read.
use crate::{
    catalog::{self, Target, windows_live},
    messages,
    screen::{self, View},
};
use regex::Regex;
use sha2::{Digest, Sha256};
use std::{path::Path, sync::LazyLock};
use windows::Win32::{
    Foundation::HANDLE, Storage::Packaging::Appx::GetApplicationUserModelId,
    System::Variant::VT_BSTR, UI::Accessibility::*,
};
use windows::core::{BSTR, PWSTR, Result as Read};

type Contact = (String, String, String);

pub(super) fn full_name(name: &str) -> bool {
    static PERSON: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"^\pL[\pL\pM]*(?:['’-]\pL[\pL\pM]*)*(?: \pL[\pL\pM]*(?:['’-]\pL[\pL\pM]*)*){1,5}$",
        )
        .unwrap()
    });
    name.encode_utf16().count() <= 64
        && PERSON.is_match(name)
        && !name
            .split(' ')
            .any(|word| word.eq_ignore_ascii_case("and") || word.eq_ignore_ascii_case("og"))
        && !matches!(
            name.to_lowercase().as_str(),
            "slack bot"
                | "unknown user"
                | "deleted user"
                | "direct message"
                | "ukjent bruker"
                | "slettet bruker"
        )
}

fn contact(app: &str, workspace: &str, name: &str) -> Option<Contact> {
    if workspace.trim() != workspace
        || workspace.is_empty()
        || workspace.encode_utf16().count() > 325
        || workspace.chars().any(char::is_control)
        || !full_name(name)
    {
        return None;
    }
    Some((
        app.to_owned(),
        format!("{:X}", Sha256::digest(workspace.as_bytes())),
        name.to_owned(),
    ))
}

fn slack(title: &str) -> Option<Contact> {
    if title.encode_utf16().count() > 300 {
        return None;
    }
    let (name, tail) = title.split_once(" (DM)")?;
    for sep in [" - ", " – ", " | "] {
        if let Some(workspace) = tail
            .strip_prefix(sep)
            .and_then(|s| s.strip_suffix("Slack"))
            .and_then(|s| s.strip_suffix(sep))
            && !workspace.contains('|')
            && !workspace.contains("(DM)")
        {
            return contact("slack", workspace, name);
        }
    }
    None
}

fn mattermost(name: &str, prompt: &str, route: &str) -> Option<Contact> {
    static ROUTE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"^(https://(?:[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?\.)*",
            r"[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?/[a-z0-9][a-z0-9_-]{0,63})",
            r"/messages/(@[a-z0-9][a-z0-9._-]{0,63})$"
        ))
        .unwrap()
    });
    if route.len() > 2048 {
        return None;
    }
    let fields = ROUTE.captures(route)?;
    let recipient = prompt.strip_prefix("Write to ")?;
    if recipient != name && recipient != &fields[2]
        || matches!(&fields[2], "@channel" | "@everyone" | "@here" | "@all")
    {
        return None;
    }
    contact("mattermost", &fields[1].to_ascii_lowercase(), name)
}

fn teams(title: &str, header: &str, nodes: i32, rows: Vec<(String, String)>) -> Option<Contact> {
    let fields = title.split(" | ").collect::<Vec<_>>();
    let ["Chat", person, org, account, "Microsoft Teams"] = fields.as_slice() else {
        return None;
    };
    if !(1..=256).contains(&nodes)
        || nodes as usize + rows.len() > 256
        || !messages::verified_teams_header(title, header, rows)
    {
        return None;
    }
    contact("teams", &format!("{org} | {account}"), person)
}

fn app_id(process: HANDLE) -> Option<String> {
    let mut id = [0u16; 256];
    let mut len = id.len() as u32;
    // SAFETY: The caller pins the process. Windows receives the exact capacity.
    unsafe { GetApplicationUserModelId(process, &mut len, Some(PWSTR(id.as_mut_ptr()))) }
        .ok()
        .ok()?;
    String::from_utf16(id.get(..len as usize)?.strip_suffix(&[0])?).ok()
}

fn recognized_path(app: &str, path: &Path, base: &Path, local: bool) -> bool {
    if !base.is_absolute() {
        return false;
    }
    let Ok(relative) = path.strip_prefix(base) else {
        return false;
    };
    let Some(relative) = relative.to_str() else {
        return false;
    };
    static VERSION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^slack\\app-[0-9]+(?:\.[0-9]+){1,4}\\slack\.exe$").unwrap()
    });
    match app {
        "mattermost" => relative.eq_ignore_ascii_case(r"Mattermost\Mattermost.exe"),
        "slack" => {
            relative.eq_ignore_ascii_case(r"slack\slack.exe") || local && VERSION.is_match(relative)
        }
        _ => false,
    }
}

fn known(app: &str, process: HANDLE, path: &str) -> bool {
    let path = Path::new(path);
    if app == "ms-teams" {
        return path
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("ms-teams.exe"))
            && app_id(process).as_deref() == Some("MSTeams_8wekyb3d8bbwe!MSTeams");
    }
    if app == "slack"
        && path
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("slack.exe"))
        && app_id(process).as_deref() == Some("com.tinyspeck.slackdesktop_8yrtsj140pw4g!Slack")
    {
        return true;
    }
    ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"]
        .iter()
        .any(|key| {
            std::env::var_os(key).is_some_and(|root| {
                recognized_path(app, path, Path::new(&root), *key == "LOCALAPPDATA")
            })
        })
}

fn visible(view: &View, condition: &IUIAutomationCondition) -> Read<IUIAutomationCondition> {
    let client = &view.client;
    // SAFETY: The view owns all conditions and UIA interfaces on its reader MTA.
    unsafe {
        client.CreateAndConditionFromNativeArray(&[
            Some(condition.clone()),
            Some(client.CreatePropertyCondition(UIA_IsOffscreenPropertyId, &false.into())?),
            Some(client.CreatePropertyCondition(UIA_IsPasswordPropertyId, &false.into())?),
            Some(client.CreatePropertyCondition(UIA_IsEnabledPropertyId, &true.into())?),
        ])
    }
}

fn current(view: &View) -> Read<()> {
    screen::check(view.hwnd, view.pid, view.deadline)
}

fn read_teams(view: &View, title: &str) -> Read<Option<Contact>> {
    let fields = title.split(" | ").collect::<Vec<_>>();
    let ["Chat", person, _, _, "Microsoft Teams"] = fields.as_slice() else {
        return Ok(None);
    };
    if !full_name(person) {
        return Ok(None);
    }
    let client = &view.client;
    // SAFETY: The foreground root and all cache results are confined to this
    // observer. Only ask for names alongside the selected tab and on matching
    // sidebar controls. No transcript item names or values enter the cache.
    unsafe {
        let role = |kind: UIA_CONTROLTYPE_ID| {
            client.CreatePropertyCondition(UIA_ControlTypePropertyId, &kind.0.into())
        };
        let tab = client.CreatePropertyCondition(
            UIA_AutomationIdPropertyId,
            &"com.microsoft.chattabs.chat".into(),
        )?;
        let controls = visible(
            view,
            &client.CreateOrCondition(&tab, &role(UIA_ListItemControlTypeId)?)?,
        )?;
        let cache = client.CreateCacheRequest()?;
        for property in [
            UIA_ProcessIdPropertyId,
            UIA_ControlTypePropertyId,
            UIA_AutomationIdPropertyId,
            UIA_BoundingRectanglePropertyId,
        ] {
            cache.AddProperty(property)?;
        }
        let nodes = view
            .root
            .FindAllBuildCache(TreeScope_Descendants, &controls, &cache)?;
        let count = nodes.Length()?;
        if !(2..=256).contains(&count) {
            return Ok(None);
        }
        let mut selected = None;
        for i in 0..count {
            let item = nodes.GetElement(i)?;
            if item.CachedControlType()? == UIA_TabItemControlTypeId
                && item
                    .GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(
                        UIA_SelectionItemPatternId,
                    )?
                    .CurrentIsSelected()?
                    .as_bool()
                && selected.replace(item).is_some()
            {
                return Ok(None);
            }
        }
        let Some(tab) = selected else { return Ok(None) };
        let bounds = tab.CachedBoundingRectangle()?;
        let pid = tab.CachedProcessId()?;
        if bounds.left >= bounds.right
            || bounds.top >= bounds.bottom
            || pid <= 0
            || pid as u32 == view.pid
        {
            return Ok(None);
        }
        current(view)?;
        let prefix = format!("{person} ");
        let mut header = None;
        for i in 0..count {
            let item = nodes.GetElement(i)?;
            if item.CachedControlType()? != UIA_ListItemControlTypeId
                || item.CachedProcessId()? != pid
                || !item
                    .CachedAutomationId()?
                    .to_string()
                    .starts_with("listItemr")
            {
                continue;
            }
            let r = item.CachedBoundingRectangle()?;
            if r.top < bounds.bottom
                && r.bottom > bounds.top
                && r.left < r.right
                && r.top < r.bottom
            {
                current(view)?;
                let name = item.CurrentName()?.to_string();
                if name.starts_with(&prefix) && header.replace(name).is_some() {
                    return Ok(None);
                }
            }
        }
        let Some(header) = header else {
            return Ok(None);
        };
        current(view)?;
        let sidebar = client.CreateAndConditionFromNativeArray(&[
            Some(role(UIA_TreeItemControlTypeId)?),
            Some(client.CreatePropertyCondition(UIA_ProcessIdPropertyId, &pid.into())?),
            Some(client.CreatePropertyConditionEx(
                UIA_AutomationIdPropertyId,
                &"menur".into(),
                PropertyConditionFlags_MatchSubstring,
            )?),
        ])?;
        let cache = client.CreateCacheRequest()?;
        cache.AddProperty(UIA_AutomationIdPropertyId)?;
        cache.AddProperty(UIA_NamePropertyId)?;
        let items = view.root.FindAllBuildCache(
            TreeScope_Descendants,
            &visible(view, &sidebar)?,
            &cache,
        )?;
        let n = items.Length()?;
        if !(1..=200).contains(&n) || count + n > 256 {
            return Ok(None);
        }
        let mut rows = Vec::new();
        for i in 0..n {
            let item = items.GetElement(i)?;
            rows.push((
                item.CachedAutomationId()?.to_string(),
                item.CachedName()?.to_string(),
            ));
        }
        Ok(teams(title, &header, count, rows))
    }
}

fn read_mattermost(view: &View) -> Read<Option<Contact>> {
    let client = &view.client;
    // SAFETY: Queries are scoped to this foreground root. Only a unique DM
    // sidebar hyperlink exposes a Value property. The editor is queried for
    // its accessibility label, never its contents or text pattern.
    unsafe {
        let id =
            |name: &str| client.CreatePropertyCondition(UIA_AutomationIdPropertyId, &name.into());
        let controls = client.CreateOrConditionFromNativeArray(&[
            Some(id("moreDmModal")?),
            Some(id("channelHeaderDropdownButton")?),
            Some(id("post_textbox")?),
        ])?;
        let nodes = view
            .root
            .FindAll(TreeScope_Descendants, &visible(view, &controls)?)?;
        if nodes.Length()? != 2 {
            return Ok(None);
        }
        let (mut header, mut editor) = (None, None);
        for index in 0..2 {
            let node = nodes.GetElement(index)?;
            match node.CurrentAutomationId()?.to_string().as_str() {
                "channelHeaderDropdownButton"
                    if node.CurrentControlType()? == UIA_ButtonControlTypeId =>
                {
                    header = Some(node)
                }
                "post_textbox" if node.CurrentControlType()? == UIA_EditControlTypeId => {
                    editor = Some(node)
                }
                _ => return Ok(None),
            }
        }
        let (Some(header), Some(editor)) = (header, editor) else {
            return Ok(None);
        };
        current(view)?;
        let pid = header.CurrentProcessId()?;
        if pid <= 0 || pid != editor.CurrentProcessId()? {
            return Ok(None);
        }
        let label = header.CurrentName()?.to_string();
        let Some(person) = label.strip_suffix(" channel menu").filter(|s| full_name(s)) else {
            return Ok(None);
        };
        let matching = client.CreateAndConditionFromNativeArray(&[
            Some(client.CreatePropertyCondition(
                UIA_ControlTypePropertyId,
                &UIA_HyperlinkControlTypeId.0.into(),
            )?),
            Some(client.CreatePropertyCondition(UIA_ProcessIdPropertyId, &pid.into())?),
            Some(client.CreatePropertyCondition(UIA_NamePropertyId, &person.into())?),
        ])?;
        let links = view
            .root
            .FindAll(TreeScope_Descendants, &visible(view, &matching)?)?;
        if links.Length()? != 1 {
            return Ok(None);
        }
        let link = links.GetElement(0)?;
        if link
            .CurrentAutomationId()?
            .to_string()
            .strip_prefix("sidebarItem_")
            .is_none_or(str::is_empty)
        {
            return Ok(None);
        }
        current(view)?;
        let value = link.GetCurrentPropertyValue(UIA_ValueValuePropertyId)?;
        if value.vt() != VT_BSTR {
            return Ok(None);
        }
        let route = BSTR::try_from(&value)?.to_string();
        let mut prompt = editor.CurrentName()?.to_string();
        if prompt.is_empty() {
            prompt = editor.CurrentHelpText()?.to_string();
        }
        if header.CurrentName()? != label {
            return Ok(None);
        }
        Ok(mattermost(person, &prompt, &route))
    }
}

pub(super) fn observe(target: &Target) -> Option<Contact> {
    observe_with_budget(target, 500)
}

pub(super) fn observe_with_budget(target: &Target, budget_ms: u64) -> Option<Contact> {
    if !matches!(target.process.as_str(), "ms-teams" | "mattermost" | "slack")
        || catalog::foreground().as_ref() != Some(target)
    {
        return None;
    }
    let app = target.process.clone();
    let found = screen::observe(target.window, target.pid, budget_ms, move |view| {
        let Some((pin, path)) = windows_live::image(view.pid) else {
            return Ok(None);
        };
        if !known(&app, *pin, &path) || !windows_live::eligible(view.hwnd, false) {
            return Ok(None);
        }
        current(view)?;
        // SAFETY: The pinned foreground root is owned by the UIA worker.
        let title = unsafe { view.root.CurrentName()? }.to_string();
        if title.is_empty()
            || title.encode_utf16().count() > 512
            || title.chars().any(char::is_control)
        {
            return Ok(None);
        }
        current(view)?;
        let result = match app.as_str() {
            "ms-teams" => read_teams(view, &title)?,
            "mattermost" => read_mattermost(view)?,
            "slack" => slack(&title),
            _ => None,
        };
        current(view)?;
        // SAFETY: Confirm that the same root still identifies this chat.
        if unsafe { view.root.CurrentName()? } != title || !windows_live::eligible(view.hwnd, false)
        {
            return Ok(None);
        }
        Ok(result)
    })
    .ok()??;
    (catalog::foreground().as_ref() == Some(target)).then_some(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn teams_needs_agreement_between_title_header_and_one_visible_person() {
        let title = "Chat | Sølvi Nord | Org | account@example.test | Microsoft Teams";
        let header = "Sølvi Nord Borte";
        let row = (
            "menur123".to_owned(),
            "Chat Sølvi Nord Borte Utkast".to_owned(),
        );
        let read = |title: &str| teams(title, header, 4, vec![row.clone()]);
        let item = read(title).unwrap();
        assert_eq!(item.0, "teams");
        assert_eq!(item.2, "Sølvi Nord");
        assert_eq!(item.1.len(), 64);
        assert!(
            item.1
                .bytes()
                .all(|x| x.is_ascii_hexdigit() && !x.is_ascii_lowercase())
        );
        assert_ne!(
            read(&title.replace("account@", "other@")).unwrap().1,
            item.1
        );
        assert_ne!(read(&title.replace("Org", "Other")).unwrap().1, item.1);
        assert!(read(&title.replace("Chat |", "Meeting |")).is_none());
        assert!(teams(title, header, 256, vec![row.clone()]).is_none());
        assert!(teams(title, header, 4, vec![row.clone(), row.clone()]).is_none());
        assert!(teams(title, "Sølvi Nord Opptatt", 4, vec![row]).is_none());
    }

    #[test]
    fn slack_requires_a_direct_chat_and_a_full_name() {
        assert_eq!(
            slack("Anne-Marie Hart (DM) - Example - Slack").unwrap().2,
            "Anne-Marie Hart"
        );
        for title in [
            "Anne Hart | Test | Slack",
            "Anne Hart (DM) | Test - Slack",
            "#support (DM) - Example - Slack",
            "Al (DM) - Example - Slack",
            "Alex Hart, Pat Hart (DM) | Test | Slack",
            "Alex and Pat (DM) | Test | Slack",
        ] {
            assert!(slack(title).is_none());
        }
    }

    #[test]
    fn mattermost_requires_an_exact_direct_link_and_matching_label() {
        let url = "https://chat.example.org/engineering/messages/@anne";
        let read = |prompt: &str, url: &str| mattermost("Anne Hart", prompt, url);
        let dm = read("Write to @anne", url).unwrap();
        assert_eq!(dm.0, "mattermost");
        assert_eq!(dm.2, "Anne Hart");
        assert_eq!(read("Write to Anne Hart", url).unwrap(), dm);
        assert!(read("Write to @another", url).is_none());
        assert!(read("Write to @anne", &url.replace("messages", "channels")).is_none());
        assert!(read("Write to @anne", &url.replace("https:", "http:")).is_none());
        assert_ne!(
            read("Write to @anne", &url.replace("engineering", "sales"))
                .unwrap()
                .1,
            dm.1
        );
    }

    #[test]
    fn limits_process_paths_to_known_client_layouts() {
        let base = Path::new(r"C:\Example\Local");
        let accepts = |relative: &str| recognized_path("slack", &base.join(relative), base, true);
        assert!(accepts(r"slack\app-4.38.12\slack.exe"));
        assert!(!accepts(r"slack\app-debug\slack.exe"));
        assert!(!accepts(r"downloads\slack\slack.exe"));
        assert!(recognized_path(
            "mattermost",
            &base.join(r"Mattermost\Mattermost.exe"),
            base,
            false
        ));
    }
}
