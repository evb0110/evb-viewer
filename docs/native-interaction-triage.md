# Native Viewer interaction triage

## Find the incident

Start with the affected machine, account, product and time zone. Match the report or recording to a short time window. Respect recording-only or other access limits. Work locally and share only a sanitized timeline. Keep raw history, identifiers and private paths out of commits, issues, PRs and uploads.

**Save Log excludes interaction history.** The [native recorder](../desktop/ARCHITECTURE.md#local-interaction-history) checks the account's enrollment marker at launch. Leave enrollment and running sessions alone. A new launch or verbose trace cannot recover past events.

| Platform | Stable and Nightly replacing Stable |
| --- | --- |
| macOS | `~/Library/Logs/EVB Viewer/interactions/` |
| Linux | `~/.local/state/evb-viewer/interactions/` (an absolute `XDG_STATE_HOME` replaces `~/.local/state`) |
| Windows | `%LOCALAPPDATA%\EVB Viewer\logs\interactions\` |

For Next and development builds use `EVB Viewer Next` or `evb-viewer-next`. Check the build in the matching `start` row. If history is unavailable or the incident has rotated out, say which evidence is missing and continue with ordinary logs, the report, recordings or an authorized reproduction.

## Read a time window

Read one JSON object per line from `events.ndjson.3`, `.2`, `.1`, then `events.ndjson`. Missing backups are normal. Use a local JSON reader or this Python 3 example to select ten seconds of events with their most recent launch headers. Replace the directory and timestamp, including the UTC offset. Use a resolved path on Windows.

```python
import json
from datetime import datetime
from pathlib import Path

root = Path("~/Library/Logs/EVB Viewer/interactions").expanduser()
begin = int(datetime.fromisoformat("2026-01-01T12:00:00+00:00").timestamp() * 1000)
headers = {}
matches = 0
for suffix in (".3", ".2", ".1", ""):
    path = root / ("events.ndjson" + suffix)
    if not path.is_file():
        continue
    with path.open("rb") as stream:
        for number, line in enumerate(stream, 1):
            try:
                row = json.loads(line)
            except ValueError:
                print("Unreadable row", path.name, number)
                continue
            pid = row["pid"]
            if row["event"] == "start":
                headers[pid] = row
            if begin <= row["ts_ms"] < begin + 10_000:
                header = headers.pop(pid, None)
                if header and header != row:
                    print(header)
                print(row)
                matches += 1
if not matches:
    print("No matching events")
```

Use `ts_ms` (Unix milliseconds) to align with outside evidence. Within a launch, subtract `elapsed_us` values and divide by 1,000 for milliseconds. Split at each `start` even when a PID repeats. Flag missing headers, incomplete rows, `dropped.count` and abrupt endings. A drop report has no `elapsed_us`. Gaps cannot establish that an action never happened or that it succeeded.

## Reconstruct the sequence

Follow `activated.window` and `view`, then track `doc`, `generation`, `page` and `engine` as they change. Two panes can share a document. A frame’s `active` flag describes its window, so identify the pane by `view`. Keep worker rows without a view and follow `engine-restart` from `previous_engine` to `engine`. Check the [event fields](../desktop/src/app_log/interactions.rs) at the recorded commit when available.

| Symptom | Evidence to compare |
| --- | --- |
| Ignored command | Read `command.action`, `source` and `decision`. A dispatch records admission. Look for a subsequent state change or completion. `input.kind` also includes lifecycle events. Wheel and pinch events can be grouped in `count`. |
| Slow or blank page turn | Check `motion` rows for `cause` (`wheel`, `trackpad`, `scrollbar`, `hand`, `keys`, `turn`, `jump`, `zoom`): `sharp_pct` (time-weighted share of visible page area painted sharp at the present zoom and revision; held old pictures count as 0%), `longest_unsharp_ms`, `late` (> 1.5 display periods), `dropped`, `worst_frame_ms`, `worst_work_ms` (start to hand-over, separating our work from compositor/display wait), `clock` (`presented` on macOS, `handoff` elsewhere) and `period_ms`. Run `node desktop/scripts/scroll-report.mjs <events.ndjson>` to summarize a day's log. For errors or opening transitions, follow `frame` rows (`opening`, `refused`, `damaged`, `paint-error`). |
| Stall or memory pressure | Check `motion.late`, `worst_frame_ms` vs `worst_work_ms`, `motion.idle_paints`, and `rest-memory` rows (emitted at rest after a motion, at most every 10 s: `app_kib`, `readers_kib`, `readers`, `metric`, `tier`). `motion.idle_paints` counts paints at rest while no motion ran since the previous motion; any idle paints after the last motion of a day are not recorded. [Engine work](../desktop/src/viewport/reader.rs) records errors and work taking at least 100 ms including pipeline waits. `wanted` is sampled before delivery. Superseded work can be normal. |
| Settings scroll jump | Compare `settings-scroll.offset_pct` with `pointer_on_rail_pct` when present. Both use 5% steps. Check for changes in `whole_page` or `range_px`. |
| Scan Cleanup restart | Group `detection` progress by document and `serial`. Compare `done` and `total` with `job` rows for `scan-settings` and `scan-run`. Check for edits, queued runs, cancellation or stale results before inferring a restart. |
| Save or OCR failure | Follow `save-request.status` by document. For a started save check `save-finished.outcome`, `dirty` and `metadata_waits`. Follow OCR separately through its `job` statuses. |

## Report what happened

Give the build, observed sequence, timings, gaps and next test. Separate hypotheses from observations. For example, three toolbar commands dispatched, the canvas held the previous image for targets 3, 4 and 5, and page 5 reached a rested ready paint 542 ms after the final dispatch. Use a screen recording or screenshot to verify what appeared on screen.

For a proactive review, bound the period and group comparable sessions by build. Count repeated slow turns, idle redraws, engine restarts, refused saves or failed jobs against the relevant total. Report recording loss separately. Treat patterns as leads and confirm the suspected cause with a reproduction when the task permits.
