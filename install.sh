#!/bin/sh
# Standalone installer & updater for gemini-unbox on macOS Apple Silicon (macOS 15+)
# Usage:
#   curl -fsSL https://github.com/M-Adoo/gemini-unbox/releases/latest/download/install.sh | sh

set -eu

REPO="${GEMINI_UNBOX_REPO:-M-Adoo/gemini-unbox}"
VERSION="${GEMINI_UNBOX_VERSION:-latest}"
ASSET="gemini-unbox-aarch64-apple-darwin"

OS="$(uname -s)"
if [ "$OS" != "Darwin" ]; then
  echo "Error: install.sh is for macOS Apple Silicon (detected OS: $OS)." >&2
  echo "On Windows (PowerShell), run:" >&2
  echo "  powershell -ExecutionPolicy ByPass -c \"irm https://github.com/${REPO}/releases/latest/download/install.ps1 | iex\"" >&2
  exit 1
fi

ARCH="$(uname -m)"
if [ "$ARCH" != "arm64" ]; then
  if [ "$(/usr/sbin/sysctl -n hw.optional.arm64 2>/dev/null || echo 0)" != "1" ]; then
    echo "Error: gemini-unbox on macOS requires Apple Silicon (arm64); detected '$ARCH'." >&2
    exit 1
  fi
fi

MACOS_VER="$(/usr/bin/sw_vers -productVersion 2>/dev/null || echo 0)"
MACOS_MAJOR="${MACOS_VER%%.*}"
case "$MACOS_MAJOR" in
  ''|*[!0-9]*) ;;
  *)
    if [ "$MACOS_MAJOR" -lt 15 ]; then
      echo "Error: gemini-unbox requires macOS 15 (Sequoia) or newer (detected macOS $MACOS_VER)." >&2
      exit 1
    fi
    ;;
esac

if [ -n "${GEMINI_UNBOX_RELEASE_BASE_URL:-}" ]; then
  BASE_URL="${GEMINI_UNBOX_RELEASE_BASE_URL%/}"
elif [ "$VERSION" = "latest" ]; then
  BASE_URL="https://github.com/${REPO}/releases/latest/download"
else
  case "$VERSION" in
    v*) TAG="$VERSION" ;;
    *)  TAG="v$VERSION" ;;
  esac
  BASE_URL="https://github.com/${REPO}/releases/download/${TAG}"
fi

TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/gemini-unbox-install.XXXXXX")"
cleanup() {
  rm -rf "$TMP_DIR"
}
trap cleanup EXIT INT TERM

echo "Downloading ${ASSET} and SHA256SUMS.txt from ${BASE_URL}..."
/usr/bin/curl -fsSL --connect-timeout 15 --max-time 60 -o "${TMP_DIR}/SHA256SUMS.txt" "${BASE_URL}/SHA256SUMS.txt"
/usr/bin/curl -fsSL --connect-timeout 15 --max-time 180 -o "${TMP_DIR}/${ASSET}" "${BASE_URL}/${ASSET}"

EXPECTED_SHA="$(/usr/bin/awk -v target="$ASSET" '
  /^[[:space:]]*#/ || NF < 2 { next }
  {
    file = $2
    sub(/^\*/, "", file)
    sub(/^\.\//, "", file)
    if (file == target) {
      print tolower($1)
      exit
    }
  }
' "${TMP_DIR}/SHA256SUMS.txt")"

if [ -z "$EXPECTED_SHA" ]; then
  echo "Error: '${ASSET}' was not found in SHA256SUMS.txt — aborting unverified install." >&2
  exit 1
fi

ACTUAL_SHA="$(/usr/bin/shasum -a 256 "${TMP_DIR}/${ASSET}" | /usr/bin/awk '{print tolower($1)}')"
if [ "$ACTUAL_SHA" != "$EXPECTED_SHA" ]; then
  echo "Error: SHA-256 checksum mismatch for ${ASSET}!" >&2
  echo "  expected: ${EXPECTED_SHA}" >&2
  echo "  actual  : ${ACTUAL_SHA}" >&2
  exit 1
fi
echo "Verified SHA-256 checksum: ${ACTUAL_SHA}"

/usr/bin/xattr -d com.apple.quarantine "${TMP_DIR}/${ASSET}" 2>/dev/null || true
chmod 0755 "${TMP_DIR}/${ASSET}"

"${TMP_DIR}/${ASSET}" install

INSTALL_DIR="${GEMINI_UNBOX_INSTALL_DIR:-${HOME}/.local/bin}"
case ":${PATH}:" in
  *":${INSTALL_DIR}:"*) ;;
  *)
    echo ""
    echo "Tip: Add '${INSTALL_DIR}' to your shell PATH to run 'gemini-unbox update' anywhere:"
    echo "  echo 'export PATH=\"\$HOME/.local/bin:\$PATH\"' >> ~/.zshrc && source ~/.zshrc"
    ;;
esac
