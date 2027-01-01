//! A read-only snapshot of the Windows Start catalog. A launch is always an
//! opaque request for the executor to re-resolve the exact AppsFolder entry.
#[path = "../../Executor/src/start_items.rs"]
mod items;
mod roles;
pub(crate) mod windows_live;

use items::{Entry, next_item, start_items};
use serde_json::{Value, json};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use windows::Win32::Storage::FileSystem::GetDriveTypeW;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::WindowsProgramming::DRIVE_FIXED;
use windows::Win32::UI::Shell::SIGDN_NORMALDISPLAY;
use windows::core::PCWSTR;
pub use windows_live::{Target, browser, foreground};

const OUTLOOK: &str = "Microsoft.OutlookForWindows_8wekyb3d8bbwe!Microsoft.OutlookforWindows";
const TEAMS: &str = "MSTeams_8wekyb3d8bbwe!MSTeams";

#[derive(Clone, Debug)]
pub struct App {
    pub name: String,
    pub action: Value,
    source: Source,
}

#[derive(Clone, Debug)]
enum Source {
    Favorite(String),
    Builtin(&'static str),
    Installed(Entry),
}

impl App {
    pub(crate) fn installed_entry(&self) -> Option<&Entry> {
        match &self.source {
            Source::Installed(entry) => Some(entry),
            _ => None,
        }
    }

    fn builtin(name: &'static str) -> Self {
        Self {
            name: match name {
                "file explorer" => "File Explorer",
                "calculator" => "Calculator",
                "notepad" => "Notepad",
                _ => unreachable!(),
            }
            .to_owned(),
            action: json!({"builtin":{"name":name}}),
            source: Source::Builtin(name),
        }
    }

    fn installed(entry: &Entry) -> Self {
        Self {
            name: entry.name.clone(),
            action: json!({"installed":{"entry":entry}}),
            source: Source::Installed(entry.clone()),
        }
    }

    pub fn activation(&self, before: &Target, to: &Target) -> Value {
        let app = match &self.source {
            Source::Favorite(_) => self.action.clone(),
            Source::Builtin(name) => json!({"builtin":name}),
            Source::Installed(entry) => json!({"installed":entry}),
        };
        json!({"activate":{"window":before.window, "pid":before.pid,
                           "destination":to.window, "owner":to.pid, "app":app}})
    }
}

pub struct Catalog {
    apps: HashMap<String, Entry>,
    duplicates: HashSet<String>,
    // A Start label remains evidence of app intent even if its shortcut
    // cannot be read or approved for launch. Never store its target here.
    unavailable: HashSet<String>,
    favorites: HashMap<String, App>,
    duplicate_favorites: HashSet<String>,
    roles: HashMap<&'static str, App>,
    role_options: Vec<(String, String)>,
    shortlists: HashMap<&'static str, Vec<(String, String)>>,
}

struct Apartment;

impl Apartment {
    fn enter() -> Option<Self> {
        // SAFETY: Only a successful initialization (including S_FALSE) is balanced.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok().ok()? };
        Some(Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: All shell objects are local to the calling thread and dropped first.
        unsafe { CoUninitialize() };
    }
}

pub(crate) fn fixed_drive(path: &str) -> bool {
    let [letter, b':', b'\\', ..] = path.as_bytes() else {
        return false;
    };
    if !letter.is_ascii_alphabetic()
        || path[3..].contains([':', '"', '<', '>', '|', '*', '?', '/'])
        || path.contains(char::is_control)
        || path.split('\\').any(|s| matches!(s, "." | ".."))
    {
        return false;
    }
    let root = [*letter as u16, b':' as u16, b'\\' as u16, 0];
    // SAFETY: Query the NUL-terminated drive root only, never a shortcut's own target.
    unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) == DRIVE_FIXED }
}

pub fn load() -> Option<Catalog> {
    let _apartment = Apartment::enter()?;
    let items = start_items().ok()?;
    let mut seen = HashSet::new();
    let mut duplicates = HashSet::new();
    let mut unavailable = HashSet::new();
    let mut entries = Vec::new();
    while let Some(item) = next_item(&items).ok()? {
        // A duplicate is ambiguous even if one of its targets cannot be read.
        let name = items::display_name(&item, SIGDN_NORMALDISPLAY)
            .ok()?
            .trim()
            .to_lowercase();
        if !seen.insert(name.clone()) {
            duplicates.insert(name);
            continue;
        }
        if let Ok(entry) = Entry::read(&item)
            && name == entry.name.to_lowercase()
            && (!entry.package.is_empty() || fixed_drive(&entry.target))
        {
            entries.push(entry);
        } else {
            unavailable.insert(name);
        }
    }
    Some(Catalog::index_snapshot(
        entries,
        duplicates,
        unavailable,
        roles::default_handler,
    ))
}

pub fn favorite(path: &str) -> Result<Value, String> {
    use sha2::{Digest, Sha256};
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
    };
    const ERROR: &str = "Choose a local .exe file on this PC.";
    let file = Path::new(path);
    let name = file.file_stem().and_then(|s| s.to_str()).ok_or(ERROR)?;
    if !fixed_drive(path)
        || !file
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("exe"))
        || name.trim() != name
        || name.is_empty()
        || name.encode_utf16().count() > 128
    {
        return Err(ERROR.into());
    }
    let mut opened = std::fs::File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(file)
        .map_err(|_| ERROR)?;
    let meta = opened.metadata().map_err(|_| ERROR)?;
    if !meta.is_file() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(ERROR.into());
    }
    let mut digest = Sha256::new();
    std::io::copy(&mut opened, &mut digest).map_err(|_| ERROR)?;
    Ok(json!({"Name":name,"Path":path,"Fingerprint":format!("{:X}",digest.finalize())}))
}

impl Catalog {
    // Only the settings owner imports favorites. A background scan must not
    // lose a recent edit or reintroduce a favorite that the user removed.
    pub(crate) fn replace_apps(&mut self, mut snapshot: Self) {
        snapshot.favorites = std::mem::take(&mut self.favorites);
        snapshot.duplicate_favorites = std::mem::take(&mut self.duplicate_favorites);
        if !snapshot.favorites.is_empty() || !snapshot.duplicate_favorites.is_empty() {
            snapshot.refresh_options();
        }
        *self = snapshot;
    }

    pub fn builtins() -> Self {
        Self::index(Vec::new(), |_| None)
    }

    pub fn indexed_count(&self) -> usize {
        self.apps.len()
    }

    fn index(entries: Vec<Entry>, handler: impl Fn(&str) -> Option<String>) -> Self {
        Self::index_snapshot(entries, HashSet::new(), HashSet::new(), |key| {
            Ok(handler(key))
        })
    }

    fn index_snapshot(
        entries: Vec<Entry>,
        mut duplicates: HashSet<String>,
        mut unavailable: HashSet<String>,
        handler: impl Fn(&str) -> Result<Option<String>, ()>,
    ) -> Self {
        let mut apps = HashMap::new();
        for entry in entries {
            let key = entry.name.to_lowercase();
            if apps.insert(key.clone(), entry).is_some() {
                duplicates.insert(key);
            }
        }
        apps.retain(|key, entry| {
            if duplicates.contains(key) {
                return false;
            }
            if entry.allowed() && expected_image(key, entry) {
                return true;
            }
            unavailable.insert(key.clone());
            false
        });
        let mut result = Self {
            apps,
            duplicates,
            unavailable,
            favorites: HashMap::new(),
            duplicate_favorites: HashSet::new(),
            roles: HashMap::new(),
            role_options: Vec::with_capacity(roles::ALL.len()),
            shortlists: HashMap::new(),
        };
        for role in roles::ALL {
            if let Some(app) = role.bind(&result, &handler)
                && !result.conflicts(role.id, &app)
            {
                result.roles.insert(role.id, app);
            }
        }
        result.refresh_options();
        result
    }

    // A favorite can make a role unavailable without changing Start. Keep
    // the original binding so removing the conflict restores its position.
    fn refresh_options(&mut self) {
        self.role_options.clear();
        self.shortlists.clear();
        for role in roles::ALL {
            if self.bound_role(role.id).is_none() {
                continue;
            }
            let option = (role.id.to_owned(), role.description.to_owned());
            if let Some(&key) = roles::related(role.id).first() {
                self.shortlists.entry(key).or_default().push(option.clone());
            }
            self.role_options.push(option);
        }
    }

    fn packaged(&self, id: &str) -> Option<&Entry> {
        unique(
            self.apps
                .values()
                .filter(|e| !e.package.is_empty() && e.id == id),
        )
    }

    pub fn outlook(&self) -> Option<App> {
        self.packaged(OUTLOOK).map(App::installed)
    }

    fn conflicts(&self, key: &str, resolved: &App) -> bool {
        self.duplicates.contains(key)
            || (self.unavailable.contains(key)
                && !(matches!(resolved.source, Source::Builtin(_))
                    && resolved.name.eq_ignore_ascii_case(key)))
            || self.duplicate_favorites.contains(key)
            || self.favorites.contains_key(key)
            || self
                .apps
                .get(key)
                .is_some_and(|entry| match &resolved.source {
                    Source::Installed(selected) => selected != entry,
                    Source::Builtin(_) => !resolved.name.eq_ignore_ascii_case(&entry.name),
                    Source::Favorite(_) => true,
                })
    }

    // Favorites can be imported after the snapshot. Never let a literal
    // name replace the destination originally bound to a model option.
    fn bound_role(&self, id: &str) -> Option<&App> {
        self.roles.get(id).filter(|app| !self.conflicts(id, app))
    }

    /// A generic app description can become one local launch only if its
    /// entire task and the bound role agree with the current Start snapshot.
    pub(crate) fn describes_app(phrase: &str) -> bool {
        phrase.len() <= 160 && roles::description(phrase).is_some()
    }

    pub(crate) fn described_role(&self, text: &str) -> Option<&'static str> {
        if text.len() > 160 || text.chars().any(char::is_control) {
            return None;
        }
        let normalized = text.trim().to_lowercase();
        let phrase = normalized.strip_suffix(['.', '!']).unwrap_or(&normalized);
        let description = roles::description(phrase)?;
        self.bind_description(phrase, description)
    }

    fn bind_description(
        &self,
        phrase: &str,
        (id, task, object): (&'static str, &str, &str),
    ) -> Option<&'static str> {
        let app = self.bound_role(id)?;
        let (_, request) = phrase.split_once(' ')?;
        for name in [
            request,
            roles::subject(request),
            task,
            object,
            roles::subject(object),
        ] {
            if self.conflicts(name, app) {
                return None;
            }
        }
        Some(id)
    }

    // The host grants only a single app-purpose request here. Match its
    // treatment of sentence endings for identity checks and the worker cache.
    pub(crate) fn may_rank_role(&self, text: &str) -> bool {
        self.role_query(text).is_some()
    }

    fn role_query<'a>(&self, text: &'a str) -> Option<(Cow<'a, str>, Option<&'static str>)> {
        let text = text.trim().trim_end_matches(['.', '!', '?']).trim_end();
        // Rank the same words we checked locally. Repeated dictation spaces
        // should not invalidate a previous decision for this exact catalog.
        let text = if text.contains("  ") {
            Cow::Owned(text.split_whitespace().collect::<Vec<_>>().join(" "))
        } else {
            Cow::Borrowed(text)
        };
        let lower = text.to_lowercase();
        if !self.can_suggest_role(&lower) {
            return None;
        }
        let hint = roles::purpose(&lower).ok()?;
        if hint.is_some_and(|id| self.bound_role(id).is_none()) {
            return None;
        }
        Some((text, hint))
    }

    fn can_suggest_role(&self, lower: &str) -> bool {
        // Host already checked this is a single app-purpose request. If a
        // literal role failed to bind, that role is absent from the options.
        // Asking Veya to pick from the remaining apps would change the task.
        if let Some(description) = roles::description(lower) {
            return self.bind_description(lower, description).is_some();
        }
        let Some((_, noun)) = lower.split_once(' ') else {
            return false;
        };
        let name = roles::subject(noun);
        !self.role_options.is_empty()
            && !name.is_empty()
            && roles::named(noun).is_none()
            // The requested tool can be explicit even after "for" or "in".
            // A missing named app must never become a different suggestion.
            && !name.match_indices(' ').any(|(i, _)| {
                let suffix = &name[i+1..];
                roles::named(suffix).is_none()
                    && (roles::known_app(alias(suffix))
                        || self.direct_name(suffix))
            })
            && ![name, alias(name)].iter().any(|&key| {
                self.direct_name(key) || roles::known_app(key)
            })
    }

    pub fn suggest_role(
        &self,
        client: &mut crate::veya::Client,
        text: &str,
        language: Option<crate::synth::Language>,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<Option<String>, String> {
        let Some((text, hint)) = self.role_query(text) else {
            return Ok(None);
        };
        let options = hint
            .and_then(|id| roles::related(id).first())
            .and_then(|&key| self.shortlists.get(key))
            .unwrap_or(&self.role_options);
        let answer = client.choose_in(
            &text,
            "Which kind of app is this request about?",
            options,
            0.75,
            language,
            cancel,
        )?;
        // A classifier must never substitute another role for an explicit one.
        Ok(answer.filter(|answer| {
            hint.is_none_or(|id| answer == id) && self.bound_role(answer).is_some()
        }))
    }

    pub fn import(&mut self, profile: &Value) {
        let had_favorites = !self.favorites.is_empty() || !self.duplicate_favorites.is_empty();
        self.favorites.clear();
        self.duplicate_favorites.clear();
        let mut seen = HashSet::new();
        for entry in profile["Favorites"].as_array().into_iter().flatten() {
            let (Some(name), Some(path), Some(hash)) = (
                entry["Name"].as_str(),
                entry["Path"].as_str(),
                entry["Fingerprint"].as_str(),
            ) else {
                continue;
            };
            if !fixed_drive(path)
                || Path::new(path).file_stem().and_then(|s| s.to_str()) != Some(name)
                || !path.to_ascii_lowercase().ends_with(".exe")
                || hash.len() != 64
                || !hash.bytes().all(|c| c.is_ascii_hexdigit())
            {
                continue;
            }
            let key = name.to_lowercase();
            if !seen.insert(key.clone()) {
                self.favorites.remove(&key);
                self.duplicate_favorites.insert(key);
                continue;
            }
            self.favorites.insert(
                key,
                App {
                    name: name.into(),
                    source: Source::Favorite(path.into()),
                    action: json!({"favorite":{"name":name,"path":path,"fingerprint":hash}}),
                },
            );
        }
        if had_favorites || !self.favorites.is_empty() || !self.duplicate_favorites.is_empty() {
            self.refresh_options();
        }
    }

    pub(crate) fn has_direct_name(&self, name: &str) -> bool {
        self.direct_name(&name.to_lowercase())
    }

    pub(crate) fn known_subject(name: &str) -> bool {
        let key = name.to_lowercase();
        roles::known_app(alias(&key)) || roles::named(&key).is_some()
    }

    fn direct_name(&self, key: &str) -> bool {
        self.unavailable.contains(key)
            || self.duplicates.contains(key)
            || self.duplicate_favorites.contains(key)
            || self.apps.contains_key(key)
            || self.favorites.contains_key(key)
    }

    // Only installed entries are re-enumerated by the executor before launch.
    // A role, alias, favorite or duplicate cannot bypass a pending scan.
    pub(crate) fn exact_installed(&self, name: &str) -> bool {
        let Some(expected) = self.apps.get(&name.to_lowercase()) else {
            return false;
        };
        self.resolve(name)
            .is_some_and(|app| app.installed_entry() == Some(expected))
    }

    pub fn resolve(&self, name: &str) -> Option<App> {
        let query = name.trim().to_lowercase();
        if let Some(role) = roles::named(&query)
            && !(role.allows_literal(&query)
                && (self.apps.contains_key(&query) || self.favorites.contains_key(&query)))
        {
            let resolved = self.bound_role(role.id)?;
            return (!self.conflicts(&query, resolved)
                && !self.conflicts(roles::subject(&query), resolved))
            .then(|| resolved.clone());
        }
        let alias = alias(&query);
        // A blocked or duplicate Start label must not silently resolve to
        // a different shortcut, package or user favorite.
        if self.duplicates.contains(&query)
            || self.duplicates.contains(alias)
            || self.unavailable.contains(&query)
            || self.unavailable.contains(alias)
            || self.duplicate_favorites.contains(&query)
            || self.duplicate_favorites.contains(alias)
        {
            return None;
        }
        let direct = self.apps.get(&query);
        let fallback = self.apps.get(alias);
        if (direct.is_some() || fallback.is_some())
            && (self.favorites.contains_key(&query) || self.favorites.contains_key(alias))
        {
            return None;
        }
        if direct.is_none()
            && fallback.is_none()
            && let Some(app) = self.favorites.get(&query)
        {
            return Some(app.clone());
        }
        if direct.is_some() && fallback.is_some() && direct != fallback {
            return None;
        }
        let entry = direct.or(fallback).or_else(|| match query.as_str() {
            "teams" | "microsoft teams" => self.packaged(TEAMS),
            "outlook" => self.packaged(OUTLOOK),
            _ => None,
        })?;
        Some(App::installed(entry))
    }
}

fn alias(query: &str) -> &str {
    match query {
        "edge" => "microsoft edge",
        "chrome" => "google chrome",
        "firefox" => "mozilla firefox",
        "teams" => "microsoft teams",
        "grok bot" => "grokbot",
        _ => query,
    }
}

fn expected_image(name: &str, entry: &Entry) -> bool {
    let expected = match name {
        "edge" | "microsoft edge" => "msedge.exe",
        "chrome" | "google chrome" => "chrome.exe",
        "firefox" | "mozilla firefox" => "firefox.exe",
        "mattermost" => "Mattermost.exe",
        _ => return true,
    };
    Path::new(&entry.target)
        .file_name()
        .is_some_and(|file| file.eq_ignore_ascii_case(expected))
}

fn unique<'a>(mut iter: impl Iterator<Item = &'a Entry>) -> Option<&'a Entry> {
    let first = iter.next()?;
    iter.all(|e| e == first).then_some(first)
}

#[cfg(test)]
pub(crate) use tests::synthetic_apps;

#[cfg(test)]
mod tests;
