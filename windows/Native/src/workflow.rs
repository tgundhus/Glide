//! Compile the whole request before doing anything. A suggestion, observed label,
//! or model reply can never become a step in this plan.
use crate::{
    catalog::{self, App, Catalog, Target},
    executor::Executor,
    plan::{self, Step},
    pointer, screen,
};
use serde_json::{Value, json};
use std::{
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

mod browser;
mod control;
mod report;

pub(crate) use browser::tab_identity;

const CHANGED: &str = "The active window changed. I stopped here.";
const CANCELLED: &str = "Stopped.";

#[derive(Debug)]
pub enum Action {
    App(App, Option<Target>),
    Site(String),
    Browser(String),
    Note(String),
    View(App, &'static str),
    Answer(String),
    Click(String),
    Point(String),
}

// Compile all app identities and reject uncertain transitions before launching the first app.
pub fn compile(text: &str, apps: &Catalog, prefs: &crate::Prefs) -> Option<Vec<Action>> {
    let steps = plan::parse_with_catalog(text, |label| apps.has_direct_name(label))?;
    resolve(&steps, apps, prefs).ok().flatten()
}

pub fn resolve(
    steps: &[Step],
    apps: &Catalog,
    prefs: &crate::Prefs,
) -> Result<Option<Vec<Action>>, &'static str> {
    let Some(actions) = bind(steps, apps, prefs) else {
        return Ok(None);
    };
    if actions.len() == 1
        || !actions
            .iter()
            .any(|step| matches!(step, Action::Browser(_)))
    {
        return Ok(Some(actions));
    }
    // An unknown foreground is checked live. Once a plan names a destination,
    // reject shortcuts we cannot verify there before any app is launched.
    let mut browser_possible = true;
    let mut allow_tab_keys = true;
    for (index, action) in actions.iter().enumerate() {
        match action {
            Action::App(app, _) => {
                browser_possible = app.supports_browser_shortcuts();
                allow_tab_keys = true;
            }
            Action::View(..) | Action::Note(_) => browser_possible = false,
            Action::Point(_) | Action::Click(_) => allow_tab_keys = false,
            Action::Browser(key) => {
                let dependent = browser::requires_proof(actions.get(index + 1));
                if dependent && !browser::verifiable(key) {
                    return Err("Use Find as the last step. I can’t verify the next action.");
                }
                let scroll = matches!(key.as_str(), "scroll_up" | "scroll_down");
                if (!scroll && !allow_tab_keys) || (!browser_possible && (!scroll || dependent)) {
                    return Err(
                        "I can’t verify that shortcut here. Try it on its own in a browser.",
                    );
                }
            }
            _ => {}
        }
    }
    Ok(Some(actions))
}

fn bind(steps: &[Step], apps: &Catalog, prefs: &crate::Prefs) -> Option<Vec<Action>> {
    let mut result = Vec::with_capacity(steps.len());
    for (index, step) in steps.iter().enumerate() {
        let action = match step {
            Step::Launch(name) => Action::App(apps.resolve(name)?, None),
            Step::Purpose(request) => {
                let role = apps.described_role(request)?;
                Action::App(apps.resolve(role)?, None)
            }
            Step::Focus(name) => {
                let app = apps.resolve(name)?;
                let target = apps.running(&app)?;
                Action::App(app, Some(target))
            }
            Step::Answer(answer) => Action::Answer(answer.clone()),
            Step::Website(address) => Action::Site(address.clone()),
            Step::Mail | Step::Calendar { .. } if prefs.desktop_mail && prefs.context => {
                Action::View(apps.outlook()?, step.mail_view()?)
            }
            Step::Browser(key) if prefs.context => Action::Browser(key.clone()),
            Step::Note(text)
                if prefs.context
                    && matches!(result.last(),Some(Action::App(app, _)) if app.action["builtin"]["name"]=="notepad")
                    && text.encode_utf16().count() <= 400 =>
            {
                Action::Note(text.clone())
            }
            Step::Click(label)
                if prefs.context
                    && plan::direct_press(label)
                    && !matches!(result.last(), Some(Action::Site(_))) =>
            {
                Action::Click(label.clone())
            }
            Step::Point(label) if prefs.context && prefs.follow => Action::Point(label.clone()),
            _ => return None,
        };
        // Opening a URL does not prove the browser loaded that URL. Do not act within it.
        if index > 0
            && matches!(result.last(), Some(Action::Site(_)))
            && !matches!(action, Action::Site(_) | Action::App(..) | Action::View(..))
        {
            return None;
        }
        // A scroll has no named destination we can check after Invoke.
        if matches!(result.last(), Some(Action::Click(_))) && matches!(action, Action::Browser(_)) {
            return None;
        }
        result.push(action);
    }
    (!result.is_empty()).then_some(result)
}

fn cancelled(flag: &AtomicBool) -> Result<(), String> {
    if flag.load(Ordering::Acquire) {
        Err(CANCELLED.into())
    } else {
        Ok(())
    }
}

fn live(target: (isize, u32)) -> Result<Target, String> {
    catalog::foreground()
        .filter(|t| (t.window, t.pid) == target)
        .ok_or_else(|| CHANGED.into())
}

fn wait_for(
    mut check: impl FnMut(&Target) -> Result<bool, String>,
    stop: &AtomicBool,
) -> Result<Target, String> {
    let until = Instant::now() + Duration::from_millis(4100);
    loop {
        cancelled(stop)?;
        if let Some(t) = catalog::foreground()
            && check(&t)?
        {
            return Ok(t);
        }
        if Instant::now() >= until {
            return Err("I couldn’t verify the destination. Check the app before retrying.".into());
        }
        thread::sleep(Duration::from_millis(24));
    }
}

pub(crate) fn open(
    app: &App,
    pinned: Option<&Target>,
    current: (isize, u32),
    apps: &Catalog,
    executor: &mut Executor,
    stop: &AtomicBool,
) -> Result<Target, String> {
    let before = if current == (0, 0) {
        None
    } else {
        Some(live(current)?)
    };
    if let Some(t) = before
        .as_ref()
        .filter(|t| app.matches(t) && pinned.is_none_or(|p| p == *t))
    {
        return Ok(t.clone());
    }
    let mut running = pinned.cloned().or_else(|| apps.running(app));
    let request = match (&before, &running) {
        (Some(from), Some(to)) => app.activation(from, to),
        (None, Some(_)) => return Err(CHANGED.into()),
        _ => app.action.clone(),
    };
    executor.execute(request, stop)?;
    // Windows can start an app behind the current window. Bind only an unambiguous
    // new window and ask the helper to activate it once, without repeating launch.
    let mut probe = Instant::now() + Duration::from_millis(220);
    let mut unchanged = true;
    wait_for(
        |t| {
            if app.matches(t) && running.as_ref().is_none_or(|p| p == t) {
                return Ok(true);
            }
            unchanged &= before.as_ref() == Some(t);
            if unchanged && running.is_none() && Instant::now() >= probe {
                probe = Instant::now() + Duration::from_millis(150);
                if let Some(to) = apps.unique_visible(app) {
                    live(current)?;
                    executor.execute(app.activation(t, &to), stop)?;
                    running = Some(to);
                }
            }
            Ok(false)
        },
        stop,
    )
}

pub fn run(
    plan: Vec<Action>,
    current: (isize, u32),
    apps: &Catalog,
    executor: &mut Executor,
    stop: &AtomicBool,
) -> Result<String, String> {
    let mut report = report::Report::default();
    let outcome = execute(plan, current, apps, executor, stop, &mut report);
    report.finish(outcome, stop)
}

fn execute(
    plan: Vec<Action>,
    mut current: (isize, u32),
    apps: &Catalog,
    executor: &mut Executor,
    stop: &AtomicBool,
    report: &mut report::Report,
) -> Result<String, String> {
    let mut result = String::new();
    let mut expected: Option<screen::Control> = None;
    let mut page = None;
    let mut plan = plan.into_iter().peekable();
    while let Some(action) = plan.next() {
        cancelled(stop)?;
        let previous_page = page.take();
        let mut send = |action: Value| executor.execute(action, stop);
        match action {
            Action::Answer(text) => result = text,
            Action::Site(address) => {
                if current != (0, 0) {
                    live(current)?;
                }
                send(json!({"website":{"address":address}}))?;
                let target = wait_for(|t| Ok(catalog::browser(t)), stop)?;
                current = (target.window, target.pid);
                result = report.browser();
            }
            Action::App(app, focus) => {
                let t = open(&app, focus.as_ref(), current, apps, executor, stop)?;
                current = (t.window, t.pid);
                result = app.name;
            }
            Action::View(app, view) => {
                let t = open(&app, None, current, apps, executor, stop)?;
                current = (t.window, t.pid);
                let navigate = json!({"window":t.window,"pid":t.pid,"view":view});
                executor.execute(json!({"outlook_navigate":navigate}), stop)?;
                live(current)?;
                executor.execute(json!({"outlook_check":navigate}), stop)?;
                let observed = match view {
                    "tomorrow" => Some(screen::read_tomorrow(t.window, t.pid)),
                    "today" => Some(screen::read_agenda(t.window, t.pid)),
                    _ => None,
                };
                live(current)?;
                cancelled(stop)?;
                result = match observed {
                    Some(rows) => report.agenda(view, rows),
                    None if view == "calendar" => "Calendar".into(),
                    None => "Inbox".into(),
                };
            }
            Action::Note(text) => {
                let t = live(current)?;
                send(json!({"notepad":{"window":t.window,"pid":t.pid,"text":text}}))?;
                live(current)?;
                result = "Note written in Notepad.".into();
            }
            Action::Browser(key) => {
                let t = live(current)?;
                page = browser::run(&t, &key, plan.peek(), previous_page, stop, || {
                    send(json!({"shortcut":{"window":t.window,"pid":t.pid,"action":key}})).map(drop)
                })?;
                live(current)?;
                result = if page.is_some() {
                    "Browser change verified."
                } else {
                    "Shortcut sent."
                }
                .into();
            }
            Action::Point(label) => {
                let t = live(current)?;
                let located = if let Some(proof) = expected.take() {
                    control::recheck(&t, &label, false, &proof)?;
                    proof
                } else {
                    screen::find(t.window, t.pid, &label)?
                };
                live(current)?;
                browser::recheck(previous_page, &t, stop)?;
                page = previous_page;
                let [left, top, right, bottom] = located.bounds;
                pointer::point(left.midpoint(right), top.midpoint(bottom));
                crate::navigation::located(&t, located);
                result = label;
            }
            Action::Click(label) => {
                let t = live(current)?;
                let previous_page = browser::click_origin(previous_page, &t, plan.peek())?;
                let (name, bounds) = match &expected {
                    Some(proof) => (proof.name.clone(), proof.bounds),
                    None => screen::find_control(t.window, t.pid, &label)?,
                };
                if !screen::direct_control(&label, &name) {
                    return Err("Review this control before using it.".into());
                }
                let receipt = send(
                    json!({"preview":{"window":t.window,"pid":t.pid,"label":name,"bounds":bounds}}),
                )?;
                let preview = receipt["seq"].as_u64().ok_or("Missing preview.")?;
                live(current)?;
                expected = control::run(&t, plan.peek(), stop, || {
                    if let Some(proof) = &expected {
                        control::recheck(&t, &label, true, proof)?;
                    }
                    live(current)?;
                    browser::recheck(previous_page, &t, stop)?;
                    send(json!({"click":{"window":t.window,"pid":t.pid,"preview":preview}}))
                        .map(drop)
                })?;
                if expected.is_some() {
                    cancelled(stop)?;
                    page = browser::after_click(previous_page, &t)?;
                }
                result = format!("Pressed {label}.");
            }
        }
    }
    cancelled(stop)?;
    Ok(result)
}
