# Glide for Windows

**0.9.0-rc.2 · Windows 11 x64 · Private test build**

Glide is a Rust desktop companion for English and Norwegian commands. You can open apps, navigate visible controls and prepare drafts locally. Voice models, meeting transcription and an AI provider are optional. The app, Veya worker and execution helper ship together. This private build is unsigned.

## First run

1. Quit the previous copy from the notification area. Extract the entire `Glide-Windows-x64.zip` into a fresh folder. Keep `Glide.exe`, its accompanying files and `runtime/` together.
2. For a portable session, open `Glide.exe`. For a Start menu shortcut, run `Glide-Native-Setup-x64.exe` if included. Leave Setup beside `runtime/` so it can copy the offline Veya packs.
3. Press **Ctrl + Space** or click the Glide tray icon. Type **Open Calculator** and press Enter. This works without a model or account.
4. Press **Ctrl + comma** in the bar or right-click the tray icon and choose **Settings**. **All settings & downloads** saves the quick settings and opens the full window. **Cancel** discards unsaved edits in the current window. An explicit install, sign-in or history deletion takes effect separately.

The [quick guide](Native/START%20HERE.txt) is included in the ZIP. For an update, quit Glide first. Run the new installer or extract the new portable release into a different folder. Mixing helper versions can prevent startup. Your profile and downloaded packs live under `%LOCALAPPDATA%\Clicky`. Check that folder for meeting files and other data you want to keep before removing it.

## Everyday controls

| Task | How to use it |
|---|---|
| Type | Press **Ctrl + Space**. Saved shortcuts take priority. Open **Shortcuts** to change them. |
| Speak once | Hold **Ctrl + Shift + Space** and release to finish. Windows must allow microphone access for desktop apps. **Show transcript first** lets you edit the recognized text before running it. |
| Keep listening | Turn on **Toggle recording** in **Shortcuts**. Press once to start, pause between commands and press again to stop. A request that needs review can interrupt the session. |
| Stop | Press **Esc**. Completed steps stay in place. If an action is uncertain, check the target app before repeating it. |
| Check local setup | Choose **Glide status** in the tray, or type **Vis Glide-status**. It shows the running version, loaded Veya languages, action helper, app count, speech installation and provider setting. It makes no vendor connection. |
| Clear or exit | Type **Clear session** to clear the current conversation. Right-click the tray icon and choose **Quit** to exit. |

### Local models

Choose **All settings & downloads → Downloads**. Pick **Install** for a new pack or **Repair** to check an existing installation. Allow enough disk space for the download and extraction. Keep the package folder intact during installation.

| Pack | What to choose |
|---|---|
| Veya English or Veya multilingual | Installs from the supplied archive. The bilingual release carries both. Choose **Veya multilingual** for Norwegian. This also installs or verifies the required English model. Glide supplies the possible choices to Veya and verifies the selected target locally. |
| Whisper Large v3 Turbo or Whisper Small | Under **Voice**, choose **Automatic**, **English** or **Norwegian**. Pick a fixed language if short commands are being misidentified. These CPU models require AVX2, FMA and F16C. |
| Vosk English | A smaller option for short English commands. |
| Reply voices | Enable **Read answers aloud** to hear local English and Norwegian replies to voice questions. |
| Meeting Assistant | Installs the local meeting components and Whisper Turbo if needed. |

## Working across apps

**Apps** indexes Start menu entries. Use **Add app** to approve a local executable outside Start. Glide verifies its fingerprint before launch. If an update changes that file, remove the saved shortcut and add the updated app.

- **Open my email and check my calendar for today** or **Åpne e-posten min og sjekk kalenderen min i dag**. Choose your destination under **Apps → Mail and calendar**. **Find Outlook accounts** offers possible inboxes for you to select and add. A desktop calendar check needs a verified Outlook window. A count covers only visible entries.
- **Open Calculator, then open Notepad and type “Call Sam”**. The destination editor must be empty. Glide checks inserted text and leaves the file unsaved.
- **Skriv til Johan på Teams: «Hei, hvordan går det?»**. A writing request prepares a draft when **Place verified drafts automatically** is enabled. Name the app if more than one is open. Use the full display name when a first name is ambiguous. For a detached Battle.net chat on another display, name Battle.net explicitly.
- **Click Search**. Control lookup depends on what Windows can identify in the foreground app. Use its displayed label. Ambiguous controls, protected windows, focus changes and missing accessibility information can stop an action.

A send requires explicit intent, a verified recipient and the exact text. Existing drafts are preserved. A press alone does not prove delivery. Check the destination before retrying a send. A browser accepting a URL or shortcut likewise leaves the website’s result unverified.

Glide compiles supported workflows locally. For eligible unfamiliar navigation, it can offer a provider-assisted plan for review. The execution helper checks each destination and effect. Suggested steps and actual results are shown separately. A failed verification stops the run. Automatic questions do not grant permission to execute a plan.

## Providers and privacy

In **Provider**, choose **No provider** to keep questions local. To handle eligible unanswered questions elsewhere, select one of these connections.

- **ChatGPT · Codex** or **Claude** uses a verified installed client. Leave the path and arguments empty for automatic discovery and model selection. Use **Sign in**, then **Check again**. A client running on your PC can send questions to its service.
- **Local server** supports Ollama and LM Studio presets. Enter the loaded model ID and a loopback endpoint ending in `/v1/chat/completions`. **Check port** checks only whether a listener answers.
- A [Glide gateway](Gateway/README.md) needs a Worker URL, model ID and gateway token. Keep vendor keys on the Worker. Windows protects the saved token for your account and that exact URL.

**Ask automatically** allows eligible unanswered questions to go to the chosen provider. With window recognition and sharing enabled, a visual question can include one fresh image of the active window, app metadata and an available game build. Verified game windows can qualify for automatic sharing. Other eligible windows require review. Glide stops if it cannot verify the original window. It does not share a whole monitor or retain images in chat history.

**Include recent chat in follow-ups** keeps up to ten text exchanges and 4,000 UTF-16 code units in memory for five minutes after the latest answer. History is scoped to the same window and profile. **Anonymous mode** pauses personal memory, saved inboxes and chat context. It preserves prior records and choices. Provider sharing, recorded audio and transcripts have separate controls.

Both local history options require opt-in and window recognition. **Remember apps I use** can observe app changes while Glide is hidden. **Remember people and sites** records names and domains during Glide interactions. These histories are encrypted locally and retained for 30 days. Use **Clear local history** or **Clear confirmed speaker names** for the corresponding records.

## Meeting Assistant

Get the participants’ consent. Bring a single supported desktop call into view with its controls visible, say **Record my meeting** and check the detected app. Glide captures audio from the selected call process and the microphone separately. Use the recording indicator or say **Stop recording** to finish.

Find local files under `%LOCALAPPDATA%\Clicky\Meetings`. Speaker names depend on visible participant indicators and explicit approval. An uncertain match can remain numbered. Previously confirmed names require fresh identity evidence in a later meeting. Glide does not build voiceprints. Meeting audio, transcripts and speaker labels stay out of provider requests.

## Build and verify

Use Windows x64, stable Rust with the MSVC toolchain and rust-docs, C++ build tools and the Windows SDK resource compiler. Install Inno Setup 6 to include the installer. Keep the matching Veya checkout at `../Laya-Pro` or pass an absolute path with `--veya-root`. Cache the locked Cargo dependencies before building offline. Run these commands from the Clicky repository root.

### Prepare the native dependency cache

Use an existing verified cache when available. For the initial import from the pinned native archive, choose a new directory that does not yet exist and run the following once.

```powershell
$deps = Join-Path $PWD '.tmp\glide-pack\deps'
$seed = Join-Path $PWD 'releases\Glide-rc1\Glide-Windows-x64.zip'
cargo run --offline --locked --release --manifest-path windows/Pack/Cargo.toml -- import --import $seed --deps $deps --models Bilingual
```

The seed ZIP is needed only for this import. Subsequent builds use the verified cache. See [notices and dependency inputs](Notices/README.txt). The bilingual cache supplies both optional Veya archives. Speech packs install through Glide.

### Package and verify RC 2 for private testing

Set `$deps` to the absolute path of the verified native cache. Choose a fresh output directory on a volume supporting hard links. The Rust packager verifies each ZIP before publishing it and its SHA-256 sidecar. The last command repeats verification against a trusted release. Install Veya English locally or set `$env:CLICKY_VEYA_MODEL` to the absolute path of an extracted Veya English model directory before packaging.

```powershell
$release = Join-Path $PWD 'releases\Glide-rc2'
$archive = Join-Path $release 'Glide-Windows-x64.zip'
cargo run --offline --locked --release --manifest-path windows/Pack/Cargo.toml -- release --models Bilingual --with-installer --deps $deps --output $release
cargo run --offline --locked --release --manifest-path windows/Pack/Cargo.toml -- verify --archive $archive --with-installer --check-model
```

Packaging builds the Rust app, executor and Veya worker from source and pins the two helpers before building the app. The bundle keeps native libraries, notices, helper binaries and optional model archives under `runtime/`. A standalone Cargo build lacks the release pins required for desktop actions.

Use `prepare` in place of `release` and omit `--output` for a local staging build. The packager prints the path to the staged `Glide` directory. Use `verify --bundle <directory>` to check that folder or `export --bundle <directory> --output <new-directory>` to package it. Both verification modes execute Glide. Use only trusted local builds.

The executable’s `--check-install` mode checks hidden Windows controls, helper identity and a local mail/calendar plan. `--check-model` adds English inference. `--check-bilingual` requires both models and also checks a Norwegian decision. With Glide closed, `Glide.exe --install-veya-bilingual` installs missing local packs from `runtime/` and runs both checks. It never downloads or replaces a damaged model. Exit code 3 means Glide was open. Use **Repair** in Downloads to replace damaged files. These checks do not establish speech accuracy, message delivery or meeting attribution. See the [release review](GLIDE-REVIEW.md) for live acceptance criteria and [product direction](PRODUCT.md) for interaction requirements.

### Sign a distribution build

Use the organization's existing Windows signing service. Supply the SHA-256 fingerprint of its trusted leaf certificate as `$fingerprint`. Keep the signing key outside the checkout. The verifier uses the Windows trust store and cached revocation information. Use a release machine with current trust data.

Run from the Clicky root. Use the same Cargo target directories throughout the build. Supply the verified native cache path as `$deps`. Start with two unused staging directories.

```powershell
$pack = (Resolve-Path 'windows/Pack/target/release/glide-pack.exe').Path
$first = Join-Path $PWD '.tmp/glide-sign/first'
$second = Join-Path $PWD '.tmp/glide-sign/second'
$bundle = Join-Path $second 'Glide'
$runtime = Join-Path $first 'Glide/runtime'
$release = Join-Path $PWD 'releases/Glide-signed-rc2'
& $pack prepare --stage $first --deps $deps --models Bilingual
```

Sign `glide-executor.exe` and `veya-worker.exe` in `$runtime`. Prepare again with those signatures so Glide pins the signed bytes. The packager checks the helpers against the fresh binaries.

```powershell
& $pack prepare --stage $second --deps $deps --models Bilingual --signed-helpers $runtime --require-signed $fingerprint
```

Sign `Glide.exe` in `$bundle`. Build Setup from the checked payload.

```powershell
& $pack installer --bundle $bundle --require-signed $fingerprint
```

Sign `Glide-Native-Setup-x64.exe` in `$bundle`. Export and verify the complete archive. Stop on any nonzero exit. Keep unsigned test ZIPs out of the distribution channel.

```powershell
& $pack export --bundle $bundle --with-installer --require-signed $fingerprint --output $release
& $pack verify --archive (Join-Path $release 'Glide-Windows-x64.zip') --with-installer --require-signed $fingerprint --check-model
```

The [release review](GLIDE-REVIEW.md) covers live acceptance. The optional [Rust gateway](Gateway/README.md) deploys independently.
