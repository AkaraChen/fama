# fama-dart

Dart formatting for fama using **real `dart_style`**, with two platform-selected
in-process backends — no sidecar process, no temp files, and no Dart SDK needed
at build or runtime.

## Backends

| Target platforms | Backend | Parallelism | `.wasmu` sidecar |
| --- | --- | --- | --- |
| `linux-x64` (GNU), `linux-arm64` (GNU), `macos-arm64` | Native `medz/dartc` AOT static library (`libdartfmt.a`) | Single-file FFI + multi-core `Isolate.run` batched FFI (`supports_batch() == true`, `batch_is_parallel() == true`) | None (`precompile()` returns `None`) |
| Windows (`x86_64-pc-windows-gnu`) & other targets (e.g. `musl`, `x86_64-apple-darwin`) | `dart2wasm` + `wasmtime` (`wasm/dart_fmt.wasm.zst`) | Per-thread `wasmtime::Store` reuse across Rayon workers | `dart_fmt-<sha256-prefix>.wasmu` |

## Native `medz/dartc` Architecture (Unix)

The Dart wrapper in `native-src/` pins `dart_style: ^3.1.0` and `dartc: ^0.6.0`
and exports two C-ABI functions via `@Export`:

- `fama_dart_format(src_ptr, src_len, page_width, use_crlf, out_ptr, out_len) -> i64`
  Formats a single UTF-8 Dart buffer directly on the calling isolate with zero
  isolate spawn overhead. Returns `0` on success (formatted UTF-8 in a
  `malloc`'d buffer) or `1` on error (error message in a `malloc`'d buffer),
  freed by Rust via `libc::free`.
- `fama_dart_format_batch(src_ptrs, src_lens, count, page_width, use_crlf, out_ptrs, out_lens, out_statuses) -> i64`
  Formats a batch in parallel across up to `Platform.numberOfProcessors` OS
  threads via `Isolate.run`, using greedy LPT (longest processing time first)
  work distribution by byte length and strict per-slot error isolation (with a
  zero-allocation fast path for unchanged files). Because `dartc`'s `@Export`
  `_leave()` drains the Dart event loop before unlocking and returning to C,
  all worker isolates complete cleanly before Rust reads the output arrays, and
  each worker isolate releases its entire heap on exit.

Vendored zstd-compressed static archives live in `native/`:

- `native/libdartfmt-linux_x64.a.zst`
- `native/libdartfmt-linux_arm64.a.zst`
- `native/libdartfmt-macos_arm64.a.zst`

At `cargo build` time, `build.rs` decompresses only the archive matching the
target triple into `$OUT_DIR/libdartfmt.a` using `ruzstd` and emits the
required static and system link flags (`m`, `pthread`, `dl` on Linux; `System`
on macOS). On native targets, `wasmtime`, `fama-wasm`, `fancy-regex`, and
`wasm/dart_fmt.wasm.zst` are completely compiled out.

### Rebuilding the native static libraries

Only needed when upgrading `dart_style` or `dartc`. Requires **Dart SDK >= 3.14**
and `zstd`; `dartc` cross-compiles all three targets from a single host:

```bash
cd formatters/dart
./build-native.sh
```

## WASM Fallback Architecture (Windows & other targets)

On platforms not yet supported by `medz/dartc`, `fama-dart` falls back to
[wasm-fmt/dart_fmt](https://github.com/wasm-fmt/dart_fmt) compiled with
**dart2wasm** and hosted in-process on **wasmtime** (Cranelift JIT).

The module is built with js-string builtins and the dart2wasm js-interop
runtime, which normally requires a JavaScript engine to host. Without one,
`src/wasm.rs`, `src/jsval.rs`, and `src/shims.rs` supply three pieces:

| Import surface | What it is | How it's hosted |
| --- | --- | --- |
| ~4200 `(import "" "<content>" (global (ref extern)))` | Constant strings, one global per literal (import name = string content) | Created per instantiation in `wasm.rs` as `ExternRef` globals |
| `wasm:js-string::*` (9 functions) | The WebAssembly js-string builtins | Implemented natively over UTF-16 strings in `shims.rs` |
| `dart2wasm::*` (single-letter names) | dart2wasm's js-interop runtime helpers (property access, closures wrapped for JS, RegExp, string ops not in js-string builtins) | Implemented over a small `JsVal` Rust model (strings, objects, arrays, functions, regexes) in `shims.rs` |

### Rebuilding the WASM module

Requires **Dart SDK >= 3.14** (standard `try_table` exception handling):

```bash
cd formatters/dart
./build-wasm.sh
```

Release CI on Windows runs `fama --precompile <dir>`, producing
`dart_fmt-<sha256-prefix>.wasmu` next to `fama.exe`.
