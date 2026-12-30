//! Fill only an empty, account-bound web compose form. Never put recipient or
//! message text in a URL. The send receipt expires on the next helper command.
mod chrome;

use crate::{Failure, Target, button, input};
use chrome::Service;
use regex::Regex;
use serde::Deserialize;
use std::{sync::LazyLock, thread, time::Duration};
use windows::{
    Win32::{Foundation::E_FAIL, UI::Accessibility::*},
    core::{BSTR, Result as Read},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Message {
    window: isize,
    pid: u32,
    service: Service,
    sender: String,
    recipient: String,
    body: String,
    for_send: bool,
}

fn address(text: &str) -> bool {
    static ADDRESS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\A[a-z0-9_+'-]+(?:\.[a-z0-9_+'-]+)*@(?:[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,63}\z").unwrap()
    });
    text.is_ascii()
        && text.len() <= 254
        && matches!(text.find('@'), Some(1..=64))
        && ADDRESS.is_match(text)
}

fn require(ok: bool) -> Read<()> {
    if ok { Ok(()) } else { Err(E_FAIL.into()) }
}

struct Form {
    page: IUIAutomationElement,
    from: IUIAutomationElement,
    to: IUIAutomationElement,
    body: IUIAutomationElement,
}

impl Form {
    fn same(&self, client: &IUIAutomation2, other: &Self) -> Read<()> {
        // SAFETY: These live UIA elements belong to the same client on this thread.
        unsafe {
            require(
                client.CompareElements(&self.page, &other.page)?.as_bool()
                    && client.CompareElements(&self.from, &other.from)?.as_bool()
                    && client.CompareElements(&self.to, &other.to)?.as_bool()
                    && client.CompareElements(&self.body, &other.body)?.as_bool(),
            )
        }
    }
}

fn field_value(edit: &IUIAutomationElement) -> Read<IUIAutomationValuePattern> {
    // SAFETY: Only a checked editor in the pinned document supports this pattern.
    unsafe {
        require(
            !edit.CurrentIsPassword()?.as_bool()
                && !edit.CurrentIsOffscreen()?.as_bool()
                && edit.CurrentIsEnabled()?.as_bool(),
        )?;
        edit.GetCurrentPatternAs(UIA_ValuePatternId)
    }
}

fn sender_button(label: &str) -> Option<&str> {
    let (name, value) = label.split_once(':')?;
    matches!(name.to_lowercase().as_str(), "from" | "fra").then_some(value)
}

fn verify_sender(from: &IUIAutomationElement, sender: &str) -> Read<()> {
    // SAFETY: The control is an observed sender selector in this dedicated composer.
    unsafe {
        require(!from.CurrentIsOffscreen()?.as_bool() && !from.CurrentIsPassword()?.as_bool())?;
        let name = from.CurrentName()?.to_string();
        if from.CurrentControlType()? == UIA_ButtonControlTypeId {
            return require(chrome::exact_sender(
                sender_button(&name).ok_or(E_FAIL)?,
                sender,
            ));
        }
        require(matches!(
            name.trim_end_matches(':').to_lowercase().as_str(),
            "from" | "fra"
        ))?;
        require(chrome::exact_sender(
            &field_value(from)?.CurrentValue()?.to_string(),
            sender,
        ))
    }
}

fn form(
    client: &IUIAutomation2,
    target: &Target,
    message: &Message,
    to: &str,
    body: &str,
) -> Read<Form> {
    let bound = || {
        target
            .check()
            .map_err(|_| windows::core::Error::from(E_FAIL))
    };
    bound()?;
    // SAFETY: All traversal stays within this client's current, verified browser
    // window. Only known form fields are read. Unknown or duplicate editors stop the operation.
    unsafe {
        let root = client.ElementFromHandle(target.hwnd())?;
        let (url, page) = chrome::toolbar(client, &root, target.pid, bound)?;
        let expected = message.service.compose(&message.sender);
        require(chrome::composer(&expected, &url))?;
        let role = |id: UIA_CONTROLTYPE_ID| {
            client.CreatePropertyCondition(UIA_ControlTypePropertyId, &id.0.into())
        };
        let fields = page.FindAll(
            TreeScope_Descendants,
            &client.CreateAndCondition(
                &client.CreateOrConditionFromNativeArray(&[
                    Some(role(UIA_EditControlTypeId)?),
                    Some(role(UIA_ComboBoxControlTypeId)?),
                    Some(role(UIA_ListItemControlTypeId)?),
                    Some(role(UIA_ButtonControlTypeId)?),
                    Some(role(UIA_DocumentControlTypeId)?),
                ])?,
                &client.CreatePropertyCondition(UIA_IsOffscreenPropertyId, &false.into())?,
            )?,
        )?;
        let count = fields.Length()?;
        require((3..=64).contains(&count))?;
        let (mut from, mut recipient, mut editor) = (None, None, None);
        for i in 0..count {
            bound()?;
            let edit = fields.GetElement(i)?;
            let role = edit.CurrentControlType()?;
            if role == UIA_ButtonControlTypeId {
                let label = edit.CurrentName()?.to_string();
                if sender_button(&label).is_some() {
                    require(from.is_none())?;
                    from = Some(edit);
                } else {
                    // A chip can represent another recipient outside the edit value.
                    require(!label.contains('@'))?;
                }
                continue;
            }
            require(role == UIA_EditControlTypeId || role == UIA_ComboBoxControlTypeId)?;
            let value = field_value(&edit)?;
            let name = edit
                .CurrentName()?
                .to_string()
                .trim_end_matches(':')
                .to_lowercase();
            let wanted = match name.as_str() {
                "from" | "fra" if from.is_none() => {
                    from = Some(edit);
                    continue;
                }
                "to" | "til" | "recipients" | "mottakere" if recipient.is_none() => {
                    recipient = Some(edit);
                    to
                }
                "message body" | "message" | "meldingstekst" | "melding" if editor.is_none() => {
                    editor = Some(edit);
                    body
                }
                "subject" | "emne" | "cc" | "bcc" | "kopi" | "blindkopi" => "",
                _ => return Err(E_FAIL.into()),
            };
            require(value.CurrentValue()? == wanted)?;
        }
        let (current_url, current_page) = chrome::toolbar(client, &root, target.pid, bound)?;
        require(url == current_url && client.CompareElements(&page, &current_page)?.as_bool())?;
        let from = from.ok_or(E_FAIL)?;
        verify_sender(&from, &message.sender)?;
        Ok(Form {
            page,
            from,
            to: recipient.ok_or(E_FAIL)?,
            body: editor.ok_or(E_FAIL)?,
        })
    }
}

fn write(target: &Target, field: &IUIAutomationElement, text: &str) -> Result<(), Failure> {
    let value = field_value(field).map_err(|_| Failure::Changed)?;
    // SAFETY: Only the verified empty editor is changed, without focus, keys
    // or clipboard. A failed write or readback must never be retried.
    unsafe {
        if value
            .CurrentIsReadOnly()
            .map_err(|_| Failure::Changed)?
            .as_bool()
            || !value
                .CurrentValue()
                .map_err(|_| Failure::Changed)?
                .is_empty()
        {
            return Err(Failure::DraftExists);
        }
        target.check()?;
        value
            .SetValue(&BSTR::from(text))
            .map_err(|_| Failure::Compose)?;
        if value.CurrentValue().map_err(|_| Failure::Compose)? != text {
            return Err(Failure::Compose);
        }
    }
    target.check()
}

pub(crate) struct Receipt {
    client: IUIAutomation2,
    original: Form,
    message: Message,
    expires: u64,
}

pub(crate) fn place(message: Message, expires: u64) -> Result<Option<Receipt>, Failure> {
    static FORBIDDEN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[\p{Cc}\p{Cf}\x{2028}\x{2029}\x{fffc}]").unwrap());
    if !address(&message.sender)
        || !address(&message.recipient)
        || message.body.trim().is_empty()
        || message.body.encode_utf16().count() > 1000
        || FORBIDDEN.is_match(&message.body)
    {
        return Err(Failure::Denied);
    }
    let target = Target {
        window: message.window,
        pid: message.pid,
        expires,
    };
    target.check()?;
    let _browser = input::browser_process(&target)?;
    let client = button::automation_client().map_err(|_| Failure::Failed)?;
    // A newly opened composer may still be loading. Only repeat observations.
    let until = crate::now() + 2200;
    let original = loop {
        target.check()?;
        if let Ok(form) = form(&client, &target, &message, "", "") {
            break form;
        }
        if crate::now() >= until {
            return Err(Failure::Changed);
        }
        thread::sleep(Duration::from_millis(95));
    };
    write(&target, &original.to, &message.recipient)?;
    let verify = |body: &str| {
        let current = form(&client, &target, &message, &message.recipient, body)?;
        original.same(&client, &current)
    };
    verify("").map_err(|_| Failure::Compose)?;
    write(&target, &original.body, &message.body)?;
    verify(&message.body).map_err(|_| Failure::Compose)?;
    target.check()?;
    Ok(message.for_send.then_some(Receipt {
        client,
        original,
        message,
        expires,
    }))
}

impl Receipt {
    pub(crate) fn submit(self, target: &Target) -> Result<(), Failure> {
        let m = &self.message;
        if (m.window, m.pid) != (target.window, target.pid) || !m.for_send {
            return Err(Failure::Changed);
        }
        let target = Target {
            expires: self.expires.min(target.expires),
            ..*target
        };
        target.check()?;
        let _browser = input::browser_process(&target)?;
        let client = &self.client;
        // SAFETY: Resolve the sole visible Send button in this exact document.
        // Recheck live sender, recipient and literal body before the one invocation.
        unsafe {
            let condition = client
                .CreateAndConditionFromNativeArray(&[
                    Some(
                        client
                            .CreatePropertyCondition(
                                UIA_ControlTypePropertyId,
                                &UIA_ButtonControlTypeId.0.into(),
                            )
                            .map_err(|_| Failure::Changed)?,
                    ),
                    Some(
                        client
                            .CreatePropertyCondition(UIA_IsOffscreenPropertyId, &false.into())
                            .map_err(|_| Failure::Changed)?,
                    ),
                    Some(
                        client
                            .CreatePropertyConditionEx(
                                UIA_NamePropertyId,
                                &"Send".into(),
                                PropertyConditionFlags_IgnoreCase,
                            )
                            .map_err(|_| Failure::Changed)?,
                    ),
                ])
                .map_err(|_| Failure::Changed)?;
            let controls = self
                .original
                .page
                .FindAll(TreeScope_Descendants, &condition)
                .map_err(|_| Failure::Changed)?;
            if controls.Length().map_err(|_| Failure::Changed)? != 1 {
                return Err(Failure::Changed);
            }
            let button = controls.GetElement(0).map_err(|_| Failure::Changed)?;
            let invoke: IUIAutomationInvokePattern = button
                .GetCurrentPatternAs(UIA_InvokePatternId)
                .map_err(|_| Failure::Changed)?;
            let current =
                form(client, &target, m, &m.recipient, &m.body).map_err(|_| Failure::Changed)?;
            self.original
                .same(client, &current)
                .map_err(|_| Failure::Changed)?;
            if !button
                .CurrentIsEnabled()
                .map_err(|_| Failure::Changed)?
                .as_bool()
                || button
                    .CurrentIsOffscreen()
                    .map_err(|_| Failure::Changed)?
                    .as_bool()
                || !button
                    .CurrentName()
                    .map_err(|_| Failure::Changed)?
                    .to_string()
                    .eq_ignore_ascii_case("Send")
            {
                return Err(Failure::Changed);
            }
            target.check()?;
            invoke.Invoke().map_err(|_| Failure::Compose)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn explicit_sender_buttons_only() {
        let owner = "person@example.org";
        let matches =
            |label| sender_button(label).is_some_and(|value| chrome::exact_sender(value, owner));
        assert!(matches("From: Name <person@example.org>"));
        assert!(matches("Fra: person@example.org"));
        assert!(!matches("From: other@example.org"));
        assert!(!matches("From: Display only"));
        assert!(!matches("To: person@example.org"));
        assert!(!matches("Remove: person@example.org"));
    }

    #[test]
    fn one_address_and_no_ambiguous_recipients() {
        assert!(address("foo+work@example.org"));
        for invalid in [
            "foo",
            "foo@example.org;other@example.org",
            "foo@example.org\n",
            "Name <foo@example.org>",
        ] {
            assert!(!address(invalid));
        }
    }
}
