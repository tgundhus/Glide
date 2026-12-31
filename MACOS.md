# Clicky for macOS

This repository includes [Farza’s original Clicky](https://github.com/farzaa/clicky), a Swift menu bar app with a cursor companion. [Watch the original demo](clicky-demo.gif) or follow the [Glide for Windows guide](windows/README.md) for the Rust app.

## Before you start

You’ll need a Mac running macOS 14.2 or later, Xcode, Node.js with npm, and API keys for [AssemblyAI](https://www.assemblyai.com/), [Anthropic](https://console.anthropic.com/) and [ElevenLabs](https://elevenlabs.io/).

Clicky streams microphone audio to AssemblyAI. Questions sent to Claude can include screenshots of **all connected displays**. ElevenLabs receives the text for spoken replies. Running the proxy locally still uses these online services.

## Run the proxy locally

From the repository root, install the [Worker](worker/src/index.ts) dependencies.

```sh
cd worker
npm ci
```

Create `worker/.dev.vars` alongside [wrangler.toml](worker/wrangler.toml). Replace the placeholders with your own values. Git ignores this file.

```dotenv
ANTHROPIC_API_KEY="your-anthropic-key"
ASSEMBLYAI_API_KEY="your-assemblyai-key"
ELEVENLABS_API_KEY="your-elevenlabs-key"
ELEVENLABS_VOICE_ID="your-voice-id"
```

Run `npm run dev` from `worker/`. Leave it running and copy the address Wrangler prints, usually `http://localhost:8787`.

<details>
<summary>Optional deployment to Cloudflare</summary>

The original proxy accepts requests without authenticating callers. Restrict access before exposing a deployed endpoint to avoid third-party use of your API accounts.

With a Cloudflare account, set `ELEVENLABS_VOICE_ID` in the existing `[vars]` section of `worker/wrangler.toml`. From `worker/`, enter each key at Wrangler’s prompt and deploy.

```sh
npx wrangler secret put ANTHROPIC_API_KEY
npx wrangler secret put ASSEMBLYAI_API_KEY
npx wrangler secret put ELEVENLABS_API_KEY
npm run deploy
```

Use the deployed HTTPS address in the next step.

</details>

## Connect and run the Mac app

In a second terminal at the repository root, find the two placeholder URLs and open the Xcode project.

```sh
grep -rnF 'https://your-worker-name.your-subdomain.workers.dev' leanring-buddy/
open leanring-buddy.xcodeproj
```

1. Set `workerBaseURL` in [CompanionManager.swift](leanring-buddy/CompanionManager.swift) to the proxy address without a trailing slash. Clicky appends `/chat` and `/tts`.
2. Set `tokenProxyURL` in [AssemblyAIStreamingTranscriptionProvider.swift](leanring-buddy/AssemblyAIStreamingTranscriptionProvider.swift) to the same address **with** `/transcribe-token` appended.
3. Select the `leanring-buddy` scheme, choose your team in **Signing & Capabilities** and press **Cmd + R**.
4. Open Clicky from the menu bar. Grant **Microphone** for voice input, **Accessibility** for the global shortcut and window controls, and **Screen Recording** for ScreenCaptureKit.

Hold **Control + Option**, say “Open Calculator” and release.

## How Clicky handles a request

The Worker issues a temporary transcription token. The Mac streams audio directly to AssemblyAI over a WebSocket. [SpokenInput](leanring-buddy/SpokenInput.swift) splits the transcript into steps, and [LocalDesktopCommands](leanring-buddy/LocalDesktopCommands.swift) handles familiar tasks such as opening apps or websites. A failed local step stops the sequence.

For questions, Clicky sends the transcript and screen context through the Worker. Claude streams a reply, [OverlayWindow](leanring-buddy/OverlayWindow.swift) maps pointing instructions to the intended display, and ElevenLabs reads the answer aloud.
