#!/bin/sh
set -eu

REPO="robinpnalex/spidget"
BIN_NAME="spidget"
INSTALL_DIR="${SPIDGET_INSTALL_DIR:-$HOME/.local/bin}"
DESKTOP_DIR="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
DESKTOP_FILE="$DESKTOP_DIR/spidget.desktop"
OS="$(uname -s)"
ARCH="$(uname -m)"

uninstall() {
    echo "Removing $BIN_NAME..."
    rm -f "$INSTALL_DIR/$BIN_NAME"
    if [ "$OS" = "Linux" ]; then
        rm -f "$DESKTOP_FILE"
        if command -v update-desktop-database >/dev/null 2>&1; then
            update-desktop-database "$DESKTOP_DIR" >/dev/null 2>&1 || true
        fi
    fi
    echo "Uninstalled $BIN_NAME."
    exit 0
}

FROM_SOURCE=0
for arg in "$@"; do
    case "$arg" in
        --uninstall) uninstall ;;
        --from-source) FROM_SOURCE=1 ;;
        -h|--help)
            echo "Usage: install.sh [--from-source | --uninstall]"
            exit 0
            ;;
    esac
done

case "$OS" in
    Linux)
        case "$ARCH" in
            x86_64|amd64) TARGET="linux-x86_64" ;;
            aarch64|arm64) TARGET="linux-aarch64" ;;
            *)
                echo "error: unsupported Linux architecture: $ARCH" >&2
                exit 1
                ;;
        esac
        ;;
    Darwin)
        case "$ARCH" in
            arm64|aarch64) TARGET="darwin-aarch64" ;;
            x86_64|amd64) TARGET="darwin-x86_64" ;;
            *)
                echo "error: unsupported macOS architecture: $ARCH" >&2
                exit 1
                ;;
        esac
        ;;
    *)
        echo "error: unsupported OS: $OS" >&2
        echo "On Windows, run in PowerShell:" >&2
        echo "  irm https://raw.githubusercontent.com/$REPO/main/install.ps1 | iex" >&2
        exit 1
        ;;
esac

mkdir -p "$INSTALL_DIR"

verify_sha256() {
    sha_file="$1"
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum -c "$sha_file" >/dev/null
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 -c "$sha_file" >/dev/null
    else
        return 1
    fi
}

install_from_source() {
    if ! command -v cargo >/dev/null 2>&1; then
        echo "error: no prebuilt binary for $TARGET and cargo is not installed." >&2
        echo "Install Rust from https://rustup.rs and re-run." >&2
        exit 1
    fi
    echo "Building $BIN_NAME from source via cargo..."
    TMP_CARGO="$(mktemp -d)"
    trap 'rm -rf "$TMP_CARGO"' EXIT
    cargo install --git "https://github.com/$REPO.git" --root "$TMP_CARGO" --force
    install -m 755 "$TMP_CARGO/bin/$BIN_NAME" "$INSTALL_DIR/$BIN_NAME"
}

install_prebuilt() {
    TMP_DIR="$(mktemp -d)"
    trap 'rm -rf "$TMP_DIR"' EXIT

    TARBALL="$BIN_NAME-$TARGET.tar.gz"
    BASE_URL="https://github.com/$REPO/releases/latest/download"

    echo "Downloading $TARBALL..."
    if ! curl -fsSL "$BASE_URL/$TARBALL" -o "$TMP_DIR/$TARBALL"; then
        return 1
    fi

    if curl -fsSL "$BASE_URL/$TARBALL.sha256" -o "$TMP_DIR/$TARBALL.sha256" 2>/dev/null; then
        if (cd "$TMP_DIR" && verify_sha256 "$TARBALL.sha256"); then
            echo "Verified SHA-256 checksum."
        else
            echo "error: SHA-256 checksum verification failed for $TARBALL" >&2
            exit 1
        fi
    fi

    tar -xzf "$TMP_DIR/$TARBALL" -C "$TMP_DIR"
    install -m 755 "$TMP_DIR/$BIN_NAME" "$INSTALL_DIR/$BIN_NAME"
    return 0
}

if [ "$FROM_SOURCE" -eq 1 ]; then
    install_from_source
else
    if ! install_prebuilt; then
        echo "Prebuilt binary unavailable for $TARGET; falling back to source build..."
        install_from_source
    fi
fi

if [ "$OS" = "Linux" ]; then
    mkdir -p "$DESKTOP_DIR"
    cat > "$DESKTOP_FILE" <<EOF
[Desktop Entry]
Type=Application
Name=Spidget
Comment=Lightweight floating album-art & synced lyrics widget
Exec=$INSTALL_DIR/$BIN_NAME
Icon=audio-x-generic
Terminal=false
Categories=AudioVideo;Audio;Player;
StartupNotify=false
EOF

    if command -v update-desktop-database >/dev/null 2>&1; then
        update-desktop-database "$DESKTOP_DIR" >/dev/null 2>&1 || true
    fi
fi

echo "Installed $BIN_NAME to $INSTALL_DIR/$BIN_NAME"
case ":$PATH:" in
    *":$INSTALL_DIR:"*) ;;
    *)
        echo "Note: add $INSTALL_DIR to your PATH:"
        echo "  export PATH=\"$INSTALL_DIR:\$PATH\""
        ;;
esac

if [ "$OS" = "Linux" ]; then
    echo "Run 'spidget' or open 'Spidget' from your application launcher."
else
    echo "Run 'spidget' from your terminal to launch."
fi
