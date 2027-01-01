//! Common reply checks for command-line clients and HTTP providers.
use serde::{Deserialize, Deserializer, de};

// A derived struct also accepts positional arrays. On the wire every event,
// choice and message must name its fields, including inside optional objects.
pub(crate) struct Object<T>(pub T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        struct Named<T>(std::marker::PhantomData<T>);

        impl<'de, T: Deserialize<'de>> de::Visitor<'de> for Named<T> {
            type Value = Object<T>;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a reply object with named fields")
            }

            fn visit_map<A: de::MapAccess<'de>>(self, map: A) -> Result<Object<T>, A::Error> {
                T::deserialize(de::value::MapAccessDeserializer::new(map)).map(Object)
            }
        }
        input.deserialize_map(Named(std::marker::PhantomData))
    }
}

pub(crate) fn plain_text(text: String) -> Option<String> {
    if (text.len() > 4096 && text.encode_utf16().count() > 4096)
        || text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\r' | '\n' | '\t'))
    {
        return None;
    }
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.starts_with("ACTION:") {
        return None;
    }
    if trimmed.len() == text.len() {
        Some(text)
    } else {
        Some(trimmed.into())
    }
}
