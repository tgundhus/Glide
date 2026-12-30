use super::{Turn, check, publish};
use crate::{synth::voices, voice::MeetingDecoder};
use std::{
    cmp::Reverse,
    collections::{BTreeSet, BinaryHeap},
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    path::Path,
    sync::atomic::AtomicBool,
};

const RATE: usize = 16_000;
const WINDOW: usize = RATE * 28;

pub(super) struct Track {
    file: File,
    position: usize,
    length: usize,
}

fn length(header: &[u8; 44], bytes: u64) -> Result<usize, ()> {
    let u32_at = |i: usize| u32::from_le_bytes(header[i..i + 4].try_into().unwrap()) as u64;
    let data = u32_at(40);
    if &header[..4] != b"RIFF"
        || u32_at(4) + 8 != bytes
        || &header[8..16] != b"WAVEfmt "
        || u32_at(16) != 16
        || header[20..24] != [1, 0, 1, 0]
        || u32_at(24) != 16_000
        || u32_at(28) != 32_000
        || header[32..36] != [2, 0, 16, 0]
        || &header[36..40] != b"data"
        || data + 44 != bytes
        || !data.is_multiple_of(2)
        || data > 8 * 3600 * 32_000
    {
        return Err(());
    }
    Ok(data as usize / 2)
}

impl Track {
    pub(super) fn open(folder: &Path, name: &str) -> Result<Self, ()> {
        let (mut file, size) = voices::lease(&folder.join(name), false)?;
        let mut header = [0; 44];
        file.read_exact(&mut header).map_err(|_| ())?;
        Ok(Self {
            file,
            position: 0,
            length: length(&header, size)?,
        })
    }

    pub(super) fn duration(&self) -> u64 {
        self.length.div_ceil(16) as u64
    }

    fn next_ms(&self) -> u64 {
        if self.position == self.length {
            u64::MAX
        } else {
            (self.position / 16) as u64
        }
    }
}

fn boundary(turns: &[Turn], start: u64, samples: usize) -> usize {
    for pair in turns.windows(2) {
        let [a, b] = [pair[0], pair[1]];
        if b.start >= start + samples.div_ceil(16) as u64 {
            break;
        }
        if b.start >= start + 500 && b.start >= a.end && a.number != b.number {
            return (b.start - start) as usize * 16;
        }
    }
    samples
}

// Prefer a pause for language detection. Keep 200 ms around the utterance,
// defer a word that began at the edge of a full Whisper window.
fn speech_window(pcm: &[i16]) -> (usize, usize) {
    let (mut first, mut last) = (pcm.len(), 0);
    let (mut lowest, mut quiet) = (i64::MAX, 0);
    const FRAME: usize = RATE / 50;
    for (i, frame) in pcm.as_chunks::<FRAME>().0.iter().enumerate() {
        let at = i * FRAME;
        let energy: i64 = frame.iter().map(|&x| i64::from(x).pow(2)).sum();
        if energy > 24 * 24 * FRAME as i64 {
            first = first.min(at);
            last = at + FRAME;
        } else if last != 0 && at >= last + RATE * 4 / 5 {
            return (first.saturating_sub(RATE / 5), last + RATE / 5);
        }
        if at >= RATE * 24 && energy < lowest {
            (lowest, quiet) = (energy, at);
        }
    }
    if last == 0 {
        return (pcm.len(), pcm.len());
    }
    let start = first.saturating_sub(RATE / 5);
    let end = if pcm.len() != WINDOW {
        pcm.len()
    } else if first > WINDOW - RATE / 2 {
        start
    } else if quiet > first + RATE / 2 {
        quiet
    } else {
        pcm.len()
    };
    (start, end)
}

fn label(turns: &[Turn], start: u64, end: u64, used: &mut BTreeSet<u8>) -> String {
    let (mut through, mut covered, mut speaker) = (start, 0, None);
    for t in turns {
        if t.start >= end {
            break;
        }
        if t.end <= start {
            continue;
        }
        if speaker.is_some_and(|id| id != t.number) {
            return "Multiple speakers".into();
        }
        speaker = Some(t.number);
        let last = t.end.min(end);
        covered += last.saturating_sub(through.max(t.start));
        through = through.max(last);
    }
    if let Some(id) = speaker
        && covered * 3 >= end - start
    {
        used.insert(id);
        return format!("Speaker {id}");
    }
    "Call".into()
}

fn line(start: u64, speaker: &str, lang: &str, text: &str) -> String {
    let language = if (2..=3).contains(&lang.len()) && lang.bytes().all(|b| b.is_ascii_lowercase())
    {
        lang
    } else {
        "und"
    };
    let clean = text.split_whitespace().collect::<Vec<_>>().join(" ");
    format!(
        "[{:02}:{:02}:{:02}.{:03}] {speaker} ({language})  {clean}",
        start / 3_600_000,
        start / 60_000 % 60,
        start / 1000 % 60,
        start % 1000
    )
}

pub(super) fn decode(
    dir: &Path,
    folder: &Path,
    mut mic: Track,
    mut call: Track,
    turns: &[Turn],
    cancel: &AtomicBool,
    mut progress: impl FnMut(u8),
) -> Result<BTreeSet<u8>, ()> {
    let mut used = BTreeSet::new();
    let mut decoder = None;
    let mut pending = BinaryHeap::new();
    let mut bytes = vec![0; WINDOW * 2];
    let mut pcm = Vec::with_capacity(WINDOW);
    let mut first_turn = 0;
    let mut percent = 0;
    let mut wrote = false;
    publish(folder, "transcript.txt", false, cancel, |output| {
        // Advance whichever track is behind. Only one window of text has to
        // wait for the opposite track, even on an hours-long call.
        while mic.position < mic.length || call.position < call.length {
            check(cancel)?;
            let local = mic.next_ms() <= call.next_ms();
            let track = if local { &mut mic } else { &mut call };
            let base = track.next_ms();
            let mut count = WINDOW.min(track.length - track.position);
            if !local {
                while first_turn < turns.len() && turns[first_turn].end <= base {
                    first_turn += 1;
                }
                count = boundary(&turns[first_turn..], base, count);
            }
            let buffer = &mut bytes[..2 * count];
            track.file.read_exact(buffer).map_err(|_| ())?;
            pcm.clear();
            pcm.extend(
                buffer
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .copied()
                    .map(i16::from_le_bytes),
            );
            let (left, right) = speech_window(&pcm);
            track.position += right;
            if right < count {
                track
                    .file
                    .seek(SeekFrom::Start(44 + track.position as u64 * 2))
                    .map_err(|_| ())?;
            }
            if left != right {
                let decoder = match &mut decoder {
                    Some(v) => v,
                    None => decoder.insert(MeetingDecoder::open(dir, "auto").map_err(|_| ())?),
                };
                for part in decoder
                    .transcribe(&pcm[left..right], cancel)
                    .map_err(|_| ())?
                {
                    check(cancel)?;
                    let origin = base + (left / 16) as u64;
                    let duration = (right - left).div_ceil(16) as u64;
                    let text = part.text.trim();
                    if part.start_ms >= duration || part.end_ms <= part.start_ms || text.is_empty()
                    {
                        continue;
                    }
                    let start = origin + part.start_ms;
                    let end = origin + part.end_ms.min(duration);
                    let who = if local {
                        "Mic".into()
                    } else {
                        label(&turns[first_turn..], start, end, &mut used)
                    };
                    pending.push(Reverse((start, line(start, &who, &part.language, text))));
                }
            }
            let through = mic.next_ms().min(call.next_ms());
            while pending
                .peek()
                .is_some_and(|Reverse((time, _))| *time <= through)
            {
                let Reverse((_, row)) = pending.pop().ok_or(())?;
                writeln!(output, "{row}").map_err(|_| ())?;
                wrote = true;
            }
            let current = (99 * (mic.position + call.position) / (mic.length + call.length)) as u8;
            if current > percent {
                percent = current;
                progress(current);
            }
        }
        if !wrote {
            writeln!(output, "No speech detected.").map_err(|_| ())?;
        }
        Ok(())
    })?;
    progress(100);
    Ok(used)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keep_speech_and_revisit_words_on_boundaries() {
        let mut signal = vec![0; WINDOW];
        assert_eq!(speech_window(&signal), (WINDOW, WINDOW));
        signal[WINDOW - 320..].fill(500);
        let (start, end) = speech_window(&signal);
        assert_eq!(start, end);
        assert!(start < WINDOW - 320);
        signal[RATE..RATE * 2].fill(500);
        assert_eq!(
            speech_window(&signal),
            (RATE - RATE / 5, RATE * 2 + RATE / 5)
        );
    }

    #[test]
    fn avoid_inventing_a_speaker_or_double_counting_coverage() {
        let a = Turn {
            start: 0,
            end: 300,
            number: 1,
        };
        let b = Turn {
            start: 600,
            end: 1200,
            number: 2,
        };
        let mut used = BTreeSet::new();
        assert_eq!(boundary(&[a, b], 0, RATE), 9600);
        assert_eq!(label(&[a, a], 0, 1000, &mut used), "Call");
        assert_eq!(label(&[a, b], 0, 1000, &mut used), "Multiple speakers");
        assert!(used.is_empty());
        assert_eq!(label(&[a, b], 600, 1200, &mut used), "Speaker 2");
        assert_eq!(
            line(3661123, "Mic", "no", "Et\nord"),
            "[01:01:01.123] Mic (no)  Et ord"
        );
    }
}
