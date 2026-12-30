//! Validate the complete chat before discovery or forwarding. No provider options,
//! tools, historical attachments or remote image URLs come from the client.
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};
use std::fmt;

const MAX_IMAGE_BYTES: usize = 2 * 1024 * 1024;
const MAX_ENCODED: usize = MAX_IMAGE_BYTES.div_ceil(3) * 4;
const MAX_MESSAGES: usize = 2 + 2 * 10;
const MAX_HISTORY_UNITS: usize = 4000;

pub(crate) fn request_limit(visual: bool) -> usize {
    48 * 1024 + if visual { MAX_ENCODED } else { 0 }
}

// The shape allows at most three object keys and 22 array elements. Enforce
// those bounds and unambiguous keys while reading, before building a large
// generic tree. Numbers and null are never part of an accepted request.
struct ChatValue(Value);
struct ChatVisitor;

impl<'de> Deserialize<'de> for ChatValue {
    fn deserialize<D: Deserializer<'de>>(reader: D) -> Result<Self, D::Error> {
        reader.deserialize_any(ChatVisitor)
    }
}

impl<'de> Visitor<'de> for ChatVisitor {
    type Value = ChatValue;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("chat content")
    }

    fn visit_bool<E>(self, value: bool) -> Result<ChatValue, E> {
        Ok(ChatValue(Value::Bool(value)))
    }

    fn visit_str<E>(self, value: &str) -> Result<ChatValue, E> {
        Ok(ChatValue(Value::String(value.to_owned())))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut reader: A) -> Result<ChatValue, A::Error> {
        let mut fields = Map::new();
        while let Some(key) = reader.next_key::<String>()? {
            if fields.len() >= 3 || fields.contains_key(&key) {
                return Err(de::Error::custom("unexpected or duplicate chat field"));
            }
            fields.insert(key, reader.next_value::<ChatValue>()?.0);
        }
        Ok(ChatValue(Value::Object(fields)))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut reader: A) -> Result<ChatValue, A::Error> {
        let mut values = Vec::new();
        while let Some(ChatValue(value)) = reader.next_element()? {
            if values.len() == MAX_MESSAGES {
                return Err(de::Error::custom("too many chat entries"));
            }
            values.push(value);
        }
        Ok(ChatValue(Value::Array(values)))
    }
}

// Match the original JavaScript trim and \s behavior at the two Unicode
// whitespace characters where it differs from Rust.
fn whitespace(c: char) -> bool {
    c == '\u{feff}' || (c != '\u{85}' && c.is_whitespace())
}

fn units(value: &Value, limit: usize) -> Option<usize> {
    let text = value.as_str()?;
    let count = text.encode_utf16().take(limit + 1).count();
    (count <= limit && text.chars().any(|c| !whitespace(c))).then_some(count)
}

fn fields(value: &Value, count: usize) -> bool {
    value.as_object().is_some_and(|m| m.len() == count)
}

fn text_message(value: &Value, role: &str, limit: usize) -> Option<usize> {
    if !fields(value, 2) || value["role"] != role {
        return None;
    }
    units(&value["content"], limit)
}

fn inline_jpeg(url: &str) -> bool {
    let Some(encoded) = url.strip_prefix("data:image/jpeg;base64,") else {
        return false;
    };
    if !encoded.starts_with("/9j/")
        || !(8..=MAX_ENCODED).contains(&encoded.len())
        || !encoded.len().is_multiple_of(4)
    {
        return false;
    }

    // /9j/ encodes FF D8 FF. Only the last two quartets need decoding to
    // verify canonical padding, the decoded size and the final FF D9 marker.
    let (head, tail) = encoded.as_bytes().split_at(encoded.len() - 8);
    if !head
        .iter()
        .all(|&b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/'))
    {
        return false;
    }
    let mut end = [0u8; 6];
    let Ok(len) = STANDARD.decode_slice(tail, &mut end) else {
        return false;
    };
    head.len() / 4 * 3 + len <= MAX_IMAGE_BYTES && end[..len].ends_with(&[0xff, 0xd9])
}

fn visual_question(message: &Value) -> Option<()> {
    if !fields(message, 2) || message["role"] != "user" {
        return None;
    }
    let [question, metadata, image] = message["content"].as_array()?.as_slice() else {
        return None;
    };
    for (part, limit) in [(question, 4096), (metadata, 512)] {
        if !fields(part, 2) || part["type"] != "text" {
            return None;
        }
        units(&part["text"], limit)?;
    }
    if metadata["text"]
        .as_str()?
        .chars()
        .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
    {
        return None;
    }
    if !fields(image, 2) || image["type"] != "image_url" || !fields(&image["image_url"], 1) {
        return None;
    }
    inline_jpeg(image["image_url"]["url"].as_str()?).then_some(())
}

pub(crate) fn parse_chat(bytes: &[u8], visual: bool) -> Option<Value> {
    if bytes.len() > request_limit(visual) {
        return None;
    }
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let ChatValue(chat) = serde_json::from_slice(bytes).ok()?;
    if !fields(&chat, 3) || chat["stream"].as_bool() != Some(true) {
        return None;
    }
    units(&chat["model"], 128)?;
    if chat["model"].as_str()?.chars().any(whitespace) {
        return None;
    }
    let [system, history @ .., current] = chat["messages"].as_array()?.as_slice() else {
        return None;
    };
    text_message(system, "system", 1024)?;
    let mut budget = MAX_HISTORY_UNITS;
    let (turns, extra) = history.as_chunks::<2>();
    if !extra.is_empty() {
        return None;
    }
    for [question, answer] in turns {
        budget = budget.checked_sub(text_message(question, "user", 600)?)?;
        budget = budget.checked_sub(text_message(answer, "assistant", 2048)?)?;
    }
    if visual {
        visual_question(current)?;
    } else {
        text_message(current, "user", 4096)?;
    }
    Some(chat)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn message(role: &str, content: impl Into<Value>) -> Value {
        let content: Value = content.into();
        json!({"role":role,"content":content})
    }

    fn jpeg(size: usize) -> String {
        let mut data = vec![0xfe; size];
        data[..3].copy_from_slice(&[0xff, 0xd8, 0xff]);
        data[size - 2..].copy_from_slice(&[0xff, 0xd9]);
        format!("data:image/jpeg;base64,{}", STANDARD.encode(data))
    }

    fn chat(visual: bool, turns: usize) -> Value {
        let mut messages = vec![message("system", "Guide the user.")];
        for _ in 0..turns {
            messages.push(message("user", "Hvilket spill?"));
            messages.push(message("assistant", "World of Warcraft."));
        }
        messages.push(if visual {
            message(
                "user",
                json!([
                    {"type":"text","text":"Hvordan fullfører jeg dette oppdraget?"},
                    {"type":"text","text":"World of Warcraft · Local match unavailable"},
                    {"type":"image_url","image_url":{"url":jpeg(16)}}
                ]),
            )
        } else {
            message("user", "Explain this.")
        });
        json!({"stream":true,"model":"example/model","messages":messages})
    }

    fn parse(value: &Value, visual: bool) -> Option<Value> {
        parse_chat(&serde_json::to_vec(value).unwrap(), visual)
    }

    #[test]
    fn exact_chat_schema_and_stream_required() {
        let mut c = chat(false, 0);
        assert_eq!(parse(&c, false).as_ref(), Some(&c));
        for model in ["", " ", "a b", "a\n", "a\u{feff}b", &"a".repeat(129)] {
            c["model"] = json!(model);
            assert!(parse(&c, false).is_none());
        }
        for (field, invalid) in [
            ("messages", json!([])),
            ("messages", json!([message("system", "guide")])),
            (
                "messages",
                json!([message("user", "Q"), message("system", "A")]),
            ),
            ("model", json!(["nested"])),
            ("stream", json!(false)),
            ("stream", json!("true")),
            ("tools", json!([])),
            ("reasoning_effort", json!("minimal")),
        ] {
            let mut invalid_chat = chat(false, 0);
            invalid_chat[field] = invalid;
            assert!(parse(&invalid_chat, false).is_none());
        }
        for invalid in [b"{".as_slice(), b"\xff", b"null", b"[true]", b"{}", b"true"] {
            assert!(parse_chat(invalid, false).is_none());
        }
    }

    #[test]
    fn duplicate_fields_and_escaped_aliases_are_not_overwritten() {
        let c = chat(true, 1).to_string();
        for (name, duplicate) in [
            ("model", r#""mod\u0065l":"x""#),
            ("stream", r#""stream":false"#),
            ("role", r#""role":"system""#),
            ("content", r#""content":"earlier""#),
            ("type", r#""type":"audio""#),
            ("text", r#""text":"earlier""#),
            ("url", r#""\u0075rl":"earlier""#),
        ] {
            let key = format!("\"{name}\":");
            let raw = c.replacen(&key, &format!("{duplicate},{key}"), 1);
            assert_ne!(raw, c);
            assert!(parse_chat(raw.as_bytes(), true).is_none());
        }
    }

    #[test]
    fn byte_budget_includes_escapes_bom_and_whitespace() {
        assert_eq!(request_limit(false), 48 * 1024);
        assert_eq!(request_limit(true), 48 * 1024 + 2_796_204);
        for visual in [false, true] {
            let mut bytes = b"\xef\xbb\xbf".to_vec();
            let c = chat(visual, 0);
            bytes.extend(serde_json::to_vec(&c).unwrap());
            bytes.resize(request_limit(visual), b' ');
            assert_eq!(parse_chat(&bytes, visual), Some(c));
            bytes.push(b' ');
            assert!(parse_chat(&bytes, visual).is_none());
        }
    }

    #[test]
    fn limits_count_utf16_units_after_unescaping() {
        let mut c = chat(false, 1);
        c["model"] = json!("🌊".repeat(64));
        for (index, n) in [1024, 600, 2048, 4096].into_iter().enumerate() {
            c["messages"][index]["content"] = json!("🌊".repeat(n / 2));
        }
        assert_eq!(parse(&c, false).as_ref(), Some(&c));
        let mut over = c.clone();
        over["model"] = json!(format!("{}x", "🌊".repeat(64)));
        assert!(parse(&over, false).is_none());
        for i in 0..4 {
            let mut over = c.clone();
            over["messages"][i]["content"] = json!(format!(
                "{}a",
                c["messages"][i]["content"].as_str().unwrap()
            ));
            assert!(parse(&over, false).is_none());
            over["messages"][i]["content"] = json!("\u{feff}\u{2028}\u{3000}");
            assert!(parse(&over, false).is_none());
            over["messages"][i]["tool_calls"] = json!([]);
            assert!(parse(&over, false).is_none());
        }
        c["messages"][3]["content"] = json!("å".repeat(4096));
        let escaped = c.to_string().replace('å', "\\u00e5");
        assert_eq!(parse_chat(escaped.as_bytes(), false), Some(c));
    }

    #[test]
    fn only_ten_complete_turns_and_four_thousand_units() {
        for visual in [false, true] {
            let mut c = chat(visual, 10);
            for i in 1..=20 {
                c["messages"][i]["content"] = json!("🌊".repeat(100));
            }
            assert_eq!(parse(&c, visual).as_ref(), Some(&c));
            c["messages"][20]["content"] = json!("ø".repeat(201));
            assert!(parse(&c, visual).is_none());
            assert!(parse(&chat(visual, 11), visual).is_none());
            let mut broken = chat(visual, 2);
            broken["messages"].as_array_mut().unwrap().remove(1);
            assert!(parse(&broken, visual).is_none());
            for i in 1..=4 {
                let mut broken = chat(visual, 2);
                broken["messages"][i]["role"] = json!("system");
                assert!(parse(&broken, visual).is_none());
                broken["messages"][i] = chat(true, 0)["messages"][1].clone();
                assert!(parse(&broken, visual).is_none());
            }
        }
    }

    #[test]
    fn visual_question_is_bound_to_the_image_header_and_exact_layout() {
        assert!(parse(&chat(true, 0), false).is_none());
        assert!(parse(&chat(false, 0), true).is_none());
        let mut c = chat(true, 2);
        let q = &mut c["messages"][5]["content"];
        q[0]["text"] = json!("å".repeat(4096));
        q[1]["text"] = json!("🌊".repeat(256));
        assert_eq!(parse(&c, true).as_ref(), Some(&c));
        for (index, text) in [
            (0usize, " ".into()),
            (0, "å".repeat(4097)),
            (1, String::new()),
            (1, "ø".repeat(513)),
        ] {
            let mut bad = c.clone();
            bad["messages"][5]["content"][index]["text"] = json!(text);
            assert!(parse(&bad, true).is_none());
        }
        for ch in [
            '\0', '\n', '\u{7f}', '\u{85}', '\u{9f}', '\u{2028}', '\u{2029}',
        ] {
            let mut bad = c.clone();
            bad["messages"][5]["content"][1]["text"] = json!(format!("app{ch}spoof"));
            assert!(parse(&bad, true).is_none());
        }
        for i in 0..3 {
            let mut bad = c.clone();
            bad["messages"][5]["content"][i]["role"] = json!("system");
            assert!(parse(&bad, true).is_none());
        }
        let mut bad = c.clone();
        bad["messages"][5]["content"][2]["image_url"]["detail"] = json!("high");
        assert!(parse(&bad, true).is_none());
        let parts = c["messages"][5]["content"].as_array_mut().unwrap();
        parts.swap(1, 2);
        assert!(parse(&c, true).is_none());
        c["messages"][5]["content"].as_array_mut().unwrap().pop();
        assert!(parse(&c, true).is_none());
    }

    #[test]
    fn accepts_only_canonical_inline_jpegs_within_decoded_budget() {
        for size in [5, 6, 7, 16, MAX_IMAGE_BYTES] {
            let mut c = chat(true, 0);
            c["messages"][1]["content"][2]["image_url"]["url"] = json!(jpeg(size));
            assert_eq!(parse(&c, true).as_ref(), Some(&c));
        }
        let mut c = chat(true, 0);
        for invalid in [
            "https://example.invalid/x.jpg",
            "data:image/png;base64,/9j//9k=",
            "data:image/jpeg;base64,/9j/AAA=",
            "data:image/jpeg;base64,/9j//9l=",
            "data:image/jpeg;base64,/9j//*==",
            "data:image/jpeg;base64,YWJj/9k=",
            "data:image/jpeg;base64,/9j/AA==AAAA/9k=",
            "data:image/jpeg;base64,/9j/🌊AAAA/9k=",
            &jpeg(MAX_IMAGE_BYTES + 1),
        ] {
            c["messages"][1]["content"][2]["image_url"]["url"] = json!(invalid);
            assert!(parse(&c, true).is_none());
        }
    }
}
