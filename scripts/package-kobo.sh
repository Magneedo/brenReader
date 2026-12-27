#!/bin/sh
# Builds dist/brenreader-VERSION-kobo.zip, to be unpacked onto the drive of a
# Kobo Libra Colour. Needs Rust with the target below, clang, lld, make,
# libclang, Python, curl, and in $SYSROOT the headers of musl and Linux for
# armv7 (Alpine's packages musl-dev and linux-headers, unpacked).
set -eu
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml)
target=armv7-unknown-linux-musleabihf
words=english-wordnet-2025.xml.gz
sum=9ca6d1dcb75f822fdd66617f7d9da48142ace38dd544d6ad5e2feca1674ad3fe

export CC_armv7_unknown_linux_musleabihf=clang CXX_armv7_unknown_linux_musleabihf=clang++
export AR_armv7_unknown_linux_musleabihf=llvm-ar LD="ld.lld -m armelf_linux_eabi"
flags="--target=armv7a-linux-musleabihf --sysroot=$SYSROOT -isystem $SYSROOT/include"
export CFLAGS_armv7_unknown_linux_musleabihf="$flags -mcpu=cortex-a53 -mfpu=neon-fp-armv8 -mthumb"
export CXXFLAGS_armv7_unknown_linux_musleabihf="$CFLAGS_armv7_unknown_linux_musleabihf"
export BINDGEN_EXTRA_CLANG_ARGS_armv7_unknown_linux_musleabihf="$flags -mfloat-abi=hard"
export CARGO_TARGET_ARMV7_UNKNOWN_LINUX_MUSLEABIHF_LINKER=rust-lld
cargo build --locked --profile kobo --features kobo --bin brenreader-kobo --target $target

folder=build/kobo
rm -rf $folder
home=$folder/.adds/brenreader
mkdir -p $home $folder/.kobo dist
cp "${CARGO_TARGET_DIR:-target}/$target/kobo/brenreader-kobo" LICENSE $home/
if ! [ -f build/$words ]; then
    curl -fL -o build/$words.new https://en-word.net/static/$words
    echo "$sum  build/$words.new" | sha256sum -c
    mv build/$words.new build/$words
fi
scripts/dictionary.py build/$words $home/english.dict
{
    scripts/licenses.py $target --features kobo
    cat kobo/licenses.txt
} > $home/licenses.txt
# Kobo's updater unpacks this one over the system: only files, no folders.
tar -C kobo --owner=0 --group=0 --mode=0644 \
    --transform 's,^99,etc/udev/rules.d/99,;s,^hook,usr/local/brenreader/hook,;s,^start,usr/local/brenreader/start.new,' \
    -czf $folder/.kobo/KoboRoot.tgz 99-brenreader.rules start hook
python3 -c 'import shutil, sys; shutil.make_archive(sys.argv[1], "zip", sys.argv[2])' "dist/brenreader-$version-kobo" $folder
ls -l "dist/brenreader-$version-kobo.zip"
