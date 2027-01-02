# Glide Local AI on Windows x64

This optional launcher serves Qwen2.5-7B-Instruct Q4_K_M for text answers. Local commands and Veya stay on CPU. Install [Glide](../../../README.md) at `%LOCALAPPDATA%\Programs\Glide Native\Glide.exe` and use the x64 Visual C++ runtime. CUDA requires a compatible NVIDIA driver with `nvidia-smi`.

## Assemble a local installation

1. From `windows/Native`, run `cargo build --release --locked --example local_ai`. Stop if the build fails. Copy `release\examples\local_ai.exe` from Cargo’s target directory (normally `windows\Native\target`) into a new `%LOCALAPPDATA%\Programs\Glide Local AI` folder. Create `bin`, `model` and `notices` directly inside that folder.
2. Keep the archives outside the installation. In PowerShell, run `Get-FileHash -Algorithm SHA256 -LiteralPath <archive-path>` for each archive. Stop on any mismatch. Copy only the files below, including the CUDA libraries even for CPU mode.

   | Archive | Expected SHA-256 | Files to copy directly into `bin` |
   | --- | --- | --- |
   | [llama.cpp b11900 CUDA 13.4 x64](https://github.com/ggml-org/llama.cpp/releases/download/b11900/llama-b11900-bin-win-cuda-13.4-x64.zip) | `0d75ad36367da00622c146a97e82fac3dcfcbe960afc2f0234eef026886b16f6` | `llama-server.exe`, `llama-server-impl.dll`, `llama-common.dll`, `llama.dll`, `mtmd.dll`, `ggml.dll`, `ggml-base.dll`, `libomp.dll`, `ggml-cuda.dll` and all 14 `ggml-cpu-*.dll` files |
   | [NVIDIA cuBLAS 13.8.0.4 Windows x64 wheel](https://files.pythonhosted.org/packages/a3/df/f1246959833e2c437db8be3e5b477f66b87f8817821ed40de6c7561c9a36/nvidia_cublas-13.8.0.4-py3-none-win_amd64.whl) | `8c5494423bb8a46822cb6b0cb95d7fa4be2d7b96a31155dff083839ec8297910` | Open as ZIP. From `nvidia/cu13/bin/x86_64/` copy `cublas64_13.dll` and `cublasLt64_13.dll` |

3. From the [pinned Qwen revision](https://huggingface.co/Qwen/Qwen2.5-7B-Instruct-GGUF/tree/bb5d59e06d9551d752d08b292a50eb208b07ab1f), put `qwen2.5-7b-instruct-q4_k_m-00001-of-00002.gguf` and `qwen2.5-7b-instruct-q4_k_m-00002-of-00002.gguf` directly in `model`. Leave them split. The launcher checks all 25 binaries and both shards against [SHA-256 pins](assets.rs) and rejects extra entries in either directory.
4. Preserve the [llama.cpp license](https://raw.githubusercontent.com/ggml-org/llama.cpp/b11900/LICENSE), ZIP’s `LICENSE-LLVM-OpenMP`, wheel’s `licenses/License.txt` and Qwen’s license and model card under `notices` with distinct names. Review each component’s terms before use or redistribution.

## Choose hardware and connect Glide

Quit Glide from the tray first. Run these commands from the installation folder.

- `./local_ai.exe --settings` saves hardware choices in `settings.json` beside the launcher for the next launch. **Automatic** picks the eligible NVIDIA GPU with the most free VRAM unless you set a GPU index. CUDA requires 4,608 MiB free plus your reserve. CPU inference needs 8 GiB free RAM. Only **Automatic** allows CPU fallback. Select **CUDA only** to require GPU inference or **CPU only** for a CPU baseline. Leave CPU threads blank for automatic selection.
- Run `(Start-Process .\local_ai.exe -ArgumentList '--check' -Wait -PassThru).ExitCode` to verify the pack, load the model and stop the server. Only exit code zero updates `status.json` beside the launcher. On failure, check the pack, available memory and port availability. Close Glide first.
- `./local_ai.exe` launches the sibling Glide installation. With the provider below selected, it first starts a loopback server and verifies the model and device. Quitting Glide stops the server. Hiding the command bar keeps it ready. Opening the launcher again while Glide runs brings back the bar. Restart Glide via the launcher after changing providers. Check `status.json` for the device and layer count on the last successful launch.
- Use `./local_ai.exe --preview` for a separate build installed at `%LOCALAPPDATA%\Programs\Glide Preview\Glide.exe` or `--release` for a rollback copy in `%LOCALAPPDATA%\Programs\Glide Release\Glide.exe`. Each installation needs its matching verified runtime. Check each build’s publisher before installation. A Start menu shortcut can target the launcher with the appropriate argument. Keep the original shortcut for rollback.

In Glide, open **Settings → All settings → Provider → Local server**. Set **Local endpoint** to `http://127.0.0.1:18084/v1/chat/completions` and **Model ID** to `glide-qwen-7b`. Leave gateway credentials untouched. Selecting Local server preserves the saved gateway and uses no gateway token. Turn off **Share this window for visual questions** and save. Enable **Ask automatically** only if you want eligible unanswered questions to go to the model automatically.

Try “Ask the AI why is the sky blue?” or “Spør AI hvorfor er himmelen blå?” for model answers. “What time is it?” and “Hva er klokka?” use Glide’s local command path.

The server has one slot, a 4,096-token context and a 256-token generation limit. Glide rejects incomplete answers. Shorten the question or start a fresh topic if the conversation is too long. The endpoint is restricted to loopback but other programs on your computer can use it while Glide runs. The launcher checks the pack at each startup and does not store prompts. To stop using the model, quit Glide and choose a different provider in the original app.
