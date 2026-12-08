#!/usr/bin/env bash
# Linux cargo tests own private Xvfb displays, including coverage and mutants.
set -euo pipefail
# Xvfb supplies the server. winit loads these client libraries at runtime.
packages=(xvfb xdotool libx11-6 libx11-xcb1 libxcursor1 libxi6 libxrandr2
          libxkbcommon0 libxkbcommon-x11-0 libxcb1 libxcb-shm0 fonts-noto-cjk libvulkan1 mesa-vulkan-drivers)
if dpkg-query -W -f='${Status}\n' "${packages[@]}" 2>/dev/null \
    | awk '$0 != "install ok installed" { bad = 1 } END { exit bad }'; then
  exit 0
fi
privilege=()
if [ "$(id -u)" -ne 0 ]; then
  privilege=(sudo)
fi
# A stalled mirror can hang apt for most of a CI job. CI sets APT_DEBS_DIR to a
# cached directory of .deb files, so a warm run needs no download; without it,
# and on a cold cache, the network steps are bounded and retried.
here="$(dirname "$0")"
if [ -n "${APT_DEBS_DIR:-}" ]; then
  "$here/apt-install-cached.sh" "$APT_DEBS_DIR" "${packages[@]}"
else
  fetch="$here/fetch-with-time-limit.sh"
  "$fetch" 60 3 "${privilege[@]}" apt-get update -qq
  "$fetch" 180 3 "${privilege[@]}" apt-get install -y -qq --no-install-recommends \
    --download-only "${packages[@]}"
  "${privilege[@]}" apt-get install -y -qq --no-install-recommends "${packages[@]}"
fi
command -v Xvfb >/dev/null
