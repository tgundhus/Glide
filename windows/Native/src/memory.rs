//! Opt-in, local ranking hints. Observations never supply executable targets.
//! Display names can prime local speech. DNS hosts stay in explicit local queries.
mod people;
mod sites;
mod speech;
pub(crate) use speech::SpeechContext;
mod stamp;
mod store;
mod watch;

use crate::{
    catalog::{self, Catalog, Target, windows_live::MemoryIndex},
    profile::Profile,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    sync::{
        Arc, LazyLock, Mutex, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
};

const LIMIT: usize = 128;
const DAY: u64 = 86400 * stamp::SECOND;
const VISIT: u64 = 300 * stamp::SECOND;
const LIFETIME: u64 = 30 * DAY;
const ERROR: &str = "Couldn't load recent activity. Check the privacy settings.";
static GENERATION: AtomicU64 = AtomicU64::new(0);
// Serialize publication with clearing and keep two independently opted-in snapshots.
static CACHE: Mutex<[Option<Vec<Item>>; 2]> = Mutex::new([None, None]);

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Rules {
    anonymous: bool,
    apps: bool,
    recent: bool,
}
impl Rules {
    fn read(p: &Value) -> Self {
        let flag = |name: &str, default: bool| {
            p.get(name)
                .map_or(default, |f| f.as_bool().unwrap_or(false))
        };
        let anonymous = !p.is_object()
            || p.get("AnonymousMode")
                .is_some_and(|a| a.as_bool() != Some(false));
        let context = !anonymous && flag("Context", true);
        Self {
            anonymous,
            apps: context && flag("RememberApps", false),
            recent: context && flag("RememberRecent", false),
        }
    }
    fn allowed(self, apps: bool) -> bool {
        if apps { self.apps } else { self.recent }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct Item {
    app: String,
    scope: String,
    name: String,
    count: u32,
    #[serde(with = "stamp")]
    seen: u64,
}
impl Item {
    fn new(app: &str, scope: &str, name: &str, seen: u64) -> Self {
        Self {
            app: app.to_owned(),
            scope: scope.to_ascii_uppercase(),
            name: name.to_owned(),
            count: 1,
            seen,
        }
    }
    fn valid(&self) -> bool {
        static SENSITIVE: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(
            r"(?i)(?:^|[ .-])(?:(?:password|passord|token|secret|api[ -]?key|bearer|otp|credential|localhost)(?:[ .-]|$)|sk-)|[a-z0-9]{24}|\d{6}|\b(?:\d{1,3}\.){3}\d{1,3}\b").unwrap()
        });
        static PRIVATE: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(
            r"(?i)password|passord|passkey|credential|authenticator|bitwarden|keepass|lastpass|vault|secret|token|privat|incognito|inkognito|api[ -]?key|bearer|localhost|\botp\b").unwrap()
        });
        static APP: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(
                r"^[\pL0-9][\pL\pM0-9]*(?:[ -][\pL0-9][\pL\pM0-9]*)*(?:\+{1,2}| \([\pL0-9]+\))?$",
            )
            .unwrap()
        });
        static PERSON: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^\pL[\pL\pM]*(?:[ '’\-]\pL[\pL\pM]*){0,6}$").unwrap());
        if !(1..=10000).contains(&self.count)
            || self.name.is_empty()
            || self.name.len() > 1024
            || SENSITIVE.is_match(&self.name)
        {
            return false;
        }
        let short = self.name.encode_utf16().count() <= 80;
        match self.app.as_str() {
            "app" => {
                self.scope.is_empty()
                    && short
                    && APP.is_match(&self.name)
                    && self.name.chars().any(char::is_alphabetic)
                    && !PRIVATE.is_match(&self.name)
                    && !MemoryIndex::restricted(&self.name)
            }
            "web" => self.scope.is_empty() && sites::domain(&self.name),
            "teams" | "slack" | "mattermost" => {
                self.scope.len() == 64
                    && self.scope.bytes().all(|c| c.is_ascii_hexdigit())
                    && short
                    && PERSON.is_match(&self.name)
            }
            _ => false,
        }
    }
    fn fresh(&self, now: u64) -> bool {
        now.checked_sub(self.seen).is_some_and(|age| age < LIFETIME)
    }
    fn same(&self, other: &Self) -> bool {
        self.app == other.app
            && self.scope.eq_ignore_ascii_case(&other.scope)
            && self.name.to_lowercase() == other.name.to_lowercase()
    }
    fn rank(&self, now: u64) -> f64 {
        (1. + f64::from(self.count).log2())
            / (1. + now.saturating_sub(self.seen) as f64 / (7 * DAY) as f64)
    }
}

fn remember(items: &mut Vec<Item>, mut item: Item) -> bool {
    let now = item.seen;
    if !item.valid() {
        return false;
    }
    if let Some(latest) = items.iter().find(|i| i.app == item.app)
        && latest.same(&item)
        && now.saturating_sub(latest.seen) < VISIT
    {
        return false;
    }
    if let Some(i) = items.iter().position(|i| i.same(&item)) {
        let last = items.remove(i);
        item.count = (last.count + u32::from(now.saturating_sub(last.seen) >= VISIT)).min(10000);
    }
    items.insert(0, item);
    items.truncate(LIMIT);
    true
}

// Recheck the stored flags before every background observation and again at
// the atomic publication boundary. No profile or provider secret enters a job.
fn enabled(apps: bool) -> bool {
    Profile::read().is_ok_and(|p| Rules::read(&p.value).allowed(apps))
}
fn cached(
    slot: &mut Option<Vec<Item>>,
    apps: bool,
    now: u64,
    permitted: impl Fn() -> bool,
) -> Result<&mut Vec<Item>, ()> {
    refresh(
        slot,
        now,
        || store::read(apps),
        |list| store::write(apps, list, permitted),
    )
}

// The speech warmer can finish its read after an observation was recorded.
// Keep the newer snapshot, and apply the same expiry rule on every load.
fn refresh(
    slot: &mut Option<Vec<Item>>,
    now: u64,
    read: impl FnOnce() -> Result<Vec<Item>, ()>,
    persist: impl FnOnce(&[Item]) -> Result<(), ()>,
) -> Result<&mut Vec<Item>, ()> {
    let mut items = match slot.take() {
        Some(items) => items,
        None => {
            let mut items = read()?;
            items.sort_by_key(|i| std::cmp::Reverse(i.seen));
            items
        }
    };
    let before = items.len();
    items.retain(|i| i.fresh(now));
    if before != items.len() {
        persist(&items)?;
    }
    Ok(slot.insert(items))
}

#[derive(Default)]
struct Session {
    index: RwLock<Arc<MemoryIndex>>,
    observing: AtomicBool,
}
impl Session {
    fn index(&self) -> Arc<MemoryIndex> {
        self.index.read().unwrap_or_else(|e| e.into_inner()).clone()
    }
    fn record(&self, version: u64, app: &str, scope: &str, name: &str) {
        let apps = app == "app";
        let valid = || version == GENERATION.load(Ordering::Acquire) && enabled(apps);
        let Ok(mut cache) = CACHE.lock() else {
            return;
        };
        if !valid() {
            return;
        }
        let slot = &mut cache[usize::from(apps)];
        let now = stamp::now();
        let Ok(items) = cached(slot, apps, now, valid) else {
            *slot = None;
            return;
        };
        if remember(items, Item::new(app, scope, name, now))
            && store::write(apps, items, valid).is_err()
        {
            *slot = None;
        }
    }
    fn app(&self, version: u64, target: &Target) {
        if version == GENERATION.load(Ordering::Acquire)
            && enabled(true)
            && let Some(name) = self.index().display_name(target)
        {
            self.record(version, "app", "", &name);
        }
    }
}

#[derive(Default)]
pub struct Memory {
    rules: Rules,
    session: Arc<Session>,
    watcher: Option<watch::Watcher>,
}
impl Memory {
    pub fn configure(&mut self, profile: &Value) {
        let next = Rules::read(profile);
        if self.rules == next {
            return;
        }
        self.watcher = None;
        self.clear();
        self.rules = next;
        if self.rules.apps {
            self.watcher = watch::start(self.session.clone());
        }
    }

    // Publish from the indexing thread so opted-in foreground observations work
    // even before the first command. A new settings session has its own index.
    pub fn indexer(&self) -> impl FnOnce(&Catalog) + Send + 'static + use<> {
        let target = self.rules.apps.then(|| Arc::downgrade(&self.session));
        move |catalog| {
            if let Some(session) = target.and_then(|target| target.upgrade()) {
                let index = Arc::new(catalog.memory_index());
                *session.index.write().unwrap_or_else(|e| e.into_inner()) = index;
            }
        }
    }

    pub(crate) fn observing_enabled(&self) -> bool {
        self.rules.apps || self.rules.recent
    }

    // Only explicit user interactions reach the UIA reader. The event listener
    // has no route to browser or chat metadata.
    pub fn observe(&mut self, target: &Target) {
        let rules = self.rules;
        if (!rules.apps && !rules.recent)
            || target.pid == 0
            || target.pid == std::process::id()
            || target.window == 0
            || self.session.observing.swap(true, Ordering::AcqRel)
        {
            return;
        }
        let session = self.session.clone();
        let target = target.clone();
        let version = GENERATION.load(Ordering::Acquire);
        if thread::Builder::new()
            .name("Glide active app".into())
            .spawn(move || {
                if rules.apps {
                    session.app(version, &target);
                }
                if rules.recent
                    && version == GENERATION.load(Ordering::Acquire)
                    && enabled(false)
                    && catalog::foreground().as_ref() == Some(&target)
                {
                    if let Some(domain) = sites::observe(&target) {
                        session.record(version, "web", "", &domain);
                    } else if let Some((app, scope, name)) = people::observe(&target) {
                        session.record(version, &app, &scope, &name);
                    }
                }
                session.observing.store(false, Ordering::Release);
            })
            .is_err()
        {
            self.session.observing.store(false, Ordering::Release);
        }
    }

    pub(crate) fn request(&self, text: &str) -> Option<Query> {
        let (app, order) = question(text)?;
        Some(Query {
            app,
            order,
            needs_catalog: app == "app" && self.rules.apps,
        })
    }

    pub(crate) fn query(&self, request: Query) -> String {
        let Query { app, order, .. } = request;
        let apps = app == "app";
        if self.rules.anonymous {
            return "Recent activity is paused in Anonymous mode.".into();
        }
        if !self.rules.allowed(apps) || !enabled(apps) {
            return if apps {
                "Enable app history in Privacy."
            } else {
                "Enable chat and site history in Privacy."
            }
            .into();
        }
        let version = GENERATION.load(Ordering::Acquire);
        let permitted = || version == GENERATION.load(Ordering::Acquire) && enabled(apps);
        let Ok(mut cache) = CACHE.lock() else {
            return ERROR.into();
        };
        if !permitted() {
            return "Recent activity is paused.".into();
        }
        let now = stamp::now();
        let slot = &mut cache[usize::from(apps)];
        let Ok(items) = cached(slot, apps, now, permitted) else {
            *slot = None;
            return ERROR.into();
        };
        let names = recall(items, app, order, now, &self.session.index());
        if !permitted() {
            return "Recent activity is paused.".into();
        }
        if names.is_empty() {
            "No recent matches yet.".into()
        } else {
            names
        }
    }

    // Pause or clear-session must never erase prior opt-ins or saved history.
    pub fn clear(&mut self) {
        GENERATION.fetch_add(1, Ordering::AcqRel);
        if let Ok(mut c) = CACHE.lock() {
            *c = [None, None];
        }
    }
    pub fn clear_saved() -> Result<(), String> {
        GENERATION.fetch_add(1, Ordering::AcqRel);
        let mut cache = CACHE.lock().map_err(|_| ERROR)?;
        *cache = [None, None];
        store::clear().map_err(|_| "Couldn't clear recent activity. Check file access.".into())
    }
}

impl Drop for Memory {
    fn drop(&mut self) {
        self.watcher = None;
        self.clear();
    }
}

pub(crate) struct Query {
    app: &'static str,
    order: Order,
    pub(crate) needs_catalog: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Order {
    Latest,
    Recent,
    Frequent,
}

fn recall(items: &[Item], app: &str, order: Order, now: u64, index: &MemoryIndex) -> String {
    let mut matching = items
        .iter()
        .filter(|i| i.app == app && (app != "app" || index.contains(&i.name)));
    // The cache is newest first. A singular request should not disclose
    // older contacts from the same app or another workspace.
    if order == Order::Latest {
        return matching.next().map(|i| i.name.clone()).unwrap_or_default();
    }
    let mut found: Vec<_> = matching.collect();
    if order == Order::Frequent {
        found.sort_by(|a, b| b.rank(now).total_cmp(&a.rank(now)));
    }
    found
        .iter()
        .take(5)
        .map(|i| i.name.as_str())
        .collect::<Vec<_>>()
        .join(" · ")
}

fn question(text: &str) -> Option<(&'static str, Order)> {
    static PEOPLE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"^(?:hvem (?:snakket|pratet|chattet) jeg (?:sist med|med sist|med) (?:på|i)|",
            r"hvem var den siste (?:personen )?jeg (?:snakket|pratet|chattet) med (?:på|i)|",
            r"who did i (?:last )?(?:chat|talk|speak) (?:to|with) (?:last )?(?:in|on)|",
            r"who was the last person i (?:chatted|talked|spoke) (?:to|with) (?:in|on)|",
            r"(?:show (?:me )?)?(?:my )?recent contacts (?:in|on)|",
            r"(?:vise? (?:meg )?)?(?:mine )?(?:siste|nylige) kontakter (?:i|på)) ",
            r"(teams|slack|mattermost)$"
        ))
        .unwrap()
    });
    if text.len() > 180 || text.chars().any(char::is_control) {
        return None;
    }
    let mut normalized = text
        .trim()
        .trim_end_matches([' ', '.', '!', '?'])
        .to_lowercase();
    if normalized.contains("  ") {
        normalized = normalized
            .split(' ')
            .filter(|word| !word.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
    }
    let words = normalized
        .strip_suffix(" please")
        .or_else(|| normalized.strip_suffix(" takk"))
        .map_or(normalized.as_str(), |request| request.trim_end_matches(','));
    // Skip the speech grammar on unrelated commands. Never strip a stop or correction.
    let last = words.rsplit_once(' ')?.1;
    if !matches!(
        last,
        "apps"
            | "apper"
            | "sites"
            | "websites"
            | "nettsider"
            | "teams"
            | "slack"
            | "mattermost"
            | "most"
            | "mest"
            | "oftest"
    ) {
        return None;
    }
    let phrase = crate::messages::courtesy(crate::natural::without_wake(words));
    // Remove a single display request only for list names. Keep complete
    // questions intact, including those that ask for just one contact.
    static DISPLAY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:show (?:me )?(?:my )?|vise? (?:meg )?(?:mine )?|my |mine )").unwrap()
    });
    let list = DISPLAY.find(phrase).map_or(phrase, |m| &phrase[m.end()..]);
    match list {
        "recent apps" | "siste apper" | "nylige apper" => return Some(("app", Order::Recent)),
        "frequent apps" | "usual apps" | "most used apps" | "mest brukte apper"
        | "ofte brukte apper" => return Some(("app", Order::Frequent)),
        "siste nettsider" | "nylige nettsider" | "recent sites" | "recent websites" => {
            return Some(("web", Order::Recent));
        }
        "frequent sites"
        | "frequent websites"
        | "most visited sites"
        | "most visited websites"
        | "mest besøkte nettsider"
        | "ofte brukte nettsider" => return Some(("web", Order::Frequent)),
        _ => {}
    }
    match phrase {
        "which apps do i use most"
        | "what apps do i use most"
        | "which apps do i use the most"
        | "what apps do i use the most"
        | "hvilke apper bruker jeg mest" => Some(("app", Order::Frequent)),
        "what websites do i visit most"
        | "which websites do i visit most"
        | "what sites do i visit most"
        | "which sites do i visit most"
        | "hvilke nettsider besøker jeg mest"
        | "hvilke nettsider besøker jeg oftest" => Some(("web", Order::Frequent)),
        _ => {
            let app = match &PEOPLE.captures(phrase)?[1] {
                "teams" => "teams",
                "slack" => "slack",
                "mattermost" => "mattermost",
                _ => return None,
            };
            let order = if phrase.starts_with("hvem var den siste ")
                || phrase
                    .split_whitespace()
                    .any(|word| matches!(word, "last" | "sist"))
            {
                Order::Latest
            } else {
                Order::Recent
            };
            Some((app, order))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn consent_is_independent_and_fail_closed() {
        let p = json!({"RememberApps":true});
        assert!(Rules::read(&p).apps && !Rules::read(&p).recent);
        for flag in ["AnonymousMode", "Context"] {
            let mut profile = json!({"RememberApps":true,"RememberRecent":true});
            profile[flag] = json!(flag == "AnonymousMode");
            assert!(!Rules::read(&profile).apps && !Rules::read(&profile).recent);
        }
        assert!(!Rules::read(&json!({"RememberApps":true,"AnonymousMode":null})).apps);
        assert!(!Rules::read(&json!({})).apps);
    }
    #[test]
    fn never_save_an_address_a_title_or_a_secret() {
        let digest = "B".repeat(64);
        for (category, text) in [
            ("web", "a.example.org/secret"),
            ("web", "intranet.local"),
            ("app", "Password Manager"),
            ("app", "Notes - draft.txt"),
            ("teams", "First Last <person@example.org>"),
        ] {
            assert!(
                !Item::new(
                    category,
                    if category == "teams" { &digest } else { "" },
                    text,
                    10
                )
                .valid()
            );
        }
        assert!(Item::new("teams", &digest, "Åse Olsen", 1).valid());
    }
    #[test]
    fn visit_coalescing_expiry_and_capacity() {
        let mut entries = Vec::new();
        assert!(remember(&mut entries, Item::new("app", "", "Notepad", 1)));
        assert!(!remember(&mut entries, Item::new("app", "", "Notepad", 2)));
        assert!(remember(
            &mut entries,
            Item::new("app", "", "Notepad", 1 + VISIT)
        ));
        assert_eq!(entries[0].count, 2);
        assert!(!entries[0].fresh(1 + VISIT + LIFETIME));
        assert!(!entries[0].fresh(VISIT));
        for i in 0..LIMIT + 5 {
            remember(
                &mut entries,
                Item::new(
                    "web",
                    "",
                    &format!("site{i}.demo.org"),
                    2 + VISIT + i as u64,
                ),
            );
        }
        assert_eq!(entries.len(), LIMIT);
    }
    #[test]
    fn last_contact_returns_one_name_without_listing_other_workspaces() {
        let index = MemoryIndex::default();
        let items = [
            Item::new("slack", &"a".repeat(64), "Another Service", 45),
            Item::new("teams", &"b".repeat(64), "Åse Moen", 44),
            Item::new("teams", &"c".repeat(64), "Old Contact", 43),
        ];
        let answer = |question_text| {
            let (app, order) = question(question_text).unwrap();
            recall(&items, app, order, 46, &index)
        };
        for prompt in [
            "Who did I last chat with on Teams?",
            "Who did I talk to last in Teams?",
            "Who was the last person I chatted with on Teams?",
            "Hvem snakket jeg sist med på Teams?",
            "Hvem chattet jeg med sist i Teams?",
            "Hei Glide, hvem snakket jeg sist med på Teams?",
            "Hvem snakket jeg med sist på Teams?",
            "Hvem var den siste personen jeg pratet med i Teams?",
        ] {
            assert_eq!(answer(prompt), "Åse Moen", "{prompt}");
        }
        assert_eq!(answer("Siste kontakter i Teams"), "Åse Moen · Old Contact");
        assert_eq!(
            answer("Glide, show recent contacts in Teams."),
            "Åse Moen · Old Contact"
        );
        assert_eq!(answer("Who did I last chat with on Mattermost?"), "");
    }

    #[test]
    fn only_enabled_app_recall_needs_the_catalog() {
        for anonymous in [false, true] {
            let history = Memory {
                rules: Rules::read(&serde_json::json!({
                    "AnonymousMode":anonymous, "RememberApps":true, "RememberRecent":true
                })),
                session: Arc::default(),
                watcher: None,
            };
            for (prompt, needs_catalog) in [
                ("Kan du vise siste apper?", !anonymous),
                ("Hei Glide, vise mest brukte apper", !anonymous),
                ("Glide, show recent contacts in Slack", false),
                ("Hvilke nettsider besøker jeg mest?", false),
            ] {
                let request = history.request(prompt).unwrap();
                assert_eq!(request.needs_catalog, needs_catalog);
                if anonymous {
                    assert!(history.query(request).contains("Anonymous mode"));
                }
            }
        }
    }

    #[test]
    fn spoken_history_requests_keep_category_and_ranking() {
        for (prompt, category, order) in [
            ("Glide, show my recent apps", "app", Order::Recent),
            ("Could you show me recent apps?", "app", Order::Recent),
            ("Show me my most visited sites", "web", Order::Frequent),
            (
                "Kan du vise meg mine siste nettsider?",
                "web",
                Order::Recent,
            ),
            ("Glide, please show recent websites!", "web", Order::Recent),
            (
                "Hey  Glide: could you  show my recent sites, please?",
                "web",
                Order::Recent,
            ),
            ("Which apps do I use most?", "app", Order::Frequent),
            ("What websites do I visit most?", "web", Order::Frequent),
            ("Hvilke nettsider besøker jeg mest?", "web", Order::Frequent),
            (
                "Hei Glide,  kan du vise siste kontakter på Slack?",
                "slack",
                Order::Recent,
            ),
            (
                "Show recent contacts in Mattermost",
                "mattermost",
                Order::Recent,
            ),
        ] {
            assert_eq!(question(prompt), Some((category, order)), "{prompt}");
        }
    }

    #[test]
    fn exact_local_commands_only() {
        assert_eq!(question("Vis nylige apper."), Some(("app", Order::Recent)));
        assert_eq!(
            question("Who did I chat with on Teams?"),
            Some(("teams", Order::Recent))
        );
        assert_eq!(question("show recent sites"), Some(("web", Order::Recent)));
        for prompt in [
            "Write a note saying show recent sites",
            "Glide, don't show recent apps",
            "Hei Glide, ikke vis siste kontakter på Teams",
            "Glide, show recent contacts in Teams and send them",
            "Glide, «vis siste apper»",
            "Glide, show recent websites for Alex",
            "no, Glide, show my recent apps",
            "Glide, show recent contacts in Teams\n",
        ] {
            assert_eq!(question(prompt), None, "{prompt}");
        }
    }
}
