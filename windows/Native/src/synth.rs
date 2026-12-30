//! Isolated local speech synthesis. One verified voice pack, at most one
//! model per language, and only bounded binary messages on the private pipes.
mod model;
mod phonemes;
pub(crate) mod voices;

use std::{
    io::{self, Read, Write},
    path::Path,
};

pub(crate) const RATE: u32 = 22_050;
pub(crate) const MAX_AUDIO: usize = RATE as usize * 2 * 45;
pub(crate) const MAX_UNITS: usize = 240;
pub(crate) const MAX_BYTES: usize = MAX_UNITS * 4;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub(crate) enum Language {
    Norwegian = 1,
    English = 2,
}

pub fn run(dir: &Path) -> Result<(), ()> {
    if !dir.is_absolute() {
        return Err(());
    }
    // The leases must outlive both voices, the phonemizer and the runtime.
    let pack = voices::open(dir)?;
    // This entry runs in a dedicated process. eSpeak can use "." even if
    // the path to the user's voice pack isn't representable in its code page.
    std::env::set_current_dir(&pack.directory).map_err(|_| ())?;
    model::init(&pack.runtime)?;
    let mut ph = phonemes::Phonemes::new(&pack.directory)?;
    let (mut norwegian, mut english) = (None, None);
    serve(io::stdin().lock(), io::stdout().lock(), |lang, text| {
        let no = lang == Language::Norwegian;
        let slot = if no { &mut norwegian } else { &mut english };
        if slot.is_none() {
            *slot = Some(model::Voice::new(&pack.model(no))?);
        }
        // An empty frame is a warm-up request for this model only.
        if text.is_empty() {
            return Ok(Vec::new());
        }
        let ipa = ph.convert(no, text)?;
        slot.as_mut().ok_or(())?.generate(&ipa)
    })
}

fn serve(
    mut input: impl Read,
    mut output: impl Write,
    mut render: impl FnMut(Language, &str) -> Result<Vec<u8>, ()>,
) -> Result<(), ()> {
    let mut data = [0; MAX_BYTES];
    let mut header = [0; 4];
    let mut code = [0];
    // EOF is valid only between frames. A malformed frame ends the session
    // instead of interpreting any leftover bytes as a second request.
    while input.read(&mut code).map_err(|_| ())? != 0 {
        let language = match code[0] {
            1 => Language::Norwegian,
            2 => Language::English,
            _ => return Err(()),
        };
        input.read_exact(&mut header).map_err(|_| ())?;
        let size = u32::from_le_bytes(header) as usize;
        let bytes = data.get_mut(..size).ok_or(())?;
        input.read_exact(bytes).map_err(|_| ())?;
        let text = std::str::from_utf8(bytes).map_err(|_| ())?;
        if text.contains('\0') || text.encode_utf16().count() > MAX_UNITS {
            return Err(());
        }
        let pcm = render(language, text)?;
        if pcm.len() > MAX_AUDIO
            || !pcm.len().is_multiple_of(2)
            || pcm.is_empty() != text.is_empty()
        {
            return Err(());
        }
        output
            .write_all(&(pcm.len() as u32).to_le_bytes())
            .map_err(|_| ())?;
        output.write_all(&pcm).map_err(|_| ())?;
        output.flush().map_err(|_| ())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(tag: u8, text: &[u8]) -> Vec<u8> {
        let mut bytes = vec![tag];
        bytes.extend_from_slice(&(text.len() as u32).to_le_bytes());
        bytes.extend_from_slice(text);
        bytes
    }

    #[test]
    fn one_worker_can_warm_and_switch_voices() {
        let mut requests = frame(1, b"");
        requests.extend(frame(1, "På".as_bytes()));
        requests.extend(frame(2, b"Hi"));
        let mut replies = Vec::new();
        serve(&requests[..], &mut replies, |lang, text| {
            match (lang, text) {
                (Language::Norwegian, "") => Ok(vec![]),
                (Language::Norwegian, "På") => Ok(vec![1, 2]),
                (Language::English, "Hi") => Ok(vec![3, 4]),
                _ => Err(()),
            }
        })
        .unwrap();
        assert_eq!(replies, [0, 0, 0, 0, 2, 0, 0, 0, 1, 2, 2, 0, 0, 0, 3, 4]);
    }

    #[test]
    fn malformed_text_never_reaches_a_voice() {
        for request in [
            frame(0, b"Hi"),
            frame(3, b"Hi"),
            vec![1, 3, 0],
            vec![1, 1, 0, 0, 0],
            vec![1, 255, 255, 255, 255],
            frame(1, &[0xff]),
            frame(2, b"a\0b"),
            frame(2, "🚀".repeat(121).as_bytes()),
        ] {
            assert!(serve(&request[..], io::sink(), |_, _| panic!("invalid request")).is_err());
        }
    }

    #[test]
    fn bad_voice_output_does_not_write_a_partial_reply() {
        for (text, pcm) in [
            ("", vec![1, 2]),
            ("Hi", vec![]),
            ("Hi", vec![0]),
            ("Hi", vec![0; MAX_AUDIO + 2]),
        ] {
            let mut output = Vec::new();
            let request = frame(2, text.as_bytes());
            let mut pcm = Some(pcm);
            assert!(serve(&request[..], &mut output, |_, _| pcm.take().ok_or(())).is_err());
            assert!(output.is_empty());
        }
    }
}
