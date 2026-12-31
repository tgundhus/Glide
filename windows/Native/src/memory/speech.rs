//! Recognition only. Never bind an app, person, or external action from history.
use super::{
    Arc, CACHE, GENERATION, Item, Memory, Ordering, Profile, Rules, Session, catalog, people,
    stamp, store,
};

#[derive(Clone)]
pub(crate) struct SpeechContext {
    session: Arc<Session>,
    rules: Rules,
    version: u64,
    profile_key: String,
}

impl Memory {
    pub(crate) fn speech(&self, profile: &Profile) -> Option<SpeechContext> {
        if !self.observing_enabled() || self.rules != Rules::read(&profile.value) {
            return None;
        }
        let context = SpeechContext {
            session: self.session.clone(),
            rules: self.rules,
            version: GENERATION.load(Ordering::Acquire),
            profile_key: profile.key(),
        };
        // Warm encrypted history alongside capture. Never wait for this read
        // on the recording thread or hold the cache lock while doing I/O.
        if let Ok(cache) = CACHE.try_lock()
            && [false, true]
                .into_iter()
                .any(|apps| self.rules.allowed(apps) && cache[usize::from(apps)].is_none())
        {
            let warm = context.clone();
            let _ = std::thread::Builder::new()
                .name("Glide vocabulary".into())
                .spawn(move || {
                    for apps in [false, true] {
                        if warm.rules.allowed(apps)
                            && warm.current()
                            && let Ok(mut items) = store::read(apps)
                        {
                            items.sort_by_key(|i| std::cmp::Reverse(i.seen));
                            if warm.current()
                                && let Ok(mut cache) = CACHE.lock()
                                && warm.version == GENERATION.load(Ordering::Acquire)
                            {
                                cache[usize::from(apps)].get_or_insert(items);
                            }
                        }
                    }
                });
        }
        Some(context)
    }
}

impl SpeechContext {
    fn current(&self) -> bool {
        self.version == GENERATION.load(Ordering::Acquire)
            && Profile::read()
                .is_ok_and(|p| p.key() == self.profile_key && Rules::read(&p.value) == self.rules)
    }

    // Run once per utterance on the decoder. Only consult accessibility when
    // the active messenger actually has history. Busy readers cost no wait.
    pub(crate) fn terms(&self, scope: (isize, u32)) -> Vec<String> {
        let Some(target) = catalog::foreground().filter(|t| (t.window, t.pid) == scope) else {
            return Vec::new();
        };
        if !self.current() {
            return Vec::new();
        }
        let app = target
            .process
            .strip_prefix("ms-")
            .unwrap_or(&target.process);
        let chat = self.rules.recent
            && matches!(app, "teams" | "slack" | "mattermost")
            && CACHE.try_lock().is_ok_and(|cache| {
                cache[0].as_ref().is_some_and(|items| {
                    let now = stamp::now();
                    items.iter().any(|i| i.app == app && i.fresh(now))
                })
            });
        let verified = if chat {
            people::observe_with_budget(&target, 55)
        } else {
            None
        };
        let index = self.session.index();
        let mut terms = Vec::new();
        if let Ok(cache) = CACHE.try_lock() {
            let now = stamp::now();
            if let (Some((app, workspace, _)), Some(items)) = (verified, &cache[0]) {
                terms.extend(ranked(items, now, &app, &workspace, people::full_name));
            }
            if self.rules.apps
                && let Some(items) = &cache[1]
            {
                terms.extend(ranked(items, now, "app", "", |name| index.contains(name)));
            }
        }
        if self.current() && catalog::foreground().as_ref() == Some(&target) {
            terms
        } else {
            Vec::new()
        }
    }
}

fn ranked(
    items: &[Item],
    now: u64,
    app: &str,
    workspace: &str,
    accepts: impl Fn(&str) -> bool,
) -> Vec<String> {
    let mut candidates: Vec<_> = items
        .iter()
        .filter(|i| {
            i.app == app
                && i.scope.eq_ignore_ascii_case(workspace)
                && i.fresh(now)
                && i.name.len() <= 56
                && accepts(&i.name)
                && !i.name.to_lowercase().split_whitespace().any(|word| {
                    matches!(
                        word,
                        "send"
                            | "submit"
                            | "click"
                            | "klikk"
                            | "open"
                            | "åpne"
                            | "write"
                            | "skriv"
                            | "delete"
                            | "slett"
                            | "cancel"
                            | "avbryt"
                            | "confirm"
                            | "bekreft"
                    )
                })
        })
        .collect();
    candidates.sort_by(|a, b| {
        b.rank(now)
            .total_cmp(&a.rank(now))
            .then(b.seen.cmp(&a.seen))
    });
    candidates
        .into_iter()
        .take(4)
        .map(|i| i.name.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::{DAY, LIFETIME};

    #[test]
    fn spelling_candidates_require_live_scope_freshness_and_supported_names() {
        let now = 40 * DAY;
        let workspace = "a".repeat(64);
        let person = |name, seen| Item::new("teams", &workspace, name, seen);
        let mut frequent = person("Åse Nord", now - DAY);
        frequent.count = 8;
        let history = [
            person("Johan Moen", now),
            frequent,
            person("Old Name", now - LIFETIME),
            person("Clock Drift", now + 1),
            person("Sondre", now),
            person("Click Send", now),
            Item::new("teams", &"b".repeat(64), "Other Tenant", now),
            Item::new("slack", &workspace, "Other Chat", now),
            Item::new("web", "", "example.com", now),
            Item::new("app", "", "Outlook", now),
            Item::new("app", "", "Deleted", now),
        ];
        assert_eq!(
            ranked(&history, now, "teams", &workspace, people::full_name),
            ["Åse Nord", "Johan Moen"]
        );
        assert!(ranked(&history, now, "teams", "", people::full_name).is_empty());
        assert_eq!(
            ranked(&history, now, "app", "", |name| name == "Outlook"),
            ["Outlook"]
        );
    }
}
