//! The same question envelope and limits as worker/src/windows.ts.
use super::INVALID;
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Serialize;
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

#[derive(Default)]
struct Reply {
    text: String,
    units: usize,
    stopped: bool,
}

impl Reply {
    fn append(&mut self, json: &str, field: &str) -> Option<()> {
        let value: Value = serde_json::from_str(json).ok()?;
        if value.get("error").is_some() {
            return None;
        }
        let choices = value["choices"].as_array()?;
        if choices.is_empty() {
            // Streaming providers may send token usage separately.
            return Some(());
        }
        let [choice] = choices.as_slice() else {
            return None;
        };
        let msg = &choice[field];
        if self.stopped
            || !msg.is_object()
            || (!msg["role"].is_null() && msg["role"] != "assistant")
            || !msg["function_call"].is_null()
            || !msg["refusal"].is_null()
            || (!msg["tool_calls"].is_null() && !msg["tool_calls"].as_array()?.is_empty())
        {
            return None;
        }
        if !choice["finish_reason"].is_null() {
            if choice["finish_reason"] != "stop" {
                return None;
            }
            self.stopped = true;
        }
        if !msg["content"].is_null() {
            let part = msg["content"].as_str()?;
            self.units += part.encode_utf16().count();
            if self.units > 4096 {
                return None;
            }
            self.text.push_str(part);
        }
        Some(())
    }

    fn stream(&mut self, body: &str) -> Option<()> {
        let mut data = String::new();
        for line in body.lines().chain(std::iter::once("")) {
            if let Some(value) = line.strip_prefix("data:") {
                if !data.is_empty() {
                    data.push('\n');
                }
                data.push_str(value.strip_prefix(' ').unwrap_or(value));
            } else if line.is_empty() && !data.is_empty() {
                if data == "[DONE]" {
                    return Some(());
                }
                self.append(&data, "delta")?;
                data.clear();
            }
        }
        self.stopped.then_some(())
    }
}

pub(super) fn answer(bytes: &[u8], streaming: bool) -> Result<String, &'static str> {
    let mut reply = Reply::default();
    let body = std::str::from_utf8(bytes)
        .map_err(|_| INVALID)?
        .trim_start_matches('\u{feff}');
    if streaming {
        reply.stream(body).ok_or(INVALID)?;
    } else {
        reply.append(body, "message").ok_or(INVALID)?;
    }
    let text = reply.text.trim();
    if text.is_empty() || text.starts_with("ACTION:") || text.contains('\0') {
        return Err(INVALID);
    }
    Ok(text.into())
}
