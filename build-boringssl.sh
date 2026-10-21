#!/bin/bash
# Cross-compiles BoringSSL's libcrypto.a/libssl.a for aarch64 Sailfish OS, to
# replace ringrtc's `system_ssl` feature (which otherwise links against
# whatever OpenSSL happens to win the linker's native-library search -- see
# boringssl/WHY-BORINGSSL.md for the full story).
#
# Must run inside the Sailfish SDK's CI build image, which ships the real
# aarch64-meego-linux-gnu cross-toolchain and matching sysroot:
#
#   docker pull registry.gitlab.com/whisperfish/sailo-rs/rust-aarch64-5.0.0.43:latest
#   docker run --rm \
#     -v /path/to/a/go/installation:/usr/lib/golang:ro \
#     -v $(pwd):/out \
#     -v /path/to/this/repo:/src:ro \
#     registry.gitlab.com/whisperfish/sailo-rs/rust-aarch64-5.0.0.43:latest \
#     bash -c 'cp /src/build-boringssl.sh /tmp/ && bash /tmp/build-boringssl.sh'
#
# cmake/ninja get installed via zypper if missing; Go must be bind-mounted in
# (checked via `go version`) since it's not packaged for this image. Output
# lands in /out/{lib,include} -- copy that tree to boringssl/aarch64-unknown-linux-gnu/.
#
# The same build also serves libsignal-net's `boring-sys` (pulled in by
# libsignal-service's `cdsi` feature, for phone-number lookup), via
# BORING_BSSL_PATH in harbour-sextant.spec. boring-sys generates its Rust
# bindings from these headers, so the source must be the exact commit its
# `deps/boringssl` submodule pins, with its always-applied boring-pq.patch on
# top. Mount boring-sys's patches/ directory at /patches:
#
#     -v ~/.cargo/git/checkouts/boring-*/<rev>/boring-sys/patches:/patches:ro
set -e
echo "=== started $(date -Is) ==="

# ARCH=aarch64 (default) or armv7hl; run it in the matching SDK image
# (rust-aarch64-5.0.0.43 / rust-armv7hl-5.0.0.43).
ARCH=${ARCH:-aarch64}
case "$ARCH" in
  aarch64)
    TRIPLE=aarch64-meego-linux-gnu
    CMAKE_PROCESSOR=aarch64
    ARCH_FLAGS="-march=armv8-a+crypto+fp+simd+sha2"  # as the spec's CFLAGS_aarch64
    ;;
  armv7hl)
    TRIPLE=armv7hl-meego-linux-gnueabi
    CMAKE_PROCESSOR=arm
    ARCH_FLAGS=""  # the compiler already defaults to ARMv7 + NEON + hard float
    ;;
  *) echo "unknown ARCH $ARCH" >&2; exit 1 ;;
esac
CROSS=/srv/mer/toolings/SailfishOS-5.0.0.43/opt/cross/bin
SYSROOT=/srv/mer/targets/SailfishOS-5.0.0.43-$ARCH
SB2_TARGET=SailfishOS-5.0.0.43-$ARCH

git config --global --add safe.directory '*'

echo "=== toolchain check ==="
"$CROSS/$TRIPLE-gcc" --version | head -1
go version
sudo zypper --non-interactive install -y cmake ninja 2>&1 | tail -5
cmake --version | head -1
ninja --version

# boring-sys signal-v5.0.2's deps/boringssl submodule.
BORINGSSL_COMMIT=${BORINGSSL_COMMIT:-91a66a59b6c1435120ff83e245d7719411294386}

WORK=$HOME/boringssl-work
SRC="$WORK/src"
if [ ! -d "$SRC/.git" ]; then
  echo "=== cloning boringssl ==="
  git init -q "$SRC"
  git -C "$SRC" remote add origin https://boringssl.googlesource.com/boringssl
fi
cd "$SRC"
git fetch -q --depth 1 origin "$BORINGSSL_COMMIT"
git checkout -q --force FETCH_HEAD
git clean -qfdx
git log --oneline -1
echo "=== applying boring-pq.patch ==="
git apply -v --whitespace=fix /patches/boring-pq.patch

# The raw cross-gcc only produces valid target code inside an sb2 session:
# outside of one, its internal `as`/`ld` invocations resolve to the
# container's native i486 binutils instead of the aarch64 ones bundled
# alongside it (`as -EL ...` failing with "unrecognized option", and `as -v`
# reporting itself as "i486-meego-linux"). But running cmake/ninja themselves
# *inside* an sb2 session breaks in the other direction: sb2's path-mapping
# hides /tmp and the natively-installed ninja/cmake binaries, and refuses to
# see files outside a few allow-listed prefixes (like $HOME). So cmake/ninja
# stay native, and only the actual compiler calls get sb2-wrapped.
mkdir -p "$WORK/sb2-wrappers"
cat > "$WORK/sb2-wrappers/cc" <<WRAP
#!/bin/sh
exec sb2 -t $SB2_TARGET -- $CROSS/$TRIPLE-gcc "\$@"
WRAP
cat > "$WORK/sb2-wrappers/c++" <<WRAP
#!/bin/sh
exec sb2 -t $SB2_TARGET -- $CROSS/$TRIPLE-g++ "\$@"
WRAP
chmod +x "$WORK/sb2-wrappers/cc" "$WORK/sb2-wrappers/c++"

cat > "$WORK/toolchain.cmake" <<EOF
set(CMAKE_SYSTEM_NAME Linux)
set(CMAKE_SYSTEM_PROCESSOR $CMAKE_PROCESSOR)
set(CMAKE_C_COMPILER $WORK/sb2-wrappers/cc)
set(CMAKE_CXX_COMPILER $WORK/sb2-wrappers/c++)
set(CMAKE_AR $CROSS/$TRIPLE-ar)
set(CMAKE_RANLIB $CROSS/$TRIPLE-ranlib)
set(CMAKE_SYSROOT $SYSROOT)
set(CMAKE_FIND_ROOT_PATH $SYSROOT)
set(CMAKE_FIND_ROOT_PATH_MODE_PROGRAM NEVER)
set(CMAKE_FIND_ROOT_PATH_MODE_LIBRARY ONLY)
set(CMAKE_FIND_ROOT_PATH_MODE_INCLUDE ONLY)
# Matches the -march flags the rest of the project builds with (see
# harbour-sextant.spec's CFLAGS_aarch64_unknown_linux_gnu). Not load-bearing
# for correctness since OPENSSL_NO_ASM disables the perlasm-generated
# NEON/crypto-extension code paths, but keeps codegen consistent.
set(CMAKE_C_FLAGS_INIT "$ARCH_FLAGS")
set(CMAKE_CXX_FLAGS_INIT "$ARCH_FLAGS")
EOF

# BoringSSL's function names collide with OpenSSL's, which this binary also
# links (SQLCipher's vendored OpenSSL, and ringrtc's libwebrtc, which needs
# OpenSSL's SSL_CTX_ctrl). So BoringSSL is built twice: once as-is, to list its
# exported symbols, and again with every one of them prefixed. patches/boring-sys
# declares the prefixed names to Rust (see its README).
PREFIX=sextant

configure_and_build() {
  # $1: build dir, remaining args: extra cmake flags
  local dir=$1; shift
  rm -rf "$dir"; mkdir -p "$dir"; cd "$dir"
  # OPENSSL_NO_ASM: skips the perlasm-generated NEON/crypto-extension
  # assembly. A call's crypto workload doesn't need it, and it sidesteps a
  # class of cross-arch assembly-correctness risk for a one-off build. It also
  # means there are no assembly symbols to prefix.
  # PIC: the archives end up inside a position-independent executable.
  cmake -GNinja \
    -DCMAKE_TOOLCHAIN_FILE="$WORK/toolchain.cmake" \
    -DCMAKE_BUILD_TYPE=Release \
    -DOPENSSL_NO_ASM=1 \
    -DBUILD_TESTING=0 \
    -DCMAKE_POSITION_INDEPENDENT_CODE=ON \
    "$@" \
    "$SRC"
  ninja crypto ssl
}

echo "=== pass 1: plain build, to list symbols ==="
configure_and_build "$WORK/build-plain"
(cd "$SRC" && go run util/read_symbols.go -out "$WORK/symbols.txt" "$WORK/build-plain/libcrypto.a" "$WORK/build-plain/libssl.a")
wc -l "$WORK/symbols.txt"

echo "=== pass 2: build with prefix $PREFIX ==="
configure_and_build "$WORK/build" -DBORINGSSL_PREFIX=$PREFIX -DBORINGSSL_PREFIX_SYMBOLS="$WORK/symbols.txt"

echo "=== output ==="
cd "$WORK/build"
ls -la libcrypto.a libssl.a symbol_prefix_include/
# The archives get distinct names so that the linker's search by name (-l) can
# never confuse them with OpenSSL's libcrypto.a/libssl.a.
rm -rf /out/lib /out/include
mkdir -p /out/lib
cp -v libcrypto.a /out/lib/lib${PREFIX}_bssl_crypto.a
cp -v libssl.a /out/lib/lib${PREFIX}_bssl_ssl.a
cp -r "$SRC/include" /out/include
# base.h includes <boringssl_prefix_symbols.h> when BORINGSSL_PREFIX is set.
cp symbol_prefix_include/boringssl_prefix_symbols*.* /out/include/
nm /out/lib/lib${PREFIX}_bssl_ssl.a 2>/dev/null | grep -c " T ${PREFIX}_SSL_new" || true
echo "=== finished $(date -Is) rc=0 ==="
