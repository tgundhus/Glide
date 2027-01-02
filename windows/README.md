# Glide for Windows

**0.9.0-rc.7 · Windows 11 x64**

Glide is a Rust desktop companion for English and Norwegian commands. You can open apps, navigate visible controls and prepare drafts locally. Voice models, meeting transcription and an AI provider are optional. Glide includes the [Veya 0.1.0 RC 5 worker](https://github.com/tgundhus/Veya/releases/tag/v0.1.0-rc.5) and execution helper.

Use the Windows ZIP from [GitHub Releases](https://github.com/tgundhus/Glide/releases) for a ready-to-run copy. To compile a source archive, see [Build and verify](#build-and-verify).

## First run

Download `Glide-Windows-x64.zip` and `Glide-Windows-x64.zip.sha256` from the same release. Run `Get-FileHash .\Glide-Windows-x64.zip -Algorithm SHA256` in PowerShell and compare the hash with the checksum file. After extraction, check **Properties → Digital Signatures** on the executable you plan to run. Stop if the hash differs, the signature is invalid or the publisher differs from the release notes.

1. Quit the previous copy from the notification area. Extract the entire `Glide-Windows-x64.zip` into a fresh folder. Keep `Glide.exe`, its accompanying files and `runtime/` together.
2. For a portable session, open `Glide.exe`. For a Start menu shortcut, run `Glide-Native-Setup-x64.exe` if included. Leave Setup beside `runtime/` so it can copy the offline Veya packs.
3. Press **Ctrl + Space** or click the Glide tray icon. If the setup hint appears, click the arrow or press Enter in the empty bar to open **Downloads**. To try a command without a model or account, type **Open Calculator** and press Enter.
4. Press **Ctrl + comma** in the bar or right-click the tray icon and choose **Settings**. Choose **Downloads** for local models or **All settings** for shortcuts, providers and other options. Both buttons save your quick settings first. **Cancel** discards unsaved edits in the current window. An explicit install, sign-in or history deletion takes effect separately.

The [quick guide](Native/START%20HERE.txt) is included in the ZIP. For an update, quit Glide first. Run the new installer or extract the new portable release into a different folder. Mixing helper versions can prevent startup. Your profile and downloaded packs live under `%LOCALAPPDATA%\Clicky`. Check that folder for meeting files and other data you want to keep before removing it.

If you have the previous Windows edition, keep the default **Glide Native** folder. Setup uses a separate shortcut named **Glide Native** when it detects the other edition. Run one copy at a time. Setup checks the supplied offline packs and notices before copying. If a pack is incomplete or damaged, extract the complete archive again. Setup also blocks an accidental downgrade.

## Everyday controls

| Task | How to use it |
|---|---|
| Type | Press **Ctrl + Space**. Saved shortcuts take priority. Open **Shortcuts** to change them. |
| Speak once | Hold **Ctrl + Shift + Space** and release to finish. Windows must allow microphone access for desktop apps. **Show transcript first** lets you edit the recognized text before running it. |
| Keep listening | Turn on **Toggle recording** in **Shortcuts**. Press once to start, pause between commands and press again to stop. A request that needs review can interrupt the session. |
| Stop | Press **Esc**. Completed steps stay in place. If an action is uncertain, check the target app before repeating it. |
| Check local setup | Choose **Glide status** in the tray, or type **Vis Glide-status**. It shows the running version, loaded Veya languages, action helper, app count, speech installation and provider setting. It makes no vendor connection. |
| Clear or exit | Say or type **Clear session** or **Tøm økten** to clear the conversation and end continuous listening. Right-click the tray icon and choose **Quit** to exit. |

### Local models

Type **Set up Glide** or **Sett opp Glide** in the bar, or choose **Settings → Downloads**. Glide checks local files and waits for you to choose what to install.

1. Review the packs marked **Setup** and the amounts to download or extract from the bundle. Glide uses your speech selection when available. Otherwise it considers installed models, processor support, memory and the Windows display language. Meeting Assistant is separate.
2. Choose **Set up Glide** to install the recommended packs, or **Set up & repair** if any of them need repair. For just one pack, choose its **Install** or **Repair** button. **Stop** skips the remaining packs and keeps completed installs.
3. Look for **Verified** beside each pack. **Check again** repeats the local check when no setup is pending. Type **Glide status** in the bar to see which Veya languages are loaded.

| Pack | What to choose |
|---|---|
| Veya English or Veya multilingual | Installs verified model weights from the supplied archives. The worker updates with Glide. Type **Glide status** to check the bundled version. Choose **Veya multilingual** for Norwegian. This also installs or verifies the required English model. Glide supplies the possible choices to Veya and verifies the selected target locally. |
| Whisper Large v3 Turbo or Whisper Small | Under **Voice**, choose **Automatic**, **English** or **Norwegian**. Pick a fixed language if short commands are being misidentified. Both require a CPU with AVX2, FMA and F16C. |
| Vosk English | A smaller option for short English commands. |
| Reply voices | Enable **Read answers aloud** to hear local English and Norwegian replies to voice questions. |
| Meeting Assistant | Installs the local meeting components and Whisper Turbo if needed. |

**Voice acceleration.** Packages with the optional Vulkan runtime try your GPU for Whisper commands. Glide loads the model while you speak. The first request can take several seconds, especially after a driver update. Glide releases the decoder after two minutes of inactivity. Meeting transcription and Vosk use the CPU. Type **Glide status** to see whether the GPU worker is running, Glide will check it on the next command, or the CPU is in use. Checking status doesn’t start a model.

If GPU startup fails or the worker stops responding, Glide switches to the CPU for the rest of that session. Only speech recognition can retry. To use the CPU from the start, quit Glide, then run these commands in PowerShell from the folder containing `Glide.exe`.

```powershell
$env:GLIDE_SPEECH_CPU = '1'
.\Glide.exe
```

To try the GPU again, quit Glide and launch it from File Explorer.

## Working across apps

**Apps** indexes Start menu entries. Use **Add app** to approve a local executable outside Start. Glide verifies its fingerprint before launch. If an update changes that file, remove the saved shortcut and add the updated app.

For an app with a name like Paint.NET, try “Launch Paint dot net”. To open its website, say “Visit paint.net”. If Glide sees a matching Start entry it can’t launch, it leaves the browser closed unless you ask for the website.

Exact commands work while Veya loads. Try “Next tab then zoom in” or “Open my email and check my calendar for today”. The latter opens the mail and calendar views. It doesn't read out your appointments. You can also ask “Hva er klokka?” or “Which app am I in?” locally. App identification requires active window recognition.

With recent chat enabled and Anonymous mode off, ask “Which application am I using?” and follow with “What version is it?” within a minute. Try “Hvilken app bruker jeg?” and “Hvilken versjon er det?” in Norwegian. Glide checks that the same app and window are still active. It reports the executable version when Windows can verify it. This is a local lookup. A file version alone doesn’t identify a game edition or the version of a website.

For a window with several search fields, try “Point to the project search” or “Pek på prosjektsøket”. Glide filters the visible controls by their labels before asking Veya to rank candidates. A point request never turns into a click.

Describe an app by what you need it for. Try “Open something for taking notes” or “Åpne noe for å spille musikk”. Glide checks the installed apps and resolves the whole sequence before starting. If several apps fit and there’s no clear default, use the app’s full Start name. For less familiar requests, Veya can rank app roles or visible controls locally and suggest a match. Voice commands include the detected language when available.

- **Open my email and check my calendar for today** or **Åpne e-posten min og sjekk kalenderen min i dag**. Choose your destination under **Apps → Mail and calendar**. **Find Outlook accounts** offers possible inboxes for you to select and add. Desktop Outlook needs a verified calendar view. For tomorrow, Glide checks the selected date. A count covers only visible entries.
- **Open Calculator, then open Notepad and type “Call Sam”**. The destination editor must be empty. Glide checks inserted text and leaves the file unsaved.
- **Skriv til Johan på Teams: «Hei, hvordan går det?»**. A writing request prepares a draft when **Place verified drafts automatically** is enabled. To send in Teams using just a first name, bring the intended chat to the front first. Use the full display name to switch chats for a send. Glide can switch to the Teams Chat tab and reveal a unique chat row that Windows exposes offscreen. If Teams hasn’t loaded the row, open the chat first. If a message mentions a draft or asks for review, put the literal message in quotes to distinguish it from a change of instruction. For a detached Battle.net chat on another display, name Battle.net explicitly.
- **Click Search**. Control lookup depends on what Windows can identify in the foreground app. Use its displayed label. Ambiguous controls, protected windows, focus changes and missing accessibility information can stop an action.

A send requires explicit intent, a verified recipient and the exact text. Quote the message if it contains a correction or a condition such as “but only tomorrow”. Glide stops on ambiguous timing instructions and does not schedule messages. If a Teams chat row changes while Glide is preparing a message, Glide stops. Existing drafts are preserved. A press alone does not prove delivery. Check the destination before retrying a send. A browser accepting a URL or shortcut likewise leaves the website’s result unverified.

Glide compiles supported workflows locally. A browser shortcut followed by another browser action, click or pointer request needs a stable change in the active tab, page, scroll position or zoom level. If the browser hides that information, Glide can stop before sending the shortcut or before the next step. Check the browser before repeating the command.

Common navigation buttons such as **Search**, **Help** and **Settings** can run directly. Other button labels require a preview. Request those presses separately from a longer workflow. If a control changes before approval, ask again.

For eligible unfamiliar navigation, Glide can offer a provider-assisted plan for review. Check the preview and choose **✓** to continue while the intended window is active. If the preview expires, ask again. Automatic questions do not grant permission to execute a plan.

When you ask for a search in a mailbox or workspace, Glide stops if it can’t search there. To request a public web search, name the search engine explicitly, for example “Search Bing for restaurants in Oslo”.

### Names and inboxes

In **All settings → Apps**, choose **Spelling hints**. Select **Contact** or **App**, enter what Glide heard and the preferred spelling, then choose **Add spelling → Save**. Use **Edit a saved spelling** to update or remove one. Whisper can use a limited set of preferred spellings, with recent edits first. With Turbo in Automatic mode, Glide can use spare room in the local hint list for common English and Norwegian desktop words. A hint cannot select a recipient, rewrite your message or authorize an action.

To add several entries, choose **Import names and inboxes**. **Copy prompt** gives you a generic request to paste into an assistant yourself. You can also prepare the JSON directly. This example uses fictional data.

```json
{
  "mailboxes": [{"provider": "Gmail", "address": "alex@example.org"}],
  "names": [{"scope": "contact", "alias": "Ase", "name": "Åse Nord"}]
}
```

Use `Gmail` or `Outlook` for a mailbox and `contact` or `app` for a spelling. Paste up to eight entries in one import. Choose **Review entries**, check every new item, then approve the list. **Save** keeps the changes. **Cancel** discards the panel’s unsaved changes. Exact duplicates are skipped. Fix conflicting spellings or unexpected fields before importing.

Windows encrypts saved spelling hints for your user account. Mailbox addresses stay in Glide’s local profile and can appear in a webmail link when you open the account. Anonymous mode pauses imports and use of saved spellings and inboxes. Turning off window recognition also pauses spelling hints.

### Webmail drafts

Select a saved Gmail or Outlook web mailbox and enable **Recognize windows**. Replace the example address in **Write an email to alex@example.org saying Hello** with one you control. Review the single recipient and one-line body in Glide. Say **Open draft** to place it in a verified empty editor, **Yes, send** to request submission or **Cancel** to discard it in Glide. The pending draft expires after three minutes of inactivity and is tied to the current window and profile.

Keep a pending email in the window and tab where you started it. In a browser, keep the same page open too. If Windows can’t identify the selected tab in a tabbed app, Glide stops the draft. Glide opens the compose page without putting the recipient or body in the URL. A redirect, hidden sender, unfamiliar browser layout or existing text can prevent verification. A provider can sync drafts once entered. If Glide reports an uncertain submission, inspect Drafts and Sent before retrying.

## Providers and privacy

In **Provider**, choose **No provider** to keep questions local. To handle eligible unanswered questions elsewhere, select one of these connections.

- **ChatGPT · Codex** or **Claude** uses a verified installed client. Leave the path and arguments empty for automatic discovery and model selection. Use **Sign in**, then **Check again**. A client running on your PC can send questions to its service.
- **Local server** supports Ollama and LM Studio presets. Enter the loaded model ID and a loopback endpoint ending in `/v1/chat/completions`. **Check port** checks only whether a listener answers.
- A [Glide gateway](Gateway/README.md) needs a Worker URL, model ID and gateway token. Keep vendor keys on the Worker. Windows protects the saved token for your account and that exact URL.

With a provider connected, **Ask automatically** allows eligible unanswered questions to go to that provider. This setting, window sharing and recent chat default to on. You can turn them off independently. If you name a specific provider in a question, Glide checks the selection first. A mismatch stops the request. With window recognition and sharing enabled, a visual question can include one fresh image of the active window, app metadata and an available game build. Verified game windows can qualify for automatic sharing. Other eligible windows require review. Glide stops if it cannot verify the original window. It does not share a whole monitor or retain images in chat history.

**Include recent chat in follow-ups** keeps up to ten text exchanges and 4,000 UTF-16 code units in memory for five minutes after the latest answer. Glide shortens older exchanges first to keep more of the latest answer. History is scoped to the same window and profile. For reviewed screenshots outside games, Glide also checks the window title. In supported browsers it checks the selected tab and document. For tabbed windows such as Notepad, Glide needs evidence of the selected tab. If it can’t verify a required tab or document, it stops before sharing. Content can still change inside a live page. Glide keeps eligible text from cited answers without the link destinations. Short follow-ups such as “What now?” or “Hva nå?” can request a fresh view of the same visual topic under the usual sharing settings. **Anonymous mode** pauses personal memory, saved inboxes and chat context. It preserves prior records and choices. Provider sharing, recorded audio and transcripts have separate controls.

Both local history options require opt-in and window recognition. **Remember apps I use** can observe app changes while Glide is hidden. **Remember people and sites** records names and domains during Glide interactions. These histories are encrypted locally and retained for 30 days. Use **Clear local history** or **Clear confirmed speaker names** for the corresponding records.

Whisper uses saved spellings first. With the matching history options enabled, it can also use up to four recent names from the verified chat workspace and four apps still in the Start menu. Glide checks the active window for each utterance. If it cannot verify a direct chat, it skips contact hints. Website domains, chat messages and meeting names never enter this vocabulary. The vocabulary stays local. Glide verifies the recipient in the app before drafting or sending.

### Compare CPU and CUDA for local answers

If you already have a CUDA build of `llama-server.exe` and a compatible GGUF model, you can compare both modes on your PC. In PowerShell, start the server on an unused loopback port. The example uses llama.cpp b11900 and eight CPU threads.

```powershell
$model = (Resolve-Path -LiteralPath (Read-Host 'Path to your GGUF model')).Path
$common = @('--model', $model, '--alias', 'glide-eval', '--offline', '--host', '127.0.0.1', '--port', '8080',
    '--no-webui', '--no-slots', '--no-cache-prompt', '--cache-ram', '0', '--no-cache-idle-slots',
    '--cors-origins', 'localhost', '--no-cors-credentials', '--verbosity', '4', '--parallel', '1', '--ctx-size', '4096',
    '--threads', '8', '--threads-batch', '8', '--temp', '0', '--seed', '42', '--n-predict', '256')
llama-server.exe @common --device none -ngl 0 --no-op-offload --no-kv-offload
```

Once the model loads, run this optional test from the Glide repository root in a second PowerShell window. It sends only fixed English and Norwegian text to the local server. It uses no saved profile, chat history or screenshots.

```powershell
$env:GLIDE_TEST_PORT = '8080'
$env:GLIDE_TEST_MODEL = 'glide-eval'
cargo test --offline --locked --release --manifest-path windows/Native/Cargo.toml provider::tests::local_answer_latency -- --ignored --exact --nocapture
```

Stop the server with **Ctrl+C**. In the same server window, run `llama-server.exe @common --device CUDA0 -ngl 999`. Check the server log for the number of layers on the GPU and repeat the test. After two warmups it reports median time from routing through the complete validated answer. Compare the 12 answers for correctness and length as well as elapsed time.

To use the running server in Glide, choose **Provider → Local server**, enter `http://127.0.0.1:8080/v1/chat/completions` and set the model ID to `glide-eval`. Veya’s local command decisions run separately.

## Meeting Assistant

Get the participants’ consent. Bring a single supported desktop call into view with its controls visible, say **Record my meeting** and check the detected app. Glide captures audio from the selected call process and the microphone separately. Use the recording indicator or say **Stop recording** to finish. You can name the app, as in “Stop recording Teams” or “Stopp Teams-opptaket”. If you name another app, Glide warns that the recording is still running.

Once recording stops, the next meeting can start while the previous transcript finishes. Glide supports one active recording and up to three meetings in progress, including pending speaker reviews.

Find local files under `%LOCALAPPDATA%\Clicky\Meetings`. With speaker analysis enabled, check the completion message. It distinguishes a numbered transcript, no detected speakers, speech that could not be assigned and a failed analysis. If detection fails after transcription, the saved audio and transcript remain available.

To use names, opt in during recording setup and keep the participant indicators visible. In **Review speaker names**, leave uncertain names blank and choose **Save named copy**. The original transcript stays unchanged. **Remember for 90 days** applies to an individual confirmed name. Reuse requires fresh evidence matching the app, participant address and roster name in a later call. Anonymous mode pauses name recognition. Glide does not build voiceprints. Meeting audio, transcripts and speaker labels stay out of provider requests.

## Build and verify

Use Windows x64, stable Rust with the MSVC toolchain and rust-docs, C++ build tools and the Windows SDK resource compiler. The installer’s file hash checks require Inno Setup 6.5 or later. Keep the matching [Veya revision for RC 7](https://github.com/tgundhus/Veya/tree/v0.1.0-rc.5) at `../Laya-Pro` or pass an absolute path with `--veya-root`. Cache the locked Cargo dependencies before building offline. Run these commands from the Glide repository root.

### Prepare the native dependency cache

Packaging requires a verified native dependency cache. If you have one, set `$deps` to its absolute path and skip the import. Otherwise, obtain a trusted Windows package containing the [required runtime files](Notices/README.txt) under `Glide/runtime/`. The GitHub source ZIP does not contain these files.

To import once, choose a destination that doesn’t exist yet. Enter the full path to the package when prompted.

```powershell
$deps = Join-Path $PWD '.tmp\glide-pack\deps'
$seed = (Resolve-Path -LiteralPath (Read-Host 'Path to the trusted Glide-Windows-x64.zip')).Path
cargo run --offline --locked --release --manifest-path windows/Pack/Cargo.toml -- import --import $seed --deps $deps --models Bilingual
```

The seed ZIP is needed only for this import. Subsequent builds use the verified cache. See [notices and dependency inputs](Notices/README.txt). The bilingual cache supplies both optional Veya archives. Speech packs install through Glide.

### Optional GPU support for voice commands

The packager imports the Vulkan files if the seed ZIP contains them. A CPU-only cache works as is. To add GPU support to that cache, use the five DLLs from `build/win-x64` in [Whisper.net.Runtime.Vulkan 1.9.1](https://www.nuget.org/packages/Whisper.net.Runtime.Vulkan/1.9.1). With this version in the default NuGet package cache, run the following once.

```powershell
$vk = Join-Path $HOME '.nuget\packages\whisper.net.runtime.vulkan\1.9.1\build\win-x64'
$dest = Join-Path $deps 'runtimes\vulkan-win-x64'
if (Test-Path -LiteralPath $dest) { throw 'Check the existing Vulkan runtime before copying.' }
Copy-Item -LiteralPath $vk -Destination $dest -Recurse -ErrorAction Stop
```

Leave `runtimes\win-x64` intact for CPU fallback. The packager checks both sets of files against the pinned hashes. An incomplete GPU directory fails the build. Omit that directory for CPU-only distribution.

### Package and verify RC 7 for private testing

Set `$deps` to the absolute path of the verified native cache. Choose a fresh output directory on a volume supporting hard links. The Rust packager verifies each ZIP before publishing it and its SHA-256 sidecar. The last command repeats verification against a trusted release. Install Veya English locally or set `$env:CLICKY_VEYA_MODEL` to the absolute path of an extracted Veya English model directory before packaging.

```powershell
$release = Join-Path $PWD 'releases\Glide-rc7'
$archive = Join-Path $release 'Glide-Windows-x64.zip'
cargo run --offline --locked --release --manifest-path windows/Pack/Cargo.toml -- release --models Bilingual --with-installer --deps $deps --output $release
cargo run --offline --locked --release --manifest-path windows/Pack/Cargo.toml -- verify --archive $archive --with-installer --check-model
```

Packaging builds the Rust app, executor and Veya worker from source and pins the two helpers before building the app. The packager checks version consistency across the application, installer, quick guide and release tooling. It also checks the installer’s offline model and notice hashes. The bundle keeps native libraries, notices, helper binaries and optional model archives under `runtime/`. A standalone Cargo build lacks the release pins required for desktop actions.

Use `prepare` in place of `release` and omit `--output` for a local staging build. The packager prints the path to the staged `Glide` directory. Use `verify --bundle <directory>` to check that folder or `export --bundle <directory> --output <new-directory>` to package it. Both verification modes execute Glide. Use only trusted local builds.

The executable’s `--check-install` mode checks hidden Windows controls, helper identity and a local mail/calendar plan. `--check-model` adds English inference. `--check-bilingual` requires both models and also checks a Norwegian decision. With Glide closed, `Glide.exe --install-veya-bilingual` installs missing local packs from `runtime/` and runs both checks. It never downloads or replaces a damaged model. Exit code 3 means Glide was open. Use **Repair** in Downloads to replace damaged files. These checks do not establish speech accuracy, message delivery or meeting attribution. See the [release review](GLIDE-REVIEW.md) for live acceptance criteria and [product direction](PRODUCT.md) for interaction requirements.

### Sign a distribution build

Before signing, compare [the bundled worker version](VEYA_VERSION) with the
most recently published Veya release, including release candidates. Run this
check from the repository root with GitHub CLI. If the versions differ, update
the Veya checkout, version pin and guide together and retest both languages.
Glide checks the source version at build time and the worker's actual version
in the finished archive. Installed copies keep their signed worker until the
next Glide upgrade.

```powershell
$published = gh release list --repo tgundhus/Veya --exclude-drafts --limit 1 --json tagName --jq '.[0].tagName'
$expected = 'v' + (Get-Content -LiteralPath windows/VEYA_VERSION -Raw).Trim()
if ($LASTEXITCODE -ne 0 -or $published -cne $expected) { throw "Check Veya release $expected" }
```

Public Windows builds use [Azure Artifact Signing](https://learn.microsoft.com/azure/artifact-signing/how-to-signing-integrations) with a public-trust certificate profile. Use the x64 Windows SDK SignTool and Microsoft's matching x64 signing client. Set `$signTool`, `$dlib` and `$metadata` to absolute paths for SignTool, `Azure.CodeSigning.Dlib.dll` and the service metadata JSON. Keep account configuration outside version control. Sign in with the approved Azure identity. Use PowerShell 7.3 or newer and stop on any error.

```powershell
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
function Set-GlideSignature([string]$Path) {
    & $signTool sign /fd SHA256 /tr 'http://timestamp.acs.microsoft.com' /td SHA256 /dlib $dlib /dmdf $metadata $Path
    & $signTool verify /pa /all /tw $Path
}
```

Set `$expectedSubject` to the approved publisher's full certificate subject from the Azure profile. The commands below compare it with the first signed helper and pin that leaf certificate's SHA-256 fingerprint. The packager requires the same leaf for all four binaries and checks the Windows trust store and cached revocation information. If the certificate rotates during packaging, start again with fresh staging folders.

Run from the Glide repository root. Use the same Cargo target directories throughout the build. Supply the verified native cache path as `$deps`. Start with two unused staging directories.

```powershell
cargo build --offline --locked --release --manifest-path windows/Pack/Cargo.toml
$pack = (Resolve-Path 'windows/Pack/target/release/glide-pack.exe').Path
$first = Join-Path $PWD '.tmp/glide-sign/first'
$second = Join-Path $PWD '.tmp/glide-sign/second'
$bundle = Join-Path $second 'Glide'
$runtime = Join-Path $first 'Glide/runtime'
$release = Join-Path $PWD 'releases/Glide-signed-rc7'
& $pack prepare --stage $first --deps $deps --models Bilingual
```

Sign `glide-executor.exe` and `veya-worker.exe` in `$runtime`. Prepare again with those signatures so Glide pins the signed bytes. The packager checks the helpers against the fresh binaries.

```powershell
Set-GlideSignature "$runtime/glide-executor.exe"
Set-GlideSignature "$runtime/veya-worker.exe"
$leaf = (Get-AuthenticodeSignature "$runtime/glide-executor.exe").SignerCertificate
if (!$expectedSubject -or $leaf.Subject -cne $expectedSubject) { throw 'Publisher mismatch' }
$fingerprint = $leaf.GetCertHashString([Security.Cryptography.HashAlgorithmName]::SHA256)
& $pack prepare --stage $second --deps $deps --models Bilingual --signed-helpers $runtime --require-signed $fingerprint
```

Sign `Glide.exe` in `$bundle`. Build Setup from the checked payload.

```powershell
Set-GlideSignature "$bundle/Glide.exe"
& $pack installer --bundle $bundle --require-signed $fingerprint
```

Sign `Glide-Native-Setup-x64.exe` in `$bundle`. Export and verify the complete archive. Stop on any nonzero exit. Keep unsigned test ZIPs out of the distribution channel.

```powershell
Set-GlideSignature "$bundle/Glide-Native-Setup-x64.exe"
& $pack export --bundle $bundle --with-installer --require-signed $fingerprint --output $release
& $pack verify --archive (Join-Path $release 'Glide-Windows-x64.zip') --with-installer --require-signed $fingerprint --check-model
```

Upload the verified ZIP and its checksum to a draft for the exact Glide commit. Compare both uploaded digests with the local files before publishing. Include the publisher, Veya revision and outstanding live checks in the release notes. Keep earlier tags and releases intact.

The [release review](GLIDE-REVIEW.md) covers live acceptance. The optional [Rust gateway](Gateway/README.md) deploys independently.
