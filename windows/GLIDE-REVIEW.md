# Glide for Windows · RC 8 release review

**Scope** covers the Windows 11 x64 Rust application, isolated execution helper, local Veya worker, voice and meeting packs, optional providers and per-user installer.

**RC 8 is a prerelease for testing.** Record the source revisions, archive digest and hardware for each validation run. An earlier archive with the same version may contain different code. The criteria below are acceptance checks. Live workflows, speech quality, speaker attribution and performance still require evidence on the candidate being distributed. A comparison against [OpenAI’s Skydive demonstration](https://openai.com/index/meet-skydive/) requires a controlled head-to-head exercise on the same tasks and hardware.

## What to verify

| Area | Exercise | Evidence required |
|---|---|---|
| Package | Verify the bilingual archive, matching helpers, installer and real local model. Try a fresh installation and an upgrade from a separate test profile. | Record the package hash, build version, CPU and verification result. A missing or mismatched helper must stop execution. |
| Installer | Test coexistence with the previous edition, native upgrade and removal in a disposable Windows profile. Try a newer installed version, a modified model ZIP and a missing companion notice. | Each edition keeps its own folder and shortcuts. An accidental downgrade or invalid pack stops before replacing files. |
| Command bar | Use the keyboard and tray. Move across monitors with different scaling, visit the taskbar briefly, cancel a request and change shortcuts. | No lost focus, duplicate tray icons, hidden stop controls or stale registrations. Cancel preserves the saved profile. |
| Local decisions | Try Calculator, a website, an unavailable app, ambiguous names and a mail/calendar sequence in English and Norwegian. Repeat with warm caches and a changed foreground window. | Correct local route or a useful refusal. No provider traffic for recognized local actions. Recheck live evidence after every switch. |
| Navigation | Follow a tab, scroll or zoom shortcut with a dependent action. Try a delayed page change, stale tab, unchanged scroll position and missing accessibility data. Let a review expire. | The correct change must be stable before continuing. Repeat observations only. An expired preview cannot authorize a click. |
| Calendar and webmail | Check tomorrow around a date boundary. Use a synthetic mailbox, another active account, a redirect, a nonempty editor and a changed recipient. Simulate submission. | Check the selected date before reporting appointments. Keep recipient and message out of URLs. Verify sender, destination and text again before using a single-use send receipt. |
| Message safety | Use disposable test conversations in Teams, Mattermost and detached Battle.net chats. Include duplicate first names, delayed controls, existing drafts, focus changes and ambiguous speech. | Exact recipient and literal text. An ordinary write remains a draft. Use simulated sends during speech evaluation. A real send requires separate explicit authorization. |
| Teams identity | Request a first-name send from another chat, even when the sidebar shows only one match. Change the active account as the editor loads. | No first-name switch for a send. A changed account, recipient or editor blocks the write. |
| Provider and screen scope | Try a text follow-up, a verified game window, a different reviewable app and a protected window. Change the provider or active window while awaiting a response. | Only the intended scope is shared. No stale answer, whole-monitor image, unintended retry or execution from an answer. |
| Privacy | Toggle anonymous mode during a pending history update. Disable window recognition. Clear history and speaker names separately. | Personal memory pauses and previous opt-ins survive. A pending write cannot restore cleared records. No voiceprints or background collection of people and domains. |
| Spelling and mailbox import | Use the [synthetic example](README.md#names-and-inboxes). Try duplicate keys, unfamiliar fields, conflicting aliases, expired settings and a switch to anonymous mode before Save. | Review shows only new entries. Rejected or cancelled edits preserve existing settings. Spelling hints remain local, encrypted and separate from identity checks. |
| Speech | Compare hold and toggle, transcript review, local English and Norwegian replies, cancellation and a missing voice pack. | Commands stay ordered. Glide does not transcribe itself. Missing synthesis leaves readable text. |
| Meetings | Start with synthetic audio. Test failed speaker analysis separately from silence. For live acceptance, use consenting speakers in two Teams calls and two Slack huddles. Include overlap, an unavailable roster and a changed account. | Capture stays with the selected call and microphone. Preserve usable transcripts if speaker analysis fails. Remember only individually confirmed names with fresh evidence on reuse. Keep meeting data out of provider requests. |

Use the [build and verification guide](README.md#build-and-verify) to produce the candidate. Keep tests isolated from personal mailboxes, provider accounts and live contacts. Use synthetic content and redact names, messages, addresses, tokens and screenshots from shared reports.

## Known limits

- Recognition and verification depend on Windows accessibility metadata and timing in the foreground application. A visible calendar count can cover only part of the day. A browser accepting a URL and a button accepting a press are both weaker evidence than a verified end result.
- Eligible model proposals are limited to navigation the local compiler can validate. Suggestions need review and cannot supply arbitrary commands, coordinates or private message text.
- A direct chat must expose enough evidence to verify the person and editor. Parsing a service name alone does not establish support for safe delivery. A failed send check must leave the result uncertain and prevent automatic replay.
- Webmail layouts vary by provider, account, locale and browser. The helper requires a recognizable empty compose form, the exact sender and a unique supported send control. Invoking it does not establish delivery.
- Whisper can use Vulkan for voice commands. CPU fallback requires AVX2, FMA and F16C. Automatic language detection adds work and may misclassify short utterances. Vosk offers a smaller English-only option. A fixed Whisper language is worth testing when names are frequently misheard.
- Meeting names depend on visible participant indicators and confirmed app identities. A remembered alias cannot identify a person by voice. Real cross-call accuracy still requires consented testing.

## Performance and accuracy

Record end-to-end elapsed time from Enter or voice release to the first visible result, first audible answer and verified completion. In toggle mode record the end of the utterance and segmentation delay separately. Report median and p95 for cold and warm runs, with the sample count, hardware, active model, app version and failure count. Separate local decision time, Windows automation, recognition, provider startup, generation and audio playback.

For speech evaluation, collect 200 consented English and Norwegian utterances across dialects, room noise, short commands, names and mixed-language labels. Use separate development and evaluation speakers. Score exact names, negation, intent, word error rate and time to result. Include a blind listening comparison with native speakers. For real workflows, count verified completions, incorrect destinations, interventions and ambiguous outcomes.

### Repeatable local checks

The [Rust workflow](../.github/workflows/glide-rust.yml) runs the default Cargo suites. The real-model routing check is opt-in. Use the verified candidate’s `runtime` directory as `GLIDE_TEST_VEYA_DIR` and its trusted worker SHA-256 as `GLIDE_TEST_VEYA_HASH`. Install both checkpoints or point `CLICKY_VEYA_MODEL` and `CLICKY_VEYA_MULTILINGUAL` at their extracted directories. From the Glide repository root, run only the synthetic desktop fixture.

```powershell
cargo test --offline --locked --release --manifest-path windows/Native/Cargo.toml catalog::tests::real_bilingual_desktop_routes -- --ignored --nocapture
```

Report worker startup, checkpoint selection, uncached decisions, repeat hits, abstentions and wrong suggestions separately. This fixture supplies fictional app metadata and dispatches no desktop actions. The speaker-memory test `confirmed_alias_requires_fresh_evidence_on_the_next_call` uses synthetic identities. It cannot establish that Teams or Slack exposes reliable active-speaker cues on the tester’s machine.

## Wider release decision

Block wider distribution on a wrong recipient, an unintended send, an unreviewed consequential action, an out-of-scope capture or a repeated uncertain write. Check publisher signing, installer updates and redistribution notices before public distribution. Record any untested live scenario explicitly. A fast local ranking or a successful package check alone cannot establish real-world reliability.
