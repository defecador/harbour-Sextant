# Why this crate is patched

Upstream `symphonia-adapter-libopus` defaults to `features = ["bundled"]`,
which builds its own copy of Opus from source (via `opusic-sys`) and links
it **statically**. `rustlegraph` (used for voice-message waveforms) depends
on this crate without disabling that default, and Cargo features are
additive across a workspace — nothing whisperfish itself declares can
un-request a feature another crate in the graph turns on.

That second, independently-built, statically-linked copy of Opus collides
with RingRTC's own vendored, statically-linked copy inside `libwebrtc.a`.
Opus's internal CELT helpers (e.g. `quant_fine_energy`) are real C-linkage
global symbols (not `static`), used across Opus's own source files, but not
part of its installed public API. With two static copies of them in one
executable, the linker keeps only one definition, and calls compiled
against the *other* copy's ABI land on it — a segfault, not a link error,
because both copies define the symbol validly, just incompatibly. Confirmed
on-device with `gdb`: WebRTC's `celt_encode_with_ec`
(`ringrtc/opus/src/celt/celt_encoder.c`) resolving into `opusic-sys`'s
`quant_fine_energy` (`opusic-sys-0.7.3/opus/celt/quant_bands.c`), with
garbage arguments (`C=-1431655766` — `0xAAAAAAAA`, an uninitialized-memory
pattern) — the SIGSEGV happens on the very first frame RingRTC's audio
encoder thread tries to encode, immediately after a call connects.

The only change here is `default = []` instead of `default = ["bundled"]`.
`opusic-sys` already declares `default-features = false` on its own
dependency edge from this crate, and its build script's non-bundled path
already defaults to *dynamic* linking (`OPUS_LIB_STATIC` unset →
`LinkMode::Dynamic`) — so this alone is enough to make it link against the
system's `libopus.so` instead of building and statically embedding a
second copy.

That's safe, not just less risky: a properly built shared library hides
its internal symbols from its own dynamic symbol table (verified with
`objdump -T` against the Sailfish OS target's `libopus.so.0` — only the 96
public `opus_*` API functions are exported; `quant_fine_energy` and
`celt_encode_with_ec` are not in there at all). So there is no longer a
second global definition to collide with anywhere in the program image.

Needs `opus-devel` available wherever this is built (present in the
Sailfish OS SDK's own `jolla` repo for the aarch64 target as of
2026-09-25 — added as a `BuildRequires` in `rpm/harbour-sextant.spec`).

Delete this vendor directory and the `[patch.crates-io]` entry in the
workspace `Cargo.toml` if upstream ever ships a `default-features = false`
option of its own (or drops the bundling default).
