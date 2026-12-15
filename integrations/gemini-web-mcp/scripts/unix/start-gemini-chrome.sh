#!/usr/bin/env bash
set -euo pipefail

PROFILE_DIR="${GEMINI_CHROME_PROFILE:-$HOME/.gemini-web-mcp/chrome-profile}"
CDP_PORT="${GEMINI_CDP_PORT:-9222}"
START_URL="${1:-https://gemini.google.com/app}"
mkdir -p "$PROFILE_DIR"

if curl -fsS --max-time 2 "http://127.0.0.1:${CDP_PORT}/json/version" >/dev/null 2>&1; then
  echo "Chrome CDP is already listening on http://127.0.0.1:${CDP_PORT} (reusing existing window)."
  exit 0
fi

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

echo "Launching $CHROME with CDP port $CDP_PORT (profile: $PROFILE_DIR)..."
nohup "$CHROME" \
  --remote-debugging-port="$CDP_PORT" \
  --user-data-dir="$PROFILE_DIR" \
  --no-first-run \
  --no-default-browser-check \
  "$START_URL" >/dev/null 2>&1 &

for _ in $(seq 1 20); do
  sleep 0.5
  if curl -fsS --max-time 1 "http://127.0.0.1:${CDP_PORT}/json/version" >/dev/null 2>&1; then
    echo "Chrome CDP is ready at http://127.0.0.1:${CDP_PORT}"
    exit 0
  fi
done

echo "Warning: Chrome started, but http://127.0.0.1:${CDP_PORT} did not respond yet." >&2
exit 1
