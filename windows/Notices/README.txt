Glide native packaging inputs

Pass an absolute dependency directory to glide-pack with --deps. Keep the
following files together, without executables, links or extra files.

At the root
  onnxruntime.dll (Microsoft ONNX Runtime 1.30.0 CPU)
  libvosk.dll, libgcc_s_seh-1.dll, libstdc++-6.dll, libwinpthread-1.dll (Vosk 0.3.38)
  msvcp140.dll, msvcp140_1.dll, vcruntime140.dll, vcruntime140_1.dll, vcomp140.dll
  (Microsoft Visual C++ 2015-2022 x64 redistributables)

In runtimes/win-x64
  whisper.dll, ggml-whisper.dll, ggml-base-whisper.dll, ggml-cpu-whisper.dll
  (Whisper.net.Runtime 1.9.1 CPU)

Optional in runtimes/vulkan-win-x64
  whisper.dll, ggml-whisper.dll, ggml-base-whisper.dll, ggml-cpu-whisper.dll,
  ggml-vulkan-whisper.dll (Whisper.net.Runtime.Vulkan 1.9.1)
  Copy all five DLLs from that NuGet package's build/win-x64 directory. Keep
  the CPU files above in place. Omit the entire Vulkan folder for a CPU build.
  Only the verified set ships. A partial or mismatched set stops packaging.

In Notices
  ONNX-LICENSE.txt, ONNX-ThirdPartyNotices.txt, Whisper.net-LICENSE.txt,
  MIT.txt, OpenBLAS-LAPACK.txt, libwinpthread.txt

With --models English, add veya-english-int8.zip and VEYA-NOTICE.txt at the root.
Bilingual also needs veya-multilingual-int8.zip and VEYA-LANGUAGES-NOTICE.txt.
None packages the native libraries without either checkpoint.

For all paths and SHA-256 digests, including optional Vulkan files, run
this command from windows.

  cargo run --offline --locked --release --manifest-path Pack/Cargo.toml -- pins --models Bilingual

Use a trusted Windows package with these files under Glide/runtime/.
The GitHub source archive does not include the runtime. To populate a new
cache directory once, run this command from windows.

  cargo run --offline --locked --release --manifest-path Pack/Cargo.toml -- import --import <archive> --deps <new-directory> --models Bilingual

See ../README.md for full build prerequisites. Packaging checks each copied
file and the four model files inside each requested ZIP, then builds current
notices.
