# Glide for Windows · beta 45 release review

**Scope** covers the Windows 11 x64 Rust application, isolated execution helper, local Veya worker, voice and meeting packs, optional providers and per-user installer.

**Release status** remains a private beta. The criteria below describe what to demonstrate on the final package. They do not claim that live applications, speech quality, speaker attribution or performance have passed. A comparison against [OpenAI’s Skydive demonstration](https://openai.com/index/meet-skydive/) requires a controlled head-to-head exercise on the same tasks and hardware.

## What to verify

| Area | Exercise | Evidence required |
|---|---|---|
| Package | Verify the bilingual archive, matching helpers, installer and real local model. Try a fresh installation and an upgrade from a separate test profile. | Record the package hash, build version, CPU and verification result. A missing or mismatched helper must stop execution. |
| Command bar | Use the keyboard and tray. Move across monitors with different scaling, visit the taskbar briefly, cancel a request and change shortcuts. | No lost focus, duplicate tray icons, hidden stop controls or stale registrations. Cancel preserves the saved profile. |
| Local decisions | Try Calculator, a website, an unavailable app, ambiguous names and a mail/calendar sequence in English and Norwegian. Repeat with warm caches and a changed foreground window. | Correct local route or a useful refusal. No provider traffic for recognized local actions. Recheck live evidence after every switch. |
| Message safety | Use disposable test conversations in Teams, Mattermost and detached Battle.net chats. Include duplicate first names, delayed controls, existing drafts, focus changes and ambiguous speech. | Exact recipient and literal text. An ordinary write remains a draft. Use simulated sends during speech evaluation. A real send requires separate explicit authorization. |
| Provider and screen scope | Try a text follow-up, a verified game window, a different reviewable app and a protected window. Change the provider or active window while awaiting a response. | Only the intended scope is shared. No stale answer, whole-monitor image, unintended retry or execution from an answer. |
| Privacy | Toggle anonymous mode during a pending history update. Disable window recognition. Clear history and speaker names separately. | Personal memory pauses and previous opt-ins survive. A pending write cannot restore cleared records. No voiceprints or background collection of people and domains. |
| Speech | Compare hold and toggle, transcript review, local English and Norwegian replies, cancellation and a missing voice pack. | Commands stay ordered. Glide does not transcribe itself. Missing synthesis leaves readable text. |
| Meetings | Start with synthetic audio. For live acceptance, use consenting speakers in two Teams calls and two Slack huddles. Include overlapping speakers and an unavailable roster. | Only the bound call and microphone are recorded. Names require fresh evidence. Uncertain speakers stay numbered. No audio, transcript or identity is sent to a provider. |

Use the [build and verification guide](README.md#build-and-verify) to produce the candidate. Keep tests isolated from personal mailboxes, provider accounts and live contacts. Use synthetic content and redact names, messages, addresses, tokens and screenshots from shared reports.

## Known limits

- Recognition and verification depend on Windows accessibility metadata and timing in the foreground application. A visible calendar count can cover only part of the day. A browser accepting a URL and a button accepting a press are both weaker evidence than a verified end result.
- Eligible model proposals are limited to navigation the local compiler can validate. Suggestions need review and cannot supply arbitrary commands, coordinates or private message text.
- A direct chat must expose enough evidence to verify the person and editor. Parsing a service name alone does not establish support for safe delivery. A failed send check must leave the result uncertain and prevent automatic replay.
- Whisper runs on the local CPU and requires AVX2, FMA and F16C. Automatic language detection adds work and may misclassify short utterances. Vosk offers a smaller English-only option. A fixed Whisper language is worth testing when names are frequently misheard.
- Meeting names depend on visible participant indicators and confirmed app identities. A remembered alias cannot identify a person by voice. Real cross-call accuracy still requires consented testing.

## Performance and accuracy

Record end-to-end elapsed time from Enter or voice release to the first visible result, first audible answer and verified completion. In toggle mode record the end of the utterance and segmentation delay separately. Report median and p95 for cold and warm runs, with the sample count, hardware, active model, app version and failure count. Separate local decision time, Windows automation, recognition, provider startup, generation and audio playback.

For speech evaluation, collect 200 consented English and Norwegian utterances across dialects, room noise, short commands, names and mixed-language labels. Use separate development and evaluation speakers. Score exact names, negation, intent, word error rate and time to result. Include a blind listening comparison with native speakers. For real workflows, count verified completions, incorrect destinations, interventions and ambiguous outcomes.

### Earlier measurements for comparison

The following figures came from the **17 December 2026 beta 9 review** on one PC. They help select regression cases. They are not beta 45 results or release thresholds.

| Earlier measurement | Interpretation |
|---|---|
| Codex 267 ms and Claude 275 ms median follow-up readiness | Seven follow-ups per setup with no submitted questions. Excludes model generation and network latency. |
| 62 ms Norwegian and 60 ms English for a warm synthesized greeting | Excludes device buffering. A fresh speech worker had additional startup cost. |
| 94 ms first Veya ranking and 0.011 ms mean over 100 cache hits | Simulated controls. A cached ranking does not verify the current target. |
| 0.054 ms median and 0.074 ms p95 helper round trip | Pipe ping only. Excludes the target app and Windows automation. |
| 17/18 languages, 12/18 exact transcripts without spelling hints and 13/18 with hints | Synthetic bilingual clips. “Hei, hvordan går det?” was misidentified. Include this phrase and real names in the next evaluation. |

## Wider release decision

Block wider distribution on a wrong recipient, an unintended send, an unreviewed consequential action, an out-of-scope capture or a repeated uncertain write. Check publisher signing, installer updates and redistribution notices before public distribution. Record any untested live scenario explicitly. A fast local ranking or a successful package check alone cannot establish real-world reliability.
