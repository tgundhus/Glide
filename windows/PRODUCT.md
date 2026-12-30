# Glide for Windows

## Product direction

Glide is a Rust companion for Windows 11 x64. People use it while working in another app. They should be able to type or speak a request, see which window Glide will use and return to their task without losing their place.

The first useful action should work on a clean installation. **Open Calculator** should need neither a model download nor an account. Local commands in English and Norwegian should stay responsive while the app index, voice models and Veya warm up.

## Interaction

- Keep the cartoon pointer, one-line command bar and compact dark settings window. Use consistent menus, a restrained blue accent, visible keyboard focus and readable text at Windows display scaling and in high contrast.
- Keep the companion near the lower-right edge of the pointer. Smooth its movement and avoid abrupt flips during brief visits to screen edges. Never cover a target, intercept a click or take focus to display a result.
- Let people open Glide from a shortcut or the notification area, move the bar and stop a request with Esc. A long-running recording needs its own visible stop control.
- Put frequently used settings in the quick window. Group the rest under **Provider**, **Shortcuts**, **Voice**, **Apps**, **Privacy** and **Downloads**. Keep explanations in short tooltips. Avoid onboarding cards, sample command chips and persistent help copy.
- Show the action, destination and any uncertainty in plain language. Keep answers separate from the editable input. Show only the specific choice needed to continue, such as choosing between two people with the same name.

## Decisions and execution

Use exact local commands first. Veya is a general decision engine. Glide supplies the relevant app names, available actions and live evidence, then verifies any suggested choice. Keep action policy and Windows automation in Glide. Cached observations can shorten a search, but each action needs current evidence.

**Open my email and check my calendar for today** is one task with two destinations. Resolve the approved mailbox, open the appropriate view and verify the calendar before reporting what is visible. Where only part of a day is visible, say so.

**Skriv til Johan på Teams: «Hei, hvordan går det?»** asks for a draft. Preserve the literal message. Verify the recipient and the empty editor, keep existing drafts intact and send only on explicit send intent. If a write or send cannot be verified, stop and explain what to check. Never repeat it automatically.

Routine, unambiguous local actions should run directly. A consequential control or provider-generated navigation proposal needs review. Show the locally compiled steps before execution. Treat screen text and provider output as untrusted. The Rust execution helper rechecks targets and effects. An answer to a question cannot authorize an action.

## Speech and meetings

Offer hold-to-talk and toggle recording. Toggle mode should keep one microphone session open, segment commands at pauses, preserve their order and ignore Glide’s own speech. Make transcript review available when accuracy matters. Support automatic speech language detection and explicit English or Norwegian selection. Choose a matching local reply voice and leave a readable answer when synthesis is unavailable.

Meeting Assistant is optional. Bind recording to a single verified desktop call and record the microphone and call process separately. Ask for consent before capture. Keep transcription and speaker labels local. Use fresh participant indicators for names and remember only confirmed identities. Uncertain speakers keep numbered labels. Never create voiceprints.

## Trust and control

Make the selected provider, sign-in state, model choice and sharing scope easy to inspect. Detect supported clients automatically. Keep advanced paths and validated arguments available. Show what is installed and let users install, repair or stop a download inside Glide.

Separate automatic questions, recent chat, window sharing and execution review. A visual question can use a fresh frame of the intended window. Never share an entire monitor. A user who disables a feature should retain the underlying preference when another setting temporarily pauses it.

Explain local history before opt-in. App switches can be remembered while Glide is hidden. People and site history comes from interactions with Glide. Anonymous mode pauses personal memory while preserving existing files. Provide independent controls for clearing history and meeting identities. Recording and provider sharing have their own choices.

## Release standard

Measure cold and warm time to a visible answer, first audio and verified completion. Include errors, cancellations, wrong-target attempts and unnecessary reviews. Compare English and Norwegian performance on the same tasks. The [release review](GLIDE-REVIEW.md) defines what still needs direct evidence.
