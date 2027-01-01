//! Recognition only. Never bind an app, person, or external action from history.
use super::{
    Arc, CACHE, GENERATION, Item, Memory, Ordering, Profile, Rules, Session, catalog, people,
    refresh, stamp, store,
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
        // Do not wait for a read on the recording thread. Plan only the
        // opted-in categories that need loading or retention cleanup.
        let now = stamp::now();
        let pending = CACHE.try_lock().map(|cache| {
            [false, true].map(|apps| {
                self.rules.allowed(apps) && needs_refresh(&cache[usize::from(apps)], now)
            })
        });
        if let Ok(pending) = pending
            && pending.contains(&true)
        {
            let warm = context.clone();
            let _ = std::thread::Builder::new()
                .name("Glide vocabulary".into())
                .spawn(move || {
                    for (slot, needed) in pending.into_iter().enumerate() {
                        let apps = slot == 1;
                        if needed
                            && warm.current()
                            && let Ok(items) = store::read(apps)
                            && warm.current()
                            && let Ok(mut cache) = CACHE.lock()
                            && warm.version == GENERATION.load(Ordering::Acquire)
                        {
                            let _ = refresh(
                                &mut cache[slot],
                                stamp::now(),
                                || Ok(items),
                                |list| store::write(apps, list, || warm.current()),
                            );
                        }
                    }
                });
        }
        Some(context)
    }
}

fn needs_refresh(slot: &Option<Vec<Item>>, now: u64) -> bool {
    // Every snapshot is sorted newest first. A clock rollback invalidates
    // the head, and ordinary expiry starts at the tail.
    slot.as_ref().is_none_or(|items| {
        items.first().is_some_and(|i| !i.fresh(now)) || items.last().is_some_and(|i| !i.fresh(now))
    })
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
    fn warmed_history_expires_old_rows_without_replacing_a_new_observation() {
        let now = 40 * DAY;
        let old = || Item::new("app", "", "Old", now - LIFETIME);
        let future = || Item::new("app", "", "Future", now + 1);
        let new = || Item::new("app", "", "Current", now);
        let mut cache = None;
        assert!(needs_refresh(&cache, now));
        let mut writes = 0;
        let snapshot = refresh(
            &mut cache,
            now,
            || Ok(vec![old(), new(), future()]),
            |items| {
                writes += 1;
                assert_eq!(items.len(), 1);
                assert_eq!(items[0].name, "Current");
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(snapshot.len(), 1);
        assert_eq!(writes, 1);
        assert!(!needs_refresh(&cache, now));
        assert!(needs_refresh(&cache, now + LIFETIME));
        assert!(needs_refresh(&cache, now - 1));

        let kept = refresh(
            &mut cache,
            now,
            || panic!("stale read"),
            |_| panic!("overwrite"),
        )
        .unwrap();
        assert_eq!(kept[0].name, "Current");
        assert!(refresh(&mut cache, now + LIFETIME, || panic!("cached"), |_| Err(())).is_err());
        assert!(cache.is_none());
    }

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
