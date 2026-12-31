use super::*;
use std::time::Instant;

#[test]
fn each_utterance_carries_only_its_own_hint_and_exact_samples() {
    let pcm = [i16::MIN, 0, -421, 88, i16::MAX];
    for words in ["Åse Lindvik, Teams", ""] {
        let frame = encode(&pcm, &Hints::from_words(words).unwrap()).unwrap();
        let (fresh, decoded) = decode(&frame).unwrap();
        assert_eq!(fresh.words(), words);
        assert_eq!(decoded, pcm);
    }
    assert!(Hints::from_words(&"å".repeat(101)).is_none());
    assert!(encode(&[], &Hints::default()).is_none());
    for bad in [
        &[][..],
        &[1, 0, 1, 2],
        &[1, 255, 1, 2],
        &[5, 1],
        &[0, 10],
        &[0],
    ] {
        assert!(decode(bad).is_none());
    }
    assert!(decode(&vec![0; 1 + 2 * (LIMIT + 1)]).is_none());
}

#[test]
fn bad_pipe_data_never_becomes_a_command_and_silence_is_final() {
    for bad in [&[][..], &[42, 1, 2], &[0, 255], &[1, 10], &[255, 0]] {
        assert!(transcript(bad, &Hints::default()).is_err());
        assert!(receive(&mut &bad[..], 8).is_err() || bad.is_empty());
    }
    let hints = Hints::from_words("Åse Lindvik").unwrap();
    assert!(transcript("\u{1}Åse Lindvik".as_bytes(), &hints).is_err());
    assert!(transcript(&[255], &hints).unwrap().is_none());
    assert_eq!(
        transcript("\u{1}Hva er klokka?".as_bytes(), &hints)
            .unwrap()
            .unwrap(),
        Transcript {
            text: "Hva er klokka?".into(),
            language: Some(Language::Norwegian)
        }
    );
}

#[test]
fn framed_reader_rejects_oversized_payload_before_allocation() {
    let mut data = Vec::new();
    send(&mut data, &[0, 1, 2]).unwrap();
    assert!(receive(&mut data.as_slice(), 2).is_err());
    assert_eq!(
        receive(&mut data.as_slice(), 3).unwrap(),
        Some(vec![0, 1, 2])
    );
    assert!(receive(&mut &[][..], 4).unwrap().is_none());
    assert!(receive(&mut &[255, 255, 255, 255][..], 201 + LIMIT * 2).is_err());
}

#[test]
fn cancelled_startup_does_not_disable_vulkan_or_retry_on_cpu() {
    for already_aborted in [true, false] {
        let cancel = AtomicBool::new(already_aborted);
        let unavailable = AtomicBool::new(false);
        let result = start_or_fallback(
            &cancel,
            &unavailable,
            |token| {
                assert!(!already_aborted, "cancelled startup reached the worker");
                token.store(true, Ordering::Release);
                Err::<(), _>(())
            },
            || panic!("cancelled startup reached CPU fallback"),
        );
        assert_eq!(result, Err(STOPPED));
        assert!(!unavailable.load(Ordering::Acquire));
    }
}

#[test]
fn device_failure_still_falls_back_and_disables_further_attempts() {
    let unavailable = AtomicBool::new(false);
    let result = start_or_fallback(
        &AtomicBool::new(false),
        &unavailable,
        |_| Err(()),
        || Ok("cpu"),
    );
    assert_eq!(result, Ok("cpu"));
    assert!(unavailable.load(Ordering::Acquire));
}

#[test]
fn next_press_rewarms_a_reset_worker_for_the_same_pack() {
    use super::super::{DecodeGuard, warm};
    let pack = Pack {
        model: "fixture".into(),
        library: "fixture".into(),
        mode: "auto".into(),
    };
    let mut cache = Some((pack.clone(), Ok(Decoder::Reset)));
    let previous = DecodeGuard::default();
    let aborted = previous.0.clone();
    drop(previous);
    warm(&mut cache, pack.clone(), &aborted, |_, _| {
        panic!("stale job")
    });
    assert!(matches!(&cache, Some((_, Ok(Decoder::Reset)))));

    let next = AtomicBool::new(false);
    warm(&mut cache, pack.clone(), &next, |_, token| {
        token.store(true, Ordering::Release);
        Err(STOPPED)
    });
    assert!(cache.is_none(), "cancelled startup must not be cached");
    warm(&mut cache, pack, &AtomicBool::new(false), |_, _| {
        Err(FAILED)
    });
    assert!(matches!(cache, Some((_, Err(FAILED)))));
}

// Explicit fixture only. A CPU-only build and a normal developer desktop
// must not launch the companion or rely on a Vulkan device to run tests.
#[test]
fn verified_vulkan_bundle_over_private_pipes() {
    let Some(folder) = std::env::var_os("GLIDE_TEST_VULKAN_BUNDLE") else {
        return;
    };
    let exe = Path::new(&folder).join("Glide.exe");
    let abort = AtomicBool::new(false);
    let start = Instant::now();
    let gpu = initialize(Worker::test_start(&exe).unwrap(), "turbo-auto", &abort)
        .expect("verified Vulkan startup");
    eprintln!("Vulkan device confirmed in {:?}", start.elapsed());
    let bytes = std::fs::read(std::env::var_os("GLIDE_TEST_SPEECH_PCM").unwrap()).unwrap();
    let pcm: Vec<_> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .map(i16::from_le_bytes)
        .collect();
    let dir = Path::new(&folder).join("runtime");
    let models = crate::veya::local_app_data().unwrap().join("Clicky/models");
    let pack = whisper_pack(&dir, &models, Some("turbo-auto")).unwrap();
    let mut decoder = Decoder::Accelerated(gpu);
    assert_eq!(status(&pack), "Whisper · GPU worker running");
    let verify = |decoder: &mut Decoder| {
        let line = decoder
            .recognize(&pack, &pcm, &abort, &Hints::default())
            .unwrap();
        assert_eq!(line.language, Some(Language::English));
        assert_eq!(
            line.text.trim_end_matches('.').to_lowercase(),
            "open my calendar for today"
        );
    };
    for _ in 0..2 {
        let start = Instant::now();
        verify(&mut decoder);
        assert!(matches!(decoder, Decoder::Accelerated(_)));
        eprintln!("Verified speech via Vulkan in {:?}", start.elapsed());
    }
    let Decoder::Accelerated(gpu) = &mut decoder else {
        unreachable!()
    };
    let frame = encode(&pcm, &Hints::default()).unwrap();
    abort.store(true, Ordering::Release);
    assert!(gpu.exchange(frame.clone(), &abort, STARTUP).is_err());
    abort.store(false, Ordering::Release);
    assert!(gpu.exchange(frame, &abort, STARTUP).is_err());

    // A dead pipe on the next utterance must decode the original PCM
    // locally. No second microphone session or action is involved.
    verify(&mut decoder);
    assert!(matches!(decoder, Decoder::Local(_)));
    assert_eq!(status(&pack), "Whisper · CPU fallback");
    eprintln!("Verified CPU recovery after losing the worker");
}
