//! The meeting worker owns a separate decoder, independent of command state.
use super::{
    AtomicBool, CStr, Handle, LIMIT, Model, Ordering, Pack, Path, QUIET, RATE, STOPPED, Text,
    speech, valid_text, whisper_pack,
};

pub(crate) struct MeetingPart {
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
    pub language: String,
}

pub(crate) struct MeetingDecoder {
    model: Model,
    mode: String,
}

fn pack(dir: &Path) -> Option<Pack> {
    let models = crate::veya::local_app_data()?.join("Clicky/models");
    whisper_pack(dir, &models, None)
}
impl MeetingDecoder {
    pub fn available(dir: &Path) -> bool {
        pack(dir).is_some()
    }
    pub fn open(dir: &Path, language: &str) -> Result<Self, String> {
        if !matches!(language, "en" | "auto" | "no") {
            return Err("Unsupported meeting language.".into());
        }
        let pack = pack(dir).ok_or("Install a Whisper speech model in Downloads.")?;
        let model = Model::load(&pack)?;
        Ok(Self {
            model,
            mode: language.into(),
        })
    }
    pub fn transcribe(
        &mut self,
        pcm: &[i16],
        cancel: &AtomicBool,
    ) -> Result<Vec<MeetingPart>, String> {
        if cancel.load(Ordering::Acquire) {
            return Err(STOPPED.into());
        }
        if pcm.len() > LIMIT {
            return Err("Split meeting audio into shorter segments.".into());
        }
        let mut parts = Vec::new();
        if !speech(pcm) {
            return Ok(parts);
        }
        let result = self.model.decode_whisper(
            &self.mode,
            pcm,
            cancel,
            Some(&mut parts),
            &super::Hints::default(),
        );
        if cancel.load(Ordering::Acquire) {
            return Err(STOPPED.into());
        }
        match result {
            Ok(_) | Err(QUIET) => Ok(parts),
            Err(reason) => Err(reason.into()),
        }
    }
}

type Time = unsafe extern "C" fn(Handle, i32) -> i64;
pub(super) struct Reader {
    start: Time,
    end: Time,
    language: String,
}

pub(super) fn detected(model: &Model) -> Result<String, &'static str> {
    let id = bind!(
        model.lib,
        c"whisper_full_lang_id",
        unsafe extern "C" fn(Handle) -> i32
    );
    let label = bind!(
        model.lib,
        c"whisper_lang_str",
        unsafe extern "C" fn(i32) -> Text
    );
    // SAFETY: after successful whisper_full the loaded model owns this
    // context. The library owns the static language string.
    let language = unsafe {
        let key = id(model.context.0);
        if key < 0 {
            None
        } else {
            let name = label(key);
            if name.is_null() {
                None
            } else {
                CStr::from_ptr(name).to_str().ok()
            }
        }
    }
    .filter(|s| matches!(s.len(), 2 | 3) && s.bytes().all(|b| b.is_ascii_alphabetic()))
    .unwrap_or("und")
    .to_ascii_lowercase();
    Ok(language)
}

impl Reader {
    pub(super) fn new(model: &Model) -> Result<Self, &'static str> {
        let start = bind!(model.lib, c"whisper_full_get_segment_t0", Time);
        let end = bind!(model.lib, c"whisper_full_get_segment_t1", Time);
        let language = detected(model)?;
        Ok(Self {
            start,
            end,
            language,
        })
    }
    pub(super) unsafe fn segment(
        &self,
        ctx: Handle,
        i: i32,
        samples: usize,
        line: &str,
        clear: bool,
    ) -> Option<MeetingPart> {
        // SAFETY: caller checked this segment index against the same live context.
        let (start, end) = unsafe { ((self.start)(ctx, i), (self.end)(ctx, i)) };
        let mut part = bounded_part(start, end, samples, line, clear)?;
        part.language = self.language.clone();
        Some(part)
    }
}

fn bounded_part(
    start: i64,
    end: i64,
    samples: usize,
    line: &str,
    clear: bool,
) -> Option<MeetingPart> {
    let start_ms = u64::try_from(start).ok()?.checked_mul(10)?;
    let end_ms = u64::try_from(end)
        .ok()?
        .checked_mul(10)?
        .min(samples as u64 * 1000 / RATE as u64);
    let line = line.trim();
    if end_ms <= start_ms
        || line.is_empty()
        || line.starts_with(['♪', '♫'])
        || (line.starts_with('[') && line.ends_with(']'))
    {
        return None;
    }
    let mut text = line.lines().collect::<Vec<_>>().join(" ");
    if !clear || !valid_text(&text) {
        text = "[unclear]".into();
    }
    Some(MeetingPart {
        start_ms,
        end_ms,
        text,
        language: String::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn meeting_timing_and_uncertainty() {
        let p = bounded_part(25, 192, RATE, "one\r\ntwo", true).unwrap();
        assert_eq!(
            (p.start_ms, p.end_ms, p.text.as_str()),
            (250, 1000, "one two")
        );
        for (from, to) in [(-1, 8), (100, 102), (3, 2), (0, i64::MAX)] {
            assert!(bounded_part(from, to, RATE, "hey", true).is_none());
        }
        assert_eq!(
            bounded_part(0, 10, RATE, "uncertain", false).unwrap().text,
            "[unclear]"
        );
        assert_eq!(
            bounded_part(0, 10, RATE, "lalalalalala", true)
                .unwrap()
                .text,
            "[unclear]"
        );
        assert!(bounded_part(0, 10, RATE, "[music]", true).is_none());
    }
}
