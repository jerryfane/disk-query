#!/bin/sh
set -eu

REPO="revofusion/disk-query"
VERSION="${DQ_VERSION:-latest}"
INSTALL_DIR="${DQ_INSTALL_DIR:-${HOME}/.local/bin}"

say() {
    printf '%s\n' "$*"
}

err() {
    printf 'error: %s\n' "$*" >&2
    exit 1
}

need_cmd() {
    command -v "$1" >/dev/null 2>&1 || err "required command not found: $1"
}

detect_target() {
    os="$(uname -s)"
    arch="$(uname -m)"

    case "$os" in
        Darwin) os_part="apple-darwin" ;;
        Linux)  os_part="unknown-linux-gnu" ;;
        *)      err "unsupported OS: $os (build from source with: cargo install --git https://github.com/${REPO})" ;;
    esac

    case "$arch" in
        x86_64|amd64)  arch_part="x86_64" ;;
        arm64|aarch64) arch_part="aarch64" ;;
        *)             err "unsupported architecture: $arch (build from source with: cargo install --git https://github.com/${REPO})" ;;
    esac

    printf '%s-%s' "$arch_part" "$os_part"
}

sha256_file() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | awk '{print $1}'
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$1" | awk '{print $1}'
    else
        return 1
    fi
}

main() {
    need_cmd curl
    need_cmd tar

    target="$(detect_target)"
    archive="dq-${target}.tar.gz"

    if [ "$VERSION" = "latest" ]; then
        base_url="https://github.com/${REPO}/releases/latest/download"
    else
        base_url="https://github.com/${REPO}/releases/download/${VERSION}"
    fi

    tmpdir="$(mktemp -d)"
    trap 'rm -rf "$tmpdir"' EXIT INT TERM

    say "Downloading ${archive} (${VERSION})..."
    curl -fsSL "${base_url}/${archive}" -o "${tmpdir}/${archive}" \
        || err "failed to download ${base_url}/${archive}"

    if curl -fsSL "${base_url}/checksums.txt" -o "${tmpdir}/checksums.txt" 2>/dev/null; then
        expected="$(awk -v f="$archive" '$2 == f {print $1}' "${tmpdir}/checksums.txt")"
        if [ -n "$expected" ]; then
            if actual="$(sha256_file "${tmpdir}/${archive}")"; then
                [ "$actual" = "$expected" ] || err "checksum mismatch for ${archive} (expected ${expected}, got ${actual})"
                say "Verified SHA256 checksum."
            fi
        fi
    fi

    tar -xzf "${tmpdir}/${archive}" -C "$tmpdir"
    [ -f "${tmpdir}/dq" ] || err "extracted archive did not contain dq binary"

    mkdir -p "$INSTALL_DIR"
    dest="${INSTALL_DIR}/dq"
    tmp_dest="${INSTALL_DIR}/.dq.tmp.$$"
    cp "${tmpdir}/dq" "$tmp_dest"
    chmod 755 "$tmp_dest"

    # Re-sign adhoc on macOS to prevent occasional AMFI SIGKILLs on copied binaries.
    if [ "$(uname -s)" = "Darwin" ] && command -v codesign >/dev/null 2>&1; then
        codesign -s - --force "$tmp_dest" >/dev/null 2>&1 || true
    fi

    mv -f "$tmp_dest" "$dest"

    ver="$("$dest" --version 2>/dev/null || printf 'dq')"
    say "Installed ${ver} to ${dest}"

    case ":${PATH}:" in
        *":${INSTALL_DIR}:"*) ;;
        *)
            say ""
            say "Note: ${INSTALL_DIR} is not in your PATH. Add it to your shell profile:"
            say "  export PATH=\"${INSTALL_DIR}:\$PATH\""
            ;;
    esac

    say ""
    say "Quick start: dq scan ~"
}

main "$@"
