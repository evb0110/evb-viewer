#!/usr/bin/env python3
"""Observe and accept an EVB update only on the disposable offline QA emulator."""

import argparse
import json
import os
import re
import stat
import subprocess
import sys
import time
from pathlib import Path
import xml.etree.ElementTree as ET

APP = "com.evbviewer.app"
APP_LABEL = "EVB Viewer"
SETTINGS = "com.android.settings"
SETTINGS_ACTIVITY = "com.android.settings.Settings$ManageAppExternalSourcesActivity"
SPA_SETTINGS_ACTIVITY = "com.android.settings.spa.SpaActivity"
EVB_ACTIVITY = f"{APP}.MainActivity"
PERMISSION_ACTION = "android.settings.MANAGE_UNKNOWN_APP_SOURCES"
WITNESS_PREFIX = "INSTRUMENTATION_STATUS: evbConsentWitness="
WITNESS_MAX_AGE_MS = 120_000
WITNESS_INT_FIELDS = {"schemaVersion", "sourceTaskId", "sourcePid", "sourceVersionCode",
                      "targetVersionCode", "flags", "elapsedRealtimeMs"}
INSTALLERS = {"com.android.packageinstaller", "com.google.android.packageinstaller"}
PACKAGE_SECTION = re.compile(r"^\s*Package \[([^]]+)] \(", re.MULTILINE)
RESUMED = re.compile(
    r"^\s*(topResumedActivity|mResumedActivity)\s*[:=]\s*ActivityRecord\{[^}\n]*?\bu0\s+([\w.]+)/([\w.$]+)[^}\n]*?\bt(\d+)(?:}\s*$|\s)",
    re.MULTILINE,
)
TASK = re.compile(r"^[ \t]*\* Task\{[^}\n]*?#(\d+)(?:[ }])", re.MULTILINE)
EVB_HISTORY = re.compile(
    r"^[ \t]*(?:\* )?Hist[ \t]+#\d+:[ \t]+ActivityRecord\{[^}\n]*?\bu0[ \t]+"
    r"com\.evbviewer\.app/(?:\.MainActivity|com\.evbviewer\.app\.MainActivity)[ \t]+t(\d+)(?:}|[ \t])",
    re.MULTILINE,
)
INTENT = re.compile(r"^[ \t]*Intent \{([^{}\n]+)}", re.MULTILINE)
BOUNDS = re.compile(r"\[(\d{1,5}),(\d{1,5})]\[(\d{1,5}),(\d{1,5})]")
PERMISSION_LABEL = "Allow from this source"
PERMISSION_HEADINGS = {"Install unknown apps", "Install other apps", "Install apps"}
SWITCH_IDS = {
    "android:id/switch_widget",
    "com.android.settings:id/switch_widget",
    "com.android.settings:id/switchWidget",
    "com.android.settings:id/settingslib_main_switch",
}


class ConsentError(RuntimeError):
    pass


class Adb:
    def __init__(self, path, serial):
        if not re.fullmatch(r"emulator-\d{4,5}", serial):
            raise ConsentError("ANDROID_SERIAL must identify the caller's verified disposable emulator")
        self.command = [path, "-s", serial]

    def run(self, *args, timeout=12):
        # Only fixed command verbs, fixture package names and validated integer
        # coordinates reach the emulated device. Never grant permissions via adb.
        try:
            return subprocess.check_output(
                [*self.command, *args], stderr=subprocess.DEVNULL, text=True, timeout=timeout,
            )
        except (OSError, subprocess.CalledProcessError, subprocess.TimeoutExpired) as exc:
            raise ConsentError(f"adb {' '.join(args[:2])} did not complete") from exc

    def shell(self, *args, timeout=12):
        return self.run("shell", *args, timeout=timeout)

    def installed_version(self):
        raw = self.shell("dumpsys", "package", APP)
        sections = list(PACKAGE_SECTION.finditer(raw))
        app_sections = []
        for index, section in enumerate(sections):
            if section[1] != APP:
                continue
            end = sections[index + 1].start() if index + 1 < len(sections) else len(raw)
            app_sections.append(raw[section.end():end])
        if len(app_sections) != 1:
            raise ConsentError("Cannot establish the installed EVB package")
        codes = re.findall(r"^\s*versionCode=(\d+)(?:\s|$)", app_sections[0], re.MULTILINE)
        names = re.findall(r"^\s*versionName=([0-9][0-9A-Za-z.-]{0,99})\s*$", app_sections[0], re.MULTILINE)
        if len(codes) != 1:
            raise ConsentError("Cannot establish the installed EVB package version")
        return int(codes[0]), names[0] if len(names) == 1 else None

    def installed_code(self):
        return self.installed_version()[0]

    def foreground(self):
        raw = self.shell("dumpsys", "activity", "activities")
        activities = RESUMED.findall(raw)
        for line in ("topResumedActivity", "mResumedActivity"):
            values = {
                (package, package + activity if activity.startswith(".") else activity, task)
                for tag, package, activity, task in activities if tag == line
            }
            if values:
                if len(values) != 1:
                    return None
                package, activity, task = next(iter(values))
                spa_target = activity == SPA_SETTINGS_ACTIVITY and task_has_permission_intent(raw, task)
                evb_source = EVB_HISTORY.findall(raw).count(task) == 1
                return package, activity, task, spa_target, evb_source
        return None

    def frame(self):
        # Stream a fresh dump. No stale shared-storage file, and no writes/removals
        # on the device. UIAutomator may emit a diagnostic before settling.
        try:
            raw = self.run("exec-out", "uiautomator", "dump", "/dev/tty", timeout=9)
        except ConsentError:
            return None
        start = raw.find("<?xml")
        end = raw.find("</hierarchy>", start)
        if start < 0 or end < 0 or end - start > 2_000_000:
            return None
        xml = raw[start:end + len("</hierarchy>")]
        if "<!DOCTYPE" in xml or "<!ENTITY" in xml:
            return None
        try:
            root = ET.fromstring(xml)
        except ET.ParseError:
            return None
        return root if root.tag == "hierarchy" else None

    def tap(self, xy):
        self.shell("input", "tap", *(str(v) for v in xy))


def task_has_permission_intent(raw, task):
    # The SPA activity itself carries only opaque route extras in dumpsys. The
    # public entry-point Intent for this same task must independently name EVB.
    tasks = list(TASK.finditer(raw))
    matching = [index for index, match in enumerate(tasks) if match[1] == task]
    if len(matching) != 1:
        return False
    index = matching[0]
    end = tasks[index + 1].start() if index + 1 < len(tasks) else len(raw)
    components = {f"{SETTINGS}/.Settings$ManageAppExternalSourcesActivity", f"{SETTINGS}/{SETTINGS_ACTIVITY}"}
    for raw_intent in INTENT.findall(raw[tasks[index].end():end]):
        fields = set(raw_intent.split())
        if ({"act=android.settings.MANAGE_UNKNOWN_APP_SOURCES", f"dat=package:{APP}"} <= fields
                and any(f"cmp={component}" in fields for component in components)):
            return True
    return False


def unique_json_object(items):
    values = dict(items)
    if len(values) != len(items):
        raise ValueError("Duplicate JSON fields")
    return values


class ActivityWitness:
    def __init__(self, path, nonce):
        if not path.is_absolute() or re.fullmatch(r"[0-9a-f]{32}", nonce) is None:
            raise ConsentError("Historical consent needs a private absolute status path and fresh 128-bit nonce")
        parent = path.parent.stat()
        if parent.st_uid != os.getuid() or parent.st_mode & 0o077:
            raise ConsentError("Historical status log directory is not task-owned and private")
        self.path = path
        self.nonce = nonce

    def matches(self, adb, task, current_code, expected):
        try:
            fd = os.open(self.path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
        except FileNotFoundError:
            return False
        except OSError as exc:
            raise ConsentError("Cannot open the private historical activity witness") from exc
        with os.fdopen(fd, "rb") as log:
            st = os.fstat(log.fileno())
            if not stat.S_ISREG(st.st_mode) or st.st_uid != os.getuid() or st.st_nlink != 1 or st.st_mode & 0o077:
                raise ConsentError("Historical activity witness is not a private regular status log")
            if not -2 <= time.time() - st.st_mtime <= WITNESS_MAX_AGE_MS / 1000:
                raise ConsentError("Stale historical activity witness log")
            data = log.read(65537)
        if len(data) > 65536:
            raise ConsentError("Historical activity witness log exceeds its safe size limit")
        marker = WITNESS_PREFIX.encode("ascii")
        # Do not parse an incomplete line still being written by am instrument.
        matches = [line[len(marker):] for line in data.split(b"\n")[:-1] if line.startswith(marker)]
        if not matches:
            return False
        if len(matches) != 1:
            raise ConsentError("Duplicate historical activity witnesses")
        try:
            witness = json.loads(matches[0], object_pairs_hook=unique_json_object)
        except (ValueError, UnicodeError) as exc:
            raise ConsentError("Malformed historical activity witness") from exc
        expected_fields = {
            "schemaVersion": 1, "nonce": self.nonce, "sourcePackage": APP, "sourceActivity": EVB_ACTIVITY,
            "sourceTaskId": int(task), "sourceVersionCode": current_code, "targetVersionCode": expected,
            "action": PERMISSION_ACTION, "uri": f"package:{APP}", "flags": 0,
        }
        if (
            not isinstance(witness, dict)
            or witness.keys() != expected_fields.keys() | {"sourcePid", "elapsedRealtimeMs"}
            or any(type(witness[key]) is not int for key in WITNESS_INT_FIELDS)
            or any(witness[key] != value for key, value in expected_fields.items())
        ):
            raise ConsentError("Historical witness does not match the exact EVB source, task, intent, or run")
        pid = witness["sourcePid"]
        if pid <= 1 or adb.shell("pidof", APP).split() != [str(pid)]:
            raise ConsentError("Historical activity witness process is not the running EVB process")
        uptime = adb.shell("cat", "/proc/uptime").split()
        if not uptime or not re.fullmatch(r"[0-9]{1,10}\.[0-9]{1,3}", uptime[0]):
            raise ConsentError("Cannot verify historical witness freshness against device uptime")
        age = int(float(uptime[0]) * 1000) - witness["elapsedRealtimeMs"]
        if not -200 <= age <= WITNESS_MAX_AGE_MS or witness["elapsedRealtimeMs"] < 0:
            raise ConsentError("Historical activity witness is stale or from another boot")
        return True


def center(node):
    match = BOUNDS.fullmatch(node.get("bounds", ""))
    if match is None:
        return None
    left, top, right, bottom = map(int, match.groups())
    if not (left < right and top < bottom and right <= 8192 and bottom <= 8192):
        return None
    return (left + right) // 2, (top + bottom) // 2


def labeled(node, label):
    return label in (node.get("text", "").strip(), node.get("content-desc", "").strip())


def owned_windows(frame, package):
    for top in frame.findall("node"):
        if top.get("package") != package:
            continue
        # Evidence must be from this system window, not another window or a
        # different package visible in the same UIAutomator hierarchy.
        nodes = [n for n in top.iter("node") if n.get("package") == package and center(n) is not None]
        if any(labeled(node, APP_LABEL) for node in nodes):
            yield top, nodes


def permission_switch(frame, *, spa=False, version=None):
    candidates = []
    for top, nodes in owned_windows(frame, SETTINGS):
        if not any(labeled(n, title) for n in nodes for title in PERMISSION_HEADINGS):
            continue
        if spa and (
            version is None or not any(labeled(n, version) or labeled(n, f"Version {version}") for n in nodes)
        ):
            continue
        parents = {child: parent for parent in top.iter("node") for child in parent}
        for node in nodes:
            if (node.get("enabled") != "true" or node.get("checkable") != "true"
                    or node.get("checked") not in {"true", "false"}):
                continue

            if spa:
                # Android Settings routes InstallUnknownApps to an app-specific
                # Compose page. Its labeled toggle is a semantic, clickable row,
                # not an ordinary View with a switch_widget resource ID.
                if (node.get("clickable") == "true"
                        and node.get("class") in {"android.widget.Switch", "android.view.View"}
                        and any(n.get("package") == SETTINGS and labeled(n, PERMISSION_LABEL) for n in node.iter("node"))
                        and [n for n in node.iter("node") if n.get("checkable") == "true"] == [node]):
                    candidates.append((center(node), node.get("checked") == "true"))
                continue

            if node.get("resource-id") not in SWITCH_IDS or node.get("class") != "android.widget.Switch":
                continue
            # An ordinary preference can expose its title separately from
            # its widget. Do not search the whole window for a matching label.
            owner = node
            while owner is not None and owner is not top and owner.get("package") == SETTINGS:
                if any(n.get("package") == SETTINGS and labeled(n, PERMISSION_LABEL) for n in owner.iter("node")):
                    matching = [n for n in owner.iter("node") if n.get("checkable") == "true"]
                    if matching == [node]:
                        candidates.append((center(node), node.get("checked") == "true"))
                    break
                owner = parents.get(owner)
    return candidates[0] if len(candidates) == 1 else None


def frame_summary(frame, package):
    if frame is None:
        return "no fresh XML"
    nodes = [node for node in frame.iter("node") if node.get("package") == package and center(node) is not None]
    return (
        f"labels(evb={any(labeled(n, APP_LABEL) for n in nodes)}, "
        f"permission-title={any(labeled(n, t) for n in nodes for t in PERMISSION_HEADINGS)}, "
        f"permission-label={any(labeled(n, PERMISSION_LABEL) for n in nodes)}, "
        f"update={any(n.get('text', '').strip().casefold() == 'update' for n in nodes)}), "
        f"checkable={sum(n.get('checkable') == 'true' for n in nodes)}"
    )


def update_button(frame, package):
    candidates = [
        center(n)
        for _, nodes in owned_windows(frame, package)
        for n in nodes
        if (n.get("class") == "android.widget.Button" and n.get("enabled") == "true"
            and n.get("clickable") == "true" and n.get("text", "").strip().casefold() == "update"
            and n.get("resource-id") in {"android:id/button1", f"{package}:id/ok_button", "com.android.packageinstaller:id/ok_button"})
    ]
    return candidates[0] if len(candidates) == 1 else None


def follow_consent(adb, expected, mode, *, activity_witness=None, timeout=100, interval=0.5, clock=time.monotonic):
    if activity_witness is not None and mode != "permission":
        raise ConsentError("Historical activity witnesses are allowed only on the first permission hop")
    if mode not in {"permission", "update"}:
        raise ConsentError("Use permission for the first hop or update for later hops")
    if (adb.shell("getprop", "ro.kernel.qemu").strip() != "1"
            or adb.shell("getprop", "sys.boot_completed").strip() != "1"):
        raise ConsentError("Refusing consent operations on an unverified emulator")
    initial, installed_name = adb.installed_version()
    if initial >= expected:
        raise ConsentError("EVB version is already at or ahead of the target before consent")

    deadline = clock() + timeout
    phase = "permission-off" if mode == "permission" else "update-dialog"
    last_system_frame = "no recognized system activity"
    accepted_witness_task = None
    while clock() < deadline:
        code = adb.installed_code()
        if phase == "installed-code" and code == expected:
            return
        if code != initial:
            raise ConsentError("EVB version changed without the expected consent and exact version code")
        if phase == "installed-code":
            time.sleep(interval)
            continue
        foreground = adb.foreground()
        package, activity, task, spa_target, evb_source = foreground or ("", "", "", False, False)
        settings_activity = package == SETTINGS and activity in {SETTINGS_ACTIVITY, SPA_SETTINGS_ACTIVITY}
        witness_ok = False
        if settings_activity and activity_witness is not None and evb_source:
            witness_ok = activity_witness.matches(adb, task, initial, expected)
        app_settings = settings_activity and (
            witness_ok if activity_witness is not None else activity == SETTINGS_ACTIVITY or spa_target
        )
        if settings_activity and not app_settings:
            last_system_frame = (
                "Settings activity without a fresh EVB launcher witness and same-task MainActivity"
                if activity_witness is not None else "SPA Activity without EVB's same-task permission intent"
            )
        if not app_settings and package not in INSTALLERS:
            time.sleep(interval)
            continue
        frame = adb.frame()
        last_system_frame = f"{package}/{activity}: {frame_summary(frame, package)}"
        if frame is None or adb.foreground() != foreground:
            time.sleep(interval)
            continue

        switch = (
            permission_switch(frame, spa=activity == SPA_SETTINGS_ACTIVITY, version=installed_name) if app_settings else None
        )
        if switch is not None:
            if adb.installed_code() != initial:
                raise ConsentError("EVB version changed before verified Settings permission")
            point, checked = switch
            if phase == "permission-off" and not checked:
                adb.tap(point)
                phase = "permission-on"
            elif phase == "permission-on" and checked:
                accepted_witness_task = task if witness_ok else None
                adb.shell("input", "keyevent", "KEYCODE_BACK")
                phase = "update-dialog"
            elif phase == "permission-off" or phase == "update-dialog":
                raise ConsentError("Unexpected EVB Settings permission state on this hop")
        elif package in INSTALLERS and (point := update_button(frame, package)) is not None:
            if phase != "update-dialog":
                raise ConsentError("Update confirmation appeared before EVB Settings permission was verified")
            if activity_witness is not None and (
                accepted_witness_task is None or not activity_witness.matches(adb, accepted_witness_task, initial, expected)
            ):
                raise ConsentError("Historical activity witness was lost before Update confirmation")
            if adb.installed_code() != initial:
                raise ConsentError("EVB version changed before verified Update confirmation")
            adb.tap(point)
            phase = "installed-code"
        time.sleep(interval)
    raise ConsentError(f"Timed out waiting for {phase} proof for EVB versionCode {expected}; last system frame: {last_system_frame}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("adb_path")
    parser.add_argument("expected_code", type=int)
    parser.add_argument("mode", choices=("permission", "update"))
    parser.add_argument("--activity-witness", type=Path)
    parser.add_argument("--witness-nonce")
    args = parser.parse_args()
    if bool(args.activity_witness) != bool(args.witness_nonce):
        parser.error("--activity-witness and --witness-nonce must be supplied together")
    if not 1 <= args.expected_code <= 2_100_000_000:
        parser.error("Expected a positive Android version code")
    try:
        witness = ActivityWitness(args.activity_witness, args.witness_nonce) if args.activity_witness else None
        follow_consent(Adb(args.adb_path, os.environ.get("ANDROID_SERIAL", "")), args.expected_code, args.mode,
                       activity_witness=witness)
    except (ConsentError, OSError) as exc:
        print(f"Android channel consent failed: {exc}", file=sys.stderr)
        return 1
    print(f"Installed EVB Viewer versionCode {args.expected_code} after verified {args.mode} consent")
    return 0


if __name__ == "__main__":
    sys.exit(main())
