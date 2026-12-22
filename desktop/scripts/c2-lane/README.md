# C2 real-input lane (work in progress, not wired into CI)

Python scripts used on BGK for stage C2 of `docs/gpui-next-parity.md`. They drive a debug
`evb-viewer-next` (with `evb-engine` beside it) through a uinput absolute pointer and keyboard,
read the workspace trace (`EVB_NEXT_WORKSPACE_LOG`), ask KWin for window geometry over
`qdbus6` scripting and capture with `spectacle`.

    EXE=/path/evb-viewer-next OUT=/tmp/out bgk-visible-run --private -- \
        uv run --with evdev --with pillow python tab_menu.py
    FRAME=drawn MODE=x11 EXE=... OUT=... bgk-visible-run --private -- uv run ... python chrome.py
    FRAME=drawn MODE=wayland EXE=... OUT=... bgk-visible-run --private --mode wayland -- uv run ... python chrome.py

`tab_menu.py` and `tab_drag.py` passed for #2685 and #2691, but no longer find the tab labels since
the window draws its own shadow. `chrome.py` verifies the drawn and
system title-bar frames on BGK X11 and KDE Wayland.
