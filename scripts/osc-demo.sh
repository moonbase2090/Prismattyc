#!/bin/sh
# SPDX-License-Identifier: MIT
set -eu

if [ "$#" -eq 0 ]; then
    set -- 0 1 2 7 8 9 22 99 777 7577
fi

for osc in "$@"; do
    case "$osc" in
        0) printf '\033]0;OSC demo icon and title\007' ;;
        1) printf '\033]1;OSC demo icon\007' ;;
        2) printf '\033]2;OSC demo title\234' ;;
        7) printf '\033]7;file:///tmp\033\\' ;;
        8) printf '\033]8;id=osc-demo;https://example.com/\033\\OSC demo link\033]8;;\033\\\n' ;;
        9) printf '\033]9;OSC demo attention\007' ;;
        22) printf '\033]22;crosshair\033\\' ;;
        99) printf '\033]99;i=1;OSC demo notification\033\\' ;;
        777) printf '\033]777;notify;OSC demo;Notification body\007' ;;
        # An unsigned sample exercises parsing without registering a resume command.
        7577) printf '\033]7577;pid=0:time=0:clear=1:mac=00\033\\' ;;
        *) printf 'Unsupported OSC number: %s\n' "$osc" >&2; exit 2 ;;
    esac
done
printf 'OSC demo complete\n'
