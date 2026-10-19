# boring-sys, for a prefixed BoringSSL

This is `boring-sys` signal-v5.0.2 (what libsignal-net uses for phone-number
lookup over CDSI), changed in two places in `build/main.rs`. Nothing else
differs, apart from the trimmed `Cargo.toml` and the dropped BoringSSL sources.

Sextant's binary already links OpenSSL (SQLCipher's vendored copy, and the
prebuilt libwebrtc used for calling, which calls OpenSSL's `SSL_CTX_ctrl` that
BoringSSL doesn't have). BoringSSL defines the same function names, so the two
can't share a binary. `build-boringssl.sh` therefore builds BoringSSL with
`BORINGSSL_PREFIX=sextant`, which renames every exported symbol
(`sextant_SSL_new`, ...) and names the archives `libsextant_bssl_crypto.a` /
`libsextant_bssl_ssl.a`. This crate is changed to match:

1. it links those archives rather than `crypto` and `ssl`, and
2. it defines `BORINGSSL_PREFIX` when generating bindings, then strips the
   prefix from the generated Rust names (keeping the prefixed link name), so
   the `boring` crate above it needs no changes.

It is used through `[patch]` in the workspace `Cargo.toml`, together with
`BORING_BSSL_PATH` pointing at the build's output. Rebuild both together when
the `boring` tag in `Cargo.lock` changes.
