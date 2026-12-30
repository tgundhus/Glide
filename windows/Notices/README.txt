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

In Notices
  ONNX-LICENSE.txt, ONNX-ThirdPartyNotices.txt, Whisper.net-LICENSE.txt,
  MIT.txt, OpenBLAS-LAPACK.txt, libwinpthread.txt

With --models English, add veya-english-int8.zip and VEYA-NOTICE.txt at the root.
Bilingual also needs veya-multilingual-int8.zip and VEYA-LANGUAGES-NOTICE.txt.
None packages the native libraries without either checkpoint.

For the paths and SHA-256 digests, run this command from windows.

  cargo run --offline --locked --release --manifest-path Pack/Cargo.toml -- pins --models Bilingual

To seed a fresh directory from the native beta 43 ZIP, use the same Cargo
command with import --import <archive> --deps <new-directory>. Later builds
need only the verified files, the Rust toolchain with rust-docs and the locked
Cargo dependencies available offline. Packaging checks each copied file and
the four model files inside each requested ZIP, then builds current notices.
