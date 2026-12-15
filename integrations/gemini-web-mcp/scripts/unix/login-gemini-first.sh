#!/usr/bin/env bash
set -euo pipefail

PROFILE_DIR="${GEMINI_CHROME_PROFILE:-$HOME/.gemini-web-mcp/chrome-profile}"
START_URL="${1:-https://gemini.google.com/app}"
mkdir -p "$PROFILE_DIR"

find_chrome() {
  if [[ "$(uname -s)" == "Darwin" ]]; then
    for p in \
      "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" \
      "/Applications/Chromium.app/Contents/MacOS/Chromium" \
      "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge"; do
      [[ -x "$p" ]] && { echo "$p"; return 0; }
    done
  else
    for bin in google-chrome google-chrome-stable chromium chromium-browser microsoft-edge; do
      command -v "$bin" >/dev/null 2>&1 && { command -v "$bin"; return 0; }
    done
  fi
  return 1
}

CHROME="$(find_chrome)" || {
  echo "Error: Could not find Chrome/Chromium/Edge." >&2
  exit 1
}

echo "Launching normal Chrome WITHOUT remote debugging flags (for clean Google OAuth sign-in)..."
echo "Profile: $PROFILE_DIR"
echo "1. Sign in to $START_URL"
echo "2. Once your avatar/history appears, close Chrome normally"
echo "3. Run ./start-gemini-chrome.sh to launch with CDP enabled"
exec "$CHROME" \
  --user-data-dir="$PROFILE_DIR" \
  --no-first-run \
  --no-default-browser-check \
  "$START_URL"
