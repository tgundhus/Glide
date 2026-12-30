//! Windows provider policy. Pair a fixed origin with its own binding and select
//! only IDs actually present in the provider's discovery response.
use serde_json::Value;
use std::cmp::Reverse;

fn provider(name: &str) -> Option<(&'static str, &'static str)> {
    match name {
        "openai" => Some(("https://api.openai.com/v1/", "CLICKY_OPENAI_KEY")),
        "gemini" => Some((
            "https://generativelanguage.googleapis.com/v1beta/openai/",
            "CLICKY_GEMINI_KEY",
        )),
        "openrouter" => Some(("https://openrouter.ai/api/v1/", "CLICKY_OPENROUTER_KEY")),
        _ => None,
    }
}

pub(crate) fn provider_root(name: &str) -> Option<&'static str> {
    provider(name).map(|(root, _)| root)
}

pub(crate) fn provider_binding(name: &str) -> Option<&'static str> {
    provider(name).map(|(_, binding)| binding)
}

fn contains(list: &Value, item: &str) -> bool {
    list.as_array()
        .is_some_and(|values| values.iter().any(|v| v == item))
}

fn slug(s: &str) -> bool {
    let mut bytes = s.bytes();
    let alphanumeric = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    bytes.next().is_some_and(alphanumeric)
        && bytes.all(|b| alphanumeric(b) || matches!(b, b'.' | b'_' | b'-'))
}

fn router_chat(model: &Value, id: &str, visual: bool) -> bool {
    let Some((vendor, model_name)) = id.split_once('/') else {
        return false;
    };
    let architecture = &model["architecture"];
    let inputs = &architecture["input_modalities"];
    vendor != "openrouter"
        && slug(vendor)
        && slug(model_name)
        && contains(inputs, "text")
        && (!visual || contains(inputs, "image"))
        && matches!(architecture["output_modalities"].as_array().map(Vec::as_slice),
                    Some([only]) if only == "text")
        && contains(&model["endpoints"], "/api/v1/chat/completions")
        && contains(&model["supported_parameters"], "max_tokens")
}

fn version_part(s: &str) -> Option<u16> {
    if !(1..=2).contains(&s.len()) || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

// Prefer a stable fast family over a newer release of a lower-ranked family.
// A version is a pair of integers, so 6.10 succeeds 6.9.
fn direct_rank(name: &str, id: &str) -> Option<(usize, Reverse<u16>)> {
    let (prefix, families, minimum) = match name {
        "openai" => ("gpt-", ["luna", "terra", "mini"], 504),
        "gemini" => ("gemini-", ["flash-lite", "hydrogen", "flash"], 300),
        _ => return None,
    };
    let (number, family) = id.strip_prefix(prefix)?.split_once('-')?;
    let priority = families.iter().position(|&item| item == family)?;
    let (major, minor) = number.split_once('.').unwrap_or((number, "0"));
    let version = 100 * version_part(major)? + version_part(minor)?;
    (version >= minimum).then_some((priority, Reverse(version)))
}

pub(crate) fn fast_chat_model(name: &str, catalog: &Value, visual: bool) -> Option<String> {
    if !catalog["error"].is_null() {
        return None;
    }
    let mut eligible = catalog["data"].as_array()?.iter().filter_map(|model| {
        let id = model["id"].as_str()?;
        let inputs = &model["input_modalities"];
        if id.len() > 128
            || !model["shutdown_date"].is_null()
            || !model["expiration_date"].is_null()
            || (visual && inputs.is_array() && !contains(inputs, "image"))
        {
            return None;
        }
        Some((model, id))
    });
    if name == "openrouter" {
        // The account-filtered catalog is already sorted by median latency.
        return eligible
            .find(|(model, id)| router_chat(model, id, visual))
            .map(|(_, id)| id.to_owned());
    }
    eligible
        .filter_map(|(_, id)| Some((direct_rank(name, id)?, id)))
        .min_by_key(|(rank, _)| *rank)
        .map(|(_, id)| id.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn each_name_binds_one_key_to_one_destination() {
        for (name, root, binding) in [
            ("openai", "https://api.openai.com/v1/", "CLICKY_OPENAI_KEY"),
            (
                "gemini",
                "https://generativelanguage.googleapis.com/v1beta/openai/",
                "CLICKY_GEMINI_KEY",
            ),
            (
                "openrouter",
                "https://openrouter.ai/api/v1/",
                "CLICKY_OPENROUTER_KEY",
            ),
        ] {
            assert_eq!(provider_root(name), Some(root));
            assert_eq!(provider_binding(name), Some(binding));
        }
        for unknown in [
            "",
            "OpenAI",
            "openai ",
            "default",
            "https://example.invalid",
        ] {
            assert_eq!(provider_root(unknown), None);
            assert_eq!(provider_binding(unknown), None);
            assert_eq!(
                fast_chat_model(unknown, &json!({"data":[{"id":"gemini-3-flash"}]}), false),
                None
            );
        }
    }

    fn direct(name: &str, ids: &[&str]) -> Option<String> {
        let data: Vec<_> = ids.iter().map(|id| json!({"id":id})).collect();
        fast_chat_model(name, &json!({"data":data}), false)
    }

    #[test]
    fn newest_discovered_version_in_preferred_family_wins() {
        for (name, ids, expected) in [
            (
                "openai",
                &[
                    "gpt-5.4-mini",
                    "gpt-6.1-terra",
                    "gpt-6-luna",
                    "gpt-5.6-luna",
                ][..],
                "gpt-6-luna",
            ),
            (
                "openai",
                &["gpt-6.9-luna", "gpt-6.10-luna"],
                "gpt-6.10-luna",
            ),
            (
                "openai",
                &["gpt-5.4-terra", "gpt-7-mini", "gpt-5.3-luna"],
                "gpt-5.4-terra",
            ),
            ("openai", &["gpt-5.4-mini", "gpt-5-mini"], "gpt-5.4-mini"),
            (
                "gemini",
                &[
                    "gemini-3.1-flash-lite",
                    "gemini-4-hydrogen",
                    "gemini-3.5-flash-lite",
                ],
                "gemini-3.5-flash-lite",
            ),
            (
                "gemini",
                &["gemini-4-flash", "gemini-3-hydrogen"],
                "gemini-3-hydrogen",
            ),
            (
                "gemini",
                &["gemini-2.9-flash-lite", "gemini-3-flash"],
                "gemini-3-flash",
            ),
        ] {
            assert_eq!(direct(name, ids).as_deref(), Some(expected));
        }
    }

    #[test]
    fn rejects_malformed_catalogs_retired_models_and_wrong_families() {
        for malformed in [
            Value::Null,
            json!([]),
            json!({"data":{}}),
            json!({"error":false,"data":[{"id":"gpt-6-luna"}]}),
            json!({"data":[null,{"id":1},{"id":"gpt-6-luna","expiration_date":""},
                {"id":"gpt-6-terra","shutdown_date":"2027-01-01"}]}),
        ] {
            assert_eq!(fast_chat_model("openai", &malformed, false), None);
        }
        assert_eq!(
            direct(
                "openai",
                &[
                    "gpt-6-luna\n",
                    "gpt-6-luna-preview",
                    "gemini-3.5-flash-lite",
                    "gpt-4o-mini-tts",
                    "gpt-image-1-mini",
                    "gpt-6.1.1-mini",
                    "gpt-6.-mini",
                    "gpt-6.100-mini",
                    "gpt-+6-luna",
                    "gpt-100-terra",
                    "gpt-5.3-mini",
                    "gpt-6-LUNA",
                ]
            ),
            None
        );
        assert_eq!(direct("gemini", &["gpt-6-luna", "gemini-2.99-flash"]), None);
    }

    #[test]
    fn direct_input_modalities_respected_when_advertised() {
        let catalog = json!({"error":null,"data":[
            {"id":"gpt-7-luna","input_modalities":["text"]},
            {"id":"gpt-6-luna","input_modalities":["text","image"],"expiration_date":null},
            {"id":"gpt-5.4-mini"}
        ]});
        assert_eq!(
            fast_chat_model("openai", &catalog, false).as_deref(),
            Some("gpt-7-luna")
        );
        assert_eq!(
            fast_chat_model("openai", &catalog, true).as_deref(),
            Some("gpt-6-luna")
        );
        let unadvertised = json!({"data":[{"id":"gemini-3.5-flash-lite"}]});
        assert!(fast_chat_model("gemini", &unadvertised, true).is_some());
    }

    fn router(id: &str) -> Value {
        json!({
            "id":id,
            "architecture":{"input_modalities":["text"], "output_modalities":["text"]},
            "endpoints":["/api/v1/chat/completions"],
            "supported_parameters":["max_tokens"]
        })
    }

    #[test]
    fn router_keeps_latency_order_and_separates_vision() {
        let mut vision = router("example/vision");
        vision["architecture"]["input_modalities"] = json!(["text", "image"]);
        let catalog = json!({"data":[router("example/fast"),vision,router("openai/gpt-6-luna")]});
        assert_eq!(
            fast_chat_model("openrouter", &catalog, false).as_deref(),
            Some("example/fast")
        );
        assert_eq!(
            fast_chat_model("openrouter", &catalog, true).as_deref(),
            Some("example/vision")
        );
        let text = json!({"data":[router("example/text")]});
        assert_eq!(fast_chat_model("openrouter", &text, true), None);
        vision["input_modalities"] = json!(["text"]);
        assert_eq!(
            fast_chat_model("openrouter", &json!({"data":[vision]}), true),
            None
        );
    }

    #[test]
    fn router_skips_aliases_and_incompatible_endpoints() {
        let mut invalid: Vec<_> = [
            "openrouter/auto",
            "private/preset:free",
            "example",
            "vendor/-model",
            "Vendor/model",
            "example/../../model",
            "/model",
            "vendor/",
            "vendor/chat?preview",
            "vendor/model\n",
        ]
        .into_iter()
        .map(router)
        .collect();
        invalid.push(router(&format!("v/{}", "a".repeat(127))));
        for (field, value) in [
            (
                "architecture",
                json!({"input_modalities":["image"],"output_modalities":["text"]}),
            ),
            (
                "architecture",
                json!({"input_modalities":["text"],"output_modalities":["text","image"]}),
            ),
            ("endpoints", json!(["/api/v1/responses"])),
            ("supported_parameters", json!(["temperature"])),
            ("supported_parameters", json!("max_tokens")),
        ] {
            let mut m = router("example/incompatible");
            m[field] = value;
            invalid.push(m);
        }
        assert_eq!(
            fast_chat_model("openrouter", &json!({"data":invalid}), false),
            None
        );
        let boundary = format!("v/{}", "a".repeat(126));
        let valid = json!({"data":[router(&boundary)]});
        assert_eq!(fast_chat_model("openrouter", &valid, false), Some(boundary));
    }
}
