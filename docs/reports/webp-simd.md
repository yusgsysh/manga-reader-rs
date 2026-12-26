# WebP codec backends

_Maintained implementation note; numbers are reproducible from the CI native
runtime job rather than stale benchmark snapshots._

The Rust backend resolves one WebP codec at startup in `src/webpcodec.rs`:

| Backend | Implementation | Selection |
|---------|----------------|-----------|
| `libwebp` | Safe binding from the `webp` crate over libwebp (vendored C sources compiled by `libwebp-sys`, statically linked) | `auto` and `libwebp` in default builds |
| `rust` | Pure-Rust `image-webp` crate | `auto` and `rust` in a `pureonly` build |

## Startup behaviour

`WEBP_BACKEND` accepts `auto` (default), `libwebp`, and `rust`. The default
Cargo feature `native-webp` links the `webp` crate; the Dockerfile's
`PURE_WEBP_BUILD=1` build arg uses `--no-default-features --features pureonly`
instead, omitting the native binding entirely. The runtime image needs no
system libwebp packages or loader symlinks in either case.

- `auto` and `libwebp` in a default build run the libwebp lossless (VP8L)
  encode/decode round-trip self-test and log `WebP backend: libwebp` at info
  level with `binding: webp`, library and architecture.
- `libwebp` in a `pureonly` build fails startup with a non-zero exit code and
  an explanatory log.
- `auto` in a `pureonly` build logs a warning `WebP backend: rust` with
  `reason: built with pureonly feature` and continues on `image-webp`.
- `rust` on a default build fails startup; in a `pureonly` build it succeeds
  and logs `WebP backend: rust` with the same reason.
- A failed startup round trip is fatal in both backends; the codec never
  silently switches backends after startup.

## SIMD

libwebp selects SSE2, SSE4.1, AVX2 or NEON internally based on the library build
and runtime CPU. The pure-Rust backend is scalar. Native does not guarantee a
specific instruction set; inspect the startup log and the runtime image
assertions in `.github/workflows/ci.yml`.
