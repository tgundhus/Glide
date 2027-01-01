//! One foreground window, one fresh observation per step. An explicit field write
//! never enters a planner. Suggested controls always need a single-use review.
use crate::{
    Prefs, Reply,
    catalog::{self, Target},
    executor::Executor,
    plan, pointer, questions, screen, veya,
};
use serde_json::json;
use std::{
    cell::RefCell,
    collections::{HashSet, VecDeque},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

macro_rules! re {
    ($($part:literal),+ $(,)?) => {{
        static RE: std::sync::LazyLock<regex::Regex>=std::sync::LazyLock::new(||regex::Regex::new(concat!("(?i)",$($part),+)).unwrap());
        &*RE
    }};
}
mod choice;
mod intent;
mod snapshot;
use intent::{Goal, Intent};
pub(crate) use snapshot::runtime_id;

const CHANGED: &str = "The active window or control changed. I stopped there.";
const MISSING: &str = "I couldn't verify a matching control in this window.";
const EXPIRED: &str = "This review expired. Ask again for a fresh preview.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Effect {
    Point,
    Press,
    Focus,
    Select,
    Expand,
    Collapse,
}
impl Effect {
    fn name(self) -> &'static str {
        match self {
            Self::Point => "point to",
            Self::Press => "press",
            Self::Focus => "focus",
            Self::Select => "select",
            Self::Expand => "expand",
            Self::Collapse => "collapse",
        }
    }
    fn past(self) -> &'static str {
        match self {
            Self::Point => "Located",
            Self::Press => "Pressed",
            Self::Focus => "Focused",
            Self::Select => "Selected",
            Self::Expand => "Expanded",
            Self::Collapse => "Collapsed",
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
struct Node {
    label: String,
    role: &'static str,
    id: String,
    bounds: [i32; 4],
    effect: Effect,
    done: bool,
    // A field sharing a name with a button is eligible only for exact focus.
    focus_only: bool,
}

// Local-only identity for the surface whose changing labels were approved.
// A missing browser document is a failed observation, unlike a desktop window.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Surface {
    window: [u8; 32],
    page: Option<[u8; 32]>,
}

impl Surface {
    pub(crate) fn capture(target: &Target) -> Option<Self> {
        Some(Self {
            window: crate::visual::review_stamp(target)?,
            page: crate::visual::review_page(target).ok()?,
        })
    }

    pub(crate) fn current(self, target: &Target) -> bool {
        self.matches(crate::visual::review_stamp(target), || {
            crate::visual::review_page(target)
        })
    }

    fn matches(
        self,
        window: Option<[u8; 32]>,
        page: impl FnOnce() -> Result<Option<[u8; 32]>, &'static str>,
    ) -> bool {
        Some(self.window) == window && page() == Ok(self.page)
    }
}

struct Route {
    target: Target,
    language: Option<crate::synth::Language>,
    goals: VecDeque<Goal>,
    provider: String,
    key: String,
    shared: bool,
    surface: Option<Surface>,
    remember_point: bool,
    used: HashSet<String>,
    proofs: Vec<String>,
    deadline: Instant,
}
impl Route {
    // Never put the title or its fingerprint in the planner payload. This also
    // excludes private, password and messaging surfaces hosted in a browser.
    fn same_surface(&self) -> bool {
        self.surface.is_some_and(|s| s.current(&self.target))
    }

    fn shareable(&self) -> bool {
        !self.provider.is_empty()
            && !questions::reviewed_window(&self.target)
            && self
                .goals
                .iter()
                .all(|goal| !questions::private(&goal.text.to_lowercase().replace('’', "'")))
            && self
                .proofs
                .iter()
                .all(|proof| !questions::private(&proof.to_lowercase()))
    }
}

// Local presses need stable tab identity even on windows whose contents
// must never be submitted to a provider. A shared proposal keeps its
// original, stricter title and page binding throughout approval.
#[derive(Clone, Copy)]
enum ClickScope {
    Local(Option<[u8; 32]>),
    Shared(Surface),
}

impl ClickScope {
    fn bind(
        shared: Option<Surface>,
        local: impl FnOnce() -> Result<Option<[u8; 32]>, &'static str>,
    ) -> Result<Self, &'static str> {
        match shared {
            Some(surface) => Ok(Self::Shared(surface)),
            None => local().map(Self::Local).map_err(|_| CHANGED),
        }
    }

    fn current(
        self,
        local: impl FnOnce() -> Result<Option<[u8; 32]>, &'static str>,
        shared: impl FnOnce(Surface) -> bool,
    ) -> bool {
        match self {
            Self::Local(page) => local() == Ok(page),
            Self::Shared(surface) => shared(surface),
        }
    }
}

enum Review {
    Click {
        label: String,
        seq: u64,
        scope: ClickScope,
    },
    Share(Route),
    Suggest(Route, Node),
}
struct Pending {
    target: Target,
    until: Instant,
    review: Review,
}
struct Location {
    target: Target,
    control: screen::Control,
    until: Instant,
}
thread_local! {
    static PENDING: RefCell<Option<Pending>> = const { RefCell::new(None) };
    static LOCATION: RefCell<Option<Location>> = const { RefCell::new(None) };
}

pub fn located(target: &Target, control: screen::Control) {
    LOCATION.set(Some(Location {
        target: target.clone(),
        control,
        until: Instant::now() + Duration::from_secs(20),
    }));
}

pub fn forget_point() {
    LOCATION.take();
}

pub fn clear() {
    PENDING.take();
}

fn current(target: &Target, stop: &AtomicBool) -> Result<(), String> {
    if stop.load(Ordering::Acquire) {
        return Err("Cancelled.".into());
    }
    if catalog::foreground().as_ref() != Some(target) {
        return Err(CHANGED.into());
    }
    Ok(())
}

fn review(
    target: Target,
    action: Review,
    message: String,
    stop: &AtomicBool,
) -> Result<Reply, String> {
    current(&target, stop)?;
    let until = Instant::now() + Duration::from_secs(28);
    PENDING.set(Some(Pending {
        target,
        until,
        review: action,
    }));
    Ok(Reply::ReviewNavigation(message, until))
}

pub(crate) struct Request(Intent);

pub(crate) fn parse(text: &str) -> Option<Request> {
    intent::parse(text).map(Request)
}

pub(crate) fn scoped_point(text: &str) -> bool {
    matches!(intent::parse(text), Some(Intent::Navigate(goals))
        if goals.len() == 1 && goals.front().is_some_and(|goal|
            goal.effect == Some(Effect::Point) && choice::scoped_search(goal)))
}

pub(crate) fn run<'a>(
    request: Request,
    origin: (isize, u32),
    helper: &mut Executor,
    model: impl FnOnce() -> Option<&'a mut veya::Client>,
    prefs: &Prefs,
    language: Option<crate::synth::Language>,
    stop: &AtomicBool,
) -> Result<Reply, String> {
    clear();
    let location = LOCATION.take();
    if !prefs.context {
        return Err("Enable active window recognition to use this window.".into());
    }
    let target = catalog::foreground()
        .filter(|t| (t.window, t.pid) == origin)
        .ok_or(CHANGED)?;
    current(&target, stop)?;
    if re!(r"^(?:logonui|credentialuibroker|consent|lockapp|keepass.*|1password|bitwarden|dashlane|lastpass|windowssecurity|sechealthui|cmd|powershell.*|pwsh|windowsterminal|conhost|regedit|mmc|glide|glide-native)$").is_match(&target.process)
       || !screen::valid_label(&target.process) {return Err("Glide can't navigate this window.".into());}
    match request.0 {
        Intent::Write {
            label,
            text,
            append,
        } => {
            current(&target, stop)?;
            helper.execute(json!({"write":{"window":target.window,"pid":target.pid,"label":label,"text":text,"append":append}}),stop)?;
            Ok(Reply::Done("Text verified. Nothing submitted.".into()))
        }
        Intent::Press(label) => press(target, &label, Source::Named, helper, stop),
        Intent::PressLocated => {
            let previous = location
                .filter(|l| {
                    !prefs.anonymous
                        && prefs.follow
                        && l.target == target
                        && Instant::now() < l.until
                })
                .ok_or("Name the button you want to press.")?;
            press(
                target,
                &previous.control.name,
                Source::Located(&previous.control),
                helper,
                stop,
            )
        }
        Intent::List => {
            let mut nodes = snapshot::read(&target, true)?;
            nodes.retain(|node| !node.focus_only);
            current(&target, stop)?;
            if nodes.is_empty() {
                return Err(MISSING.into());
            }
            Ok(Reply::Done(
                nodes
                    .iter()
                    .take(12)
                    .map(|n| n.label.as_str())
                    .collect::<Vec<_>>()
                    .join(" · "),
            ))
        }
        Intent::Navigate(goals)
            if !prefs.follow && goals.iter().any(|g| g.effect == Some(Effect::Point)) =>
        {
            Err("Enable the pointer in Settings to show a control.".into())
        }
        Intent::Navigate(goals) => drive(
            Route {
                target,
                language,
                goals,
                provider: prefs.provider_name.clone(),
                key: prefs.profile_key.clone(),
                shared: false,
                surface: None,
                remember_point: !prefs.anonymous,
                used: HashSet::new(),
                proofs: Vec::new(),
                deadline: Instant::now() + Duration::from_secs(120),
            },
            helper,
            model,
            stop,
            None,
        ),
    }
}

fn click(
    target: &Target,
    label: &str,
    seq: u64,
    helper: &mut Executor,
    stop: &AtomicBool,
) -> Result<Reply, String> {
    current(target, stop)?;
    helper.execute(
        json!({"click":{"window":target.window,"pid":target.pid,"preview":seq}}),
        stop,
    )?;
    Ok(Reply::Done(format!("Pressed {label}.")))
}

enum Source<'a> {
    Named,
    Located(&'a screen::Control),
    Proposed(&'a Node, Option<Surface>),
}

fn same_button(node: &Node, resolved: Option<&screen::Control>) -> bool {
    resolved.is_some_and(|control| {
        control.id == node.id && control.name == node.label && control.bounds == node.bounds
    })
}

fn press(
    target: Target,
    name: &str,
    source: Source<'_>,
    helper: &mut Executor,
    stop: &AtomicBool,
) -> Result<Reply, String> {
    current(&target, stop)?;
    let (label, bounds) = match source {
        Source::Proposed(n, _) => {
            if n.label != name || plan::review(name) {
                return Err(CHANGED.into());
            }
            (n.label.clone(), n.bounds)
        }
        Source::Located(previous) => (previous.name.clone(), previous.bounds),
        Source::Named => screen::find_control(target.window, target.pid, name)?,
    };
    let direct = matches!(source, Source::Named) && screen::direct_control(name, &label);
    let shared = match source {
        Source::Proposed(_, surface) => surface,
        _ => None,
    };
    let scope = if direct {
        None
    } else {
        Some(ClickScope::bind(shared, || {
            crate::visual::local_click_page(&target)
        })?)
    };
    current(&target, stop)?;
    let receipt = helper.execute(
        json!({"preview":{"window":target.window,"pid":target.pid,"label":label,"bounds":bounds}}),
        stop,
    )?;
    let seq = receipt["seq"].as_u64().ok_or(MISSING)?;
    // Resolve once after the inert preview. A replacement button can reuse
    // both the name and the rectangle. The helper pins its preview to Invoke.
    if let Source::Proposed(node, surface) = source {
        let now = screen::observe_control(target.window, target.pid, name, true, 1100)?;
        if !same_button(node, now.as_ref()) || surface.is_some_and(|s| !s.current(&target)) {
            return Err(CHANGED.into());
        }
    } else if let Source::Located(original) = source {
        let now = screen::observe_control(target.window, target.pid, name, true, 1100)?;
        if now.as_ref() != Some(original) {
            return Err(CHANGED.into());
        }
    }
    let Some(scope) = scope else {
        return click(&target, &label, seq, helper, stop);
    };
    let message = format!("Press “{label}” in {}?", target.process);
    indicate(bounds);
    review(target, Review::Click { label, seq, scope }, message, stop)
}

fn indicate([left, top, right, bottom]: [i32; 4]) {
    pointer::point(left.midpoint(right), top.midpoint(bottom));
}

fn unchanged(original: &Node, now: &[Node]) -> bool {
    now.iter().any(|n| {
        n.id == original.id
            && n.label == original.label
            && n.role == original.role
            && n.bounds == original.bounds
            && n.focus_only == original.focus_only
            && (original.effect == Effect::Point || n == original)
    })
}

fn proved(node: &Node, now: &[Node]) -> bool {
    now.iter().any(|live| {
        live.label == node.label
            && live.role == node.role
            && live.id == node.id
            && match node.effect {
                Effect::Select | Effect::Focus => live.effect == node.effect && live.done,
                Effect::Expand => live.effect == Effect::Collapse,
                Effect::Collapse => live.effect == Effect::Expand,
                _ => false,
            }
    })
}

// Only read operations belong in this loop. The returned snapshot contains
// both the observed effect and controls revealed by that exact change.
fn verify(
    node: &Node,
    until: Instant,
    mut check: impl FnMut() -> Result<(), String>,
    mut read: impl FnMut(Duration) -> Result<Vec<Node>, String>,
) -> Result<Vec<Node>, String> {
    let mut delay = Duration::from_millis(24);
    loop {
        check()?;
        let remaining = until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err("I couldn't verify the change. I stopped without repeating it.".into());
        }
        if let Ok(nodes) = read(remaining)
            && proved(node, &nodes)
            && Instant::now() < until
        {
            check()?;
            return Ok(nodes);
        }
        std::thread::sleep(delay.min(until.saturating_duration_since(Instant::now())));
        delay = (delay * 2).min(Duration::from_millis(96));
    }
}

fn perform(
    route: &mut Route,
    node: Node,
    mut observed: Vec<Node>,
    helper: &mut Executor,
    stop: &AtomicBool,
) -> Result<Vec<Node>, String> {
    current(&route.target, stop)?;
    if route.shared && !route.same_surface() {
        return Err(CHANGED.into());
    }
    if Instant::now() >= route.deadline || !route.used.insert(node.id.clone()) {
        return Err(EXPIRED.into());
    }
    if node.effect == Effect::Point {
        indicate(node.bounds);
        if route.remember_point {
            located(
                &route.target,
                screen::Control {
                    name: node.label.clone(),
                    bounds: node.bounds,
                    id: node.id.clone(),
                },
            );
        }
    } else if !node.done {
        if node.effect == Effect::Press || plan::review(&node.label) {
            return Err(MISSING.into());
        }
        let t = &route.target;
        helper.execute(
            json!({"navigate":{"window":t.window,"pid":t.pid,"operation":node.effect.name(),
            "label":node.label,"runtime_id":node.id,"bounds":node.bounds}}),
            stop,
        )?;
        let until = route
            .deadline
            .min(Instant::now() + Duration::from_millis(2400));
        observed = verify(
            &node,
            until,
            || current(t, stop),
            |remaining| snapshot::read_with_limit(t, route.shared, remaining),
        )?;
    }
    route
        .proofs
        .push(format!("{} {}", node.effect.past(), node.label));
    Ok(observed)
}

fn drive<'a>(
    mut route: Route,
    helper: &mut Executor,
    model: impl FnOnce() -> Option<&'a mut veya::Client>,
    stop: &AtomicBool,
    mut observed: Option<Vec<Node>>,
) -> Result<Reply, String> {
    while let Some(goal) = route.goals.front() {
        current(&route.target, stop)?;
        if Instant::now() >= route.deadline || route.shared && !route.same_surface() {
            return Err(EXPIRED.into());
        }
        // The read proving the preceding effect is already the next step's
        // starting state. Never carry a snapshot through a review or model call.
        let nodes = match observed.take() {
            Some(nodes) => nodes,
            None => snapshot::read(&route.target, route.shared)?,
        };
        if let Some(node) = choice::exact(goal, &nodes)? {
            if node.effect == Effect::Press {
                if route.goals.len() != 1 {
                    return Err("I can only press a button as the last step.".into());
                }
                return press(
                    route.target,
                    &node.label,
                    Source::Proposed(&node, route.surface),
                    helper,
                    stop,
                );
            }
            observed = Some(perform(&mut route, node, nodes, helper, stop)?);
            route.goals.pop_front();
            continue;
        }
        let proposed = if let Some(n) =
            choice::local(goal, &nodes, &route.used, model, route.language, stop)
        {
            n
        } else if !route.shared {
            if !route.shareable() {
                return Err(MISSING.into());
            }
            route.surface = Some(Surface::capture(&route.target).ok_or(MISSING)?);
            let message = format!(
                "Share the task and changing control labels in {} with {}? Labels can contain private names.",
                route.target.process, route.provider
            );
            return review(route.target.clone(), Review::Share(route), message, stop);
        } else {
            choice::ask(&route, goal, &nodes, stop)?
        };
        current(&route.target, stop)?;
        if !unchanged(&proposed, &snapshot::read(&route.target, route.shared)?) {
            return Err(CHANGED.into());
        }
        if proposed.effect == Effect::Press {
            if route.goals.len() != 1 {
                return Err(MISSING.into());
            }
            return press(
                route.target,
                &proposed.label,
                Source::Proposed(&proposed, route.surface),
                helper,
                stop,
            );
        }
        let message = format!(
            "{} “{}” in {}?",
            proposed.effect.name(),
            proposed.label,
            route.target.process
        );
        indicate(proposed.bounds);
        return review(
            route.target.clone(),
            Review::Suggest(route, proposed),
            message,
            stop,
        );
    }
    Ok(Reply::Done(route.proofs.join(" · ")))
}

pub fn approve<'a>(
    origin: (isize, u32),
    helper: &mut Executor,
    model: impl FnOnce() -> Option<&'a mut veya::Client>,
    stop: &AtomicBool,
) -> Result<Reply, String> {
    let pending = PENDING.take().ok_or(EXPIRED)?;
    if Instant::now() >= pending.until || (pending.target.window, pending.target.pid) != origin {
        return Err(EXPIRED.into());
    }
    current(&pending.target, stop)?;
    match pending.review {
        Review::Click { label, seq, scope } => {
            if !scope.current(
                || crate::visual::local_click_page(&pending.target),
                |s| s.current(&pending.target),
            ) {
                return Err(CHANGED.into());
            }
            click(&pending.target, &label, seq, helper, stop)
        }
        Review::Share(mut route) => {
            if !route.shareable() || crate::profile::Profile::read()?.key() != route.key {
                return Err(CHANGED.into());
            }
            route.shared = true;
            drive(route, helper, || None, stop, None)
        }
        Review::Suggest(mut route, node) => {
            if route.shared && !route.same_surface() {
                return Err(CHANGED.into());
            }
            let now = snapshot::read(&route.target, route.shared)?;
            if !unchanged(&node, &now) {
                return Err(CHANGED.into());
            }
            let reached = route
                .goals
                .front()
                .is_some_and(|goal| choice::reaches(goal, &node));
            let observed = perform(&mut route, node, now, helper, stop)?;
            if reached {
                route.goals.pop_front();
            }
            drive(route, helper, model, stop, Some(observed))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_clicks_require_the_original_tab_without_window_sharing() {
        let local = ClickScope::bind(None, || Ok(Some([7; 32]))).unwrap();
        let no_sharing = |_| panic!("local clicks must not require screenshot eligibility");
        assert!(local.current(|| Ok(Some([7; 32])), no_sharing));
        assert!(!local.current(|| Ok(Some([9; 32])), no_sharing));
        assert!(!local.current(|| Ok(None), no_sharing));
        assert!(!local.current(|| Err("missing"), no_sharing));
        assert!(ClickScope::bind(None, || Err("missing")).is_err());
        let reviewed = Surface {
            window: [8; 32],
            page: Some([7; 32]),
        };
        let shared = ClickScope::bind(Some(reviewed), || panic!("cannot downgrade")).unwrap();
        assert!(shared.current(|| panic!(), |s| s == reviewed));
        assert!(!shared.current(|| Ok(reviewed.page), |_| false));
    }

    #[test]
    fn sharing_and_action_approval_are_bound_to_the_reviewed_document() {
        let surface = Surface {
            window: [7; 32],
            page: Some([1; 32]),
        };
        let window = Some(surface.window);
        assert!(surface.matches(window, || Ok(surface.page)));
        assert!(!surface.matches(window, || Ok(Some([2; 32]))));
        assert!(!surface.matches(window, || Ok(None)));
        assert!(!surface.matches(window, || Err("unreadable")));
        assert!(!surface.matches(Some([8; 32]), || panic!("stale window")));
        assert!(!surface.matches(None, || panic!("no window")));
        let desktop = Surface {
            page: None,
            ..surface
        };
        assert!(desktop.matches(window, || Ok(None)));
        assert!(!desktop.matches(window, || Err("unreadable")));
    }

    #[test]
    fn a_same_label_replacement_cannot_inherit_a_proposed_press() {
        let node = Node {
            label: "Details".into(),
            role: "button",
            id: "42.7".into(),
            effect: Effect::Press,
            done: false,
            focus_only: false,
            bounds: [-40, 10, -20, 25],
        };
        let mut control = screen::Control {
            name: node.label.clone(),
            id: node.id.clone(),
            bounds: node.bounds,
        };
        assert!(same_button(&node, Some(&control)));
        assert!(!same_button(&node, None));
        control.id = "42.8".into();
        assert!(!same_button(&node, Some(&control)));
        control.id = node.id.clone();
        control.bounds[0] += 1;
        assert!(!same_button(&node, Some(&control)));
        control.bounds = node.bounds;
        control.name.push('…');
        assert!(!same_button(&node, Some(&control)));
    }

    #[test]
    fn verification_returns_newly_revealed_controls_only_after_a_fresh_target_check() {
        let menu = Node {
            label: "Filter".into(),
            role: "tree",
            id: "42.7".into(),
            effect: Effect::Expand,
            done: false,
            focus_only: false,
            bounds: [5, 10, 20, 25],
        };
        let opened = Node {
            effect: Effect::Collapse,
            ..menu.clone()
        };
        let field = Node {
            label: "Search".into(),
            role: "field",
            id: "42.8".into(),
            effect: Effect::Focus,
            done: false,
            focus_only: false,
            bounds: [5, 30, 20, 45],
        };
        let until = Instant::now() + Duration::from_secs(2);
        let mut reads = [vec![menu.clone()], vec![opened.clone(), field.clone()]].into_iter();
        let now = verify(&menu, until, || Ok(()), |_| Ok(reads.next().unwrap())).unwrap();
        assert_eq!(reads.len(), 0);
        assert!(unchanged(&field, &now));
        let mut checks = 0;
        let stopped = verify(
            &menu,
            until,
            || {
                checks += 1;
                if checks == 1 {
                    Ok(())
                } else {
                    Err(CHANGED.into())
                }
            },
            |_| Ok(vec![opened.clone()]),
        );
        assert_eq!(stopped.unwrap_err(), CHANGED);
        assert!(verify(&menu, Instant::now(), || Ok(()), |_| panic!("expired read")).is_err());
    }
    #[test]
    fn live_identity_and_effect_are_required_for_proof() {
        let node = Node {
            label: "Filter".into(),
            role: "tree",
            id: "42.7".into(),
            effect: Effect::Expand,
            done: false,
            focus_only: false,
            bounds: [5, 10, 20, 25],
        };
        assert!(!proved(&node, &[]));
        assert!(!proved(&node, std::slice::from_ref(&node)));
        let mut changed = node.clone();
        changed.effect = Effect::Collapse;
        assert!(proved(&node, std::slice::from_ref(&changed)));
        assert!(!unchanged(&node, std::slice::from_ref(&changed)));
        changed.id = "42.8".into();
        assert!(!proved(&node, &[changed]));
    }
    #[test]
    fn no_private_or_spoofed_labels() {
        for text in [
            "passord",
            "secret key",
            "Account",
            "alex@work",
            "verylongopaqueaddressoridentifier",
            "Reply\u{202e}",
            "https://example.com",
            "Search... now",
            "Passord…",
            "Secret key...",
        ] {
            assert!(!snapshot::safe_label(text));
        }
        assert!(snapshot::safe_label("Search (Ctrl-L)"));
        assert!(snapshot::safe_label("Search…"));
        assert!(snapshot::safe_label("Search..."));
    }
}
