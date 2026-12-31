//! One submitted request, one verified direct chat. No message enters a model,
//! a command plan or a persistent cache. The same pinned helper owns the draft
//! and consumes its one-use receipt on the only possible submission attempt.
mod battle;
#[path = "../../Executor/src/mattermost/identity.rs"]
mod identity;
#[path = "../../Executor/src/mattermost/image.rs"]
mod image;
mod intent;
mod teams;
#[cfg(test)]
mod tests;

pub(crate) use intent::{addressed, courtesy, review_spoken_app};
pub(crate) use teams::verified_teams_header;

use crate::{
    Prefs,
    catalog::{self, Catalog, Target},
    executor::{Executor, MATTERMOST_RESTART},
    profile::Profile,
    workflow,
};
use regex::Regex;
use serde_json::{Value, json};
use std::sync::{
    LazyLock,
    atomic::{AtomicBool, Ordering},
};
use unicode_normalization::UnicodeNormalization;

const CHANGED: &str = "The active window changed. Check the chat before continuing.";
const VERIFY: &str = "I couldn’t verify the direct chat. Open it and try the full name.";
const SETTINGS_CHANGED: &str = "Chat settings changed. Check the conversation before continuing.";
const SUBMISSION: &str =
    "I couldn’t verify submission. Check the chat before sending anything else. I won’t retry.";

#[derive(Debug, PartialEq, Eq, Copy, Clone)]
enum Channel {
    Teams,
    Mattermost,
    Battle,
    Other,
}

impl Channel {
    fn active(process: &str) -> Option<Self> {
        match process {
            "ms-teams" => Some(Self::Teams),
            "mattermost" => Some(Self::Mattermost),
            "battle.net" => Some(Self::Battle),
            "slack" | "discord" | "signal" | "telegram" | "whatsapp" | "olk" | "outlook" => {
                Some(Self::Other)
            }
            _ => None,
        }
    }
}

#[derive(Debug)]
struct Request {
    app: Option<Channel>,
    recipient: String,
    body: Option<String>,
    send: bool,
}

fn person(name: &str) -> bool {
    static NAME: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^\pL[\pL\pM]*(?:[ '’-]\pL[\pL\pM]*){1,6}$").unwrap());
    name.encode_utf16().count() <= 80
        && name.contains(' ')
        && NAME.is_match(name)
        && !name
            .split(' ')
            .any(|word| word.eq_ignore_ascii_case("and") || word.eq_ignore_ascii_case("og"))
}

fn name_key(name: &str) -> String {
    name.nfc()
        .collect::<String>()
        .replace('’', "'")
        .to_lowercase()
}

fn same_person(full: &str, requested: &str) -> bool {
    let actual = name_key(full);
    let key = name_key(requested);
    actual == key
        || !key.contains(' ')
            && actual
                .split_once(' ')
                .is_some_and(|(first, _)| first == key)
}

#[derive(Clone, Copy)]
struct Barrier<'a> {
    target: &'a Target,
    stop: &'a AtomicBool,
}

impl Barrier<'_> {
    fn check(self) -> Result<(), String> {
        if self.stop.load(Ordering::Acquire) {
            return Err("Stopped.".into());
        }
        if catalog::foreground().as_ref() != Some(self.target) {
            return Err(CHANGED.into());
        }
        Ok(())
    }
}

pub fn matches(text: &str) -> bool {
    intent::matches(text)
}

/// Display an editable request, never a worker action. Including the channel
/// makes an inferred destination visible even if focus shifts during review.
pub fn suggest(
    text: &str,
    origin: (isize, u32),
    prefs: &Prefs,
    stop: &AtomicBool,
) -> Option<String> {
    if !prefs.context || stop.load(Ordering::Acquire) {
        return None;
    }
    let from = catalog::foreground().filter(|t| (t.window, t.pid) == origin)?;
    let destination = Channel::active(&from.process);
    let edit = intent::suggest(text, destination, |recipient| {
        if Profile::read().ok()?.key() != prefs.profile_key {
            return None;
        }
        battle::find(recipient, stop)
            .ok()
            .flatten()
            .map(|(_, name)| name)
    })?;
    if stop.load(Ordering::Acquire) || catalog::foreground().as_ref() != Some(&from) {
        return None;
    }
    Some(edit)
}

// The kernel reports an updated process under its rollback filename.
// This is a reason to stop, never to attribute a window to Mattermost.
fn stale_chat_window(target: &Target) -> bool {
    target.process.len() == 8
        && target.process.bytes().all(|c| c.is_ascii_hexdigit())
        && catalog::windows_live::image(target.pid).is_some_and(|(_, path)| image::rollback(&path))
        && catalog::windows_live::class(windows::Win32::Foundation::HWND(target.window as _))
            .as_deref()
            == Some("Chrome_WidgetWin_1")
}

pub(crate) fn verified_install(app: &catalog::App, teams: bool) -> bool {
    let Some(entry) = app.installed_entry().filter(|e| e.arguments.is_empty()) else {
        return false;
    };
    if teams {
        entry.id == "MSTeams_8wekyb3d8bbwe!MSTeams"
            && entry.package == "MSTeams_8wekyb3d8bbwe"
            && entry.target.is_empty()
    } else {
        entry.package.is_empty()
            && entry
                .target
                .eq_ignore_ascii_case(r"C:\Program Files\Mattermost\Mattermost.exe")
    }
}

fn open_chat(
    app: &catalog::App,
    original: Barrier<'_>,
    apps: &Catalog,
    helper: &mut Executor,
) -> Result<Target, String> {
    original.check()?;
    let from = original.target;
    if app.matches(from) {
        return Ok(from.clone());
    }
    // An app name doesn't specify an account. Never use stacking order to
    // choose a workspace, even when one of its windows is minimized.
    let pinned = apps.unique_running(app)?;
    let target = workflow::open(
        app,
        pinned.as_ref(),
        (from.window, from.pid),
        apps,
        helper,
        original.stop,
    )?;
    // A cold launch can restore several signed-in windows. Verify the
    // destination again before inspecting contacts or selecting a row.
    if apps.unique_running(app)?.as_ref() != Some(&target) {
        return Err(CHANGED.into());
    }
    Ok(target)
}

pub fn run(
    text: &str,
    origin: (isize, u32),
    apps: &Catalog,
    helper: &mut Executor,
    prefs: &Prefs,
    stop: &AtomicBool,
) -> Result<String, String> {
    let req = intent::parse(text)?;
    if !prefs.context {
        return Err("Turn on window recognition to verify the chat.".into());
    }
    if req.body.is_some() && !req.send && !prefs.auto_draft {
        return Err("Automatic drafts are off. Turn them on to place an unsent message.".into());
    }
    let profile = Profile::read()?;
    if profile.key() != prefs.profile_key {
        return Err(SETTINGS_CHANGED.into());
    }
    let unchanged = profile.guard();
    drop(profile);
    let from = catalog::foreground()
        .filter(|t| (t.window, t.pid) == origin)
        .ok_or(CHANGED)?;
    let original = Barrier {
        target: &from,
        stop,
    };
    original.check()?;
    let Some(channel) = req.app.or_else(|| Channel::active(&from.process)) else {
        return Err("Name the chat app or bring the direct chat to the front.".into());
    };
    if channel == Channel::Other {
        return Err(
            "I can’t verify the recipient in that app. Open the direct chat and write there."
                .into(),
        );
    }
    if req.recipient.starts_with('@') && channel != Channel::Mattermost {
        return Err("Use the person’s display name for this chat.".into());
    }
    let mut battle_name = None;
    let target = match channel {
        Channel::Battle => {
            if req.body.is_none() {
                return Err(
                    "Open the detached Battle.net chat and include the message after a colon."
                        .into(),
                );
            }
            let (to, name) = battle::find(&req.recipient, stop)?
                .ok_or("Open the person's Battle.net chat in its own window.")?;
            if to != from {
                if req.app.is_none() {
                    return Err("Name Battle.net to switch to its other chat window.".into());
                }
                if !unchanged() {
                    return Err(SETTINGS_CHANGED.into());
                }
                original.check()?;
                helper.execute(json!({"activate":{"window":from.window,"pid":from.pid,"destination":to.window,"owner":to.pid,
                    "app":{"battle_chat":{"recipient":name}}}}),stop)?;
            }
            battle_name = Some(name);
            to
        }
        Channel::Teams => {
            let app = apps
                .resolve("teams")
                .ok_or("Refresh Apps to locate Microsoft Teams.")?;
            if !verified_install(&app, true) {
                return Err("I couldn’t verify the Teams installation.".into());
            }
            if teams::needs_current(&req) {
                if !app.matches(&from) {
                    return Err(teams::FULL_NAME.into());
                }
                from
            } else {
                open_chat(&app, original, apps, helper)?
            }
        }
        Channel::Mattermost => {
            if req.body.is_none() {
                return Err(
                    "Include the message after a colon for the Mattermost direct chat.".into(),
                );
            }
            if from.process == "mattermost" {
                from
            } else {
                if stale_chat_window(&from) {
                    return Err(MATTERMOST_RESTART.into());
                }
                let app = apps
                    .resolve("mattermost")
                    .ok_or("Open Mattermost and try again.")?;
                if !verified_install(&app, false) {
                    return Err("I couldn’t verify the Mattermost installation.".into());
                }
                open_chat(&app, original, apps, helper).map_err(|error| {
                    if !stop.load(Ordering::Acquire)
                        && catalog::foreground()
                            .as_ref()
                            .is_some_and(stale_chat_window)
                    {
                        MATTERMOST_RESTART.to_owned()
                    } else {
                        error
                    }
                })?
            }
        }
        Channel::Other => return Err(VERIFY.into()),
    };
    if Channel::active(&target.process) != Some(channel) {
        return Err(CHANGED.into());
    }
    let barrier = Barrier {
        target: &target,
        stop,
    };
    let mut dispatch = |action| {
        if !unchanged() {
            return Err(SETTINGS_CHANGED.into());
        }
        barrier.check()?;
        helper.execute(action, stop)
    };
    match channel {
        Channel::Teams => {
            let chat = teams::locate(&target, &req, &mut dispatch, barrier)?;
            direct(&req, chat, true, &mut dispatch)
        }
        Channel::Battle => direct(
            &req,
            json!({"window":target.window,"pid":target.pid,"recipient":battle_name}),
            false,
            &mut dispatch,
        ),
        Channel::Mattermost => mattermost(&req, &target, &mut dispatch),
        Channel::Other => Err(VERIFY.into()),
    }
}

fn direct(
    req: &Request,
    mut chat: Value,
    teams: bool,
    dispatch: &mut impl FnMut(Value) -> Result<Value, String>,
) -> Result<String, String> {
    let name = chat["recipient"].as_str().ok_or(VERIFY)?;
    if !person(name) || !same_person(name, &req.recipient) {
        return Err(VERIFY.into());
    }
    let Some(body) = &req.body else {
        if !teams || req.send {
            return Err(VERIFY.into());
        }
        dispatch(json!({"teams_check":chat}))?;
        return Ok("Verified the Teams direct chat.".into());
    };
    chat["body"] = json!(body);
    let (draft, submit) = if teams {
        ("teams_draft", "teams_send")
    } else {
        ("battle_draft", "battle_send")
    };
    dispatch(json!({(draft):chat}))?;
    finish(req.send, || dispatch(json!({(submit):chat})))
}

fn mattermost(
    req: &Request,
    target: &Target,
    dispatch: &mut impl FnMut(Value) -> Result<Value, String>,
) -> Result<String, String> {
    let body = req.body.as_ref().ok_or(VERIFY)?;
    let approval = dispatch(
        json!({"mattermost_prepare":{"window":target.window,"pid":target.pid,
        "recipient":req.recipient,"body":body,"workspace":null}}),
    )?;
    let preview = approval["seq"]
        .as_u64()
        .filter(|&seq| seq > 0)
        .ok_or(VERIFY)?;
    let (workspace, user) = approval["identity"]
        .as_str()
        .and_then(|v| v.split_once("\n@"))
        .ok_or(VERIFY)?;
    // A complete helper frame may still describe a malformed or stale route.
    // Apply the same direct-chat grammar used for fresh sidebar observations.
    if workspace.len() > 325
        || identity::direct_username(&format!("{workspace}/messages/@{user}")) != Some(user)
        || req
            .recipient
            .strip_prefix('@')
            .is_some_and(|handle| !handle.eq_ignore_ascii_case(user))
    {
        return Err(VERIFY.into());
    }
    let bound = json!({"window":target.window,"pid":target.pid,"preview":preview,"body":body});
    let mut place = bound.clone();
    place["for_send"] = json!(req.send);
    dispatch(json!({"mattermost_place":place}))?;
    // Both operations bind the original prepare sequence, not the place ack.
    finish(req.send, || dispatch(json!({"mattermost_send":bound})))
}

fn finish(send: bool, submit: impl FnOnce() -> Result<Value, String>) -> Result<String, String> {
    if !send {
        return Ok("Draft verified. Nothing was sent.".into());
    }
    submit().map_err(|_| SUBMISSION)?;
    Ok("Submitted once. Delivery hasn’t been confirmed.".into())
}
