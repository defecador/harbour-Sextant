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

CROSS=/srv/mer/toolings/SailfishOS-5.0.0.43/opt/cross/bin
SYSROOT=/srv/mer/targets/SailfishOS-5.0.0.43-aarch64
SB2_TARGET=SailfishOS-5.0.0.43-aarch64

git config --global --add safe.directory '*'

echo "=== toolchain check ==="
"$CROSS/aarch64-meego-linux-gnu-gcc" --version | head -1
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
exec sb2 -t $SB2_TARGET -- $CROSS/aarch64-meego-linux-gnu-gcc "\$@"
WRAP
cat > "$WORK/sb2-wrappers/c++" <<WRAP
#!/bin/sh
exec sb2 -t $SB2_TARGET -- $CROSS/aarch64-meego-linux-gnu-g++ "\$@"
WRAP
chmod +x "$WORK/sb2-wrappers/cc" "$WORK/sb2-wrappers/c++"

cat > "$WORK/toolchain.cmake" <<EOF
set(CMAKE_SYSTEM_NAME Linux)
set(CMAKE_SYSTEM_PROCESSOR aarch64)
set(CMAKE_C_COMPILER $WORK/sb2-wrappers/cc)
set(CMAKE_CXX_COMPILER $WORK/sb2-wrappers/c++)
set(CMAKE_AR $CROSS/aarch64-meego-linux-gnu-ar)
set(CMAKE_RANLIB $CROSS/aarch64-meego-linux-gnu-ranlib)
set(CMAKE_SYSROOT $SYSROOT)
set(CMAKE_FIND_ROOT_PATH $SYSROOT)
set(CMAKE_FIND_ROOT_PATH_MODE_PROGRAM NEVER)
set(CMAKE_FIND_ROOT_PATH_MODE_LIBRARY ONLY)
set(CMAKE_FIND_ROOT_PATH_MODE_INCLUDE ONLY)
# Matches the -march flags the rest of the project builds with (see
# harbour-sextant.spec's CFLAGS_aarch64_unknown_linux_gnu). Not load-bearing
# for correctness since OPENSSL_NO_ASM disables the perlasm-generated
# NEON/crypto-extension code paths, but keeps codegen consistent.
set(CMAKE_C_FLAGS_INIT "-march=armv8-a+crypto+fp+simd+sha2")
set(CMAKE_CXX_FLAGS_INIT "-march=armv8-a+crypto+fp+simd+sha2")
EOF

BUILD="$WORK/build"
rm -rf "$BUILD"
mkdir -p "$BUILD"
cd "$BUILD"

echo "=== cmake configure ==="
# OPENSSL_NO_ASM: skips the perlasm-generated NEON/crypto-extension assembly.
# A real call's crypto workload (SRTP key derivation once, then AES-CM/GCM
# over a modest voice bitrate) doesn't need it, and it sidesteps an entire
# class of cross-arch assembly-correctness risk for a one-off build.
cmake -GNinja \
  -DCMAKE_TOOLCHAIN_FILE="$WORK/toolchain.cmake" \
  -DCMAKE_BUILD_TYPE=Release \
  -DOPENSSL_NO_ASM=1 \
  -DBUILD_TESTING=0 \
  "$SRC"

echo "=== ninja build (crypto + ssl only) ==="
ninja crypto ssl

echo "=== output ==="
ls -la libcrypto.a libssl.a
file libcrypto.a libssl.a 2>&1 || true

mkdir -p /out/lib
cp -v libcrypto.a libssl.a /out/lib/
rm -rf /out/include
cp -r "$SRC/include" /out/include
echo "=== finished $(date -Is) rc=0 ==="
