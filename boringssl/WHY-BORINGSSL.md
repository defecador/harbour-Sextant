# Why there is a locally-built, prefixed BoringSSL

## What it is for

Phone-number lookup ("New conversation" -> enter or pick a number). Signal's
contact discovery service (CDSI) is reached through `libsignal-net`, which
needs BoringSSL (via `boring-sys`). That comes in through
`libsignal-service`'s `cdsi` feature, enabled in `whisperfish/Cargo.toml`.

It is **not** used for calling. See "Calling" below.

## The problem it solves

Sextant's binary already links OpenSSL:

- SQLCipher's vendored OpenSSL (`libsqlite3-sys`, `bundled-sqlcipher-vendored-openssl`)
- with `--with calling`, ringrtc's `system_ssl` feature: the prebuilt
  `libwebrtc.a` calls OpenSSL functions BoringSSL does not have
  (`SSL_CTX_ctrl`, ...).

BoringSSL defines the same function names as OpenSSL, so the two cannot share
a binary: the linker picks one set for everybody. Linking them together
failed on exactly that (`SSL_CTX_ctrl@@OPENSSL_1_1_0` undefined), and, worse,
could have silently pointed SQLCipher at BoringSSL.

## How

1. `build-boringssl.sh` cross-compiles BoringSSL (aarch64 or armv7hl, via
   `ARCH=`) in the Sailfish SDK image, twice: once as-is to list its exported
   symbols (`util/read_symbols.go`), then again with `BORINGSSL_PREFIX=sextant`
   so every one of them becomes `sextant_<name>`. The archives are renamed
   `libsextant_bssl_crypto.a` / `libsextant_bssl_ssl.a`, so a `-lcrypto`/`-lssl`
   can never resolve to them. It is built as PIC (it ends up in a PIE), with
   `OPENSSL_NO_ASM`, from the commit and patch `boring-sys` pins (see the
   script's header).
2. `patches/boring-sys/` is a copy of `boring-sys` signal-v5.0.2, used through
   `[patch]` in the workspace `Cargo.toml`. It links the renamed archives and
   defines `BORINGSSL_PREFIX` for bindgen, stripping the prefix from the
   generated Rust names, so nothing above it changes.
3. `rpm/harbour-sextant.spec` points `BORING_BSSL_PATH` at the output
   (`boringssl/<rust target triple>/`), and passes bindgen a libclang
   (`libclang_path`, see below) and a `protoc` wrapper (`shim_path`).

The output is gitignored (`boringssl/`, ~45 MB per arch); only this file is
tracked. Rebuild whenever the `boring` tag in `Cargo.lock` moves.

## Things in the build environment that bit

- `cmake`/`ninja` can't run inside sb2; they run natively and only the compiler
  calls are wrapped in `sb2` (see the script).
- bindgen (a 32-bit build tool under sb2) needs the SDK *tooling's* libclang and
  libLLVM. sb2 can stat but not list directories under `/srv/mer/toolings`, so
  they are copied to a plain directory and given via `--define "libclang_path"`.
- `libsignal-svrb`'s build script looks `protoc` up on `PATH`, and does not
  find `/usr/bin/protoc` (a symlink) from inside sb2; a one-line wrapper script
  in its own directory (`--define "shim_path"`) does.
- Cargo does not notice that the archives (bundled into boring-sys's rlib)
  changed; delete the cached `boring-sys-*` build when they do.
- Parallel jobs deadlock the SDK's sb2; build with one job.

## Calling

An earlier version of this file said calls should use BoringSSL, and that
the OpenSSL-vs-BoringSSL difference might explain the SRTP key mismatch with
real Signal clients. Both were wrong:

- ringrtc's prebuilt `libwebrtc.a` needs OpenSSL (`SSL_CTX_ctrl`); it can't link
  against BoringSSL at all. The earlier "BoringSSL calling test" had silently
  linked OpenSSL (the `CARGO_TARGET_<triple>_RUSTFLAGS` it relied on is ignored
  whenever `RUSTFLAGS` is set, which the spec always does).
- Signal's 1:1 calling does not derive SRTP keys from DTLS anyway; it uses its own
  X25519 + HKDF over the identity keys.

So the SRTP mismatch is still unexplained and still points at the stale
prebuilt WebRTC; see the project notes.
