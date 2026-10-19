# Why calling links against a locally-built BoringSSL

## The symptom

Calls reached `call state: (Connected)` cleanly on our side -- offer,
answer, ICE, all clean, direct Wi-Fi route, continuous mic capture -- but a
real Signal iOS client never confirmed the connection and kept ringing for
9-14 seconds before giving up with `RemoteHangup`. Wiring up WebRTC's own
internal logging (`ringrtc::webrtc::logging::set_logger` +
`tracing_log::LogTracer`, see `init_webrtc_logging()` in
`whisperfish/src/worker/client/call.rs`) surfaced the actual cause:

    (srtp_session.cc:279): Failed to unprotect SRTCP packet, err=7
    (srtp_session.cc:254): Failed to unprotect SRTP packet, err=7, previous failure count: 0

libsrtp error 7 is a key/authentication mismatch. The DTLS-SRTP handshake
completes and both sides call it "connected," but the derived keys don't
match, so nothing decrypts on either end -- exactly why the caller never
sees audio and just keeps ringing.

## What it isn't

RingRTC's prebuilt `libwebrtc.a` bundles no crypto of its own (confirmed
with `nm`: every `SSL_*`/`EVP_*` symbol, including `SSL_export_keying_material`,
`SSL_get_selected_srtp_profile`, `SSL_CTX_set_tlsext_use_srtp`, is `U`
(undefined)) and requires `ringrtc`'s `system_ssl` feature, whose
`build.rs` just does `cargo:rustc-link-lib=ssl` / `=crypto` and lets the
linker's native-library search resolve them.

The first hypothesis was an OpenSSL-version ABI mismatch: `libwebrtc.a`
ships in two variants, one compiled against OpenSSL 1.1.1's API, one
against 3.2.2's (`ringrtc`'s own `build.rs` comment: "these differ in
ABI"), and this project was building with the 3.2.2 variant while Sailfish
ships system OpenSSL 1.1.1v. Switching `whisperfish/build.rs` /
`rpm/harbour-sextant.spec`'s `OUTPUT_DIR` to the matching 1.1.1 variant
seemed like the obvious cheap fix -- but it failed to *link at all*:

    ld: libwebrtc.a(openssl_utility.o): undefined reference to symbol 'SSL_get_peer_certificate@@OPENSSL_1_1_0'
    ld: /usr/lib64/libssl.so.1.1: error adding symbols: DSO missing from command line

Chasing that down turned up something more important than the link error
itself: this project *also* builds a vendored OpenSSL 3.6.2 from source
(via `openssl-sys`, pulled in by `libsqlite3-sys`'s
`bundled-sqlcipher-vendored-openssl` feature, for SQLCipher). That
vendored build's `-L` search directory happens to reach the linker before
Sailfish's system `/usr/lib64`, and its static `libssl.a`/`libcrypto.a`
were *already* silently satisfying every OpenSSL symbol the 3.2.2-compiled
`libwebrtc.a` needed -- so `system_ssl` was never actually linking against
Sailfish's system OpenSSL 1.1.1 at all. It was linking against this
project's own vendored OpenSSL 3.6.2, and OpenSSL's 3.x series guarantees
ABI stability across minor releases, so 3.2.2-compiled code calling into a
3.6.2 build is safe. (The 1.1.1 experiment only broke because forcing the
*system* library exposed a separate, pre-existing bug: that vendored `-L`
directory's static archives can't satisfy a *shared* library's own
`DT_NEEDED` chain -- see `rpm/harbour-sextant.spec`'s "currently no way to
link against our vendored openssl" comment, which already knew about
this.)

That matters because it rules out an OpenSSL-version mismatch as the cause
of the SRTP failures: the calls that failed were already linked against a
single, internally-consistent, ABI-compatible OpenSSL 3.x build the whole
time. The remaining, much better-supported explanation is that real Signal
clients use Google's **BoringSSL**, not OpenSSL, and the two have
historically diverged in DTLS extension / key-export behavior in ways
that don't always interoperate cleanly -- even though both are spec-
compliant TLS/DTLS implementations individually.

## The fix

Cross-compile BoringSSL for aarch64 and make `ringrtc`'s `-lssl`/`-lcrypto`
resolve to it instead of whichever OpenSSL wins the ambient linker search.

`build-boringssl.sh` (repo root) does the cross-compile, inside the same
Sailfish SDK CI Docker image (`registry.gitlab.com/whisperfish/sailo-rs/
rust-aarch64-5.0.0.43`) the rest of the project builds in, using its real
`aarch64-meego-linux-gnu` GCC 10.3.1 cross-toolchain directly (CMake +
Ninja, `OPENSSL_NO_ASM=1` -- a one-off build doesn't need the
perlasm-generated NEON/crypto-extension paths, and skipping them avoids an
entire class of cross-arch assembly-correctness risk). Output goes in
`boringssl/aarch64-unknown-linux-gnu/lib/{libcrypto.a,libssl.a}` (gitignored
-- ~55MB of prebuilt static archives don't belong in git; rebuild with the
script when needed, the same way `ringrtc/`'s prebuilt `libwebrtc.a` is
fetched rather than committed).

Two non-obvious things about *why* the build script looks the way it does:

- The raw cross-`gcc` only produces valid target code inside an `sb2`
  session: outside of one, its internal `as`/`ld` calls resolve to the
  container's *native* i486 binutils instead of the aarch64 ones bundled
  alongside it (`as -EL ...` fails with "unrecognized option", and `as -v`
  reports itself as `i486-meego-linux`). But `cmake`/`ninja` themselves
  can't run *inside* an `sb2` session either: `sb2`'s path-mapping hides
  `/tmp` and the natively zypper-installed `cmake`/`ninja` binaries, and
  only lets a handful of prefixes (like `$HOME`) through untranslated. So
  `cmake`/`ninja` run natively, and only the actual `cc`/`c++` compiler
  invocations get shelled out through tiny `sb2 -t SailfishOS-5.0.0.43-
  aarch64 --` wrapper scripts.
- Getting our BoringSSL archives to actually *win* `-lssl`/`-lcrypto` over
  the vendored OpenSSL is not a matter of "put our `-L` first": Cargo
  assembles the final link command's native `-L`/`-l` flags from every
  build script's own emitted directives, in whatever order those build
  scripts happen to finish (they run concurrently), which is not a
  property you can reliably control from any *one* build script -- ours or
  ringrtc's. `RUSTFLAGS`-derived `-L` paths, by contrast, are baked into
  the base `rustc` invocation *before* Cargo appends any build-script
  output, so they always win the search regardless of that race. That's
  wired up by appending to `RUSTFLAGS` in `rpm/harbour-sextant.spec`,
  pointing at this directory. (It was first done via
  `CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS`, which silently did
  nothing: the spec always sets `RUSTFLAGS` on aarch64, and when it's set
  Cargo ignores the per-target variable entirely. So the BoringSSL calling
  test described above was most likely still linked against the vendored
  OpenSSL, and doesn't actually rule BoringSSL in or out.)

The same build also serves libsignal-net's `boring-sys` (phone-number lookup
over CDSI, via libsignal-service's `cdsi` feature) through `BORING_BSSL_PATH`.
boring-sys generates its Rust bindings from `include/`, so this has to be the
exact BoringSSL commit its `deps/boringssl` submodule pins, with its
`boring-pq.patch` applied -- `build-boringssl.sh` does both. Rebuild it
whenever the `boring` git tag in `Cargo.lock` moves.

To rebuild:

    docker run --rm \
      -v /usr/lib/golang:/usr/lib/golang:ro \
      -v $(pwd)/boringssl/aarch64-unknown-linux-gnu:/out \
      -v $(pwd):/src:ro \
      -v ~/.cargo/git/checkouts/boring-*/<rev>/boring-sys/patches:/patches:ro \
      registry.gitlab.com/whisperfish/sailo-rs/rust-aarch64-5.0.0.43:latest \
      bash -c 'export PATH=$PATH:/usr/lib/golang/bin; bash /src/build-boringssl.sh'

(cmake/ninja get installed via zypper automatically; Go must be bind-mounted
in from the host since it isn't packaged for this image.)
