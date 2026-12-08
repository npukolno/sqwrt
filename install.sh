#!/bin/sh
# Installs sqwrt from its GitHub releases:
#
#   curl -fsSL https://raw.githubusercontent.com/npukolno/sqwrt/sqwrt/install.sh | sh
#
# SQWRT_VERSION=v0.8.0 installs that release instead of the latest, and
# SQWRT_INSTALL_DIR another folder than ~/.local/bin. Running it again
# replaces the sqwrt that is there.
#
# SQWRT_DOWNLOAD_URL names a folder that holds the archives in place of the
# release's, for mirrors and for testing this script.

set -eu

REPO="https://github.com/npukolno/sqwrt"

say() {
    printf 'sqwrt: %s\n' "$*"
}

fail() {
    printf 'sqwrt: %s\n' "$*" >&2
    exit 1
}

has() {
    command -v "$1" > /dev/null 2>&1
}

# The release target this machine runs.
target() {
    os=$(uname -s)
    arch=$(uname -m)
    case "$os" in
        Linux) os=unknown-linux-musl ;;
        Darwin)
            os=apple-darwin
            # A shell under Rosetta says x86_64 on Apple silicon.
            if [ "$arch" = x86_64 ] && [ "$(sysctl -n sysctl.proc_translated 2> /dev/null || true)" = 1 ]; then
                arch=arm64
            fi
            ;;
        MINGW* | MSYS* | CYGWIN* | Windows_NT)
            fail "on Windows, run in PowerShell: irm https://raw.githubusercontent.com/npukolno/sqwrt/sqwrt/install.ps1 | iex"
            ;;
        *) fail "there is no sqwrt build for $os; build it from source: cargo install --git $REPO sqwrt-cli --locked" ;;
    esac
    case "$arch" in
        x86_64 | amd64) arch=x86_64 ;;
        aarch64 | arm64) arch=aarch64 ;;
        *) fail "there is no sqwrt build for $arch on $(uname -s); build it from source: cargo install --git $REPO sqwrt-cli --locked" ;;
    esac
    echo "$arch-$os"
}

# download URL FILE
download() {
    if has curl; then
        curl -fsSL --retry 3 -o "$2" "$1" || fail "could not download $1"
    elif has wget; then
        wget -q -O "$2" "$1" || fail "could not download $1"
    else
        fail "neither curl nor wget is installed; install one of them and run this again"
    fi
}

sha256() {
    if has sha256sum; then
        sha256sum "$1" | cut -d ' ' -f 1
    elif has shasum; then
        shasum -a 256 "$1" | cut -d ' ' -f 1
    elif has openssl; then
        openssl dgst -sha256 -r "$1" | cut -d ' ' -f 1
    else
        fail "found no sha256sum, shasum or openssl to check the download with"
    fi
}

main() {
    has tar || fail "tar is needed to unpack the download"
    has curl || has wget || fail "neither curl nor wget is installed; install one of them and run this again"
    target=$(target)
    version=${SQWRT_VERSION:-latest}
    case "$version" in
        latest) base="$REPO/releases/latest/download" ;;
        v*) base="$REPO/releases/download/$version" ;;
        *) version="v$version"; base="$REPO/releases/download/$version" ;;
    esac
    base=${SQWRT_DOWNLOAD_URL:-$base}
    dir=${SQWRT_INSTALL_DIR:-$HOME/.local/bin}
    asset="sqwrt-$target.tar.gz"

    tmp=$(mktemp -d 2> /dev/null || mktemp -d -t sqwrt)
    trap 'rm -rf "$tmp"' EXIT
    trap 'exit 130' INT TERM

    say "downloading $asset ($version)"
    download "$base/$asset" "$tmp/$asset"
    download "$base/$asset.sha256" "$tmp/$asset.sha256"

    want=$(cut -d ' ' -f 1 < "$tmp/$asset.sha256" | tr 'A-F' 'a-f')
    got=$(sha256 "$tmp/$asset")
    [ -n "$want" ] || fail "$asset.sha256 is empty"
    [ "$got" = "$want" ] || fail "$asset does not match its checksum (expected $want, got $got); nothing was installed"

    tar -xzf "$tmp/$asset" -C "$tmp" || fail "could not unpack $asset"
    bin="$tmp/sqwrt-$target/sqwrt"
    [ -f "$bin" ] || fail "$asset has no sqwrt in it"

    mkdir -p "$dir" || fail "could not make $dir"
    # Copied next to the old one, then renamed over it: a running sqwrt
    # keeps its file, and a failed copy leaves the old one as it was.
    cp "$bin" "$dir/.sqwrt.new" || fail "could not write to $dir"
    chmod 755 "$dir/.sqwrt.new"
    mv -f "$dir/.sqwrt.new" "$dir/sqwrt" || fail "could not replace $dir/sqwrt"

    say "installed $("$dir/sqwrt" --version 2> /dev/null || echo sqwrt) to $dir/sqwrt"
    case ":$PATH:" in
        *":$dir:"*) say "run sqwrt to start" ;;
        *)
            say "$dir is not on your PATH; add it in your shell's startup file:"
            # shellcheck disable=SC2016 # $PATH is for the user to type.
            printf '\n    export PATH="%s:$PATH"\n\n' "$dir"
            say "then open a new terminal and run sqwrt"
            ;;
    esac
}

main "$@"
