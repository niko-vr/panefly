#!/usr/bin/env bash
# Build a ready-to-run package for the current OS. End users do not need Rust.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
DIST="$ROOT/dist"
mkdir -p "$DIST"

need_rust() {
  if ! command -v cargo >/dev/null 2>&1; then
    echo "cargo not found; install Rust to produce the package" >&2
    exit 1
  fi
}

need_rust
cargo build --release

OS="$(uname -s)"
ARCH="$(uname -m)"
case "$ARCH" in
  x86_64|amd64) ARCH_TAG=x64 ;;
  aarch64|arm64) ARCH_TAG=arm64 ;;
  *) ARCH_TAG="$ARCH" ;;
esac

if [[ "$OS" == "Linux" ]]; then
  NAME="panefly-v${VERSION}-linux-${ARCH_TAG}"
  STAGE="$DIST/$NAME"
  rm -rf "$STAGE"
  mkdir -p "$STAGE"
  cp target/release/panefly target/release/paneflyw "$STAGE/"
  cat > "$STAGE/README.txt" <<EOF
Panefly ${VERSION} for Linux (${ARCH_TAG})

Run:
  ./panefly --help
  ./panefly doctor

Optional: ./install.sh   # copies binaries to ~/.local/bin

Linux notes:
  Screen capture and input need an X11 DISPLAY.
  Isolated agent desktop needs Xvfb (package xvfb).
  Parsec VDD, DXGI, UIA, Win32 viewer/bar/tray, and SAPI5 are Windows-only.
EOF
  cat > "$STAGE/install.sh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
DEST="${HOME}/.local/bin"
mkdir -p "$DEST"
install -m 755 "$HERE/panefly" "$DEST/panefly"
install -m 755 "$HERE/paneflyw" "$DEST/paneflyw"
echo "installed $DEST/panefly"
EOF
  chmod +x "$STAGE/panefly" "$STAGE/paneflyw" "$STAGE/install.sh"
  tar -C "$DIST" -czf "$DIST/${NAME}.tar.gz" "$NAME"
  echo "$DIST/${NAME}.tar.gz"
elif [[ "$OS" == "Darwin" ]]; then
  NAME="panefly-v${VERSION}-macos-${ARCH_TAG}"
  APP="$DIST/Panefly.app"
  rm -rf "$APP" "$DIST/$NAME"
  mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources" "$DIST/$NAME"
  cp target/release/panefly "$APP/Contents/MacOS/panefly"
  cp target/release/paneflyw "$APP/Contents/MacOS/paneflyw"
  cat > "$APP/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Panefly</string>
  <key>CFBundleDisplayName</key><string>Panefly</string>
  <key>CFBundleIdentifier</key><string>dev.nixrunner.panefly</string>
  <key>CFBundleVersion</key><string>${VERSION}</string>
  <key>CFBundleShortVersionString</key><string>${VERSION}</string>
  <key>CFBundleExecutable</key><string>paneflyw</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
EOF
  cp -R "$APP" "$DIST/$NAME/"
  cp target/release/panefly "$DIST/$NAME/panefly"
  cat > "$DIST/$NAME/README.txt" <<EOF
Panefly ${VERSION} for Mac (${ARCH_TAG})

Open Panefly.app, or run:
  ./panefly --help
  ./panefly doctor

Grant Screen Recording and Accessibility if capture or input is blocked.
Parsec VDD, DXGI, UIA, and the Win32 hidden desktop are Windows-only.
EOF
  tar -C "$DIST" -czf "$DIST/${NAME}.tar.gz" "$NAME"
  echo "$DIST/${NAME}.tar.gz"
else
  echo "use scripts/package.ps1 on Windows" >&2
  exit 1
fi
