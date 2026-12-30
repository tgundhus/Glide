use crate::model::{provider_binding, provider_root};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

pub(crate) const PROVIDERS: [&str; 3] = ["openai", "gemini", "openrouter"];
pub(crate) const ENDPOINT: &str = "/v1/chat/completions";
const REFRESH_MS: u64 = 60_000;
const EXPIRE_MS: u64 = 300_000;
pub(crate) type Failure = (u16, &'static str);

pub(crate) fn authorize(token: &str, header: &str) -> Result<(), Failure> {
    if token.trim().encode_utf16().count() < 32 {
        return Err((503, "Windows gateway unavailable"));
    }
    let expected = Sha256::new()
        .chain_update(b"Bearer ")
        .chain_update(token)
        .finalize();
    if expected.ct_eq(&Sha256::digest(header)).into() {
        Ok(())
    } else {
        Err((401, "Unauthorized"))
    }
}

pub(crate) struct Route {
    pub name: &'static str,
    pub root: &'static str,
    pub key: String,
    pub explicit: bool,
}

pub(crate) fn route(
    selected: Option<&str>,
    default: Option<&str>,
    get: impl Fn(&str) -> Option<String>,
) -> Result<Route, Failure> {
    let explicit = selected.is_some();
    let unknown = (if explicit { 400 } else { 503 }, "Unknown provider");
    let name = PROVIDERS
        .into_iter()
        .find(|p| Some(*p) == selected.or(default))
        .ok_or(unknown)?;
    let binding = provider_binding(name).ok_or(unknown)?;
    // A request header can only select the corresponding provider's named key.
    let key = get(binding)
        .or_else(|| {
            if explicit {
                None
            } else {
                get("CLICKY_PROVIDER_KEY")
            }
        })
        .filter(|k| !k.trim().is_empty() && !k.chars().any(char::is_control))
        .ok_or((503, "Provider unavailable"))?;
    Ok(Route {
        name,
        root: provider_root(name).ok_or(unknown)?,
        key,
        explicit,
    })
}

impl Route {
    pub fn catalog(&self) -> &'static str {
        if self.name == "openrouter" {
            "models/user?output_modalities=text&sort=latency-low-to-high&limit=100"
        } else {
            "models"
        }
    }

    pub fn complete(&self, chat: &mut Value, automatic: Option<&str>) {
        if let Some(id) = automatic {
            chat["model"] = json!(id);
            if self.name == "openrouter" {
                chat["provider"] = json!({"sort":"latency","allow_fallbacks":false});
            } else {
                chat["reasoning_effort"] = json!(if self.name == "openai" {
                    "none"
                } else {
                    "minimal"
                });
            }
        }
        let key = if self.name == "openai" {
            "max_completion_tokens"
        } else {
            "max_tokens"
        };
        chat[key] = json!(1024);
    }

    pub fn scope(&self, token: &str, visual: bool) -> Scope {
        let digest = Sha256::new()
            .chain_update(token.len().to_le_bytes())
            .chain_update(token)
            .chain_update(&self.key)
            .finalize();
        Scope {
            name: self.name,
            visual,
            credentials: digest.into(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Scope {
    name: &'static str,
    visual: bool,
    credentials: [u8; 32],
}

#[derive(Clone)]
struct Entry {
    scope: Scope,
    id: Option<String>,
    generation: u64,
    checked: u64,
    refresh: u64,
}

pub(crate) struct Lookup {
    pub id: Option<String>,
    pub generation: u64,
    pub refresh: bool,
}

// Only the six provider/modality slots exist in each isolate. No chat, image,
// request handle or raw credential is retained. Do not borrow across await.
#[derive(Default)]
pub(crate) struct Catalog {
    entries: Vec<Entry>,
    generation: u64,
}

impl Catalog {
    pub fn lookup(&mut self, scope: Scope, now: u64) -> Lookup {
        if let Some(entry) = self.entries.iter_mut().find(|e| e.scope == scope)
            && entry.id.is_some()
            && now.saturating_sub(entry.checked) < EXPIRE_MS
        {
            let refresh = now >= entry.refresh;
            if refresh {
                entry.refresh = now.saturating_add(REFRESH_MS);
            }
            return Lookup {
                id: entry.id.clone(),
                generation: entry.generation,
                refresh,
            };
        }
        self.entries
            .retain(|e| e.scope.name != scope.name || e.scope.visual != scope.visual);
        self.generation = self.generation.wrapping_add(1);
        self.entries.push(Entry {
            scope,
            id: None,
            generation: self.generation,
            checked: now,
            refresh: now,
        });
        Lookup {
            id: None,
            generation: self.generation,
            refresh: true,
        }
    }

    pub fn finish(&mut self, ticket: u64, id: Option<String>, now: u64) -> u64 {
        let Some(entry) = self.entries.iter_mut().find(|e| e.generation == ticket) else {
            return ticket;
        };
        self.generation = self.generation.wrapping_add(1);
        entry.generation = self.generation;
        entry.id = id;
        entry.checked = now;
        entry.refresh = now.saturating_add(REFRESH_MS);
        entry.generation
    }

    pub fn invalidate(&mut self, ticket: u64) {
        self.entries.retain(|e| e.generation != ticket);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_exact_bearer_and_configured_routes() {
        let token = "x".repeat(32);
        assert_eq!(ENDPOINT, "/v1/chat/completions");
        assert_eq!(authorize("short", "").unwrap_err().0, 503);
        assert_eq!(authorize(&token, &token).unwrap_err().0, 401);
        assert!(authorize(&token, &format!("Bearer {token}")).is_ok());
        let default = |k: &str| (k == "CLICKY_PROVIDER_KEY").then(|| "default".into());
        assert!(route(Some("gemini"), Some("openai"), default).is_err());
        assert!(route(Some("https://elsewhere"), None, default).is_err());
        let r = route(None, Some("gemini"), default).unwrap();
        assert!(!r.explicit);
        assert_eq!(r.key, "default");
        assert_eq!(r.catalog(), "models");
        assert_eq!(
            r.root,
            "https://generativelanguage.googleapis.com/v1beta/openai/"
        );
    }

    #[test]
    fn manual_and_automatic_completion_budgets() {
        for name in PROVIDERS {
            let r = route(Some(name), None, |_| Some("key".into())).unwrap();
            let mut msg = json!({"model":"manual"});
            r.complete(&mut msg, None);
            assert_eq!(msg["model"], "manual");
            assert_eq!(
                msg[if name == "openai" {
                    "max_completion_tokens"
                } else {
                    "max_tokens"
                }],
                1024
            );
            assert!(msg.get("provider").is_none() && msg.get("reasoning_effort").is_none());
            r.complete(&mut msg, Some("fast"));
            assert_eq!(msg["model"], "fast");
            if name == "openrouter" {
                assert_eq!(msg["provider"]["allow_fallbacks"], false);
                assert!(r.catalog().contains("latency-low-to-high"));
            } else {
                assert_eq!(
                    msg["reasoning_effort"],
                    if name == "openai" { "none" } else { "minimal" }
                );
            }
        }
    }

    #[test]
    fn refresh_expiry_rotation_and_out_of_order_responses() {
        let mut c = Catalog::default();
        let r = route(Some("openai"), None, |_| Some("key".into())).unwrap();
        let s = r.scope("first", false);
        let cold = c.lookup(s, 0);
        let old = c.finish(cold.generation, Some("a".into()), 0);
        assert!(!c.lookup(s, 59_999).refresh);
        let warm = c.lookup(s, 60_000);
        assert_eq!(warm.id.as_deref(), Some("a"));
        assert!(warm.refresh);
        assert!(!c.lookup(s, 60_001).refresh);
        assert!(c.lookup(r.scope("first", true), 60_002).id.is_none());
        c.finish(warm.generation, Some("b".into()), 60_010);
        c.invalidate(old);
        assert_eq!(c.lookup(s, 60_011).id.as_deref(), Some("b"));
        let expired = c.lookup(s, 360_010);
        assert!(expired.id.is_none());
        let rotated = r.scope("second", false);
        let next = c.lookup(rotated, 360_011);
        c.finish(next.generation, Some("c".into()), 360_012);
        c.finish(expired.generation, Some("stale".into()), 360_014);
        assert_eq!(c.lookup(rotated, 360_015).id.as_deref(), Some("c"));
        assert!(c.lookup(s, 360_016).id.is_none());
        assert_eq!(c.entries.len(), 2);
    }
}
