//! Microsoft Teams, one verified foreground personal conversation. Sending
//! consumes the same worker's short-lived receipt for the exact plain draft.
use crate::{Failure, Target, activate, button, now};
use regex::Regex;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{sync::LazyLock, thread, time::Duration};
use windows::Win32::{
    Foundation::{E_FAIL, HANDLE, RECT},
    UI::Accessibility::*,
};
use windows::core::{BSTR, Owned, Result as ComResult};

const FAMILY: &str = "MSTeams_8wekyb3d8bbwe";
const APP_ID: &str = "MSTeams_8wekyb3d8bbwe!MSTeams";
const TAB: &str = "com.microsoft.chattabs.chat";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Message {
    window: isize,
    pid: u32,
    recipient: String,
    row: String,
    editor: String,
    scope: String,
    body: String,
}

pub(crate) struct Receipt {
    proof: [u8; 32],
    expires: u64,
}

pub(crate) fn person(recipient: &str) -> bool {
    static NAME: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\A\pL[\pL\pM]*(?:[ '’-]\pL[\pL\pM]*){1,6}\z").unwrap());
    recipient.encode_utf16().count() <= 80
        && recipient.contains(' ')
        && NAME.is_match(recipient)
        && !recipient
            .split(' ')
            .any(|p| p.eq_ignore_ascii_case("and") || p.eq_ignore_ascii_case("og"))
}

fn valid_scope(scope: &str) -> bool {
    scope.len() == 64 && scope.bytes().all(|b| matches!(b,b'0'..=b'9'|b'A'..=b'F'))
}
fn identity(recipient: &str, scope: &str) -> bool {
    person(recipient) && valid_scope(scope)
}

pub(crate) fn plain_body(body: &str) -> bool {
    static UNSAFE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[\p{Cc}\p{Cf}\x{2028}\x{2029}\x{fffc}]").unwrap());
    body.trim() == body
        && !body.starts_with('/')
        && body.encode_utf16().count() <= 500
        && !UNSAFE.is_match(body)
}

impl Message {
    fn validate(&self, check_only: bool) -> Result<(), Failure> {
        static ID: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"\Anew-message-[\da-fA-F]{8}(?:-[\da-fA-F]{4}){3}-[\da-fA-F]{12}\z")
                .unwrap()
        });
        if !identity(&self.recipient, &self.scope)
            || !row_id(&self.row)
            || !self.editor.is_ascii()
            || !ID.is_match(&self.editor)
            || self.body.is_empty() != check_only
            || !plain_body(&self.body)
        {
            return Err(Failure::Denied);
        }
        Ok(())
    }

    fn proof(&self, title: &str, renderer: u32) -> [u8; 32] {
        let mut hash = Sha256::new();
        hash.update(self.window.to_le_bytes());
        hash.update(self.pid.to_le_bytes());
        hash.update(renderer.to_le_bytes());
        for field in [
            &self.recipient[..],
            &self.row,
            &self.editor,
            &self.body,
            title,
        ] {
            hash.update(field.len().to_le_bytes());
            hash.update(field);
        }
        hash.finalize().into()
    }

    fn bound_row(&self, key: &str, label: &str, offscreen: bool, found: bool) -> ComResult<bool> {
        if !row_candidate(&self.recipient, label, found)? {
            return Ok(false);
        }
        // A second match outside the viewport is still ambiguous. A single
        // match must be the same visible row that the shell resolved.
        if offscreen || key != self.row {
            return Err(E_FAIL.into());
        }
        Ok(true)
    }
}

fn valid_title(title: &str, recipient: &str) -> bool {
    let parts: Vec<_> = title.split(" | ").collect();
    matches!(parts.as_slice(), ["Chat", who, org, account, "Microsoft Teams"]
        if *who == recipient && !org.is_empty() && !account.is_empty())
}

mod status;
mod view;
use status::presence;

// UIA's substring filter also finds groups and people with longer names.
// A second possible copy of this person with an unknown status blocks use.
fn contact_candidate(recipient: &str, header: &str) -> ComResult<bool> {
    let Some(rest) = header.strip_prefix(recipient) else {
        return Ok(false);
    };
    if rest.is_empty() || rest.len() > 512 {
        return Err(E_FAIL.into());
    }
    if rest.strip_prefix(' ').is_some_and(presence) {
        return Ok(true);
    }
    if [", ", " og ", " and ", " & ", " + "].iter().any(|sep| {
        rest.strip_prefix(sep)
            .is_some_and(|tail| !tail.trim().is_empty())
    }) {
        return Ok(false);
    }
    for (i, _) in rest.match_indices(' ') {
        if i > 0 && presence(&rest[i + 1..]) && person(&header[..recipient.len() + i]) {
            if rest[..i].strip_prefix(' ').is_some_and(presence) {
                return Err(E_FAIL.into());
            }
            return Ok(false);
        }
    }
    Err(E_FAIL.into())
}

fn same_contact(recipient: &str, header: &str, row: &str) -> bool {
    if !matches!(contact_candidate(recipient, header), Ok(true)) {
        return false;
    }
    row.strip_prefix("Chat ")
        .and_then(|name| name.strip_prefix(header))
        .is_some_and(|suffix| matches!(suffix, "" | " Utkast" | " Draft"))
}

// Both access paths must agree, including whitespace. WebView2 exposes a
// structural line break at the end of the single paragraph.
fn matches_text(value: &str, document: &str, expected: &str) -> bool {
    value == document
        && value
            .strip_prefix(expected)
            .is_some_and(|end| matches!(end, "" | "\n" | "\r" | "\r\n"))
}

fn adjacent(editor: RECT, button: RECT) -> bool {
    let center = i64::from(button.top) + i64::from(button.bottom);
    editor.left < editor.right
        && button.left < button.right
        && button.top < button.bottom
        && button.left >= editor.right
        && center >= 2 * i64::from(editor.top)
        && center <= 2 * i64::from(editor.bottom)
}

struct Chat {
    proof: [u8; 32],
    renderer: u32,
    editor: IUIAutomationElement,
    send: Option<IUIAutomationElement>,
}

impl Chat {
    fn value(&self) -> ComResult<IUIAutomationValuePattern> {
        // SAFETY: The editor was resolved in this client's active Teams account.
        unsafe {
            let value = self
                .editor
                .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)?;
            if value.CurrentIsReadOnly()?.as_bool() {
                return Err(E_FAIL.into());
            }
            Ok(value)
        }
    }

    fn contains(&self, expected: &str) -> ComResult<bool> {
        // SAFETY: Both patterns are read from the exact editor on this COM thread.
        unsafe {
            let text = self
                .editor
                .GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)?;
            let range = text.DocumentRange()?;
            if range.GetChildren()?.Length()? != 0 {
                return Ok(false);
            }
            let value = self.value()?.CurrentValue()?;
            let document = range.GetText(505)?;
            Ok(matches_text(
                &value.to_string(),
                &document.to_string(),
                expected,
            ))
        }
    }
}

// Scope the query to the active Chat tab, header, sidebar row and controls.
// Never enumerate conversation history or obtain message bodies from the feed.
fn inspect(
    client: &IUIAutomation2,
    target: &Target,
    message: &Message,
    sending: bool,
) -> ComResult<Chat> {
    // SAFETY: All cache entries are explicitly requested. Every element is
    // resolved under the foreground HWND, then pinned to the WebView PID.
    unsafe {
        let root = client.ElementFromHandle(target.hwnd())?;
        let title = root.CurrentName()?.to_string();
        if root.CurrentProcessId()? as u32 != target.pid
            || root.CurrentNativeWindowHandle()? != target.hwnd()
            || !valid_title(&title, &message.recipient)
            || format!("{:X}", Sha256::digest(title.as_bytes())) != message.scope
        {
            return Err(E_FAIL.into());
        }
        let role = |id: UIA_CONTROLTYPE_ID| {
            client.CreatePropertyCondition(UIA_ControlTypePropertyId, &id.0.into())
        };
        let id =
            |name: &str| client.CreatePropertyCondition(UIA_AutomationIdPropertyId, &name.into());
        let name = |name: &str| client.CreatePropertyCondition(UIA_NamePropertyId, &name.into());
        let named = client.CreatePropertyConditionEx(
            UIA_NamePropertyId,
            &message.recipient.as_str().into(),
            PropertyConditionFlags_MatchSubstring,
        )?;
        let sidebar = client.CreateAndCondition(&role(UIA_TreeItemControlTypeId)?, &named)?;
        let controls = client.CreateOrConditionFromNativeArray(&[
            Some(client.CreateAndCondition(&role(UIA_ListItemControlTypeId)?, &named)?),
            Some(id(TAB)?),
            Some(id(&message.editor)?),
            Some(client.CreateAndCondition(&role(UIA_ButtonControlTypeId)?, &name("Send")?)?),
        ])?;
        // Include offscreen sidebar matches in the same cached query. Only
        // the visible editor, tab, header and button may be acted on.
        let visible = client.CreateAndCondition(
            &controls,
            &client.CreatePropertyCondition(UIA_IsOffscreenPropertyId, &false.into())?,
        )?;
        let filter = client.CreateAndCondition(
            &client.CreateOrCondition(&visible, &sidebar)?,
            &client.CreatePropertyCondition(UIA_IsPasswordPropertyId, &false.into())?,
        )?;
        let cache = client.CreateCacheRequest()?;
        for property in [
            UIA_ControlTypePropertyId,
            UIA_AutomationIdPropertyId,
            UIA_NamePropertyId,
            UIA_ProcessIdPropertyId,
            UIA_IsEnabledPropertyId,
            UIA_IsOffscreenPropertyId,
            UIA_ClassNamePropertyId,
        ] {
            cache.AddProperty(property)?;
        }
        let items = root.FindAllBuildCache(TreeScope_Descendants, &filter, &cache)?;
        let count = items.Length()?;
        if !(4..=64).contains(&count) {
            return Err(E_FAIL.into());
        }
        let mut renderer = None;
        let mut header = None;
        let mut row = None;
        let mut editor = None;
        let mut send = None;
        let mut tab = false;
        for i in 0..count {
            let item = items.GetElement(i)?;
            let label = item.CachedName()?.to_string();
            let key = item.CachedAutomationId()?.to_string();
            match item.CachedControlType()? {
                kind if kind == UIA_ListItemControlTypeId
                    && key.starts_with("listItemr")
                    && contact_candidate(&message.recipient, &label)? =>
                {
                    let contact = item.FindAll(
                        TreeScope_Descendants,
                        &client.CreateAndCondition(
                            &role(UIA_TextControlTypeId)?,
                            &name(&message.recipient)?,
                        )?,
                    )?;
                    if header.replace(label).is_some()
                        || contact.Length()? != 1
                        || contact.GetElement(0)?.CurrentProcessId()? != item.CachedProcessId()?
                        || contact.GetElement(0)?.CurrentIsOffscreen()?.as_bool()
                    {
                        return Err(E_FAIL.into());
                    }
                }
                kind if kind == UIA_TreeItemControlTypeId
                    && key.starts_with("menur")
                    && message.bound_row(
                        &key,
                        &label,
                        item.CachedIsOffscreen()?.as_bool(),
                        row.is_some(),
                    )? =>
                {
                    row = Some(label);
                }
                kind if kind == UIA_TabItemControlTypeId && key == TAB => {
                    if tab
                        || !item
                            .GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(
                                UIA_SelectionItemPatternId,
                            )?
                            .CurrentIsSelected()?
                            .as_bool()
                    {
                        return Err(E_FAIL.into());
                    }
                    tab = true;
                }
                kind if kind == UIA_EditControlTypeId && key == message.editor => {
                    let class = item.CachedClassName()?.to_string();
                    if !matches!(label.as_str(), "Skriv en melding" | "Type a message")
                        || !["ck-content", "ck-editor__editable"]
                            .iter()
                            .all(|expected| class.split_whitespace().any(|p| p == *expected))
                        || editor.replace(item.clone()).is_some()
                    {
                        return Err(E_FAIL.into());
                    }
                }
                kind if kind == UIA_ButtonControlTypeId && sending && label == "Send" => {
                    if send.replace(item.clone()).is_some() {
                        return Err(E_FAIL.into());
                    }
                }
                _ => continue,
            }
            let pid = item.CachedProcessId()? as u32;
            if !item.CachedIsEnabled()?.as_bool()
                || pid == 0
                || pid == target.pid
                || renderer
                    .replace(pid)
                    .is_some_and(|previous| previous != pid)
            {
                return Err(E_FAIL.into());
            }
        }
        let renderer = renderer.ok_or(E_FAIL)?;
        let editor = editor.ok_or(E_FAIL)?;
        if !tab
            || !same_contact(
                &message.recipient,
                &header.ok_or(E_FAIL)?,
                &row.ok_or(E_FAIL)?,
            )
            || sending
                && !adjacent(
                    editor.CurrentBoundingRectangle()?,
                    send.as_ref().ok_or(E_FAIL)?.CurrentBoundingRectangle()?,
                )
            || root.CurrentName()? != title.as_str()
        {
            return Err(E_FAIL.into());
        }
        Ok(Chat {
            proof: message.proof(&title, renderer),
            renderer,
            editor,
            send,
        })
    }
}

struct Bound {
    _host: Owned<HANDLE>,
    _renderer: Owned<HANDLE>,
    client: IUIAutomation2,
    initial: Chat,
}

fn host_process(target: &Target) -> Result<Owned<HANDLE>, Failure> {
    target.check()?;
    verified_host(target.pid)
}

pub(crate) fn installed(entry: &crate::catalog::Entry) -> bool {
    entry.package == FAMILY && entry.id == APP_ID && entry.allowed()
}

pub(crate) fn host_matches(path: &str, family: &str, app_id: &str) -> bool {
    family == FAMILY
        && app_id == APP_ID
        && path
            .rsplit_once('\\')
            .is_some_and(|(_, file)| file.eq_ignore_ascii_case("ms-teams.exe"))
}

fn verified_host(pid: u32) -> Result<Owned<HANDLE>, Failure> {
    let host = activate::process(pid)?;
    if !host_matches(
        &activate::image(*host)?,
        &activate::package_id(*host, false)?,
        &activate::package_id(*host, true)?,
    ) {
        return Err(Failure::Denied);
    }
    Ok(host)
}

fn bind(target: &Target, message: &Message, sending: bool) -> Result<Bound, Failure> {
    let host = host_process(target)?;
    let client = button::automation_client().map_err(|_| Failure::Failed)?;
    let initial = inspect(&client, target, message, sending).map_err(|_| Failure::Changed)?;
    let renderer = activate::webview_process(initial.renderer)?;
    target.check()?;
    Ok(Bound {
        _host: host,
        _renderer: renderer,
        client,
        initial,
    })
}

pub(crate) fn check(
    target: Target,
    recipient: String,
    row: String,
    editor: String,
    scope: String,
) -> Result<(), Failure> {
    let message = Message {
        window: target.window,
        pid: target.pid,
        recipient,
        row,
        editor,
        scope,
        body: String::new(),
    };
    message.validate(true)?;
    // Navigation requires the verified direct chat, never an empty composer.
    // Leave any draft unread. The write path checks emptiness before SetValue.
    bind(&target, &message, false).map(drop)
}

fn row_header(label: &str) -> Option<&str> {
    let rest = label.strip_prefix("Chat ")?;
    Some(
        rest.strip_suffix(" Utkast")
            .or_else(|| rest.strip_suffix(" Draft"))
            .unwrap_or(rest),
    )
}

fn row_candidate(recipient: &str, label: &str, already_found: bool) -> ComResult<bool> {
    let Some(header) = row_header(label) else {
        return Ok(false);
    };
    let matched = contact_candidate(recipient, header)?;
    if matched && already_found {
        return Err(E_FAIL.into());
    }
    Ok(matched)
}

fn row_id(key: &str) -> bool {
    key.strip_prefix("menur").is_some_and(|id| {
        (1..=32).contains(&id.len())
            && id
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
    })
}

fn navigation_scope<'a>(title: &'a str, scope: &str) -> ComResult<Option<&'a str>> {
    let (_, _, chat) = view::parse(title).ok_or(E_FAIL)?;
    if format!("{:X}", Sha256::digest(title.as_bytes())) != scope {
        return Err(E_FAIL.into());
    }
    Ok(chat)
}

fn chat_tab(
    client: &IUIAutomation2,
    target: &Target,
    scope: &str,
) -> ComResult<(u32, IUIAutomationElement)> {
    // SAFETY: Resolve only the fixed Teams tab on the checked, account-bound
    // shell. A meeting, unknown view or already selected Chat cannot qualify.
    unsafe {
        let root = client.ElementFromHandle(target.hwnd())?;
        let title = root.CurrentName()?.to_string();
        if root.CurrentProcessId()? as u32 != target.pid
            || root.CurrentNativeWindowHandle()? != target.hwnd()
            || navigation_scope(&title, scope)?.is_some()
        {
            return Err(E_FAIL.into());
        }
        let items = root.FindAll(
            TreeScope_Descendants,
            &client.CreatePropertyCondition(UIA_AutomationIdPropertyId, &TAB.into())?,
        )?;
        if items.Length()? != 1 {
            return Err(E_FAIL.into());
        }
        let tab = items.GetElement(0)?;
        let pid = tab.CurrentProcessId()?;
        if pid <= 0
            || pid as u32 == target.pid
            || tab.CurrentControlType()? != UIA_TabItemControlTypeId
            || tab.CurrentAutomationId()? != TAB
            || !tab.CurrentIsEnabled()?.as_bool()
            || !tab.CurrentIsControlElement()?.as_bool()
            || tab.CurrentIsPassword()?.as_bool()
            || tab.CurrentIsOffscreen()?.as_bool()
            || tab
                .GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(
                    UIA_SelectionItemPatternId,
                )?
                .CurrentIsSelected()?
                .as_bool()
            || root.CurrentName()? != title.as_str()
        {
            return Err(E_FAIL.into());
        }
        Ok((pid as u32, tab))
    }
}

pub(crate) fn open_chat_tab(target: Target, scope: &str) -> Result<(), Failure> {
    if !valid_scope(scope) {
        return Err(Failure::Denied);
    }
    let _host = host_process(&target)?;
    let client = button::automation_client().map_err(|_| Failure::Failed)?;
    let resolve = || chat_tab(&client, &target, scope).map_err(|_| Failure::Changed);
    let (pid, initial) = resolve()?;
    let _renderer = activate::webview_process(pid)?;
    target.check()?;
    let (current_pid, current) = resolve()?;
    // SAFETY: Only select the twice-verified tab. No keyboard or click fallback.
    unsafe {
        if pid != current_pid
            || !client
                .CompareElements(&initial, &current)
                .map_err(|_| Failure::Changed)?
                .as_bool()
        {
            return Err(Failure::Changed);
        }
        let pattern = current
            .GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)
            .map_err(|_| Failure::Changed)?;
        target.check()?;
        pattern.Select().map_err(|_| Failure::TeamsUnverified)?;
    }
    target.check().map_err(|_| Failure::TeamsUnverified)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum RowAction {
    Reveal,
    Select,
}

fn sidebar_rows(
    client: &IUIAutomation2,
    root: &IUIAutomationElement,
    recipient: &str,
) -> ComResult<(IUIAutomationElementArray, i32)> {
    // SAFETY: Include offscreen rows in duplicate detection. chat_row verifies
    // visibility independently for the tab and intended operation.
    unsafe {
        let role = client.CreatePropertyCondition(
            UIA_ControlTypePropertyId,
            &UIA_TreeItemControlTypeId.0.into(),
        )?;
        let label = client.CreatePropertyConditionEx(
            UIA_NamePropertyId,
            &recipient.into(),
            PropertyConditionFlags_MatchSubstring,
        )?;
        let cache = client.CreateCacheRequest()?;
        cache.AddProperty(UIA_AutomationIdPropertyId)?;
        cache.AddProperty(UIA_NamePropertyId)?;
        let matches = root.FindAllBuildCache(
            TreeScope_Descendants,
            &client.CreateAndConditionFromNativeArray(&[
                Some(client.CreateOrCondition(
                    &client.CreateAndCondition(&role, &label)?,
                    &client.CreatePropertyCondition(UIA_AutomationIdPropertyId, &TAB.into())?,
                )?),
                Some(client.CreatePropertyCondition(UIA_IsPasswordPropertyId, &false.into())?),
            ])?,
            &cache,
        )?;
        let count = matches.Length()?;
        if !(2..=64).contains(&count) {
            return Err(E_FAIL.into());
        }
        Ok((matches, count))
    }
}

fn chat_row(
    client: &IUIAutomation2,
    target: &Target,
    recipient: &str,
    row: &str,
    scope: &str,
    action: RowAction,
) -> ComResult<(u32, IUIAutomationElement, String)> {
    // SAFETY: Look up a unique live tree item within the checked Teams HWND,
    // never by screen coordinates or by a name found inside the conversation.
    unsafe {
        let root = client.ElementFromHandle(target.hwnd())?;
        let title = root.CurrentName()?.to_string();
        let current = navigation_scope(&title, scope)?.ok_or(E_FAIL)?;
        if root.CurrentProcessId()? as u32 != target.pid
            || root.CurrentNativeWindowHandle()? != target.hwnd()
            || action == RowAction::Select && current == recipient
        {
            return Err(E_FAIL.into());
        }
        let (matches, count) = sidebar_rows(client, &root, recipient)?;
        let mut tab = None;
        let mut item = None;
        for i in 0..count {
            let candidate = matches.GetElement(i)?;
            if candidate.CachedAutomationId()? == TAB {
                if tab.replace(candidate).is_some() {
                    return Err(E_FAIL.into());
                }
            } else if row_candidate(
                recipient,
                &candidate.CachedName()?.to_string(),
                item.is_some(),
            )? {
                item = Some(candidate);
            }
        }
        let tab = tab.ok_or(E_FAIL)?;
        let item = item.ok_or(E_FAIL)?;
        let name = item.CurrentName()?.to_string();
        let pid = item.CurrentProcessId()?;
        if pid <= 0
            || pid as u32 == target.pid
            || tab.CurrentProcessId()? != pid
            || tab.CurrentIsOffscreen()?.as_bool()
            || tab.CurrentAutomationId()? != TAB
            || tab.CurrentControlType()? != UIA_TabItemControlTypeId
            || !tab.CurrentIsEnabled()?.as_bool()
            || !tab
                .GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(
                    UIA_SelectionItemPatternId,
                )?
                .CurrentIsSelected()?
                .as_bool()
            || item.CurrentControlType()? != UIA_TreeItemControlTypeId
            || item.CurrentAutomationId()? != row
            || item.CurrentIsOffscreen()?.as_bool() != (action == RowAction::Reveal)
            || !item.CurrentIsEnabled()?.as_bool()
            || !item.CurrentIsControlElement()?.as_bool()
            || !row_candidate(recipient, &name, false)?
        {
            return Err(E_FAIL.into());
        }
        // Fluent's Teams tree can expose its direct group with class fui-Tree.
        let walker = client.ControlViewWalker()?;
        let mut parent = walker.GetParentElement(&item)?;
        for _ in 0..6 {
            if parent.CurrentProcessId()? != pid
                || (action == RowAction::Select && parent.CurrentIsOffscreen()?.as_bool())
            {
                return Err(E_FAIL.into());
            }
            let kind = parent.CurrentControlType()?;
            if kind == UIA_TreeControlTypeId
                || kind == UIA_GroupControlTypeId
                    && parent
                        .CurrentClassName()?
                        .to_string()
                        .split_whitespace()
                        .any(|class| class == "fui-Tree")
            {
                if parent.CurrentIsOffscreen()?.as_bool() || root.CurrentName()? != title.as_str() {
                    return Err(E_FAIL.into());
                }
                return Ok((pid as u32, item, name));
            }
            parent = walker.GetParentElement(&parent)?;
        }
        Err(E_FAIL.into())
    }
}

fn legacy_supported(
    legacy: &IUIAutomationLegacyIAccessiblePattern,
    label: &str,
) -> ComResult<bool> {
    // SAFETY: Inspect only the already bound row's accessible properties.
    unsafe {
        Ok(legacy.CurrentRole()? == ROLE_SYSTEM_OUTLINEITEM
            && legacy.CurrentName()? == label
            && matches!(
                legacy
                    .CurrentDefaultAction()?
                    .to_string()
                    .to_lowercase()
                    .as_str(),
                "select" | "velg" | "click" | "klikk" | "open" | "åpne" | "press" | "trykk"
            ))
    }
}

pub(crate) fn row_action(
    target: Target,
    recipient: &str,
    row: &str,
    scope: &str,
    action: RowAction,
) -> Result<(), Failure> {
    if !identity(recipient, scope) || !row_id(row) {
        return Err(Failure::Denied);
    }
    let _host = host_process(&target)?;
    let client = button::automation_client().map_err(|_| Failure::Failed)?;
    let resolve =
        || chat_row(&client, &target, recipient, row, scope, action).map_err(|_| Failure::Changed);
    let (pid, initial, label) = resolve()?;
    let _renderer = activate::webview_process(pid)?;
    target.check()?;
    let (current_pid, current, current_label) = resolve()?;
    // SAFETY: Both observations must agree, including runtime identity, PID,
    // active account and row label. No fallback after an attempted action.
    unsafe {
        if pid != current_pid
            || label != current_label
            || !client
                .CompareElements(&initial, &current)
                .map_err(|_| Failure::Changed)?
                .as_bool()
        {
            return Err(Failure::Changed);
        }
        if action == RowAction::Reveal {
            let scroll = current
                .GetCurrentPatternAs::<IUIAutomationScrollItemPattern>(UIA_ScrollItemPatternId)
                .map_err(|_| Failure::Changed)?;
            target.check()?;
            scroll
                .ScrollIntoView()
                .map_err(|_| Failure::TeamsUnverified)?;
        } else if let Ok(pattern) = current
            .GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)
        {
            if pattern
                .CurrentIsSelected()
                .map_err(|_| Failure::Changed)?
                .as_bool()
            {
                return Err(Failure::Changed);
            }
            target.check()?;
            pattern.Select().map_err(|_| Failure::TeamsUnverified)?;
        } else {
            let legacy = current
                .GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(
                    UIA_LegacyIAccessiblePatternId,
                )
                .map_err(|_| Failure::Changed)?;
            if !legacy_supported(&legacy, &label).map_err(|_| Failure::Changed)? {
                return Err(Failure::Changed);
            }
            target.check()?;
            legacy
                .DoDefaultAction()
                .map_err(|_| Failure::TeamsUnverified)?;
        }
    }
    target.check().map_err(|_| Failure::TeamsUnverified)
}

fn run(message: Message, expires: u64, receipt: Option<Receipt>) -> Result<Receipt, Failure> {
    message.validate(false)?;
    let sending = receipt.is_some();
    let target = Target {
        window: message.window,
        pid: message.pid,
        expires,
    };
    let Bound {
        _host,
        _renderer,
        client,
        initial,
    } = bind(&target, &message, sending)?;
    let current = |send| -> Result<Chat, Failure> {
        target.check()?;
        let chat = inspect(&client, &target, &message, send).map_err(|_| Failure::Changed)?;
        // SAFETY: Both elements belong to this client and the same renderer.
        let same = unsafe { client.CompareElements(&initial.editor, &chat.editor) }
            .map_err(|_| Failure::Changed)?;
        if chat.proof != initial.proof || !same.as_bool() {
            return Err(Failure::Changed);
        }
        Ok(chat)
    };
    if let Some(receipt) = receipt {
        if receipt.proof != initial.proof || now() >= receipt.expires {
            return Err(Failure::Changed);
        }
        let chat = current(true)?;
        // SAFETY: Only the aligned Send button can expose this pattern. We
        // consume the receipt even if Invoke fails or returns an unknown result.
        unsafe {
            let button = chat.send.as_ref().ok_or(Failure::Changed)?;
            let invoke = button
                .GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                .map_err(|_| Failure::Changed)?;
            if !chat.contains(&message.body).map_err(|_| Failure::Changed)?
                || now() >= receipt.expires
            {
                return Err(Failure::Changed);
            }
            target.check()?;
            invoke.Invoke().map_err(|_| Failure::TeamsUnverified)?;
        }
    } else {
        if !initial.contains("").map_err(|_| Failure::Changed)? {
            return Err(Failure::TeamsOccupied);
        }
        target.check()?;
        // SAFETY: Focus and ValuePattern are scoped only to the verified editor.
        // Recheck the exact chat and empty editor after focusing, before writing.
        unsafe {
            initial.editor.SetFocus().map_err(|_| Failure::Changed)?;
            let chat = current(false)?;
            let value = chat.value().map_err(|_| Failure::Changed)?;
            if !chat
                .editor
                .CurrentHasKeyboardFocus()
                .map_err(|_| Failure::Changed)?
                .as_bool()
            {
                return Err(Failure::Changed);
            }
            if !chat.contains("").map_err(|_| Failure::Changed)? {
                return Err(Failure::TeamsOccupied);
            }
            target.check()?;
            value
                .SetValue(&BSTR::from(message.body.as_str()))
                .map_err(|_| Failure::TeamsUnverified)?;
        }
    }
    // Repeat readback only. A cleared composer confirms local submission,
    // never delivery. Any interruption after dispatch has an uncertain result.
    let expected = if sending { "" } else { message.body.as_str() };
    let deadline = now() + 1200;
    loop {
        let observed = current(false).map_err(|_| Failure::TeamsUnverified)?;
        if observed
            .contains(expected)
            .map_err(|_| Failure::TeamsUnverified)?
        {
            target.check().map_err(|_| Failure::TeamsUnverified)?;
            return Ok(Receipt {
                proof: initial.proof,
                expires: now() + 90_000,
            });
        }
        if now() >= deadline {
            return Err(Failure::TeamsUnverified);
        }
        thread::sleep(Duration::from_millis(40));
    }
}

pub(crate) fn draft(message: Message, expires: u64) -> Result<Receipt, Failure> {
    run(message, expires, None)
}

pub(crate) fn send(message: Message, expires: u64, receipt: Receipt) -> Result<(), Failure> {
    run(message, expires, Some(receipt)).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    const TITLE: &str = "Chat | Alex Morgan | Org | Account | Microsoft Teams";

    #[test]
    fn chat_navigation_scope_rejects_stale_or_unknown_views() {
        let title = "Kalender | Org | work | Microsoft Teams";
        let scope = format!("{:X}", Sha256::digest(title.as_bytes()));
        assert_eq!(navigation_scope(title, &scope).unwrap(), None);
        assert!(navigation_scope(&title.replace("work", "personal"), &scope).is_err());
        assert!(navigation_scope(TITLE, &scope).is_err());
        let other = "Meeting | Org | work | Microsoft Teams";
        let other_scope = format!("{:X}", Sha256::digest(other.as_bytes()));
        assert!(navigation_scope(other, &other_scope).is_err());
        let chat_scope = format!("{:X}", Sha256::digest(TITLE.as_bytes()));
        assert_eq!(
            navigation_scope(TITLE, &chat_scope).unwrap(),
            Some("Alex Morgan")
        );
    }

    #[test]
    #[ignore = "Read-only Teams host and chat tab check. Requires GLIDE_TEST_TEAMS_HWND."]
    fn live_host_without_actions() {
        crate::probe_window("GLIDE_TEST_TEAMS_HWND", |target| {
            let _host = verified_host(target.pid).unwrap();
            let client = button::automation_client().unwrap();
            // SAFETY: Restrict UIA to this pinned host and the fixed chat tab.
            // Query metadata only, without reading names, conversations or field text.
            unsafe {
                let root = client.ElementFromHandle(target.hwnd()).unwrap();
                assert_eq!(root.CurrentProcessId().unwrap() as u32, target.pid);
                assert!(root.CurrentNativeWindowHandle().unwrap() == target.hwnd());
                let condition = client
                    .CreatePropertyCondition(UIA_AutomationIdPropertyId, &TAB.into())
                    .unwrap();
                let tab = root.FindFirst(TreeScope_Descendants, &condition).unwrap();
                let pid = tab.CurrentProcessId().unwrap() as u32;
                assert_ne!(pid, target.pid);
                let _renderer = activate::webview_process(pid).unwrap();
                assert!(tab.CurrentControlType().unwrap() == UIA_TabItemControlTypeId);
                assert!(tab.CurrentIsEnabled().unwrap().as_bool());
                let _selected = tab
                    .GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(
                        UIA_SelectionItemPatternId,
                    )
                    .unwrap()
                    .CurrentIsSelected()
                    .unwrap();
            }
        });
    }

    #[test]
    fn focus_requires_the_exact_teams_entry_and_live_host() {
        let entry = serde_json::json!({
            "name": "Microsoft Teams", "package": FAMILY, "id": APP_ID, "target": "", "arguments": ""
        });
        assert!(installed(&serde_json::from_value(entry.clone()).unwrap()));
        for (field, value) in [
            ("name", "Terminal"),
            ("package", "MSTeams_Other"),
            ("id", "MSTeams_8wekyb3d8bbwe!Other"),
            ("target", r"C:\Apps\ms-teams.exe"),
            ("arguments", "--open"),
        ] {
            let mut invalid = entry.clone();
            invalid[field] = value.into();
            let entry = serde_json::from_value(invalid).unwrap();
            assert!(!installed(&entry));
        }
        let path = r"C:\Program Files\WindowsApps\Teams\MS-Teams.exe";
        assert!(host_matches(path, FAMILY, APP_ID));
        assert!(!host_matches(path, "Other", APP_ID));
        assert!(!host_matches(path, FAMILY, "Other"));
        assert!(!host_matches(r"C:\Apps\other-ms-teams.exe", FAMILY, APP_ID));
        assert!(!host_matches(r"C:\Apps\ms-teams.exe.bak", FAMILY, APP_ID));
    }

    #[test]
    #[ignore = "Read-only Teams sidebar probe. Requires GLIDE_TEST_TEAMS_HWND and GLIDE_TEST_TEAMS_FIRST."]
    fn reads_visible_sidebar_patterns_without_actions() {
        use windows::Win32::{
            System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize},
            UI::WindowsAndMessaging::{GetWindowThreadProcessId, IsIconic, IsWindowVisible},
        };
        fn probe(mut target: Target, first: &str) -> ComResult<()> {
            // SAFETY: The test accepts an explicit visible HWND without activating it.
            // Validate its Teams package before reading any UIA data. No action calls.
            unsafe {
                let hwnd = target.hwnd();
                if !IsWindowVisible(hwnd).as_bool()
                    || IsIconic(hwnd).as_bool()
                    || GetWindowThreadProcessId(hwnd, Some(&mut target.pid)) == 0
                {
                    return Err(E_FAIL.into());
                }
                let _host = verified_host(target.pid).map_err(|_| E_FAIL)?;
                let client = button::automation_client()?;
                let root = client.ElementFromHandle(hwnd)?;
                if root.CurrentProcessId()? as u32 != target.pid
                    || root.CurrentNativeWindowHandle()? != hwnd
                {
                    return Err(E_FAIL.into());
                }
                eprintln!("host=verified");
                let title = root.CurrentName()?.to_string();
                let scope = format!("{:X}", Sha256::digest(title.as_bytes()));
                let (rows, count) = sidebar_rows(&client, &root, first)?;
                let mut found = None;
                let prefix = format!("{first} ");
                for i in 0..count {
                    let item = rows.GetElement(i)?;
                    let id = item.CachedAutomationId()?.to_string();
                    let label = item.CachedName()?.to_string();
                    let Some(header) = row_header(&label).filter(|h| h.starts_with(&prefix)) else {
                        continue;
                    };
                    let candidate = header
                        .match_indices(' ')
                        .find_map(|(i, _)| presence(&header[i + 1..]).then_some(&header[..i]));
                    let Some(name) = candidate.filter(|n| identity(n, &scope)) else {
                        if contact_candidate(first, header)? {
                            return Err(E_FAIL.into());
                        }
                        continue;
                    };
                    if !row_id(&id) || found.replace((name.to_owned(), id)).is_some() {
                        return Err(E_FAIL.into());
                    }
                }
                let (name, id) = found.ok_or(E_FAIL)?;
                eprintln!("unique=true already_active={}", valid_title(&title, &name));
                if valid_title(&title, &name) {
                    return Ok(());
                }
                let (pid, item, label) =
                    chat_row(&client, &target, &name, &id, &scope, RowAction::Select)?;
                let _renderer = activate::webview_process(pid).map_err(|_| E_FAIL)?;
                let selection = item
                    .GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(
                        UIA_SelectionItemPatternId,
                    )
                    .ok();
                let selectable = selection
                    .as_ref()
                    .is_some_and(|p| p.CurrentIsSelected().is_ok_and(|s| !s.as_bool()));
                let legacy = item
                    .GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(
                        UIA_LegacyIAccessiblePatternId,
                    )
                    .is_ok_and(|p| legacy_supported(&p, &label).unwrap_or(false));
                eprintln!(
                    "row=verified selection={} selectable={selectable} legacy_supported={legacy}",
                    selection.is_some()
                );
                if !(selectable || selection.is_none() && legacy)
                    || root.CurrentName()? != title.as_str()
                {
                    return Err(E_FAIL.into());
                }
                Ok(())
            }
        }
        let first = std::env::var("GLIDE_TEST_TEAMS_FIRST").unwrap_or_default();
        assert!(!first.is_empty() && first.len() <= 80 && first.chars().all(char::is_alphabetic));
        let window = std::env::var("GLIDE_TEST_TEAMS_HWND")
            .ok()
            .and_then(|v| v.parse().ok())
            .expect("Provide a visible Teams HWND");
        let target = Target {
            window,
            pid: 0,
            expires: now() + 5000,
        };
        // SAFETY: The probe drops all COM interfaces before uninitializing this thread.
        unsafe {
            assert!(CoInitializeEx(None, COINIT_MULTITHREADED).is_ok());
            let result = probe(target, &first);
            CoUninitialize();
            assert!(result.is_ok(), "Could not verify the Teams sidebar.");
        }
    }

    fn message() -> Message {
        Message {
            window: 1,
            pid: 2,
            recipient: "Alex Morgan".into(),
            row: "menur7i".into(),
            editor: "new-message-11111111-2222-3333-4444-555555555555".into(),
            scope: format!("{:X}", Sha256::digest(TITLE.as_bytes())),
            body: "kommer du inn?".into(),
        }
    }

    #[test]
    fn final_inspection_rejects_offscreen_duplicates_and_replaced_rows() {
        let m = message();
        let label = "Chat Alex Morgan Away Draft";
        assert!(m.bound_row("menur7i", label, false, false).unwrap());
        for found in [false, true] {
            assert!(m.bound_row("menur7j", label, true, found).is_err());
            assert!(m.bound_row("menur7j", label, false, found).is_err());
            assert!(m.bound_row("menur7i", label, true, found).is_err());
            assert!(
                !m.bound_row("menur7j", "Chat Alex Morgan Smith Busy", true, found)
                    .unwrap()
            );
        }
        assert!(m.bound_row("menur7i", label, false, true).is_err());
    }

    #[test]
    fn external_badge_does_not_strip_group_members_or_bypass_identity_checks() {
        let header = "Johan Nord Ekstern og ukjent Frakoblet";
        assert!(same_contact(
            "Johan Nord",
            header,
            &format!("Chat {header} Utkast")
        ));
        assert!(!same_contact(
            "Johan Nord",
            header,
            "Chat Johan Nord Frakoblet"
        ));
        assert!(!same_contact(
            "Johan Nord",
            "Johan Nord og Kari Nord Borte",
            "Chat Johan Nord og Kari Nord Borte"
        ));
        assert!(contact_candidate("Johan Nord", "Johan Nord Ekstern og ukjent").is_err());
        assert!(row_candidate("Johan Nord", &format!("Chat {header}"), true).is_err());
    }

    #[test]
    fn navigation_rejects_near_matches_groups_and_unknown_actions() {
        assert!(row_id("menur7i"));
        for id in ["menur", "menur7i\n", "menu", "menur_1", "listItemr7i"] {
            assert!(!row_id(id));
        }
        assert!(row_candidate("Alex Morgan", "Chat Alex Morgan Borte Utkast", false).unwrap());
        assert!(row_candidate("Alex Morgan", "Chat Alex Morgan Away", false).unwrap());
        for label in [
            "Chat Alex Morgan Smith Away",
            "Chat Alex Morgan and Vic",
            "Chat Alex Morgan",
            "Chat Alex Morgan Busy Meeting",
            "Group Alex Morgan Busy",
        ] {
            assert!(!matches!(
                row_candidate("Alex Morgan", label, false),
                Ok(true)
            ));
        }
    }

    #[test]
    fn one_person_can_coexist_with_groups_and_longer_names() {
        let mut found = false;
        for label in [
            "Chat Sam, Alex Morgan",
            "Chat Alex Morgan og Sam",
            "Chat Alex Morgan Borte Utkast",
            "Chat Alex Morgan and Sam",
            "Chat Alex Morgan, Sam",
            "Chat Alex Morgan Smith I et møte Draft",
            "Chat Alex Morgan-Jones Busy",
        ] {
            if row_candidate("Alex Morgan", label, found).unwrap() {
                assert_eq!(label, "Chat Alex Morgan Borte Utkast");
                found = true;
            }
        }
        assert!(found);
        assert!(!person("Alex Morgan og Sam"));
        assert!(!person("Alex Morgan and Sam"));
        assert!(person("Alex Morgan Anders"));
    }

    #[test]
    fn duplicate_or_unrecognised_person_blocks_selection_in_either_order() {
        assert!(row_candidate("Alex Morgan", "Chat Alex Morgan Away", true).is_err());
        for label in [
            "Chat Alex Morgan",
            "Chat Alex Morgan Utkast",
            "Chat Alex Morgan Unknown",
            "Chat Alex Morgan Busy Meeting",
            "Chat Alex Morgan\u{a0}Borte",
            "Chat Alex Morgan•Busy",
            "Chat Alex Morgan Busy Away",
            "Chat Alex Morgan Busy and unavailable",
        ] {
            for found in [false, true] {
                assert!(row_candidate("Alex Morgan", label, found).is_err());
            }
        }
    }

    #[test]
    fn only_a_verified_editor_and_one_literal_line() {
        assert!(message().validate(false).is_ok());
        assert_eq!(message().validate(true), Err(Failure::Denied));
        let mut item = message();
        for invalid in [
            "",
            "  ",
            "\u{200b}",
            "Æ\nØ",
            "/submit",
            "Send \u{202e}",
            "Hello\u{fffc}",
            &"a".repeat(501),
        ] {
            item.body = invalid.into();
            assert_eq!(item.validate(false), Err(Failure::Denied));
        }
        let mut item = message();
        item.row = "menur".into();
        assert_eq!(item.validate(false), Err(Failure::Denied));
        let mut item = message();
        item.editor.push('0');
        assert_eq!(item.validate(false), Err(Failure::Denied));
        let mut item = message();
        item.recipient = "Alex".into();
        assert_eq!(item.validate(false), Err(Failure::Denied));
        let mut item = message();
        item.scope = "x".repeat(64);
        assert_eq!(item.validate(false), Err(Failure::Denied));
    }

    #[test]
    fn title_sidebar_and_header_agree_on_one_person() {
        assert!(valid_title(TITLE, "Alex Morgan"));
        assert!(!valid_title(TITLE, "Alex"));
        assert!(!valid_title(
            "Meeting | Alex Morgan | Org | Account | Microsoft Teams",
            "Alex Morgan"
        ));
        assert!(same_contact(
            "Alex Morgan",
            "Alex Morgan Borte",
            "Chat Alex Morgan Borte Utkast"
        ));
        assert!(same_contact(
            "Alex Morgan",
            "Alex Morgan Busy",
            "Chat Alex Morgan Busy"
        ));
        for wrong in [
            "Chat Alex Morgan and Jane Busy",
            "Chat Alex Morgan Busy Group",
            "Chat Alex Morgan Away",
            "Chat Alex Morgan-Jones Busy",
        ] {
            assert!(!same_contact("Alex Morgan", "Alex Morgan Busy", wrong));
        }
        assert!(!same_contact(
            "Alex Morgan",
            "Alex Morgan Smith Busy",
            "Chat Alex Morgan Smith Busy"
        ));
    }

    #[test]
    fn exact_plain_text_and_empty_editor() {
        for end in ["", "\r", "\n", "\r\n"] {
            assert!(matches_text(end, end, ""));
            let text = format!("hei{end}");
            assert!(matches_text(&text, &text, "hei"));
        }
        for occupied in [" ", "\n\n", "\u{200B}", "hello", " hello ", "\u{fffc}"] {
            assert!(!matches_text(occupied, occupied, ""));
        }
        assert!(!matches_text("abc\n", "abc", "abc"));
        assert!(!matches_text("abc\n", "abc\n", "ab"));
        assert!(!matches_text("abc \n", "abc \n", "abc"));
    }

    #[test]
    fn receipt_binds_body_editor_person_process_and_account() {
        let original = message().proof(TITLE, 3);
        assert_ne!(original, message().proof(TITLE, 4));
        assert_ne!(
            original,
            message().proof(&TITLE.replace("Account", "Other"), 3)
        );
        for changed in [
            Message {
                pid: 3,
                ..message()
            },
            Message {
                window: 4,
                ..message()
            },
            Message {
                body: "Another message".into(),
                ..message()
            },
            Message {
                row: "menur7j".into(),
                ..message()
            },
            Message {
                editor: "new-message-99999999-2222-3333-4444-555555555555".into(),
                ..message()
            },
            Message {
                recipient: "Alex Morgan Smith".into(),
                ..message()
            },
        ] {
            assert_ne!(original, changed.proof(TITLE, 3));
        }
    }

    #[test]
    fn only_adjacent_send_control() {
        let editor = RECT {
            left: 101,
            top: 808,
            right: 602,
            bottom: 841,
        };
        let button = RECT {
            left: 744,
            top: 812,
            right: 772,
            bottom: 840,
        };
        assert!(adjacent(editor, button));
        assert!(!adjacent(
            editor,
            RECT {
                top: 40,
                bottom: 70,
                ..button
            }
        ));
        assert!(!adjacent(
            editor,
            RECT {
                left: 120,
                right: 148,
                ..button
            }
        ));
    }
}
