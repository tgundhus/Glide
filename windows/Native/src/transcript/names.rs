use super::{
    Turn, check, memory, publish,
    roster::{self, Person, canonical, valid_name},
};
use crate::{downloads, synth::voices};
use regex::Regex;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

struct Cue {
    at: u64,
    person: Person,
    run: usize,
}
#[derive(Default)]
struct Cues {
    samples: Vec<Cue>,
    active: Option<Person>,
    run: usize,
}

impl Cues {
    fn observe(&mut self, at: u64, person: Option<Person>) {
        if self.samples.len() >= 45_000
            || self.samples.last().is_some_and(|last| at < last.at + 500)
        {
            return;
        }
        if self.active != person {
            self.run += 1;
            self.active = person.clone();
        }
        if let Some(person) = person {
            self.samples.push(Cue {
                at,
                person,
                run: self.run,
            });
        }
    }

    fn matches(&self, turns: &[Turn]) -> BTreeMap<u8, Person> {
        let mut votes = BTreeMap::<u8, Vec<&Cue>>::new();
        let mut remaining = turns;
        for cue in &self.samples {
            let Some(left) = cue.at.checked_sub(550) else {
                continue;
            };
            let right = cue.at + 550;
            while remaining.first().is_some_and(|t| t.end <= left) {
                remaining = &remaining[1..];
            }
            let Some(turn) = remaining.first() else { break };
            if turn.start > left
                || turn.end < right
                || remaining.get(1).is_some_and(|next| next.start < right)
            {
                continue;
            }
            votes.entry(turn.number).or_default().push(cue);
        }
        let mut result = BTreeMap::new();
        for (&number, list) in &votes {
            let person = &list[0].person;
            if list.iter().any(|c| &c.person != person)
                || list
                    .chunk_by(|a, b| a.run == b.run)
                    .filter(|run| run.len() >= 2)
                    .count()
                    < 2
            {
                continue;
            }
            // A single conflict across voices vetoes an otherwise good match.
            let name = canonical(&person.name);
            if votes.iter().any(|(&other, other_votes)| {
                other != number
                    && other_votes.iter().any(|c| {
                        canonical(&c.person.name) == name
                            || (person.identity.is_some() && person.identity == c.person.identity)
                    })
            }) {
                continue;
            }
            result.insert(number, person.clone());
        }
        result
    }
}

pub struct Evidence {
    cues: Arc<Mutex<Cues>>,
    anonymous: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    cache: Option<PathBuf>,
}

static READING: AtomicBool = AtomicBool::new(false);
struct Permit;
impl Drop for Permit {
    fn drop(&mut self) {
        READING.store(false, Ordering::Release);
    }
}

// A missing toolbar or roster is an observation gap, never evidence of silence.
// Check the call again after reading, before a roster cue can influence a name.
fn verified_sample<T>(
    mut verify: impl FnMut() -> Result<bool, ()>,
    read: impl FnOnce() -> Option<T>,
) -> Result<Option<T>, ()> {
    if !verify()? {
        return Ok(None);
    }
    let Some(sample) = read() else {
        return Ok(None);
    };
    Ok(verify()?.then_some(sample))
}

// Never queue behind a stalled UIA provider. Losing a roster sample must
// not delay call liveness checks, audio capture, or stopping a recording.
pub fn watch(
    hwnd: isize,
    pid: u32,
    renderer: u32,
    started: Instant,
    stop: Arc<AtomicBool>,
    anonymous: Arc<AtomicBool>,
    valid: impl Fn() -> Result<bool, ()> + Send + 'static,
) -> Evidence {
    let evidence = Evidence {
        cues: Default::default(),
        anonymous: anonymous.clone(),
        stop: stop.clone(),
        cache: memory::folder().ok(),
    };
    let weak = Arc::downgrade(&evidence.cues);
    if check(&stop).is_err()
        || check(&anonymous).is_err()
        || READING
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
    {
        return evidence;
    }
    let permit = Permit;
    let _ = thread::Builder::new()
        .name("glide-participants".into())
        .spawn(move || {
            let _permit = permit;
            let live = || {
                !stop.load(Ordering::Acquire)
                    && !anonymous.load(Ordering::Acquire)
                    && weak.strong_count() > 0
            };
            let Ok(dir) = downloads::speaker_directory() else {
                return;
            };
            let Ok(_pack) = downloads::verified_speaker_pack(&dir, &stop) else {
                return;
            };
            // SAFETY: This dedicated thread owns and balances its MTA initialization.
            if unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_err() {
                return;
            }
            let mut misses = 0;
            while live() {
                let before = started.elapsed();
                let current = || {
                    live() && started.elapsed().saturating_sub(before) <= Duration::from_millis(450)
                };
                let Ok(sample) = verified_sample(
                    || if current() { valid() } else { Ok(false) },
                    || roster::read(hwnd, pid, renderer, current).ok(),
                ) else {
                    anonymous.store(true, Ordering::Release);
                    stop.store(true, Ordering::Release);
                    break;
                };
                let after = started.elapsed();
                if let Some(person) = sample
                    && live()
                    && after - before <= Duration::from_millis(500)
                {
                    if let Some(cues) = weak.upgrade()
                        && let Ok(mut cues) = cues.lock()
                        && live()
                    {
                        cues.observe(((before + after).as_millis() / 2) as u64, person);
                    }
                    misses = 0;
                } else {
                    misses += 1;
                }
                for _ in 0..if misses >= 4 { 60 } else { 13 } {
                    if !live() {
                        break;
                    }
                    thread::sleep(Duration::from_millis(50));
                }
            }
            // SAFETY: All UIA handles have been dropped on this MTA.
            unsafe { CoUninitialize() };
            if anonymous.load(Ordering::Acquire)
                && let Some(cues) = weak.upgrade()
                && let Ok(mut cues) = cues.lock()
            {
                *cues = Cues::default();
            }
        });
    evidence
}

pub(super) struct Row {
    pub number: u8,
    pub name: String,
    pub identity: Option<String>,
    pub alias: Option<String>,
}

pub struct Review {
    app: String,
    folder: PathBuf,
    cache: Option<PathBuf>,
    rows: Vec<Row>,
    anonymous: Arc<AtomicBool>,
    digest: [u8; 32],
}

fn original(folder: &Path) -> Result<String, ()> {
    let (mut input, size) = voices::lease(&folder.join("transcript.txt"), false)?;
    if size > 8 * 1024 * 1024 {
        return Err(());
    }
    let mut text = String::with_capacity(size as usize);
    input.read_to_string(&mut text).map_err(|_| ())?;
    Ok(text)
}

impl Evidence {
    pub(super) fn resolve(
        self,
        folder: &Path,
        app: &str,
        turns: &[Turn],
        used: &BTreeSet<u8>,
        cancel: &AtomicBool,
    ) -> Option<Review> {
        if used.is_empty()
            || !self.stop.load(Ordering::Acquire)
            || check(cancel).is_err()
            || check(&self.anonymous).is_err()
        {
            return None;
        }
        let matches = self.cues.lock().ok()?.matches(turns);
        let aliases = self
            .cache
            .as_deref()
            .filter(|_| matches.values().any(|m| m.identity.is_some()))
            .and_then(|dir| memory::access(dir, app, &[], &self.anonymous).ok());
        let mut rows = Vec::new();
        for &number in used {
            let person = matches.get(&number);
            let identity = person.and_then(|m| m.identity.clone());
            let name = person.map(|m| m.name.clone()).unwrap_or_default();
            let alias = aliases
                .as_ref()
                .and_then(|memory| memory.find(app, identity.as_deref()?, &name));
            rows.push(Row {
                number,
                name,
                identity,
                alias,
            });
        }
        check(cancel).ok()?;
        check(&self.anonymous).ok()?;
        let digest = Sha256::digest(original(folder).ok()?.as_bytes()).into();
        Some(Review {
            app: app.to_owned(),
            folder: folder.to_owned(),
            cache: self.cache,
            rows,
            anonymous: self.anonymous,
            digest,
        })
    }
}

fn named(
    text: &str,
    labels: &BTreeMap<u8, &str>,
    output: &mut impl Write,
    cancel: &AtomicBool,
) -> Result<(), ()> {
    static PREFIX: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?m)^\[0[0-7]:[0-5][0-9]:[0-5][0-9]\.[0-9]{3}\] Speaker ([1-4]) \([a-z]{2,3}\)  \S",
        )
        .unwrap()
    });
    let mut offset = 0;
    let mut seen = BTreeSet::new();
    for captures in PREFIX.captures_iter(text) {
        check(cancel)?;
        let id = captures.get(1).ok_or(())?;
        let number = id.as_str().as_bytes()[0] - b'0';
        if let Some(name) = labels.get(&number) {
            write!(output, "{} · {name}", &text[offset..id.end()]).map_err(|_| ())?;
            seen.insert(number);
            offset = id.end();
        }
    }
    if seen.is_empty() || seen.len() != labels.len() {
        return Err(());
    }
    output.write_all(&text.as_bytes()[offset..]).map_err(|_| ())
}

impl Review {
    pub(super) fn app(&self) -> &str {
        &self.app
    }

    pub(super) fn rows(&self) -> &[Row] {
        if self.anonymous.load(Ordering::Acquire) {
            &[]
        } else {
            &self.rows
        }
    }

    // Only a successful, explicitly requested named copy can add aliases.
    pub(super) fn confirm(&self, names: &[(u8, String, bool)]) -> Result<bool, String> {
        let invalid = "Use a different name for each speaker. Leave unknown names blank.";
        let failed = "Could not save a named copy. Check the original transcript and folder.";
        let mut labels = BTreeMap::new();
        let mut distinct = HashSet::new();
        let mut remember = Vec::new();
        for (number, name, save) in names {
            let name = name.trim();
            if name.is_empty() {
                continue;
            }
            let row = self
                .rows()
                .iter()
                .find(|r| r.number == *number)
                .ok_or(invalid)?;
            if !valid_name(name)
                || !distinct.insert(canonical(name))
                || labels.insert(*number, name).is_some()
            {
                return Err(invalid.into());
            }
            if *save {
                let account = row.identity.as_deref().ok_or(invalid)?;
                remember.push((account, row.name.as_str(), name));
            }
        }
        if labels.is_empty() {
            return Err(invalid.into());
        }
        let _pins = voices::pin_directory(&self.folder).map_err(|_| failed)?;
        let text = original(&self.folder).map_err(|_| failed)?;
        if Sha256::digest(text.as_bytes()).as_slice() != self.digest {
            return Err(failed.into());
        }
        publish(
            &self.folder,
            "transcript-named.txt",
            false,
            &self.anonymous,
            |out| named(&text, &labels, out, &self.anonymous),
        )
        .map_err(|_| failed)?;
        Ok(remember.is_empty()
            || self.cache.as_deref().is_some_and(|dir| {
                memory::access(dir, &self.app, &remember, &self.anonymous).is_ok()
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_call_skips_the_roster_and_only_fresh_samples_resume() {
        let mut checks = [
            Ok(false),
            Ok(true),
            Ok(false),
            Ok(true),
            Ok(true),
            Ok(true),
            Err(()),
        ]
        .into_iter();
        let mut verify = || checks.next().unwrap();
        let skipped = verified_sample::<u32>(&mut verify, || panic!("unverified read"));
        assert_eq!(skipped, Ok(None));
        assert_eq!(verified_sample(&mut verify, || Some(1)), Ok(None));
        assert_eq!(verified_sample(&mut verify, || Some(2)), Ok(Some(2)));
        assert_eq!(verified_sample(&mut verify, || Some(3)), Err(()));
    }

    fn person() -> Person {
        Person {
            name: "Zoë".into(),
            identity: Some("demo@example.org".into()),
        }
    }

    #[test]
    fn confirmed_alias_requires_fresh_evidence_on_the_next_call() {
        use std::fs;
        let parent = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .unwrap()
            .join(r".tmp\native-transcript-tests");
        fs::create_dir_all(&parent).unwrap();
        let dir = parent.join(format!(
            "{:032x}",
            windows::core::GUID::new().unwrap().to_u128()
        ));
        fs::create_dir(&dir).unwrap();
        let cache = dir.join("speaker-names.bin");
        let transcript = dir.join("transcript.txt");
        let named = dir.join("transcript-named.txt");
        let call = |app: &str, number: u8, remote: Option<Person>, anonymous: bool| {
            let mut cues = Cues::default();
            for at in [1000, 2000, 4000, 7000, 8000] {
                cues.observe(at, if at == 4000 { None } else { remote.clone() });
            }
            let turns = [(0, 3000), (6000, 9000)].map(|(start, end)| Turn { start, end, number });
            let evidence = Evidence {
                cues: Arc::new(Mutex::new(cues)),
                anonymous: Arc::new(AtomicBool::new(anonymous)),
                stop: Arc::new(AtomicBool::new(true)),
                cache: Some(dir.clone()),
            };
            evidence.resolve(
                &dir,
                app,
                &turns,
                &BTreeSet::from([number]),
                &AtomicBool::new(false),
            )
        };
        for (app, alias) in [("Teams", "Zoe Nord"), ("Slack", "Zoe Vest")] {
            fs::write(&transcript, "[00:00:01.000] Speaker 1 (no)  Hei!\n").unwrap();
            let first = call(app, 1, Some(person()), false).unwrap();
            assert!(first.rows()[0].alias.is_none());
            assert!(first.confirm(&[(1, alias.into(), true)]).unwrap());
            assert!(fs::read_to_string(&named).unwrap().contains(alias));
            fs::remove_file(&named).unwrap();
            let encrypted = fs::read(&cache).unwrap();
            assert!(
                !encrypted
                    .windows(alias.len())
                    .any(|w| w == alias.as_bytes())
            );

            // A different speaker number can match. A repeated number alone cannot.
            assert!(call(app, 1, None, false).unwrap().rows()[0].alias.is_none());
            fs::write(&transcript, "[00:00:07.000] Speaker 3 (en)  Hello!\n").unwrap();
            let second = call(app, 3, Some(person()), false).unwrap();
            assert_eq!(second.rows()[0].alias.as_deref(), Some(alias));
            assert!(!named.exists());

            second.anonymous.store(true, Ordering::Release);
            assert!(second.rows().is_empty());
            assert!(second.confirm(&[(3, alias.into(), true)]).is_err());
            assert!(call(app, 3, Some(person()), true).is_none());
            assert!(!named.exists());
            assert_eq!(fs::read(&cache).unwrap(), encrypted);
        }
        fs::remove_file(cache).unwrap();
        fs::remove_file(transcript).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn require_two_independent_runs_and_veto_conflicting_speakers() {
        let turns = [
            Turn {
                start: 0,
                end: 3000,
                number: 1,
            },
            Turn {
                start: 6000,
                end: 9000,
                number: 1,
            },
        ];
        let mut samples = Cues::default();
        for at in [1000, 2000, 7000, 8000] {
            samples.observe(at, Some(person()));
        }
        assert!(samples.matches(&turns).is_empty());
        let mut samples = Cues::default();
        for at in [1000, 2000, 4000, 7000, 8000] {
            samples.observe(at, (at != 4000).then(person));
        }
        assert_eq!(samples.matches(&turns).get(&1), Some(&person()));
        let overlap = [
            turns[0],
            turns[1],
            Turn {
                start: 6200,
                end: 8700,
                number: 2,
            },
        ];
        assert!(samples.matches(&overlap).is_empty());
        samples.observe(11000, Some(person()));
        assert!(
            samples
                .matches(&[
                    turns[0],
                    turns[1],
                    Turn {
                        start: 10000,
                        end: 12000,
                        number: 2
                    }
                ])
                .is_empty()
        );
    }
    #[test]
    fn anonymous_latch_discards_even_previously_resolved_names() {
        let disabled = Arc::new(AtomicBool::new(false));
        let review = Review {
            app: "Teams".into(),
            folder: PathBuf::new(),
            cache: None,
            rows: vec![Row {
                number: 1,
                name: "Alex".into(),
                identity: Some("test@example.org".into()),
                alias: None,
            }],
            anonymous: disabled.clone(),
            digest: [0; 32],
        };
        assert_eq!(review.rows().len(), 1);
        disabled.store(true, Ordering::Release);
        assert!(review.rows().is_empty());
        assert!(review.confirm(&[(1, "Alex".into(), true)]).is_err());
        let evidence = Evidence {
            cues: Default::default(),
            anonymous: disabled,
            stop: Arc::new(AtomicBool::new(true)),
            cache: None,
        };
        assert!(
            evidence
                .resolve(
                    Path::new(""),
                    "Teams",
                    &[],
                    &BTreeSet::from([1]),
                    &AtomicBool::new(false)
                )
                .is_none()
        );
    }

    #[test]
    fn name_only_the_generated_label_and_respect_cancellation() {
        let text = "[00:00:00.123] Speaker 1 (no)  Speaker 1\n[00:00:04.456] Mic (en)  Speaker 1\n";
        let labels = BTreeMap::from([(1, "Zoë")]);
        let mut out = Vec::new();
        named(text, &labels, &mut out, &AtomicBool::new(false)).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            text.replacen("Speaker 1", "Speaker 1 · Zoë", 1)
        );
        assert!(named(text, &labels, &mut Vec::new(), &AtomicBool::new(true)).is_err());
    }
}
