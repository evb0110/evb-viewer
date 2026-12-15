"""Offline scripted-ADB consent verification. Run with python3 -B -m unittest discover -s scripts/android/qa -p 'channelConsent_test.py'."""

import itertools
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
import xml.etree.ElementTree as ET

from channelConsent import (
    Adb, APP, SETTINGS, EVB_ACTIVITY, PERMISSION_ACTION, WITNESS_PREFIX, ActivityWitness, ConsentError, follow_consent,
)

SERIAL = "emulator-5554"
GOOGLE = "com.google.android.packageinstaller"
AOSP = "com.android.packageinstaller"
INITIAL = 106140
TARGET = 107100
NONCE = "5a" * 16

FAKE_ADB = """#!/usr/bin/env python3
import json, os, sys
from pathlib import Path
assert sys.argv[1:3] == ['-s', 'emulator-5554'], sys.argv
case = Path(os.environ['FAKE_ADB_CASE'])
cfg = json.loads(case.read_text())
trace = case.with_suffix('.trace')
calls = json.loads(trace.read_text()) if trace.exists() else []
args = sys.argv[3:]
calls.append(args)
trace.write_text(json.dumps(calls))
actions = [c for c in calls if c[:2] == ['shell', 'input']]
if args in [['shell', 'getprop', 'ro.kernel.qemu'], ['shell', 'getprop', 'sys.boot_completed']]:
    print('1')
elif args == ['shell', 'dumpsys', 'package', 'com.evbviewer.app']:
    code = cfg.get('installed', 106140)
    if len(actions) >= cfg.get('replace_after', 999):
        code = cfg.get('target', 107100)
    if len([c for c in calls if c[0] == 'exec-out']) >= cfg.get('advance_after_dumps', 999):
        code = cfg.get('target', 107100)
    print('Packages:')
    print('  Package [com.evbviewer.app] (1345):')
    print(f'    versionCode={code} minSdk=29 targetSdk=36')
    print('    versionName=0.1.605')
elif args == ['shell', 'dumpsys', 'activity', 'activities']:
    index = min(len(actions), len(cfg['screens'])-1)
    screen = cfg['screens'][index]
    name = screen[0]
    activity = screen[2] if len(screen) > 2 else ('.Settings$ManageAppExternalSourcesActivity' if name == 'com.android.settings' else '.Entry')
    print('  * Task{session #34 type=standard}')
    print(f'    topResumedActivity=ActivityRecord{{abc123 u0 {name}/{activity} t34}}')
    if cfg.get('witness_source', True):
        task = cfg.get('source_task', 34)
        print(f'      * Hist #0: ActivityRecord{{987abc u0 com.evbviewer.app/.MainActivity t{task}}}')
    if activity == '.spa.SpaActivity' and cfg.get('retained_intent', True):
        if cfg.get('route_task') != 34 and 'route_task' in cfg:
            print(f"  * Task{{another #{cfg['route_task']} type=standard}}")
        target = cfg.get('route_package', 'com.evbviewer.app')
        print(f'      Intent {{ act=android.settings.MANAGE_UNKNOWN_APP_SOURCES dat=package:{target} cmp=com.android.settings/.Settings$ManageAppExternalSourcesActivity }}')
elif args == ['shell', 'pidof', 'com.evbviewer.app']:
    print(cfg.get('source_pid', 4242))
elif args == ['shell', 'cat', '/proc/uptime']:
    print('150.19 18.24')
elif args == ['exec-out', 'uiautomator', 'dump', '/dev/tty']:
    index = min(len(actions), len(cfg['screens'])-1)
    print(cfg['screens'][index][1])
    print('UI hierchary dumped to: /dev/tty')
elif args[:2] == ['shell', 'input']:
    assert args[2] in ['tap', 'keyevent'], args
else:
    raise AssertionError(args)
"""


def node(parent, package, *, bounds="[0,0][400,700]", **attrs):
    return ET.SubElement(
        parent, "node", {"package": package, "bounds": bounds, **{k.replace("_", "-"): v for k, v in attrs.items()}},
    )


def xml(root):
    return "<?xml version='1.0' encoding='UTF-8'?>" + ET.tostring(root, encoding="unicode")


def settings(*, checked=False, title="EVB Viewer", unrelated_switch=False, switch_label=True, heading="Install unknown apps"):
    root = ET.Element("hierarchy")
    content = node(root, SETTINGS)
    node(content, SETTINGS, text=heading)
    node(content, SETTINGS, text=title)
    row = node(content, SETTINGS, bounds="[0,190][400,300]")
    if switch_label:
        node(row, SETTINGS, text="Allow from this source")
    node(
        content if unrelated_switch else row, SETTINGS,
        resource_id="com.android.settings:id/switch_widget", bounds="[320,200][380,280]", enabled="true",
        checkable="true", checked="true" if checked else "false",
    ).attrib["class"] = "android.widget.Switch"
    if unrelated_switch:
        node(row, SETTINGS, checkable="true").attrib["class"] = "android.widget.CheckBox"
    return SETTINGS, xml(root)


def spa_settings(*, checked=False, version="Version 0.1.605", unrelated=False, role="android.view.View"):
    root = ET.Element("hierarchy")
    content = node(root, SETTINGS, bounds="[0,0][1080,2400]")
    node(content, SETTINGS, text="Install unknown apps")
    node(content, SETTINGS, text="EVB Viewer")
    node(content, SETTINGS, text=version)
    row = node(content, SETTINGS, bounds="[0,976][1080,1132]", clickable="true", enabled="true",
               checkable="true", checked="true" if checked else "false")
    row.attrib["class"] = role
    node(content if unrelated else row, SETTINGS, text="Allow from this source", bounds="[33,982][430,1087]")
    return SETTINGS, xml(root), ".spa.SpaActivity"


def installer(package=GOOGLE, *, label="EVB Viewer", button="Update", button_package=None, focus=None, button_id="android:id/button1"):
    root = ET.Element("hierarchy")
    content = node(root, package)
    node(content, package, text=label, resource_id="android:id/alertTitle")
    node(
        content, button_package or package, text=button, bounds="[285,495][385,555]",
        resource_id=button_id, enabled="true", clickable="true",
    ).attrib["class"] = "android.widget.Button"
    return focus or package, xml(root)


def fixture():
    root = ET.Element("hierarchy")
    node(root, APP, text="waiting")
    return APP, xml(root)


class ConsentTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        root = Path(temp.name)
        self.config = root / "case.json"
        self.witness_path = root / "historical.log"
        self.script = root / "adb"
        self.script.write_text(FAKE_ADB)
        self.script.chmod(0o700)
        env = patch.dict(os.environ, {"FAKE_ADB_CASE": str(self.config)})
        env.start()
        self.addCleanup(env.stop)

    def run_case(self, mode, *, screens, witness=None, **config):
        self.config.write_text(json.dumps({"screens": screens, **config}))
        adb = Adb(str(self.script), SERIAL)
        follow_consent(adb, TARGET, mode, activity_witness=witness,
                       timeout=5, interval=0, clock=itertools.count().__next__)

    def make_witness(self, *, duplicate=False, **changes):
        record = {
            "schemaVersion": 1, "nonce": NONCE, "sourcePackage": APP, "sourceActivity": EVB_ACTIVITY,
            "sourceTaskId": 34, "sourcePid": 4242, "sourceVersionCode": INITIAL, "targetVersionCode": TARGET,
            "action": PERMISSION_ACTION, "uri": f"package:{APP}", "flags": 0, "elapsedRealtimeMs": 149000,
        }
        record.update(changes)
        line = WITNESS_PREFIX + json.dumps(record) + "\n"
        self.witness_path.write_text(line * (2 if duplicate else 1))
        self.witness_path.chmod(0o600)
        return ActivityWitness(self.witness_path, NONCE)

    def actions(self):
        trace = self.config.with_suffix(".trace")
        return [c for c in json.loads(trace.read_text()) if c[:2] == ["shell", "input"]]

    def test_permission_then_google_update(self):
        self.run_case("permission", screens=[settings(heading="Install apps"), settings(checked=True, heading="Install apps"), installer(), fixture()], replace_after=3)
        self.assertEqual(self.actions(), [
            ["shell", "input", "tap", "350", "240"],
            ["shell", "input", "keyevent", "KEYCODE_BACK"],
            ["shell", "input", "tap", "335", "525"],
        ])

    def test_spa_permission_uses_exact_labeled_compose_row_then_update(self):
        self.run_case("permission", screens=[spa_settings(), spa_settings(checked=True, version="0.1.605"),
                                             installer(), fixture()], replace_after=3)
        self.assertEqual(self.actions(), [
            ["shell", "input", "tap", "540", "1054"],
            ["shell", "input", "keyevent", "KEYCODE_BACK"],
            ["shell", "input", "tap", "335", "525"],
        ])

    def test_spa_never_taps_mismatched_app_version_unlabeled_row_or_scroll_container(self):
        for frame in (spa_settings(version="0.1.604"), spa_settings(unrelated=True),
                      spa_settings(role="android.widget.ScrollView")):
            with self.subTest(frame=frame), self.assertRaisesRegex(ConsentError, "permission-off proof.*SpaActivity"):
                self.config.with_suffix(".trace").unlink(missing_ok=True)
                self.run_case("permission", screens=[frame])
            self.assertEqual(self.actions(), [])

    def test_spa_route_proof_must_name_evb_in_the_resumed_task(self):
        for changes in ({"route_task": 35}, {"route_package": "com.other.app"}, {"route_package": APP + ".other"}):
            with self.subTest(changes=changes), self.assertRaisesRegex(ConsentError, "without EVB's same-task permission intent"):
                self.config.with_suffix(".trace").unlink(missing_ok=True)
                self.run_case("permission", screens=[spa_settings()], **changes)
            self.assertEqual(self.actions(), [])

    def test_historical_witness_needs_no_opaque_alias_but_retains_source_task_and_exact_ui(self):
        self.run_case("permission", witness=self.make_witness(), retained_intent=False,
                      screens=[spa_settings(), spa_settings(checked=True), installer(), fixture()], replace_after=3)
        self.assertEqual(self.actions(), [
            ["shell", "input", "tap", "540", "1054"],
            ["shell", "input", "keyevent", "KEYCODE_BACK"],
            ["shell", "input", "tap", "335", "525"],
        ])

    def test_historical_witness_does_not_authorize_wrong_task_or_unobserved_evb_main_activity(self):
        for changes in ({"source_task": 35}, {"witness_source": False}):
            with self.subTest(changes=changes), self.assertRaisesRegex(ConsentError, "same-task MainActivity"):
                self.config.with_suffix(".trace").unlink(missing_ok=True)
                self.run_case("permission", screens=[spa_settings()], witness=self.make_witness(),
                              retained_intent=False, **changes)
            self.assertEqual(self.actions(), [])

    def test_historical_witness_rejects_a_stale_mismatched_duplicate_or_replayed_launch(self):
        for changes in ({"nonce": "f9" * 16}, {"sourceTaskId": 33}, {"sourcePid": 1111},
                        {"sourceActivity": "com.evbviewer.app.Other"}, {"flags": 0x10000000},
                        {"uri": "package:com.evbviewer.app.other"}, {"targetVersionCode": 1},
                        {"elapsedRealtimeMs": 1000}, {"duplicate": True}):
            with self.subTest(changes=changes), self.assertRaises(ConsentError):
                self.config.with_suffix(".trace").unlink(missing_ok=True)
                self.run_case("permission", screens=[spa_settings()], witness=self.make_witness(**changes),
                              retained_intent=False)
            self.assertEqual(self.actions(), [])

    def test_historical_witness_does_not_allow_an_unsafe_log_or_update_only_mode(self):
        witness = self.make_witness()
        self.witness_path.chmod(0o644)
        with self.assertRaisesRegex(ConsentError, "not a private regular status log"):
            self.run_case("permission", screens=[spa_settings()], witness=witness)
        self.assertEqual(self.actions(), [])
        with self.assertRaisesRegex(ConsentError, "only on the first permission hop"):
            self.run_case("update", screens=[installer()], witness=witness)
        self.assertEqual(self.actions(), [])

    def test_update_only_supports_aosp_and_never_touches_settings(self):
        self.run_case("update", screens=[installer(AOSP, button_id=f"{AOSP}:id/ok_button"), fixture()], replace_after=1)
        self.assertEqual(self.actions(), [["shell", "input", "tap", "335", "525"]])

    def test_wrong_packages_app_label_and_non_update_controls_are_never_tapped(self):
        for frame in (
            installer("com.example.imposter", focus=GOOGLE),
            installer(button_package="com.example.imposter"),
            installer(focus="com.android.chrome"),
            installer(label="Another app"),
            installer(button="Install"),
            installer(button_id="android:id/button2"),
        ):
            with self.subTest(frame=frame[0]):
                self.config.with_suffix(".trace").unlink(missing_ok=True)
                with self.assertRaisesRegex(ConsentError, "Timed out waiting for update-dialog proof"):
                    self.run_case("update", screens=[frame])
                self.assertEqual(self.actions(), [])

    def test_version_ahead_or_already_installed_before_permission_fails_without_tapping(self):
        for code in (TARGET, TARGET + 1):
            with self.subTest(code=code), self.assertRaisesRegex(ConsentError, "before consent"):
                self.run_case("permission", screens=[settings()], installed=code)
            self.assertEqual(self.actions(), [])

    def test_first_hop_installer_is_not_enough_without_settings_proof(self):
        with self.assertRaisesRegex(ConsentError, "before EVB Settings permission"):
            self.run_case("permission", screens=[installer()])
        self.assertEqual(self.actions(), [])

    def test_never_grants_settings_permission_on_later_hops(self):
        with self.assertRaisesRegex(ConsentError, "Unexpected EVB Settings permission"):
            self.run_case("update", screens=[settings()])
        self.assertEqual(self.actions(), [])

    def test_missing_settings_checked_proof_fails_after_the_only_tap(self):
        with self.assertRaisesRegex(ConsentError, "permission-on proof"):
            self.run_case("permission", screens=[settings(), settings()])
        self.assertEqual(self.actions(), [["shell", "input", "tap", "350", "240"]])

    def test_version_change_without_ui_confirmation_is_not_success(self):
        with self.assertRaisesRegex(ConsentError, "without the expected consent"):
            self.run_case("update", screens=[installer(label="Another app")], advance_after_dumps=1)
        self.assertEqual(self.actions(), [])

    def test_unrelated_settings_control_is_never_tapped(self):
        with self.assertRaisesRegex(ConsentError, "permission-off proof"):
            self.run_case("permission", screens=[settings(unrelated_switch=True)])
        self.assertEqual(self.actions(), [])

    def test_settings_label_on_wrong_activity_is_not_permission_proof(self):
        frame = (*settings(), ".Settings$ManageExternalSourcesActivity")
        with self.assertRaisesRegex(ConsentError, "permission-off proof"):
            self.run_case("permission", screens=[frame])
        self.assertEqual(self.actions(), [])

    def test_wrong_installed_version_after_consent_is_not_success(self):
        with self.assertRaisesRegex(ConsentError, "exact version code"):
            self.run_case("update", screens=[installer(), fixture()], replace_after=1, target=TARGET + 1)
        self.assertEqual(self.actions(), [["shell", "input", "tap", "335", "525"]])


if __name__ == "__main__":
    unittest.main()
