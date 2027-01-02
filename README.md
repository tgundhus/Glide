<img src="windows/Native/assets/Glide.png" width="80" alt="" align="right">

# Glide for Windows

A small companion that follows your cursor. Press **Ctrl + Space** to type a request or hold **Ctrl + Shift + Space** to speak in English or Norwegian.

[Windows guide](windows/README.md) · [Build from source](windows/README.md#build-and-verify) · [Releases](https://github.com/tgundhus/Glide/releases) · [Clicky for macOS](MACOS.md)

## Why I’m building Glide

I switch between Norwegian and English throughout the day. My apps don’t always switch with me. I want to be able to say *“Åpne e-posten min og sjekk kalenderen min i dag”* and have Glide figure out which app to open, even when the buttons say *Mail* and *Calendar*.

I also want “write” and “send” to mean different things. If I ask for a draft, I want to find it in the right conversation, ready to edit. If Glide can’t tell which person I mean, I want it to stop there.

That’s the standard I’m building toward. The everyday commands run on your PC. You choose whether to connect an AI provider for the questions Glide can’t answer locally.

— [Tobias Gundhus](https://github.com/tgundhus)

## Try it

**Windows 11 x64 · RC 7.** Look for `Glide-Windows-x64.zip` and its SHA-256 checksum in [GitHub Releases](https://github.com/tgundhus/Glide/releases). The Windows ZIP includes the portable app, installer, [Veya 0.1.0 RC 5](https://github.com/tgundhus/Veya/releases/tag/v0.1.0-rc.5) and both Veya language packs. GitHub’s automatic source archives require a [separate build](windows/README.md#build-and-verify).

Start with the [download and signature checks](windows/README.md#first-run).

1. Extract the entire ZIP into a new folder. Open `Glide.exe` for portable use or run `Glide-Native-Setup-x64.exe` to install. Keep `runtime` beside both executables.
2. Press **Ctrl + Space**, type `Open Calculator` and press **Enter**. This works without an account or a model download.
3. For voice, press **Ctrl + comma** in the bar. Choose **Downloads** and select **Set up Glide** to install the recommended packs. For local suggestions in Norwegian, install **Veya multilingual** as well.

Hold **Ctrl + Shift + Space** while speaking and release to finish. Prefer a toggle? Change it in **Shortcuts**. Press **Esc** to stop a task. Steps that already finished stay in place.

## A few requests to try

| Ask Glide | What to expect |
|---|---|
| “Hva er klokka?” | Get the local time in Norwegian. |
| “Next tab then zoom in” | Switch tabs and zoom in with a supported browser in front. |
| `Open Calculator, then open Notepad and type “Call Sam”` | Glide checks for an empty editor, verifies the text and leaves the file unsaved. |
| “Open my email and check my calendar for today” | Open your configured mail and calendar views. Choose the destination under **Apps → Mail and calendar**. |
| “Skriv til Johan på Teams: «Hei, hvordan går det?»” | Prepare a draft if Glide can verify the chat and draft placement is enabled. Sending requires an explicit request. |

## What stays on your PC

**Voice and actions.** Glide transcribes speech locally. For familiar commands it can go straight to the task. For less obvious choices, [Veya](https://github.com/tgundhus/Veya) ranks candidates from installed apps or visible controls. A separate Rust helper checks the target before acting. A suggested navigation plan needs your review.

**Questions.** You can use Glide without a provider. When you connect a provider, **Ask automatically** defaults to on. Eligible questions that Glide can’t answer locally can go to that provider. Options include ChatGPT through Codex, Claude, a local server such as Ollama or LM Studio, and an [optional gateway](windows/Gateway/README.md). A signed-in desktop client can still send data to its online service.

**Screen and memory.** Window sharing and recent chat have separate controls. Both default to on. A visual question can include one fresh image of the active window and app details. Verified games can qualify for automatic sharing. Other eligible windows require review. Follow-ups can include up to ten recent text exchanges from the same window.

Saving app, contact and site history is opt-in. **Anonymous mode** pauses personal memory and recent chat. It preserves existing records. Provider requests and recording have separate controls.

**Meetings.** Install [Meeting Assistant](windows/README.md#meeting-assistant) separately. With everyone’s consent, Glide can record a supported call and transcribe it locally. Review speaker names before saving a named copy. Meeting audio and transcripts stay out of provider requests.

## Help improve Glide

The most useful report is a command that should have worked. Include the exact words with private details replaced, the app in front, the language, whether you typed or spoke, and what Glide did. For a voice issue, include what Glide heard. Type `Glide status` to check your version and local setup.

[Product direction](windows/PRODUCT.md) · [Testing checklist](windows/GLIDE-REVIEW.md)

Glide grew out of [Farza’s Clicky](https://github.com/farzaa/clicky). The original Swift app and its setup instructions are in the [macOS guide](MACOS.md). The Windows companion, decision worker and action helper use Rust.

[MIT license](LICENSE) · [Windows third-party notices](windows/Notices/README.txt)
