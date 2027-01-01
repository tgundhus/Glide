//! The question envelope and limits match Gateway/src/payload.rs.
use super::INVALID;
use crate::chat::response::{Object, plain_text};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Deserializer, Serialize, de};
use serde_json::Value;

const MALFORMED: &str = "Glide couldn't prepare this question.";
const JPEG_MAX: usize = 2 * 1024 * 1024;
const BASE64_MAX: usize = JPEG_MAX.div_ceil(3) * 4;

pub(super) struct Request {
    pub body: Vec<u8>,
    pub visual: bool,
}

fn text(value: &Value, limit: usize) -> Option<usize> {
    let value = value.as_str()?;
    let length = value.encode_utf16().count();
    (!value.trim().is_empty() && length <= limit).then_some(length)
}

fn message<'a>(value: &'a Value, role: &str) -> Option<&'a Value> {
    (value.as_object()?.len() == 2 && value["role"] == role).then_some(&value["content"])
}

fn is_visual(parts: &[Value]) -> Option<()> {
    let [question, metadata, image] = parts else {
        return None;
    };
    for (part, max) in [(question, 4096), (metadata, 512)] {
        if part.as_object()?.len() != 2 || part["type"] != "text" {
            return None;
        }
        text(&part["text"], max)?;
    }
    if metadata["text"]
        .as_str()?
        .chars()
        .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
        || image.as_object()?.len() != 2
        || image["type"] != "image_url"
        || image["image_url"].as_object()?.len() != 1
    {
        return None;
    }
    // Accept only our in-memory JPEG. No URLs, paths or attachments from past turns.
    let jpeg = image["image_url"]["url"]
        .as_str()?
        .strip_prefix("data:image/jpeg;base64,")?;
    let data = jpeg.trim_end_matches('=');
    let padding = jpeg.len() - data.len();
    if !(8..=BASE64_MAX).contains(&jpeg.len())
        || !jpeg.len().is_multiple_of(4)
        || padding > 2
        || jpeg.len() / 4 * 3 - padding > JPEG_MAX
        || !jpeg.starts_with("/9j/")
        || !data
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/')
    {
        return None;
    }
    let mut tail = [0; 6];
    let len = STANDARD
        .decode_slice(&jpeg.as_bytes()[jpeg.len() - 8..], &mut tail)
        .ok()?;
    tail[..len].ends_with(&[0xff, 0xd9]).then_some(())
}

fn validate(messages: &[Value]) -> Option<bool> {
    let [system, history @ .., current] = messages else {
        return None;
    };
    let (pairs, extra) = history.as_chunks::<2>();
    if pairs.len() > 10 || !extra.is_empty() {
        return None;
    }
    text(message(system, "system")?, 1024)?;
    let mut units = 0;
    for [question, answer] in pairs {
        units += text(message(question, "user")?, 600)?;
        units += text(message(answer, "assistant")?, 2048)?;
    }
    if units > 4000 {
        return None;
    }
    let content = message(current, "user")?;
    if let Some(parts) = content.as_array() {
        is_visual(parts)?;
        Some(true)
    } else {
        text(content, 4096)?;
        Some(false)
    }
}

pub(super) fn encode(model: &str, messages: &[Value]) -> Result<Request, &'static str> {
    #[derive(Serialize)]
    struct Chat<'a> {
        model: &'a str,
        messages: &'a [Value],
        stream: bool,
    }
    let visual = validate(messages).ok_or(MALFORMED)?;
    let body = serde_json::to_vec(&Chat {
        model,
        messages,
        stream: true,
    })
    .map_err(|_| MALFORMED)?;
    if body.len() > 48 * 1024 + if visual { BASE64_MAX } else { 0 } {
        return Err(MALFORMED);
    }
    Ok(Request { body, visual })
}

// Decode only answer fields. Serde rejects duplicate named fields, even if
// escaped differently. A defaulted unit field accepts only omission or null.
#[derive(Deserialize)]
struct Completion {
    id: Option<Value>,
    #[serde(default, rename = "error")]
    _error: (),
    #[serde(rename = "choices", deserialize_with = "one_choice")]
    choice: Option<Choice>,
}

#[derive(Deserialize)]
struct Choice {
    #[serde(default)]
    index: u64,
    #[serde(default, rename = "error")]
    _error: (),
    finish_reason: Option<String>,
    message: Option<Object<Message>>,
    delta: Option<Object<Message>>,
}

#[derive(Deserialize)]
struct Message {
    role: Option<String>,
    content: Option<String>,
    #[serde(default, rename = "error")]
    _error: (),
    #[serde(default, rename = "function_call")]
    _function_call: (),
    #[serde(default, rename = "refusal")]
    _refusal: (),
    // Some providers emit [] even when no tool was used.
    #[serde(rename = "tool_calls")]
    _tool_calls: Option<[(); 0]>,
}

// Empty arrays carry usage metadata. Reject extra choices without allocating
// an entire list of alternatives for a request that asked for one answer.
fn one_choice<'de, D: Deserializer<'de>>(input: D) -> Result<Option<Choice>, D::Error> {
    struct Choices;
    impl<'de> de::Visitor<'de> for Choices {
        type Value = Option<Choice>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("zero or one choice")
        }

        fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let Some(Object(choice)) = seq.next_element()? else {
                return Ok(None);
            };
            if seq.next_element::<de::IgnoredAny>()?.is_some() {
                return Err(de::Error::custom("multiple choices"));
            }
            Ok(Some(choice))
        }
    }
    input.deserialize_seq(Choices)
}

enum Part {
    Message,
    Delta,
}

#[derive(Default)]
struct Reply {
    id: Option<Value>,
    text: String,
    units: usize,
    stopped: bool,
}

impl Reply {
    fn append(&mut self, json: &str, part: Part) -> Option<()> {
        let Object(completion): Object<Completion> = serde_json::from_str(json).ok()?;
        let Some(choice) = completion.choice else {
            return Some(());
        };
        // Index zero is scoped to a single completion. Local servers may
        // omit the ID, but two different IDs must never produce one answer.
        if let Some(id) = completion.id {
            if !(id.is_string() || id.is_number()) || self.id.as_ref().is_some_and(|old| *old != id)
            {
                return None;
            }
            self.id.get_or_insert(id);
        }
        let Object(msg) = match (part, choice.message, choice.delta) {
            (Part::Message, Some(msg), None) | (Part::Delta, None, Some(msg)) => msg,
            _ => return None,
        };
        if self.stopped
            || choice.index != 0
            || !matches!(msg.role.as_deref(), None | Some("assistant"))
        {
            return None;
        }
        match choice.finish_reason.as_deref() {
            Some("stop") => self.stopped = true,
            None => (),
            _ => return None,
        }
        if let Some(part) = msg.content {
            self.units += part.encode_utf16().count();
            if self.units > 4096 {
                return None;
            }
            if self.text.is_empty() {
                self.text = part;
            } else {
                self.text.push_str(&part);
            }
        }
        Some(())
    }

    fn finish(self) -> Result<String, &'static str> {
        plain_text(self.text).ok_or(INVALID)
    }
}

pub(super) fn json_answer(bytes: &[u8]) -> Result<String, &'static str> {
    let mut reply = Reply::default();
    let body = std::str::from_utf8(bytes)
        .map_err(|_| INVALID)?
        .trim_start_matches('\u{feff}');
    reply.append(body, Part::Message).ok_or(INVALID)?;
    reply.finish()
}

// A WinHTTP read may split a Unicode character, a CRLF or an entire event.
// Keep incomplete lines as bytes and publish only a complete terminal event.
#[derive(Default)]
pub(super) struct Stream {
    reply: Reply,
    line: Vec<u8>,
    data: String,
    received: usize,
    started: bool,
    skip_lf: bool,
}

impl Stream {
    pub fn feed(&mut self, bytes: &[u8]) -> Result<bool, &'static str> {
        if bytes.len() > 1024 * 1024 - self.received || self.reply.stopped {
            return Err(INVALID);
        }
        self.received += bytes.len();
        for &byte in bytes {
            if byte == b'\n' && self.skip_lf {
                self.skip_lf = false;
                continue;
            }
            self.skip_lf = byte == b'\r';
            if !matches!(byte, b'\r' | b'\n') {
                self.line.push(byte);
                continue;
            }
            let mut line = std::str::from_utf8(&self.line).map_err(|_| INVALID)?;
            if !self.started {
                line = line.strip_prefix('\u{feff}').unwrap_or(line);
                self.started = true;
            }
            if line
                .strip_prefix("event:")
                .is_some_and(|kind| kind.trim() == "error")
            {
                return Err(INVALID);
            }
            if let Some(value) = line.strip_prefix("data:") {
                if !self.data.is_empty() {
                    self.data.push('\n');
                }
                self.data.push_str(value.strip_prefix(' ').unwrap_or(value));
            } else if line.is_empty() && !self.data.is_empty() {
                if self.data == "[DONE]" {
                    self.reply.stopped = true;
                } else {
                    self.reply.append(&self.data, Part::Delta).ok_or(INVALID)?;
                }
                self.data.clear();
                if self.reply.stopped {
                    return Ok(true);
                }
            }
            self.line.clear();
        }
        Ok(false)
    }

    pub fn finish(self) -> Result<String, &'static str> {
        if !self.reply.stopped {
            return Err(INVALID);
        }
        self.reply.finish()
    }
}
