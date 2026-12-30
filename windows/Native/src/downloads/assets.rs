//! Immutable release manifests shared by the offline and downloadable editions.
use super::{Pack, whisper as pin};

#[derive(Clone, Copy)]
pub(super) struct Asset {
    pub name: &'static str,
    pub url: &'static str,
    pub size: u64,
    pub sha256: &'static str,
}

impl Asset {
    const fn new(name: &'static str, url: &'static str, size: u64, sha256: &'static str) -> Self {
        Self {
            name,
            url,
            size,
            sha256,
        }
    }

    // Vosk pins the ZIP digest and an upper bound rather than an exact byte count.
    pub fn variable_size(&self) -> bool {
        self.url == VOSK.url
    }
}

pub(super) const VOSK: Asset = Asset::new(
    "vosk.zip",
    "https://alphacephei.com/vosk/models/vosk-model-small-en-us-0.15.zip",
    50_000_000,
    "30F26242C4EB449F948E42CB302DD7A686CB29A3423A8367F99FF41780942498",
);

pub(super) fn whisper(pack: Pack) -> Asset {
    let (name, size, hash) = pin(pack);
    let url = if pack == Pack::WhisperSmall {
        "https://huggingface.co/ggerganov/whisper.cpp/resolve/5359861c739e955e79d9a303bcbc70fb988958b1/ggml-small-q8_0.bin"
    } else {
        "https://huggingface.co/ggerganov/whisper.cpp/resolve/5359861c739e955e79d9a303bcbc70fb988958b1/ggml-large-v3-turbo-q8_0.bin"
    };
    Asset::new(name, url, size, hash)
}

macro_rules! piper {
    ($path:literal) => {
        concat!("https://huggingface.co/rhasspy/piper-voices/resolve/614fc090ceb399b07c52e6c9e4c8cc6523a44b9f/", $path)
    };
}

pub(super) const REPLY: &[Asset] = &[
    Asset::new(
        "piper.zip",
        "https://github.com/rhasspy/piper/releases/download/2023.11.14-2/piper_windows_amd64.zip",
        22_477_236,
        "F3C58906402B24F3A96D92145F58ACBA6D86C9B5DB896D207F78DC80811EFCEA",
    ),
    Asset::new(
        "no_NO-talesyntese-medium.onnx",
        piper!("no/no_NO/talesyntese/medium/no_NO-talesyntese-medium.onnx"),
        63_221_984,
        "F5F33D4E2A67CBEF7CC5BAB6D4B773A815E6A5CB02438509EA9B7493696F539F",
    ),
    Asset::new(
        "no_NO-talesyntese-medium.onnx.json",
        piper!("no/no_NO/talesyntese/medium/no_NO-talesyntese-medium.onnx.json"),
        6_256,
        "373BCAB7364E99F8AB9D4FFC79DFB7599171000E62C010D4354A3268BD2D404C",
    ),
    Asset::new(
        "talesyntese-MODEL_CARD.txt",
        piper!("no/no_NO/talesyntese/medium/MODEL_CARD"),
        453,
        "D728ECEA4943D315EE7E4CD5DE00F425A40B79C691E01F72062F4C9EBAAA8BB6",
    ),
    Asset::new(
        "en_GB-alba-medium.onnx",
        piper!("en/en_GB/alba/medium/en_GB-alba-medium.onnx"),
        63_221_984,
        "1F9DA809B6DA1EF4190BB5DD6CCE4F4AF803274539E9CF9E0693085150BAC3D7",
    ),
    Asset::new(
        "en_GB-alba-medium.onnx.json",
        piper!("en/en_GB/alba/medium/en_GB-alba-medium.onnx.json"),
        6_295,
        "ED4B1F015A8AAE5EB26D4BDEED7B712C660F5698A0DD954AA6DF9C8BE60B900B",
    ),
    Asset::new(
        "alba-MODEL_CARD.txt",
        piper!("en/en_GB/alba/medium/MODEL_CARD"),
        501,
        "0190E1016A03C46C23F8E920F395A83FC82705ED1B49BA1DED185D7D8357DD6A",
    ),
    Asset::new(
        "eSpeak-NG-COPYING.txt",
        "https://raw.githubusercontent.com/rhasspy/espeak-ng/0f65aa301e0d6bae5e172cc74197d32a6182200f/COPYING",
        35_147,
        "8CEB4B9EE5ADEDDE47B31E975C1D90C73AD27B6B165A1DCD80C7C545EB65B903",
    ),
];

pub(super) const SPEAKER_TREE: &str =
    "43E0E4D9066EF11EDE478F0A5D8225378F0C31D35FE729DBA8D5785277226B75";
pub(super) const SPEAKER: &[Asset] = &[
    Asset::new(
        "runtime.zip",
        "https://github.com/NVIDIA/NeMo-Speech.cpp/releases/download/v0.3.1/nemo-speech-0.3.1-windows-x86_64-cpu.zip",
        8_704_456,
        "18B422ADC6866FCC0778C6505A5EA0BD5D4E10E4916CDE6B8687B63AC25AE3C8",
    ),
    Asset::new(
        "CC-BY-4.0.txt",
        "https://creativecommons.org/licenses/by/4.0/legalcode.txt",
        18_657,
        "9BA9550AD48438D0836DDAB3DA480B3B69FFA0AAC7B7878B5A0039E7AB429411",
    ),
    Asset::new(
        "NVIDIA-model-card.md",
        "https://huggingface.co/nvidia/diar_streaming_sortformer_4spk-v2/raw/5240a64075176943f677d30fa2171c780229f341/README.md",
        27_294,
        "ECA3DC8D004A33EA8A48C781CEAE02454E87F69AE27B90146D0225D4408A5418",
    ),
    Asset::new(
        "diar_streaming_sortformer_4spk-v2.q8_0.gguf",
        "https://huggingface.co/nvidia/diar_streaming_sortformer_4spk-v2/resolve/5240a64075176943f677d30fa2171c780229f341/diar_streaming_sortformer_4spk-v2.q8_0.gguf",
        147_075_776,
        "0679CFEB1CE356D0DEA9470B31274F4BFC7EB927497D82005483770666DA998A",
    ),
];

// LF-only, without a trailing newline. The full tree digest includes these notices.
pub(super) const NOTICE: &str = r"Glide local reply voices

eSpeak NG library and pronunciation data (GPL-3.0-or-later)
https://github.com/rhasspy/piper/releases/tag/2023.11.14-2
https://github.com/rhasspy/espeak-ng/tree/0f65aa301e0d6bae5e172cc74197d32a6182200f
See eSpeak-NG-COPYING.txt.

Piper voice models and configurations (unmodified)
https://huggingface.co/rhasspy/piper-voices/tree/614fc090ceb399b07c52e6c9e4c8cc6523a44b9f
See talesyntese-MODEL_CARD.txt and alba-MODEL_CARD.txt.

Norwegian Talesyntese
National Library of Norway, NST text-to-speech corpus (CC0)
https://www.nb.no/sprakbanken/en/resource-catalogue/oai-nb-no-sbr-15/
Fine-tuned from rdh (CC0)
https://github.com/r-dh/dutch-vl-tts

English Alba
Cassia Valentini-Botinhao and Junichi Yamagishi, University of Edinburgh (2019)
Alba speech corpus (CC BY 4.0)
https://doi.org/10.7488/ds/2506
Fine-tuned from Hi-Fi Multi-Speaker English TTS Dataset, reader 92, Cori Samuel
E. Bakhturina, V. Lavrukhin, B. Ginsburg and Y. Zhang, NVIDIA (2021, CC BY 4.0)
https://www.openslr.org/109/
https://creativecommons.org/licenses/by/4.0/";
pub(super) const ATTRIBUTION: &str = r"NVIDIA Streaming Sortformer 4-speaker v2 (unmodified Q8_0 GGUF)
https://huggingface.co/nvidia/diar_streaming_sortformer_4spk-v2/tree/5240a64075176943f677d30fa2171c780229f341
Creative Commons Attribution 4.0 International
https://creativecommons.org/licenses/by/4.0/
See CC-BY-4.0.txt and NVIDIA-model-card.md.

NVIDIA NeMo-Speech.cpp 0.3.1 for Windows x64 CPU
https://github.com/NVIDIA/NeMo-Speech.cpp/releases/tag/v0.3.1
See nemo-speech-LICENSE, nemo-speech-NOTICE and third-party notices.";
