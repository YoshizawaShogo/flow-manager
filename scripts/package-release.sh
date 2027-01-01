#!/bin/bash
# 配布用の fm-linux-x86_64.tar.gz を dist/ に作る(リリースの GitHub Actions と、手元での確認の両方で使う)。
#
# - fm: glibc を使わない静的な実行ファイル(musl)。古い Linux でもそのまま動く
# - fm-gui: 画面のライブラリ(OpenGL・X11・Wayland)を実行時に読み込むので、静的にはできない。古い glibc に
#   合わせるため、AlmaLinux 8(RHEL 8 相当、glibc 2.28)のコンテナの中で作る
#
# 必要なもの: rustup target add x86_64-unknown-linux-musl、gcc、docker か podman
set -euo pipefail
cd "$(dirname "$0")/.."

# 動かせる環境を狭めないための上限。これより新しいものが必要になったら失敗させる。
glibc_max=2.28
# あとから中身が変わらないように、版の名前ではなくダイジェストで指定する。
image=docker.io/library/almalinux@sha256:768bedc30fe0a536adb0a65d2eddb7caad364e514fbddd0ae9e026975f590342
target=x86_64-unknown-linux-musl
name=fm-linux-x86_64
engine=$(command -v docker || command -v podman)

cargo fetch --locked
# musl 用のコンパイラがなければ、ふつうの gcc で足りる(C の部分は blake3 の計算だけで、libc を使わない)。
command -v musl-gcc >/dev/null || export CC_x86_64_unknown_linux_musl=gcc
cargo build --release --locked --target "$target" -p fm-cli

# ツールチェーンと取得済みの依存だけを貸し、ソースは読み取り専用で見せる。
mkdir -p target/old-glibc
"$engine" run --rm \
    -v "$PWD":/src:ro -v "$PWD/target/old-glibc":/out \
    -v "$(rustc --print sysroot)":/toolchain:ro \
    -v "${CARGO_HOME:-$HOME/.cargo}/registry":/cargo/registry \
    "$image" bash -euc '
        dnf -q -y install gcc >/dev/null
        export PATH=/toolchain/bin:$PATH CARGO_HOME=/cargo CARGO_TARGET_DIR=/out
        cd /src
        cargo build --release --locked --offline -p fm-gui
        # コンテナの中は root なので、外の利用者が片付けられるようにする。
        chown -R --reference=/src /out 2>/dev/null || true
    '

fm=target/$target/release/fm
gui=target/old-glibc/release/fm-gui
if readelf -d "$fm" | grep -q NEEDED; then
    echo "fm is not static" >&2
    exit 1
fi
need=$(objdump -T "$gui" | grep -oE 'GLIBC_[0-9.]+' | sed 's/GLIBC_//' | sort -uV | tail -1)
if [ "$(printf '%s\n' "$need" "$glibc_max" | sort -V | tail -1)" != "$glibc_max" ]; then
    echo "fm-gui needs glibc $need, newer than $glibc_max" >&2
    exit 1
fi
echo "fm is static; fm-gui needs glibc $need or newer"

# tar にするのは、ダウンロードしても実行権限が残るようにするため。
rm -rf "dist/$name"
mkdir -p "dist/$name"
install -m 755 "$fm" "$gui" "dist/$name/"
install -m 644 LICENSE-MIT LICENSE-APACHE THIRD-PARTY-LICENSES.txt "dist/$name/"
tar -C dist --sort=name --owner=0 --group=0 --numeric-owner -czf "dist/$name.tar.gz" "$name"
ls -l "dist/$name.tar.gz"
