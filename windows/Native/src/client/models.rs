//! Select a model from Codex's local catalog. Only a validated identifier
//! and reasoning effort leave this module, never vendor-supplied instructions.

use regex::{Regex, RegexSet};
use serde::de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor};
use serde_json::Value;
use std::{
    cell::Cell,
    fmt,
    path::PathBuf,
    sync::LazyLock,
    time::{SystemTime, UNIX_EPOCH},
};

pub(super) fn valid_model(id: &str) -> bool {
    let bytes = id.as_bytes();
    (1..=80).contains(&bytes.len())
        && bytes[0].is_ascii_alphanumeric()
        && !bytes
            .get(..3)
            .is_some_and(|s| s.eq_ignore_ascii_case(b"sk-"))
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(b))
}

pub(super) fn resolve(
    requested: Option<&str>,
    effort: Option<&str>,
    image: bool,
) -> Result<(Option<String>, Option<String>), String> {
    // Even a pinned model with default effort must accept text.
    let catalog = read_catalog();
    choose(catalog.as_ref(), requested, effort, image)
}

fn read_catalog() -> Option<Value> {
    let home = PathBuf::from(std::env::var_os("USERPROFILE")?);
    let bytes = super::trust::snapshot(&home.join(r".codex\models_cache.json"))?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_millis();
    parse(&bytes, now)
}

fn parse(bytes: &[u8], now: u128) -> Option<Value> {
    if !(1..=4 * 1024 * 1024).contains(&bytes.len()) {
        return None;
    }
    let mut parser = serde_json::Deserializer::from_slice(bytes);
    // Bound allocations as well as input bytes. Tiny nested arrays can
    // otherwise expand a short file into hundreds of megabytes of Values.
    let root = Catalog {
        depth: 0,
        budget: &Cell::new(65_536),
    }
    .deserialize(&mut parser)
    .ok()?;
    parser.end().ok()?;
    let fetched = timestamp(root["fetched_at"].as_str()?)?;
    let models = root["models"].as_array()?;
    if fetched + 86_400_000 < now || fetched > now + 300_000 || models.len() > 512 {
        return None;
    }

    Some(root)
}

fn choose(
    catalog: Option<&Value>,
    requested: Option<&str>,
    effort: Option<&str>,
    image: bool,
) -> Result<(Option<String>, Option<String>), String> {
    if requested.is_some_and(|id| !valid_model(id))
        || !matches!(effort, None | Some("low" | "medium" | "high" | "xhigh"))
    {
        return Err("Check the ChatGPT model and effort in Settings.".into());
    }
    let fallback = (requested.map(str::to_owned), effort.map(str::to_owned));
    let Some(models) = catalog.and_then(|c| c["models"].as_array()) else {
        return Ok(fallback);
    };
    let mut incompatible = false;
    let mut possible_default = false;
    let mut unsupported_effort = false;
    let mut choice = None;
    let mut best = (u8::MAX, i32::MAX);
    for model in models {
        let Some(slug) = model["slug"].as_str().filter(|id| valid_model(id)) else {
            continue;
        };
        // Only eligible models can rule out the CLI default. An unranked
        // model with explicit levels still supplies capability evidence.
        let levels = model["supported_reasoning_levels"].as_array();
        let (speed, ranked) = match requested {
            Some(id) if id == slug => (0, true),
            Some(_) => continue,
            None if model["visibility"] != "list" => continue,
            None => {
                let Some(speed) =
                    speed_rank(slug, model["description"].as_str().unwrap_or_default())
                else {
                    continue;
                };
                speed
            }
        };
        if let Some(inputs) = model.get("input_modalities") {
            let accepts = |kind: &str| {
                inputs
                    .as_array()
                    .is_some_and(|a| a.iter().any(|m| m == kind))
            };
            if !accepts("text") || (image && !accepts("image")) {
                incompatible = true;
                continue;
            }
        } else if image && requested.is_none() {
            continue;
        }
        // A pinned ID may not override the model's declared capabilities.
        // With no catalog evidence, leave custom IDs and efforts to the CLI.
        let wanted = effort.unwrap_or("low");
        let supported = levels.is_some_and(|a| a.iter().any(|level| level["effort"] == wanted));
        if effort.is_some() && levels.is_some() && !supported {
            unsupported_effort = true;
            continue;
        }
        if requested.is_some() {
            return Ok(fallback);
        }
        if !ranked && !image && !(effort.is_some() && levels.is_some()) {
            possible_default = true;
            continue;
        }
        let priority = model["priority"]
            .as_i64()
            .and_then(|n| i32::try_from(n).ok())
            .unwrap_or(i32::MAX);
        if (speed, priority) >= best {
            continue;
        }
        best = (speed, priority);
        choice = Some((slug, effort.or(supported.then_some(wanted))));
    }
    // A fresh catalog can rule out an image. Missing metadata on a fresh
    // install leaves the choice to the selected CLI, without dropping the image.
    if let Some((slug, level)) = choice {
        Ok((Some(slug.to_owned()), level.map(str::to_owned)))
    } else if unsupported_effort {
        Err("Choose a supported ChatGPT reasoning effort in Settings.".into())
    } else if image && incompatible {
        Err("Choose a ChatGPT model that accepts screenshots in Settings.".into())
    } else if incompatible && !possible_default {
        Err("Choose a ChatGPT model that accepts text in Settings.".into())
    } else {
        Ok(fallback)
    }
}

// Picker order breaks ties only. A fast legacy model ranks below current ones.
fn speed_rank(slug: &str, description: &str) -> Option<(u8, bool)> {
    static HINTS: LazyLock<RegexSet> = LazyLock::new(|| {
        RegexSet::new([
            r"\b(retired|deprecated|unavailable)\b",
            r"\b(legacy|previous generation)\b",
            r"\b(fastest|ultra[- ]?fast|lowest[- ]latency)\b",
            r"\b(nano|mini|instant|low[- ]latency)\b",
            r"\b(fast|quick|efficient)\b",
        ])
        .unwrap()
    });
    static LUNA: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bluna\b").unwrap());
    let hints = HINTS.matches(&format!("{slug} {description}").to_lowercase());
    if hints.matched(0) {
        return None;
    }
    let rank = if hints.matched(2) {
        0
    } else if LUNA.is_match(slug) {
        1
    } else if hints.matched(3) {
        2
    } else if hints.matched(4) {
        3
    } else {
        4
    };
    Some((rank + if hints.matched(1) { 10 } else { 0 }, rank != 4))
}

// Codex writes an ISO timestamp with a UTC designator or an explicit offset.
fn timestamp(text: &str) -> Option<u128> {
    static ISO: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"^([0-9]{4})-([0-9]{2})-([0-9]{2})T([0-9]{2}):([0-9]{2}):([0-9]{2})",
            r"(?:\.([0-9]{1,16}))?(?:Z|([+-])([0-9]{2}):([0-9]{2}))$"
        ))
        .unwrap()
    });
    let parts = ISO.captures(text)?;
    let n = |i: usize| parts[i].parse::<i64>().ok();
    let (year, month, day) = (n(1)?, n(2)?, n(3)?);
    let (hour, minute, second) = (n(4)?, n(5)?, n(6)?);
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let months = [
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    let prior = usize::try_from(month - 1).ok()?;
    if !(1..=*months.get(prior)?).contains(&day) || hour >= 24 || minute >= 60 || second >= 60 {
        return None;
    }
    let offset = if let Some(sign) = parts.get(8) {
        let (h, m) = (n(9)?, n(10)?);
        if h > 14 || m >= 60 || (h == 14 && m != 0) {
            return None;
        }
        (h * 60 + m) * if sign.as_str() == "-" { -1 } else { 1 }
    } else {
        0
    };
    let leaps = |y: i64| y / 4 - y / 100 + y / 400;
    let days = (year - 1970) * 365 + leaps(year - 1) - leaps(1969)
        + months[..prior].iter().sum::<i64>()
        + day
        - 1;
    let millis = parts.get(7).map_or(0, |s| {
        s.as_str()
            .bytes()
            .chain([b'0'; 3])
            .take(3)
            .fold(0, |m, b| m * 10 + i64::from(b - b'0'))
    });
    let seconds = ((days * 24 + hour) * 60 + minute - offset) * 60 + second;
    u128::try_from(seconds * 1000 + millis).ok()
}

// serde_json::Value ordinarily overwrites duplicate keys. Reject ambiguity
// throughout the document, even when names use different JSON escapes.
#[derive(Clone, Copy)]
struct Catalog<'a> {
    depth: u8,
    budget: &'a Cell<usize>,
}

impl Catalog<'_> {
    fn nested<E: de::Error>(self) -> Result<Self, E> {
        if self.depth >= 32 {
            return Err(E::custom("nested too deeply"));
        }
        Ok(Self {
            depth: self.depth + 1,
            ..self
        })
    }
}

impl<'de> DeserializeSeed<'de> for Catalog<'_> {
    type Value = Value;
    fn deserialize<D: de::Deserializer<'de>>(self, parser: D) -> Result<Value, D::Error> {
        let Some(remaining) = self.budget.get().checked_sub(1) else {
            return Err(de::Error::custom("oversized catalog"));
        };
        self.budget.set(remaining);
        parser.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Catalog<'_> {
    type Value = Value;
    fn expecting(&self, fmt: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt.write_str("a model catalog")
    }
    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Value, M::Error> {
        let mut values = serde_json::Map::new();
        let nested = self.nested::<M::Error>()?;
        while let Some(key) = map.next_key::<String>()? {
            if values.contains_key(&key) || values.len() >= 4096 {
                return Err(de::Error::custom("invalid catalog object"));
            }
            values.insert(key, map.next_value_seed(nested)?);
        }
        Ok(Value::Object(values))
    }
    fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<Value, S::Error> {
        let nested = self.nested::<S::Error>()?;
        let mut values = Vec::new();
        while let Some(value) = seq.next_element_seed(nested)? {
            if values.len() >= 4096 {
                return Err(de::Error::custom("oversized array"));
            }
            values.push(value);
        }
        Ok(Value::Array(values))
    }
    fn visit_str<E>(self, s: &str) -> Result<Value, E> {
        Ok(s.into())
    }
    fn visit_i64<E>(self, n: i64) -> Result<Value, E> {
        Ok(n.into())
    }
    fn visit_u64<E>(self, n: u64) -> Result<Value, E> {
        Ok(n.into())
    }
    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_bool<E>(self, _: bool) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_f64<E>(self, _: f64) -> Result<Value, E> {
        Ok(Value::Null)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u128 = 1_704_067_200_000; // 2024-01-01 UTC

    fn select(bytes: &[u8], effort: Option<&str>, now: u128) -> Option<(String, Option<String>)> {
        let (slug, level) = choose(parse(bytes, now).as_ref(), None, effort, false).unwrap();
        Some((slug?, level))
    }

    #[test]
    fn declared_non_text_models_cannot_take_a_text_question() {
        let mut root = serde_json::json!({"models":[
            {"slug":"audio-fast","visibility":"list","input_modalities":["audio"]},
            {"slug":"vision","visibility":"list","input_modalities":["image"]}
        ]});
        for model in [Some("audio-fast"), Some("vision"), None] {
            assert!(
                choose(Some(&root), model, None, false).is_err(),
                "{model:?}"
            );
        }
        root["models"][1]["input_modalities"] = serde_json::json!(["text"]);
        assert_eq!(
            choose(Some(&root), None, None, false).unwrap(),
            (None, None)
        );
        assert!(choose(Some(&root), Some("audio-fast"), None, false).is_err());
        assert_eq!(
            choose(Some(&root), Some("custom"), None, false).unwrap(),
            (Some("custom".into()), None)
        );
    }

    #[test]
    fn verifies_images_without_overriding_pinned_models() {
        let mut root = serde_json::json!({"models":[
            {"slug":"text-fastest","visibility":"list","input_modalities":["text"]},
            {"slug":"unknown-luna","visibility":"list"}
        ]});
        assert!(choose(Some(&root), None, None, true).is_err());
        root["models"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({
                "slug":"vision","visibility":"list","input_modalities":["text","image"]
            }));
        assert_eq!(
            choose(Some(&root), None, None, true).unwrap(),
            (Some("vision".into()), None)
        );
        assert!(choose(Some(&root), Some("text-fastest"), None, true).is_err());
        root["models"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({
                "slug":"vision-luna","visibility":"list","input_modalities":["text","image","audio"]
            }));
        assert_eq!(
            choose(Some(&root), None, None, true).unwrap(),
            (Some("vision-luna".into()), None)
        );
        assert_eq!(
            choose(Some(&root), Some("vision"), Some("high"), true).unwrap(),
            (Some("vision".into()), Some("high".into()))
        );
        assert_eq!(
            choose(None, Some("custom"), None, true).unwrap(),
            (Some("custom".into()), None)
        );
        assert_eq!(
            choose(None, None, Some("low"), true).unwrap(),
            (None, Some("low".into()))
        );
        assert_eq!(
            choose(Some(&root), Some("unknown-luna"), None, true).unwrap(),
            (Some("unknown-luna".into()), None)
        );
    }

    #[test]
    fn chooses_visible_fast_text_models_and_respects_effort() {
        let catalog = br#"{"fetched_at":"2024-01-01T01:00:00.0000000+01:00","models":[
            {"slug":"hidden-fastest","visibility":"hide"},
            {"slug":"sound-fastest","visibility":"list","input_modalities":["audio"]},
            {"slug":"legacy-fastest","visibility":"list"},
            {"slug":"old-luna","visibility":"list","description":"Deprecated"},
            {"slug":"text-mini","visibility":"list","priority":1},
            {"slug":"text-luna","visibility":"list","priority":8,"supported_reasoning_levels":[{"effort":"low"}]}
        ]}"#;
        assert_eq!(
            select(catalog, None, NOW),
            Some(("text-luna".into(), Some("low".into())))
        );
        assert_eq!(
            select(catalog, Some("high"), NOW),
            Some(("text-mini".into(), Some("high".into())))
        );
        assert_eq!(select(catalog, None, NOW + 86_400_001), None);
        assert_eq!(select(catalog, None, NOW - 300_001), None);
        let updated = br#"{"fetched_at":"2024-01-01T00:00:00Z","models":[
            {"slug":"one","visibility":"list","description":"fastest","priority":5},
            {"slug":"two","visibility":"list","description":"Ultra-fast","priority":2,"supported_reasoning_levels":[]}
        ]}"#;
        assert_eq!(select(updated, None, NOW), Some(("two".into(), None)));
    }

    #[test]
    fn excluded_models_cannot_veto_the_default_reasoning_effort() {
        for (slug, description, visibility) in [
            ("retired-fast", "", "list"),
            ("older-mini", "Deprecated", "list"),
            ("offline", "Unavailable", "list"),
            ("hidden-fast", "", "hide"),
        ] {
            let root = serde_json::json!({"models":[
                {"slug":slug,"description":description,"visibility":visibility,
                 "supported_reasoning_levels":[{"effort":"low"}]},
                {"slug":"standard","visibility":"list"}
            ]});
            assert_eq!(
                choose(Some(&root), None, Some("high"), false).unwrap(),
                (None, Some("high".into())),
                "{slug}"
            );
            assert!(choose(Some(&root), Some(slug), Some("high"), false).is_err());
        }
        let root = serde_json::json!({"models":[
            {"slug":"standard","visibility":"list",
             "supported_reasoning_levels":[{"effort":"low"}]}
        ]});
        assert!(choose(Some(&root), None, Some("high"), false).is_err());
        assert_eq!(
            choose(Some(&root), None, Some("low"), false).unwrap(),
            (Some("standard".into()), Some("low".into()))
        );
    }

    #[test]
    fn explicit_effort_cannot_fall_back_to_a_known_incompatible_model() {
        let mut root = serde_json::json!({"models":[
            {"slug":"fastest","visibility":"list","input_modalities":["text","image"],
             "supported_reasoning_levels":[{"effort":"low"}]}
        ]});
        for image in [false, true] {
            assert!(choose(Some(&root), Some("fastest"), Some("high"), image).is_err());
            assert!(choose(Some(&root), None, Some("high"), image).is_err());
            assert_eq!(
                choose(Some(&root), Some("custom"), Some("high"), image).unwrap(),
                (Some("custom".into()), Some("high".into()))
            );
        }
        root["models"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({
                "slug":"standard","visibility":"list","input_modalities":["text","image"],
                "supported_reasoning_levels":[{"effort":"high"}]
            }));
        for image in [false, true] {
            assert_eq!(
                choose(Some(&root), None, Some("high"), image).unwrap(),
                (Some("standard".into()), Some("high".into()))
            );
            assert!(choose(Some(&root), Some("fastest"), Some("high"), image).is_err());
        }
    }

    #[test]
    fn rejects_invalid_ids_dates_and_ambiguous_or_excessive_metadata() {
        for id in [
            "",
            "--unsafe",
            "one two",
            "SK-test",
            "ok\n",
            &"a".repeat(81),
        ] {
            assert!(!valid_model(id));
        }
        assert!(valid_model("demo-1.0_test"));
        assert!(timestamp("2023-02-29T00:00:00Z").is_none());
        assert_eq!(
            timestamp("2024-02-29T23:30:00.12345-00:30"),
            Some(NOW + 60 * 86_400_000 + 123)
        );
        let base = r#"{"fetched_at":"2024-01-01T00:00:00Z","models":[{"slug":"mini","visibility":"list"}]"#;
        for extra in [
            r#","metadata":{"a":1,"\u0061":2}}"#.to_string(),
            format!(r#","x":{}{} }}"#, "[".repeat(32), "]".repeat(32)),
            "} trailing".into(),
            format!("}}{}", " ".repeat(4 * 1024 * 1024)),
        ] {
            assert!(select(format!("{base}{extra}").as_bytes(), None, NOW).is_none());
        }
    }
}
