//! Only direct participant rows in one visible roster in a verified call.
use regex::Regex;
use std::{collections::HashSet, sync::LazyLock};
use unicode_normalization::UnicodeNormalization;
use windows::{
    Win32::{
        Foundation::{E_FAIL, HWND, RECT},
        System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
        UI::{
            Accessibility::*,
            Input::KeyboardAndMouse::IsWindowEnabled,
            WindowsAndMessaging::{GetWindowThreadProcessId, IsIconic, IsWindowVisible},
        },
    },
    core::Result as Read,
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Person {
    pub name: String,
    pub identity: Option<String>,
}

macro_rules! re {
    ($pattern:literal) => {{
        static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new($pattern).unwrap());
        &*RE
    }};
}

pub(super) fn canonical(name: &str) -> String {
    name.nfc().collect::<String>().to_lowercase()
}

pub(super) fn valid_name(name: &str) -> bool {
    !name.ends_with(' ')
        && name.encode_utf16().count() <= 80
        && re!(r"\A\p{L}[\p{L}\p{M} .’'-]*\z").is_match(name)
}

pub(super) fn address(text: &str) -> bool {
    text.len() <= 254 && text.find('@').is_some_and(|i| i <= 64) &&
    re!(r"\A[A-Za-z0-9_+'-]+(?:\.[A-Za-z0-9_+'-]+)*@(?:[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?\.)+[A-Za-z]{2,63}\z").is_match(text)
}

fn is_roster(label: &str) -> bool {
    label.encode_utf16().count() <= 80 &&
    re!(r"(?i)\A(?:(?:meeting |call |huddle )?participants|in this meeting|in this call|participant gallery|video gallery|deltakere(?: i møtet| i samtalen)?|møtedeltakere|i dette møtet|videogalleri)(?: *\([0-9]{1,4}\))?\z").is_match(label.trim())
}

fn excluded(label: &str) -> bool {
    label.encode_utf16().count() > 256 ||
    re!(r"(?i)\b(?:(?:møte)?chats?|messages?|captions?|transcripts?|meldinger|(?:direkte)?teksting|undertekster|transkripsjon)\b").is_match(label)
}

// None means no usable observation; Some(None) is a *positive* observation
// of silence or the local speaker. A missing roster cannot split a frozen cue.
fn parse(rows: &[(&str, &str)]) -> Option<Option<Person>> {
    if !(1..=64).contains(&rows.len()) {
        return None;
    }
    let mut names = HashSet::new();
    let mut accounts = HashSet::new();
    let mut observed = None;
    let mut speaking = false;
    let mut remote = false;
    for &(label, status) in rows {
        if !(1..=256).contains(&label.encode_utf16().count())
            || status.encode_utf16().count() > 96
            || label.contains(['\r', '\n'])
            || status.contains(['\r', '\n'])
        {
            return None;
        }
        let mut fields = label.split(',').chain(status.split(',')).map(str::trim);
        let mut name = fields.next()?;
        let cue = re!(r"(?i)\A(?:speaking: |snakker: )(.+)\z|\A(.+)(?: is speaking| snakker nå)\z")
            .captures(name);
        let (mut active, mut silent) = (cue.is_some(), false);
        if let Some(c) = cue {
            name = c.get(1).or_else(|| c.get(2))?.as_str();
        }
        let local = re!(r"(?i)\A(.+) \((?:you|me|du|deg|meg)\)\z").captures(name);
        let mut own = local.is_some() || re!(r"(?i)\A(?:you|me|du|deg|meg)\z").is_match(name);
        if let Some(c) = local {
            name = c.get(1)?.as_str();
        }
        let mut identity = None;
        for field in fields {
            match field.to_lowercase().as_str() {
                "speaking" | "is speaking" | "active speaker" | "snakker" | "snakker nå"
                | "aktiv taler" => active = true,
                "muted" | "not speaking" | "dempet" | "snakker ikke" | "lyd av" => silent = true,
                "you" | "me" | "du" | "deg" | "meg" => own = true,
                "" | "unmuted" | "lyd på" | "organizer" | "organisator" | "arrangør"
                | "presenter" | "presentatør" | "guest" | "gjest" | "external" | "ekstern" => (),
                _ => {
                    let email = re!(r"(?i)\A(?:e-?mail|e-post): *([^ ]+)\z").captures(field)?;
                    let value = email.get(1)?.as_str();
                    if identity.is_some()
                        || !address(value)
                        || !accounts.insert(value.to_ascii_lowercase())
                    {
                        return None;
                    }
                    identity = Some(value.to_ascii_lowercase());
                }
            }
        }
        if (active && (silent || speaking)) || !valid_name(name) || !names.insert(canonical(name)) ||
            re!(r"(?i)\A(?:anonymous|unknown(?: speaker| user)?|guest|participant|speaker|private|hidden|anonym|ukjent(?: taler)?|gjest|deltaker|taler|skjult)\z").is_match(name) {
            return None;
        }
        speaking |= active;
        remote |= !own;
        if active && !own {
            observed = Some(Person {
                name: name.into(),
                identity,
            });
        }
    }
    remote.then_some(observed)
}

fn require(ok: bool) -> Read<()> {
    ok.then_some(()).ok_or_else(|| E_FAIL.into())
}

fn visible(
    client: &IUIAutomation2,
    renderer: u32,
    kinds: &[UIA_CONTROLTYPE_ID],
) -> Read<IUIAutomationCondition> {
    // SAFETY: Conditions and property values stay in the owning MTA.
    unsafe {
        let mut kind =
            client.CreatePropertyCondition(UIA_ControlTypePropertyId, &kinds[0].0.into())?;
        for t in &kinds[1..] {
            kind = client.CreateOrCondition(
                &kind,
                &client.CreatePropertyCondition(UIA_ControlTypePropertyId, &t.0.into())?,
            )?;
        }
        client.CreateAndConditionFromNativeArray(&[
            Some(kind),
            Some(
                client
                    .CreatePropertyCondition(UIA_ProcessIdPropertyId, &(renderer as i32).into())?,
            ),
            Some(client.CreatePropertyCondition(UIA_IsPasswordPropertyId, &false.into())?),
            Some(client.CreatePropertyCondition(UIA_IsOffscreenPropertyId, &false.into())?),
        ])
    }
}

fn intersection(a: RECT, b: RECT) -> Option<RECT> {
    let rect = RECT {
        left: a.left.max(b.left),
        top: a.top.max(b.top),
        right: a.right.min(b.right),
        bottom: a.bottom.min(b.bottom),
    };
    (rect.left < rect.right && rect.top < rect.bottom).then_some(rect)
}

pub(super) fn read(
    window: isize,
    pid: u32,
    renderer: u32,
    current: impl Fn() -> bool,
) -> Read<Option<Person>> {
    let hwnd = HWND(window as *mut _);
    // SAFETY: The observer thread owns all COM interfaces. Every sample is
    // scoped to the still-bound call window and its verified renderer.
    unsafe {
        let bound = || {
            let mut owner = 0;
            current()
                && IsWindowVisible(hwnd).as_bool()
                && !IsIconic(hwnd).as_bool()
                && IsWindowEnabled(hwnd).as_bool()
                && GetWindowThreadProcessId(hwnd, Some(&mut owner)) != 0
                && owner == pid
        };
        require(bound() && renderer != 0)?;
        let client: IUIAutomation2 = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
        client.SetConnectionTimeout(300)?;
        client.SetTransactionTimeout(300)?;
        client.SetAutoSetFocus(false)?;
        let root = client.ElementFromHandle(hwnd)?;
        require(
            root.CurrentProcessId()? as u32 == pid && root.CurrentNativeWindowHandle()? == hwnd,
        )?;
        let bounds = root.CurrentBoundingRectangle()?;
        let cache = client.CreateCacheRequest()?;
        cache.AddProperty(UIA_NamePropertyId)?;
        cache.AddProperty(UIA_BoundingRectanglePropertyId)?;
        let containers = visible(
            &client,
            renderer,
            &[
                UIA_ListControlTypeId,
                UIA_GroupControlTypeId,
                UIA_DataGridControlTypeId,
                UIA_TableControlTypeId,
                UIA_TreeControlTypeId,
            ],
        )?;
        require(bound())?;
        let candidates = root.FindAllBuildCache(TreeScope_Descendants, &containers, &cache)?;
        let length = candidates.Length()?;
        require((1..=128).contains(&length))?;
        let mut selected = None;
        for index in 0..length {
            require(current())?;
            let candidate = candidates.GetElement(index)?;
            let Some(area) = intersection(bounds, candidate.CachedBoundingRectangle()?) else {
                continue;
            };
            if !is_roster(&String::from_utf16(&candidate.CachedName()?).map_err(|_| E_FAIL)?) {
                continue;
            }
            require(selected.is_none())?;
            selected = Some((candidate, area));
        }
        let (roster, area) = selected.ok_or(E_FAIL)?;
        let walker = client.ControlViewWalker()?;
        let mut parent = roster.clone();
        let mut in_call = false;
        for _ in 0..20 {
            require(current())?;
            parent = walker.GetParentElement(&parent)?;
            if client.CompareElements(&parent, &root)?.as_bool() {
                in_call = true;
                break;
            }
            let owner = parent.CurrentProcessId()? as u32;
            require(
                (owner == renderer || owner == pid)
                    && !parent.CurrentIsPassword()?.as_bool()
                    && parent.CurrentControlType()? != UIA_EditControlTypeId
                    && !excluded(&String::from_utf16(&parent.CurrentName()?).map_err(|_| E_FAIL)?),
            )?;
        }
        require(in_call && bound())?;
        cache.AddProperty(UIA_ItemStatusPropertyId)?;
        let types = visible(
            &client,
            renderer,
            &[
                UIA_ListItemControlTypeId,
                UIA_GroupControlTypeId,
                UIA_DataItemControlTypeId,
                UIA_TreeItemControlTypeId,
            ],
        )?;
        let entries = roster.FindAllBuildCache(TreeScope_Children, &types, &cache)?;
        let count = entries.Length()?;
        require((1..=64).contains(&count))?;
        let mut values = Vec::new();
        for index in 0..count {
            require(current())?;
            let entry = entries.GetElement(index)?;
            if intersection(area, entry.CachedBoundingRectangle()?).is_some() {
                values.push((
                    String::from_utf16(&entry.CachedName()?).map_err(|_| E_FAIL)?,
                    String::from_utf16(&entry.CachedItemStatus()?).map_err(|_| E_FAIL)?,
                ));
            }
        }
        require(bound())?;
        parse(
            &values
                .iter()
                .map(|(name, status)| (name.as_str(), status.as_str()))
                .collect::<Vec<_>>(),
        )
        .ok_or_else(|| E_FAIL.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn accept_only_unambiguous_structured_remote_rows() {
        let person = parse(&[
            ("Åse snakker nå", "E-post: Test@example.org"),
            ("You", "Muted"),
        ])
        .unwrap()
        .unwrap();
        assert_eq!(person.name, "Åse");
        assert_eq!(person.identity.as_deref(), Some("test@example.org"));
        assert_eq!(
            parse(&[("You", "Speaking"), ("Zoë", "Unmuted")]),
            Some(None)
        );
        for rows in [
            [("Ola", "Speaking"), ("Åse", "Speaking")],
            [("Åse", "Snakker"), ("A\u{30a}se", "Dempet")],
            [("Ola", "Muted, Speaking"), ("You", "")],
            [("Guest", "Speaking"), ("You", "")],
            [("Ola", "Email: not-an-email"), ("Zoë", "")],
            [("Ola", "Was speaking"), ("Zoë", "")],
            [
                ("Ola", "Email: a@example.org"),
                ("Åse", "E-post: A@example.org"),
            ],
        ] {
            assert!(parse(&rows).is_none());
        }
        assert!(is_roster("Deltakere i møtet (3)"));
        assert!(!is_roster("Meeting chat"));
        assert!(excluded("Møtechat"));
    }
}
