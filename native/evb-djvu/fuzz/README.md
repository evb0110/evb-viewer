# DjVu container fuzzing

Run from `native/evb-djvu` with nightly Rust and cargo-fuzz. Use a disposable
corpus directory seeded with copies of the DjVu fixtures. The target opens
the container and reads its index without granting filesystem access.

```sh
cargo +nightly fuzz run container "$corpus"
```

On macOS, both the viewer and djvu-rs also produce shared libraries. Their
instrumentation refers to sanitizer coverage hooks supplied by the final
fuzzer executable. For a coverage-only smoke run, let dyld resolve them there.

```sh
RUSTFLAGS="-C link-arg=-Wl,-undefined,dynamic_lookup" cargo +nightly fuzz run --dev --sanitizer none container "$corpus" -- -runs=1500
```
