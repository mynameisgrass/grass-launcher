#!/usr/bin/env bash
set -euo pipefail

REPO="${GRASS_REPO:-mynameisgrass/grass-launcher}"
INSTALL_DIR="${HOME}/.local/bin"
APP_DIR="${HOME}/.local/share/applications"
ICON_DIR="${HOME}/.local/share/icons/hicolor/scalable/apps"
BIN_PATH="${INSTALL_DIR}/grass-launcher"

echo "=== Grass Launcher Installer (Linux x86_64) ==="
mkdir -p "${INSTALL_DIR}" "${APP_DIR}" "${ICON_DIR}"

LATEST_URL="https://github.com/${REPO}/releases/latest/download/grass-launcher-linux"
FALLBACK_URL="https://cloud1.tailddbdaf.ts.net/proj/grass-launcher/grass-launcher-linux"

echo "Downloading from GitHub Releases (${LATEST_URL})..."
if ! curl -fSL --progress-bar "${LATEST_URL}" -o "${BIN_PATH}.tmp"; then
  echo "GitHub release not found yet; falling back to cloud1 mirror..."
  curl -fSL --progress-bar "${FALLBACK_URL}" -o "${BIN_PATH}.tmp"
fi

chmod +x "${BIN_PATH}.tmp"
mv "${BIN_PATH}.tmp" "${BIN_PATH}"

cat <<'EOF' > "${ICON_DIR}/grass-launcher.svg"
<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <rect width="64" height="64" rx="10" fill="#6b4423"/>
  <rect width="64" height="22" rx="10" fill="#22c55e"/>
  <rect y="14" width="64" height="10" fill="#22c55e"/>
</svg>
EOF

cat <<EOF > "${APP_DIR}/grass-launcher.desktop"
[Desktop Entry]
Type=Application
Name=Grass Launcher
Comment=Prism-inspired offline Minecraft launcher for Banker SMP
Exec=${BIN_PATH}
Icon=grass-launcher
Terminal=false
Categories=Game;
EOF

command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "${APP_DIR}" >/dev/null 2>&1 || true

echo ""
echo "Installed Grass Launcher to ${BIN_PATH}"
echo "Run 'grass-launcher' (make sure ~/.local/bin is in PATH) or open it from your app menu!"
