//! Single-speaker Piper inference in Glide's isolated reply process.

use ort::{environment::Environment, session::Session, value::TensorRef};
use serde::Deserialize;
use std::{collections::HashMap, path::Path, sync::OnceLock};
use unicode_normalization::UnicodeNormalization;

const MAX_IPA: usize = 512;
const SAMPLE_RATE: usize = 22_050;
static ENVIRONMENT: OnceLock<Environment> = OnceLock::new();

// The caller holds verified file leases for the runtime and both voices.
// Never let an ORT API trigger implicit library discovery before init_from.
pub(super) fn init(runtime: &Path) -> Result<(), ()> {
    if !runtime.is_absolute() || !runtime.is_file() || ENVIRONMENT.get().is_some() {
        return Err(());
    }
    let environment = ort::init_from(runtime)
        .map_err(|_| ())?
        .with_telemetry(false)
        .build()
        .map_err(|_| ())?;
    ENVIRONMENT.set(environment).map_err(|_| ())
}

#[derive(Deserialize)]
struct Config {
    piper_version: String,
    audio: Audio,
    num_speakers: u32,
    phoneme_type: String,
    num_symbols: i64,
    phoneme_id_map: HashMap<String, [i64; 1]>,
    inference: Inference,
}

#[derive(Deserialize)]
struct Audio {
    sample_rate: usize,
}

#[derive(Deserialize)]
struct Inference {
    noise_scale: f32,
    length_scale: f32,
    noise_w: f32,
}

struct Phonemes {
    symbols: HashMap<(char, Option<char>), i64>,
    scales: [f32; 3],
}

impl Phonemes {
    fn parse(json: &[u8]) -> Result<Self, ()> {
        let config: Config = serde_json::from_slice(json).map_err(|_| ())?;
        let version = config
            .piper_version
            .split('.')
            .map(str::parse::<u32>)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| ())?;
        let settings = config.inference;
        let scales = [
            settings.noise_scale,
            settings.length_scale,
            settings.noise_w,
        ];
        if !(2..=4).contains(&version.len())
            || (version[0], version[1]) < (1, 5)
            || config.audio.sample_rate != SAMPLE_RATE
            || config.num_speakers != 1
            || config.phoneme_type != "espeak"
            || !scales.iter().all(|scale| scale.is_finite())
        {
            return Err(());
        }
        let mut symbols = HashMap::with_capacity(config.phoneme_id_map.len());
        for (symbol, [id]) in config.phoneme_id_map {
            if !(0..config.num_symbols).contains(&id) || symbol.encode_utf16().count() > 2 {
                return Err(());
            }
            let mut chars = symbol.chars();
            symbols.insert((chars.next().ok_or(())?, chars.next()), id);
        }
        if !['_', '^', '$']
            .iter()
            .all(|&key| symbols.contains_key(&(key, None)))
        {
            return Err(());
        }
        Ok(Self { symbols, scales })
    }

    fn encode(&self, ipa: &str) -> Result<Vec<i64>, ()> {
        if ipa.encode_utf16().take(MAX_IPA + 1).count() > MAX_IPA || ipa.trim().is_empty() {
            return Err(());
        }
        let normalized: String = ipa.nfd().collect();
        let length = normalized.encode_utf16().count();
        if length > MAX_IPA {
            return Err(());
        }
        let pad = self.symbols[&('_', None)];
        let mut ids = Vec::with_capacity(length * 2 + 3);
        ids.extend([self.symbols[&('^', None)], pad]);
        let mut voiced = false;
        let mut chars = normalized.chars().peekable();
        while let Some(first) = chars.next() {
            // Prefer vowel pairs. Unsupported IPA marks must add no padding.
            let pair = chars
                .peek()
                .and_then(|&next| self.symbols.get(&(first, Some(next))));
            let id = if let Some(&id) = pair {
                chars.next();
                id
            } else if matches!(first, '^' | '$' | '_') {
                continue;
            } else if let Some(&id) = self.symbols.get(&(first, None)) {
                id
            } else {
                continue;
            };
            voiced |= first.is_alphanumeric();
            ids.extend([id, pad]);
        }
        if !voiced {
            return Err(());
        }
        ids.push(self.symbols[&('$', None)]);
        Ok(ids)
    }
}

pub(super) struct Voice {
    session: Session,
    phonemes: Phonemes,
}

impl Voice {
    pub(super) fn new(path: &Path) -> Result<Self, ()> {
        let environment = ENVIRONMENT.get().ok_or(())?;
        if !path.is_absolute() {
            return Err(());
        }
        let config = std::fs::read(path.with_added_extension("json")).map_err(|_| ())?;
        let phonemes = Phonemes::parse(&config)?;
        let threads = std::thread::available_parallelism()
            .map_or(1, usize::from)
            .min(4);
        let session = Session::builder(environment)
            .map_err(|_| ())?
            .with_intra_threads(threads)
            .map_err(|_| ())?
            .with_config_entry("session.force_spinning_stop", "1")
            .map_err(|_| ())?
            .commit_from_file(path)
            .map_err(|_| ())?;
        Ok(Self { session, phonemes })
    }

    pub(super) fn generate(&mut self, ipa: &str) -> Result<Vec<u8>, ()> {
        let ids = self.phonemes.encode(ipa)?;
        let lengths = [ids.len() as i64];
        let input = TensorRef::from_array_view(([1, ids.len()], ids.as_slice())).map_err(|_| ())?;
        let input_lengths =
            TensorRef::from_array_view(([1], lengths.as_slice())).map_err(|_| ())?;
        let scales =
            TensorRef::from_array_view(([3], self.phonemes.scales.as_slice())).map_err(|_| ())?;
        let outputs = self
            .session
            .run(ort::inputs! {
                "input" => input, "input_lengths" => input_lengths, "scales" => scales
            })
            .map_err(|_| ())?;
        let (_, samples) = outputs
            .get("output")
            .ok_or(())?
            .try_extract_tensor::<f32>()
            .map_err(|_| ())?;
        pcm(samples)
    }
}

fn pcm(samples: &[f32]) -> Result<Vec<u8>, ()> {
    if !(1..=SAMPLE_RATE * 45).contains(&samples.len()) {
        return Err(());
    }
    let mut peak = 0.0_f32;
    for &sample in samples {
        if !sample.is_finite() {
            return Err(());
        }
        peak = peak.max(sample.abs());
    }
    if peak < 1e-8 {
        return Err(());
    }
    let limit = f32::from(i16::MAX);
    let gain = limit / peak;
    let mut bytes = Vec::with_capacity(samples.len() * 2);
    for &sample in samples {
        let amplitude = (sample * gain).clamp(-limit, limit) as i16;
        bytes.extend_from_slice(&amplitude.to_le_bytes());
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str = r#"{
        "piper_version":"1.5.0", "audio":{"sample_rate":22050}, "num_speakers":1,
        "phoneme_type":"espeak", "num_symbols":8,
        "inference":{"noise_scale":0.5,"length_scale":1.0,"noise_w":0.333},
        "phoneme_id_map":{"_":[0],"^":[1],"$":[2],"a":[3],"ɪ":[4],"aɪ":[5],"!":[6]," ":[7]}
    }"#;

    #[test]
    fn encodes_diphthongs_and_decomposes_accents_without_extra_padding() {
        let phonemes = Phonemes::parse(CONFIG.as_bytes()).unwrap();
        assert_eq!(phonemes.scales, [0.5, 1.0, 0.333]);
        assert_eq!(
            phonemes.encode("^aɪ_ å!$").unwrap(),
            [1, 0, 5, 0, 7, 0, 3, 0, 6, 0, 2]
        );
        assert_eq!(
            phonemes.encode("a\u{30a}").unwrap(),
            phonemes.encode("å").unwrap()
        );
    }

    #[test]
    fn rejects_invalid_voice_configurations_before_loading_onnx() {
        for (original, invalid) in [
            ("1.5.0", "1.4.9"),
            ("22050", "44100"),
            ("espeak", "text"),
            (r#""num_speakers":1"#, r#""num_speakers":2"#),
            ("[5]", "[5,1]"),
            ("[3]", "[-1]"),
            ("[3]", "[8]"),
            ("aɪ", "aaa"),
            ("^", "b"),
        ] {
            assert!(Phonemes::parse(CONFIG.replace(original, invalid).as_bytes()).is_err());
        }
        assert!(init(Path::new("onnxruntime.dll")).is_err());
        assert!(Voice::new(Path::new("test.onnx")).is_err());
    }

    #[test]
    fn bounds_ipa_before_and_after_normalization() {
        let phonemes = Phonemes::parse(CONFIG.as_bytes()).unwrap();
        assert_eq!(
            phonemes.encode(&"a".repeat(MAX_IPA)).unwrap().len(),
            MAX_IPA * 2 + 3
        );
        for invalid in [
            "",
            " ",
            "!^_$",
            "☃",
            &"a".repeat(MAX_IPA + 1),
            &"å".repeat(MAX_IPA / 2 + 1),
        ] {
            assert!(phonemes.encode(invalid).is_err());
        }
    }

    #[test]
    fn normalizes_finite_non_silent_mono_pcm_in_little_endian_order() {
        assert_eq!(
            pcm(&[-0.5, 0.0, 0.25, 0.5]).unwrap(),
            [1, 128, 0, 0, 255, 63, 255, 127]
        );
        for invalid in [&[][..], &[0.0], &[1e-9], &[1.0, f32::NAN], &[f32::INFINITY]] {
            assert!(pcm(invalid).is_err());
        }
        assert!(pcm(&vec![0.5; SAMPLE_RATE * 45 + 1]).is_err());
    }
}
