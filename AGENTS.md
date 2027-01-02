# Clicky - Agent Instructions

<!-- This is the single source of truth for all AI coding agents. CLAUDE.md is a symlink to this file. -->
<!-- AGENTS.md spec: https://github.com/agentsmd/agents.md — supported by Claude Code, Cursor, Copilot, Gemini CLI, and others. -->

## Overview

This fork also contains **Glide**, a separate Windows app in `windows/`. See [the Windows guide](windows/README.md) for setup and runtime behavior. The macOS instructions below still apply to the original app.

macOS menu bar companion app. Lives entirely in the macOS status bar (no dock icon, no main window). Clicking the menu bar icon opens a custom floating panel with companion voice controls. Uses push-to-talk (ctrl+option) to capture voice input, transcribes it via AssemblyAI streaming, and sends the transcript + a screenshot of the user's screen to Claude. Claude responds with text (streamed via SSE) and voice (ElevenLabs TTS). A blue cursor overlay can fly to and point at UI elements Claude references on any connected monitor.

All API keys live on a Cloudflare Worker proxy — nothing sensitive ships in the app.

## Architecture

### Windows

The Windows production app is Rust. `windows/Native/src/main.rs` starts `session.rs`, which coordinates a Win32 command bar, pointer, tray, global shortcuts, both settings windows and the task workers. Keep UI handles on their owning thread. Suspend bar hotkeys while editing settings and resume with the saved profile. Keep the compact dark controls, visible focus, per-monitor DPI and system contrast behavior described in [the product guide](windows/PRODUCT.md).

Use the Rust packager in `windows/Pack` with an absolute path to a verified native dependency cache. Build the app, executor and Veya worker from the current sources. Keep `Glide.exe` beside `runtime/`, which carries hash-checked Rust helpers, unmanaged x64 libraries, notices and optional model archives. Build and pin the executor and decision worker before compiling the shell. Reject missing pins, changed helpers and unverified dependencies. Never publish a tester’s working folder or include personal profiles, recordings or keys.

Veya is a generic local decision worker. Glide supplies ordered role names and descriptions from `Native/src/catalog/roles.rs`. Keep exact English and Norwegian commands responsive while the catalog and decision model warm up. Normalize conversational phrasing before broad app lookup, preserving literal messages and dictation. Rank only choices supplied by Glide. Installation checks, live evidence, confirmation policy and execution belong to Glide.

Quick and advanced settings stage changes against a private profile copy. Save only validated fields, preserve unrelated values and reject stale writes. Keep gateway tokens protected for the current Windows account and exact endpoint. Use a masked control, never preload the clear token and never pass it to local-model or CLI providers. Pin downloads, support cancellation and retain working packs until the replacement verifies.

Anonymous mode pauses personal history, speaker identities, saved mailboxes and chat context while preserving existing files and preferences. Invalidate pending writes when the mode changes. Require window recognition and separate opt-ins for app history and for names and domains. App changes may be observed while the bar is hidden. Record names and domains only during interactions. Keep these records local, encrypted and limited to 30 days. Stop roster matching for the rest of a recording when anonymity is enabled. Provider sharing and recording are separate choices.

Keep meeting recording local and opt-in. Bind one verified native call and recheck before capture. Use process-tree loopback and a separate microphone, never whole-system audio. Preserve the visible stop control while the main bar is hidden. Never send recordings, transcripts or speaker labels to a provider. Test with synthetic speech and process-local silence unless the user explicitly requests a live recording.

Speaker naming requires an installed local pack and an explicit choice to record with names. Only observe the bound call's visible participant rows during recording. Keep cues in memory and correlate repeated exclusive speaking signals with fresh audio segments. Use the encrypted speaker cache only for individually confirmed aliases, and require a fresh match on the app, roster name and explicit account address. Never build voiceprints or reuse speaker numbers between calls.

Keep hold-to-talk and active toggle sessions distinct. A toggle session keeps one recorder open while it segments speech at pauses. Process commands in order against fresh foreground evidence. Suppress recording of Glide’s own speech and never act on speech during a review. Respect transcript review, stop and cancellation. Speech synthesis runs in the isolated Rust `--reply-engine` process using the verified local voice pack and runtime.

All desktop actions go through the separate hash-checked Rust executor over bounded private pipes. Verify process, window, scope and permissions again in the helper. Keep deadlines and reject elevated execution. Prefer generic live control lookup over app-specific commands. Require review for consequential presses and suggested controls. Compile built-in workflows before acting. Bind each destination and verify each effect. Repeat only observations. Never replay an uncertain write, click or send.

Resolve mail and calendar requests before literal app lookup. Verify Outlook views locally, report only visible evidence, and keep addresses, account names and appointments out of diagnostics and planning prompts. Use approved mailboxes only after matching provider and address. An Outlook discovery result is a suggestion until the user adds it. Keep text insertion scoped to one empty, non-password editor with readback. Never submit or save as a side effect of dictation.

Keep all recipient resolution, drafts and sends local. Verify the application, workspace, live recipient, empty editor and literal text. Preserve existing drafts. An ordinary writing request leaves a draft. Require explicit send intent and an exact verified recipient. Consume the matching draft receipt at most once. Keep test sends simulated unless the user expressly requests delivery. A pressed button alone is insufficient evidence of delivery.

A suggested control or model proposal is inert until reviewed. Limit provider inputs to the filtered, eligible task and required app or control metadata. Exclude screenshots, field values, account lists, recordings and background context from action plans. Validate each returned choice or locally compile the proposed navigation before showing it for review. Never execute raw provider text, arbitrary keys or coordinates. Recheck the target before each action and stop on an unverified change.

Prefer local answers. Automatic fallback is limited to newly submitted eligible questions. Respect `AutoAsk`, `RecentChat`, `ShareWindow`, `Context` and the reviewed scope. Verify the foreground and profile before sharing and before showing a reply. Limit automatic visual sharing to verified game windows. Other eligible windows require explicit review and a fresh identity check. Capture at most one fresh window, never a monitor or idle desktop. Codex uses a locked, delete-on-close JPEG. Claude and HTTP transport the image inline. Never silently retry a failed image as text.

Keep answers read-only. Retain at most ten exchanges and 4,000 UTF-16 code units of text in memory for five minutes, bound to the same window and profile. Never retain screenshots for follow-ups. Verify CLI client identity and sign-in before sending. Keep vendor secrets for hosted Windows gateways on the Worker in `windows/Gateway/wrangler.toml`. The macOS proxy instructions below cover a separate deployment.

### macOS

- **App Type**: Menu bar-only (`LSUIElement=true`), no dock icon or main window
- **Framework**: SwiftUI (macOS native) with AppKit bridging for menu bar panel and cursor overlay
- **Pattern**: MVVM with `@StateObject` / `@Published` state management
- **AI Chat**: Claude (Sonnet 4.6 default, Opus 4.6 optional) via Cloudflare Worker proxy with SSE streaming
- **Speech-to-Text**: AssemblyAI real-time streaming (`u3-rt-pro` model) via websocket, with OpenAI and Apple Speech as fallbacks
- **Text-to-Speech**: ElevenLabs (`eleven_flash_v2_5` model) via Cloudflare Worker proxy
- **Screen Capture**: ScreenCaptureKit (macOS 14.2+), multi-monitor support
- **Voice Input**: Push-to-talk via `AVAudioEngine` + pluggable transcription-provider layer. System-wide keyboard shortcut via listen-only CGEvent tap.
- **Local Commands**: `CompanionManager.handleFinalTranscript` sorts each transcript before Claude sees it. `SpokenInput` splits several commands said in one breath; `LocalDesktopCommands` opens or switches to an app, opens a site, mail or the calendar, and minimizes a window, with no network call. A sentence that is not clearly one of these, or names something not found on the Mac, goes to Claude with a screenshot as before. A failed local step skips the steps said after it.
- **Element Pointing**: Claude embeds `[POINT:x,y:label:screenN]` tags in responses. The overlay parses these, maps coordinates to the correct monitor, and animates the blue cursor along a bezier arc to the target.
- **Concurrency**: `@MainActor` isolation, async/await throughout
- **Analytics**: PostHog via `ClickyAnalytics.swift`

### API Proxy (Cloudflare Worker)

The app never calls external APIs directly. All requests go through a Cloudflare Worker (`worker/src/index.ts`) that holds the real API keys as secrets.

| Route | Upstream | Purpose |
|-------|----------|---------|
| `POST /chat` | `api.anthropic.com/v1/messages` | Claude vision + streaming chat |
| `POST /tts` | `api.elevenlabs.io/v1/text-to-speech/{voiceId}` | ElevenLabs TTS audio |
| `POST /transcribe-token` | `streaming.assemblyai.com/v3/token` | Fetches a short-lived (480s) AssemblyAI websocket token |

Worker secrets: `ANTHROPIC_API_KEY`, `ASSEMBLYAI_API_KEY`, `ELEVENLABS_API_KEY`
Worker vars: `ELEVENLABS_VOICE_ID`

### Key Architecture Decisions

**Menu Bar Panel Pattern**: The companion panel uses `NSStatusItem` for the menu bar icon and a custom borderless `NSPanel` for the floating control panel. This gives full control over appearance (dark, rounded corners, custom shadow) and avoids the standard macOS menu/popover chrome. The panel is non-activating so it doesn't steal focus. A global event monitor auto-dismisses it on outside clicks.

**Cursor Overlay**: A full-screen transparent `NSPanel` hosts the blue cursor companion. It's non-activating, joins all Spaces, and never steals focus. The cursor position, response text, waveform, and pointing animations all render in this overlay via SwiftUI through `NSHostingView`.

**Global Push-To-Talk Shortcut**: Background push-to-talk uses a listen-only `CGEvent` tap instead of an AppKit global monitor so modifier-based shortcuts like `ctrl + option` are detected more reliably while the app is running in the background.

**Shared URLSession for AssemblyAI**: A single long-lived `URLSession` is shared across all AssemblyAI streaming sessions (owned by the provider, not the session). Creating and invalidating a URLSession per session corrupts the OS connection pool and causes "Socket is not connected" errors after a few rapid reconnections.

**Transient Cursor Mode**: When "Show Clicky" is off, pressing the hotkey fades in the cursor overlay for the duration of the interaction (recording → response → TTS → optional pointing), then fades it out automatically after 1 second of inactivity.

## Key Files

Windows source paths below are relative to `windows/` except for the Worker.

| File | Lines | Purpose |
|------|-------|---------|
| `Native/src/main.rs`, `session.rs`, `session/status.rs`, `ui.rs`, `pointer.rs` | ~90, ~2,200, ~70, ~1,140, ~570 | Rust entry point, task sessions, local status, command bar and companion |
| `Native/src/pointer/mascot.rs`, `ui/appearance.rs`, `ui/scrollbar.rs` | ~230, ~490, ~320 | Shared mascot scaling, command bar rendering and result scrollbar |
| `Native/src/session/facts.rs` | ~680 | Local date and time answers, active app identification and version follow-ups |
| `Native/src/natural.rs`, `plan.rs`, `calculator.rs`, `workflow.rs` | ~560, ~1,050, ~350, ~360 | English and Norwegian commands, local sums and action sequences |
| `Native/src/workflow/browser.rs` | ~810 | Verify stable tab, document, scroll and zoom changes before dependent actions |
| `Native/src/catalog.rs`, `catalog/{roles,windows_live,tests}.rs` | ~580, ~730, ~490, ~880 | Start entries, unambiguous roles, live window selection and synthetic bilingual routing checks |
| `Native/src/screen.rs`, `navigation.rs`, `planning.rs` | ~980, ~830, ~200 | Live controls, local navigation and reviewed proposals |
| `Native/src/navigation/{intent,choice,snapshot}.rs` | ~260, ~1,130, ~390 | Bilingual control requests, ranking and filtered UI Automation observations |
| `Native/src/voice.rs`, `voice/{continuous,hints}.rs`, `veya.rs`, `executor.rs` | ~1,130, ~1,830, ~200, ~860, ~530 | Speech recognition and segmentation, local vocabulary, language-aware model requests and helper transport |
| `Native/src/settings_ui.rs`, `settings_ui/paint.rs`, `profile.rs` | ~720, ~420, ~210 | Quick settings, rendering and profile writes |
| `Native/src/advanced.rs`, `advanced/{widgets,providers,apps,jobs}.rs` | ~880, ~590, ~650, ~350, ~270 | Full native settings, masked tokens, shortcuts, approved apps and asynchronous jobs |
| `Native/src/aliases.rs`, `advanced/vocabulary.rs` | ~470, ~290 | Strict reviewed JSON imports, encrypted spelling hints and staged Apps edits. Hints never authorize a target |
| `Native/src/downloads.rs`, `memory.rs` | ~610, ~700 | Verified pack installation and opt-in local activity history |
| `Native/src/mail.rs`, `mail/{browser,compose,navigation}.rs` | ~370, ~780, ~340, ~910 | Account and browser evidence, pending mail drafts and calendar routing |
| `Native/src/messages.rs`, `messages/teams.rs` | ~420, ~530 | Chat selection, current recipient checks and draft policy |
| `Native/src/meeting.rs`, `transcript.rs`, `transcript/{memory,names,review}.rs` | ~990, ~240, ~260, ~600, ~430 | Bound call recording, speaker analysis status, verified name matching and opt-in named transcripts |
| `Native/src/meeting/{request,tracks}.rs` | ~350, ~460 | Local meeting commands and recovery of the microphone and call WAV files after interrupted writes |
| `Native/src/chat.rs`, `chat/response.rs`, `questions.rs` | ~610, ~45, ~1,360 | Question routing, shared reply validation, foreground checks and scoped in-memory history |
| `Native/src/client.rs`, `client/{models,process,trust,wire}.rs` | ~600, ~430, ~480, ~400, ~750 | Verified CLI providers, model selection, attachments and transport |
| `Native/src/provider.rs`, `provider/{wire,winhttp,tests}.rs` | ~220, ~320, ~320, ~680 | Loopback and gateway questions, streamed responses and fixtures |
| `Native/examples/local_ai/{main,hardware,assets,server,dialog}.rs`, `local_ai/README.md` | ~260, ~240, ~120, ~260, ~200, ~25 | Optional local text model, hardware choice, pack verification, child lifetime, settings and setup |
| `Native/src/visual.rs`, `visual/{identity,frame}.rs` | ~280, ~310, ~280 | Window identity, single-window capture and JPEG encoding |
| `Native/src/reply.rs`, `synth.rs`, `synth/{voices,phonemes,model}.rs` | ~1,220, ~150, ~260, ~220, ~280 | Speech playback, isolated Piper worker, verified packs and ONNX inference |
| `Executor/src/main.rs`, `protocol.rs`, `input.rs` | ~210, ~680, ~370 | Bounded transport, approved actions and verified input |
| `Executor/src/activate.rs`, `launch.rs`, `catalog.rs`, `start_items.rs`, `favorite.rs` | ~410, ~380, ~210, ~160, ~90 | Recheck app identity and activate the intended destination |
| `Executor/src/navigation.rs`, `button.rs`, `field.rs`, `notepad.rs`, `calculator.rs` | ~300, ~220, ~190, ~340, ~140 | Control verification, focused text insertion and bounded app operations |
| `Executor/src/mail.rs`, `mail/chrome.rs` | ~380, ~250 | Verified webmail composer, single-use send receipt and browser account checks |
| `Executor/src/outlook.rs`, `outlook/view.rs`, `outlook/view/{date,today}.rs` | ~320, ~370, ~260, ~320 | Mail and calendar views, date selection and visible appointment evidence |
| `Executor/src/teams.rs`, `mattermost.rs`, `battle.rs` | ~1,180, ~1,090, ~220 | Verified chat destinations and draft receipts |
| `Pack/src/` | Rust | Import pinned assets, package the Windows release and verify its contents |
| `Installer/GlideNative.iss`, `Native/START HERE.txt`, `Notices/` | Installer, guide, notices | Per-user installation, onboarding and redistributable dependencies |
| `Gateway/src/`, `Gateway/wrangler.toml` | Rust / WebAssembly | Authenticated vendor discovery, model selection, validation and streamed responses |

| File | Lines | Purpose |
|------|-------|---------|
| `leanring_buddyApp.swift` | ~89 | Menu bar app entry point. Uses `@NSApplicationDelegateAdaptor` with `CompanionAppDelegate` which creates `MenuBarPanelManager` and starts `CompanionManager`. No main window — the app lives entirely in the status bar. |
| `CompanionManager.swift` | ~1026 | Central state machine. Owns dictation, shortcut monitoring, screen capture, Claude API, ElevenLabs TTS, and overlay management. Tracks voice state (idle/listening/processing/responding), conversation history, model selection, and cursor visibility. Coordinates the full push-to-talk → screenshot → Claude → TTS → pointing pipeline. |
| `MenuBarPanelManager.swift` | ~243 | NSStatusItem + custom NSPanel lifecycle. Creates the menu bar icon, manages the floating companion panel (show/hide/position), installs click-outside-to-dismiss monitor. |
| `CompanionPanelView.swift` | ~761 | SwiftUI panel content for the menu bar dropdown. Shows companion status, push-to-talk instructions, model picker (Sonnet/Opus), permissions UI, DM feedback button, and quit button. Dark aesthetic using `DS` design system. |
| `OverlayWindow.swift` | ~881 | Full-screen transparent overlay hosting the blue cursor, response text, waveform, and spinner. Handles cursor animation, element pointing with bezier arcs, multi-monitor coordinate mapping, and fade-out transitions. |
| `CompanionResponseOverlay.swift` | ~217 | SwiftUI view for the response text bubble and waveform displayed next to the cursor in the overlay. |
| `CompanionScreenCaptureUtility.swift` | ~132 | Multi-monitor screenshot capture using ScreenCaptureKit. Returns labeled image data for each connected display. |
| `SpokenInput.swift` | ~150 | Sorts a transcript (stop, aside, answer, question, dictation, command) and splits several commands said in one breath. Text handling only, unit tested |
| `LocalDesktopCommands.swift` | ~330 | Commands the Mac carries out itself: open or switch to an app, open a site, mail or the calendar, minimize a window. `parse` reads the words, `prepare` finds the target, `perform` runs it through `NSWorkspace` and the Accessibility API |
| `BuddyDictationManager.swift` | ~866 | Push-to-talk voice pipeline. Handles microphone capture via `AVAudioEngine`, provider-aware permission checks, keyboard/button dictation sessions, transcript finalization, shortcut parsing, contextual keyterms, and live audio-level reporting for waveform feedback. |
| `BuddyTranscriptionProvider.swift` | ~100 | Protocol surface and provider factory for voice transcription backends. Resolves provider based on `VoiceTranscriptionProvider` in Info.plist — AssemblyAI, OpenAI, or Apple Speech. |
| `AssemblyAIStreamingTranscriptionProvider.swift` | ~478 | Streaming transcription provider. Fetches temp tokens from the Cloudflare Worker, opens an AssemblyAI v3 websocket, streams PCM16 audio, tracks turn-based transcripts, and delivers finalized text on key-up. Shares a single URLSession across all sessions. |
| `OpenAIAudioTranscriptionProvider.swift` | ~317 | Upload-based transcription provider. Buffers push-to-talk audio locally, uploads as WAV on release, returns finalized transcript. |
| `AppleSpeechTranscriptionProvider.swift` | ~147 | Local fallback transcription provider backed by Apple's Speech framework. |
| `BuddyAudioConversionSupport.swift` | ~108 | Audio conversion helpers. Converts live mic buffers to PCM16 mono audio and builds WAV payloads for upload-based providers. |
| `GlobalPushToTalkShortcutMonitor.swift` | ~132 | System-wide push-to-talk monitor. Owns the listen-only `CGEvent` tap and publishes press/release transitions. |
| `ClaudeAPI.swift` | ~291 | Claude vision API client with streaming (SSE) and non-streaming modes. TLS warmup optimization, image MIME detection, conversation history support. |
| `OpenAIAPI.swift` | ~142 | OpenAI GPT vision API client. |
| `ElevenLabsTTSClient.swift` | ~81 | ElevenLabs TTS client. Sends text to the Worker proxy, plays back audio via `AVAudioPlayer`. Exposes `isPlaying` for transient cursor scheduling. |
| `ElementLocationDetector.swift` | ~335 | Detects UI element locations in screenshots for cursor pointing. |
| `DesignSystem.swift` | ~880 | Design system tokens — colors, corner radii, shared styles. All UI references `DS.Colors`, `DS.CornerRadius`, etc. |
| `ClickyAnalytics.swift` | ~121 | PostHog analytics integration for usage tracking. |
| `WindowPositionManager.swift` | ~262 | Window placement logic, Screen Recording permission flow, and accessibility permission helpers. |
| `AppBundleConfiguration.swift` | ~28 | Runtime configuration reader for keys stored in the app bundle Info.plist. |
| `worker/src/index.ts` | ~142 | Cloudflare Worker proxy. Three routes: `/chat` (Claude), `/tts` (ElevenLabs), `/transcribe-token` (AssemblyAI temp token). |

## Build & Run

For Windows use stable Rust targeting x64 MSVC with rust-docs, C++ build tools, the Windows SDK resource compiler and Inno Setup 6. Keep the matching Veya checkout, locked Rust dependencies and verified native dependency cache available. From the repository root use `cargo run --offline --locked --release --manifest-path windows/Pack/Cargo.toml -- release --models Bilingual --with-installer --deps $deps --output $release`. For an existing trusted archive use the same Cargo command followed by `verify --archive $archive --with-installer --check-model`. Use absolute paths for the cache and release directory. See [Build and verify](windows/README.md#build-and-verify) for one-time cache import.

Run the locked Cargo suites for `windows/Native`, `windows/Executor`, `windows/Gateway` and `windows/Pack` when testing code changes. Use isolated settings and synthetic data by default. Keep live app reads, microphone capture, meeting recording and message delivery opt-in. Review [release criteria and measurement limits](windows/GLIDE-REVIEW.md) before reporting readiness.

Run `npm run typecheck` and `npm test` from `worker/` when changing the Worker. See [the Windows gateway guide](windows/Gateway/README.md) for provider-specific secrets and the optional `/v1/chat/completions` route. For macOS follow the existing Xcode workflow.

```bash
# Open in Xcode
open leanring-buddy.xcodeproj

# Select the leanring-buddy scheme, set signing team, Cmd+R to build and run

# Known non-blocking warnings: Swift 6 concurrency warnings,
# deprecated onChange warning in OverlayWindow.swift. Do NOT attempt to fix these.
```

**Do NOT run `xcodebuild` from the terminal** — it invalidates TCC (Transparency, Consent, and Control) permissions and the app will need to re-request screen recording, accessibility, etc.

## Cloudflare Worker

```bash
cd worker
npm install

# Add secrets
npx wrangler secret put ANTHROPIC_API_KEY
npx wrangler secret put ASSEMBLYAI_API_KEY
npx wrangler secret put ELEVENLABS_API_KEY

# Deploy
npx wrangler deploy

# Local dev (create worker/.dev.vars with your keys)
npx wrangler dev
```

## Code Style & Conventions

### Variable and Method Naming

IMPORTANT: Follow these naming rules strictly. Clarity is the top priority.

- Be as clear and specific with variable and method names as possible
- **Optimize for clarity over concision.** A developer with zero context on the codebase should immediately understand what a variable or method does just from reading its name
- Use longer names when it improves clarity. Do NOT use single-character variable names
- Example: use `originalQuestionLastAnsweredDate` instead of `originalAnswered`
- When passing props or arguments to functions, keep the same names as the original variable. Do not shorten or abbreviate parameter names. If you have `currentCardData`, pass it as `currentCardData`, not `card` or `cardData`

### Code Clarity

- **Clear is better than clever.** Do not write functionality in fewer lines if it makes the code harder to understand
- Write more lines of code if additional lines improve readability and comprehension
- Make things so clear that someone with zero context would completely understand the variable names, method names, what things do, and why they exist
- When a variable or method name alone cannot fully explain something, add a comment explaining what is happening and why

### Swift/SwiftUI Conventions

- Use SwiftUI for all UI unless a feature is only supported in AppKit (e.g., `NSPanel` for floating windows)
- All UI state updates must be on `@MainActor`
- Use async/await for all asynchronous operations
- Comments should explain "why" not just "what", especially for non-obvious AppKit bridging
- AppKit `NSPanel`/`NSWindow` bridged into SwiftUI via `NSHostingView`
- All buttons must show a pointer cursor on hover
- For any interactive element, explicitly think through its hover behavior (cursor, visual feedback, and whether hover should communicate clickability)

### Do NOT

- Do not add features, refactor code, or make "improvements" beyond what was asked
- Do not add docstrings, comments, or type annotations to code you did not change
- Do not try to fix the known non-blocking warnings (Swift 6 concurrency, deprecated onChange)
- Do not rename the project directory or scheme (the "leanring" typo is intentional/legacy)
- Do not run `xcodebuild` from the terminal — it invalidates TCC permissions

## Git Workflow

- Branch naming: `feature/description` or `fix/description`
- Commit messages: imperative mood, concise, explain the "why" not the "what"
- Do not force-push to main

## Self-Update Instructions

<!-- AI agents: follow these instructions to keep this file accurate. -->

When you make changes to this project that affect the information in this file, update this file to reflect those changes. Specifically:

1. **New files**: Add new source files to the "Key Files" table with their purpose and approximate line count
2. **Deleted files**: Remove entries for files that no longer exist
3. **Architecture changes**: Update the architecture section if you introduce new patterns, frameworks, or significant structural changes
4. **Build changes**: Update build commands if the build process changes
5. **New conventions**: If the user establishes a new coding convention during a session, add it to the appropriate conventions section
6. **Line count drift**: If a file's line count changes significantly (>50 lines), update the approximate count in the Key Files table

Do NOT update this file for minor edits, bug fixes, or changes that don't affect the documented architecture or conventions.
