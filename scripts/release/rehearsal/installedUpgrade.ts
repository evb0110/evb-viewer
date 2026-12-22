/** Install, update, interrupt and repair Next on a disposable runner.
 * The verified installers and isolated HTTPS feed never leave the job. */
import assert from 'node:assert/strict';
import { execFile } from 'node:child_process';
import { existsSync } from 'node:fs';
import { mkdir, mkdtemp, realpath, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { promisify } from 'node:util';
import { PDFDocument, rgb } from 'pdf-lib';
import * as v from 'valibot';
import { readRecentFiles, seedReturningAccount, type TAccountModels } from './installedAccount';
import { checkLegacyProxy } from './installedMcp';
import {
    fingerprint,
    type IInstalledNote,
    seedElectronProfile,
    waitForCheckpoint,
    waitForComposition,
    withBlockedDraftWrites,
} from './installedProfile';
import { continueDraft, opened, painted, readRecord, saveAndQuit, savedNotes } from './installedProof';
import { installedReader, type TInstalledReader, waitUntil } from './installedReader';
import { checkWindowsNamesake, checkWindowsRefusal } from './installedWindowsHold';
import type { INativeTarget } from '../nativeArtifacts';
import { installerFiles, PRIVATE_FEED_ROUTES } from './privateFeedRoutes';
import type { IPrivateFeedHandle } from './privateUpdateFeed';

const execFileAsync = promisify(execFile);

const a11yButtonSchema = v.object({
    role: v.string(),
    name: v.string(),
    enabled: v.boolean(),
});

const a11yDialogSchema = v.object({
    role: v.string(),
    name: v.string(),
    buttons: v.array(a11yButtonSchema),
});

export const a11ySnapshotSchema = v.object({
    pid: v.number(),
    alive: v.boolean(),
    dialogs: v.array(a11yDialogSchema),
    updaterTexts: v.array(v.string()),
    invoked: v.boolean(),
    installReady: v.optional(v.boolean()),
    visibleElements: v.optional(v.array(v.string())),
    // Swift's JSONEncoder omits nil optionals; the Windows probe writes null.
    invokedButton: v.optional(v.nullable(v.string()), null),
    error: v.optional(v.nullable(v.string()), null),
});

export type TA11ySnapshot = v.InferOutput<typeof a11ySnapshotSchema>;
export type TA11yProbeMode = 'inspect' | 'press-install' | 'press-save';
export type TA11yProbe = (pid: number, mode: TA11yProbeMode) => Promise<TA11ySnapshot>;

const SAVE_CHANGES_LABEL = 'Save changes';
const DISCARD_CHANGES_LABEL = 'Discard changes';
const INSTALL_LABEL = 'Install and Restart';
const HELD_PATTERNS = [/restart postponed/iu, /stayed open/iu] as const;

const WINDOWS_A11Y_SCRIPT = String.raw`
param([int]$TargetPid, [string]$Mode)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes

function Out-Snap([bool]$alive, $dialogs, $texts, [bool]$invoked, $invokedBtn, $err) {
    [ordered]@{
        pid = $TargetPid
        alive = $alive
        dialogs = @($dialogs)
        updaterTexts = @($texts)
        invoked = $invoked
        invokedButton = $invokedBtn
        error = $err
    } | ConvertTo-Json -Depth 6 -Compress
}

$proc = Get-Process -Id $TargetPid -ErrorAction SilentlyContinue
if ($null -eq $proc -or $proc.HasExited) {
    Write-Output (Out-Snap $false @() @() $false $null $null)
    exit 0
}
if ($proc.MainWindowHandle -eq [IntPtr]::Zero) {
    Write-Output (Out-Snap $true @() @() $false $null 'No MainWindowHandle yet')
    exit 0
}
try {
    $root = [System.Windows.Automation.AutomationElement]::FromHandle($proc.MainWindowHandle)
    $all = $root.FindAll([System.Windows.Automation.TreeScope]::Descendants, [System.Windows.Automation.Condition]::TrueCondition)
    $dialogs = New-Object System.Collections.ArrayList
    $texts = New-Object System.Collections.ArrayList
    $seenText = @{}
    $saveTarget = $null
    $updaterPattern = 'Restart postponed|EVB Viewer stayed open|Preparing update|Restarting to update|Updating to|is available|has been downloaded|Install and Restart|Failed to prepare|Update failed'

    foreach ($el in $all) {
        try {
            $name = [string]$el.Current.Name
            $ctrl = [string]$el.Current.ControlType.ProgrammaticName
            $loc = [string]$el.Current.LocalizedControlType
            if ($name -and ($name -match $updaterPattern) -and -not $seenText.ContainsKey($name)) {
                $seenText[$name] = $true
                [void]$texts.Add($name)
            }
            $isDialog = ($loc -match 'dialog') -or ($name -eq 'Close window with unsaved changes?') -or ($name -eq 'Updates')
            if ($isDialog -and ($ctrl -notmatch 'Button|Text')) {
                $btnCond = New-Object System.Windows.Automation.PropertyCondition(
                    [System.Windows.Automation.AutomationElement]::ControlTypeProperty,
                    [System.Windows.Automation.ControlType]::Button
                )
                $btnEls = $el.FindAll([System.Windows.Automation.TreeScope]::Descendants, $btnCond)
                $btns = New-Object System.Collections.ArrayList
                $candSave = $null
                $hasDiscard = $false
                foreach ($b in $btnEls) {
                    $bn = [string]$b.Current.Name
                    $be = [bool]$b.Current.IsEnabled
                    [void]$btns.Add([ordered]@{ role = [string]$b.Current.ControlType.ProgrammaticName; name = $bn; enabled = $be })
                    if ($bn -eq 'Save changes' -and $be) { $candSave = $b }
                    if ($bn -eq 'Discard changes') { $hasDiscard = $true }
                }
                if ($btns.Count -gt 0 -or $name -eq 'Close window with unsaved changes?' -or $name -eq 'Updates') {
                    [void]$dialogs.Add([ordered]@{ role = $ctrl; name = $name; buttons = @($btns) })
                }
                if ($hasDiscard -and $null -ne $candSave -and $null -eq $saveTarget) {
                    $saveTarget = $candSave
                }
            }
        } catch {}
    }

    $invoked = $false
    $invokedBtn = $null
    $err = $null
    if ($Mode -eq 'press-save') {
        if ($null -eq $saveTarget) {
            $err = 'Save changes button inside ConfirmClose dialog not found'
        } else {
            $patternObj = $null
            if ($saveTarget.TryGetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern, [ref]$patternObj)) {
                # Read the name first: the dialog can close, and the element with it, as soon as Invoke acts.
                $targetName = [string]$saveTarget.Current.Name
                $patternObj.Invoke()
                $invoked = $true
                $invokedBtn = $targetName
            } else {
                $err = 'Save changes button does not expose UIA InvokePattern'
            }
        }
    }
    Write-Output (Out-Snap $true $dialogs $texts $invoked $invokedBtn $err)
} catch {
    $stillUp = $null -ne (Get-Process -Id $TargetPid -ErrorAction SilentlyContinue)
    Write-Output (Out-Snap $stillUp @() @() $false $null $_.Exception.Message)
}
`;

const MACOS_A11Y_SWIFT = String.raw`
import AppKit
import ApplicationServices
import Foundation

struct BtnInfo: Encodable { let role: String; let name: String; let enabled: Bool }
struct DlgInfo: Encodable { let role: String; let name: String; let buttons: [BtnInfo] }
struct Snap: Encodable {
  let pid: Int32
  let alive: Bool
  let dialogs: [DlgInfo]
  let updaterTexts: [String]
  let invoked: Bool
  let invokedButton: String?
  let error: String?
  var installReady: Bool = false
  var visibleElements: [String] = []
}

func emit(_ snap: Snap) -> Never {
  let data = try! JSONEncoder().encode(snap)
  FileHandle.standardOutput.write(data)
  exit(0)
}

func strAttr(_ el: AXUIElement, _ attr: String) -> String {
  var value: CFTypeRef?
  guard AXUIElementCopyAttributeValue(el, attr as CFString, &value) == .success, let value else { return "" }
  return value as? String ?? ""
}

func boolAttr(_ el: AXUIElement, _ attr: String, defaultValue: Bool) -> Bool {
  var value: CFTypeRef?
  guard AXUIElementCopyAttributeValue(el, attr as CFString, &value) == .success, let num = value as? NSNumber else {
    return defaultValue
  }
  return num.boolValue
}

func childrenOf(_ el: AXUIElement) -> [AXUIElement] {
  var value: CFTypeRef?
  guard AXUIElementCopyAttributeValue(el, kAXChildrenAttribute as CFString, &value) == .success,
    let list = value as? [AXUIElement]
  else { return [] }
  return list
}

func labelOf(_ el: AXUIElement) -> String {
  let title = strAttr(el, kAXTitleAttribute as String)
  if !title.isEmpty { return title }
  let desc = strAttr(el, kAXDescriptionAttribute as String)
  if !desc.isEmpty { return desc }
  return strAttr(el, kAXValueAttribute as String)
}

guard CommandLine.arguments.count == 3, let pid = Int32(CommandLine.arguments[1]) else {
  emit(Snap(pid: 0, alive: false, dialogs: [], updaterTexts: [], invoked: false, invokedButton: nil, error: "bad args"))
}
let mode = CommandLine.arguments[2]
guard let appProc = NSRunningApplication(processIdentifier: pid), !appProc.isTerminated else {
  emit(Snap(pid: pid, alive: false, dialogs: [], updaterTexts: [], invoked: false, invokedButton: nil, error: nil))
}

let appEl = AXUIElementCreateApplication(pid)
var winVal: CFTypeRef?
let winErr = AXUIElementCopyAttributeValue(appEl, kAXWindowsAttribute as CFString, &winVal)
guard winErr == .success, let windows = winVal as? [AXUIElement] else {
  emit(Snap(pid: pid, alive: !appProc.isTerminated, dialogs: [], updaterTexts: [], invoked: false, invokedButton: nil, error: "AXWindows error \(winErr.rawValue)"))
}

let updaterRegex = try! NSRegularExpression(
  pattern: "Restart postponed|EVB Viewer stayed open|Preparing update|Restarting to update|Updating to|is available|has been downloaded|Install and Restart|Failed to prepare|Update failed|^(Restart to update|Check for Updates|Download)$",
  options: [.caseInsensitive]
)

var dialogs: [DlgInfo] = []
var texts: [String] = []
var seenTexts = Set<String>()
var saveTarget: AXUIElement?
var installTarget: AXUIElement?
let installLabel = "${INSTALL_LABEL}"
let diagnosticLabels: Set<String> = [
  "Settings", "Updates", "Close window with unsaved changes?", "Save changes", "Discard changes", installLabel
]
var visibleElements: [String] = []

func collectButtons(_ root: AXUIElement, depth: Int = 0) -> [(AXUIElement, BtnInfo)] {
  if depth > 24 { return [] }
  var result: [(AXUIElement, BtnInfo)] = []
  for child in childrenOf(root) {
    let role = strAttr(child, kAXRoleAttribute as String)
    if role == "AXButton" {
      let name = labelOf(child)
      let enabled = boolAttr(child, kAXEnabledAttribute as String, defaultValue: true)
      result.append((child, BtnInfo(role: role, name: name, enabled: enabled)))
    }
    result.append(contentsOf: collectButtons(child, depth: depth + 1))
  }
  return result
}

func walk(_ el: AXUIElement, depth: Int = 0) {
  if depth > 36 { return }
  let role = strAttr(el, kAXRoleAttribute as String)
  let subrole = strAttr(el, kAXSubroleAttribute as String)
  let name = labelOf(el)
  // Include only known UI labels, never document titles or field values.
  if visibleElements.count < 30, diagnosticLabels.contains(name) || depth < 4 {
    let kind = subrole.isEmpty ? role : "\(role):\(subrole)"
    visibleElements.append(diagnosticLabels.contains(name) ? "\(kind) \(name)" : kind)
  }
  if role == "AXButton", name == installLabel, installTarget == nil,
     boolAttr(el, kAXEnabledAttribute as String, defaultValue: true) {
    installTarget = el
  }
  if !name.isEmpty {
    let range = NSRange(location: 0, length: (name as NSString).length)
    if updaterRegex.firstMatch(in: name, options: [], range: range) != nil && !seenTexts.contains(name) {
      seenTexts.insert(name)
      texts.append(name)
    }
  }
  let isDialog = (subrole == "AXDialog" || role == "AXSheet" || name == "Close window with unsaved changes?" || name == "Updates")
    && role != "AXButton" && role != "AXStaticText"
  if isDialog {
    let found = collectButtons(el)
    let infos = found.map { $0.1 }
    if !infos.isEmpty || name == "Close window with unsaved changes?" || name == "Updates" {
      dialogs.append(DlgInfo(role: subrole.isEmpty ? role : "\(role):\(subrole)", name: name, buttons: infos))
    }
    let hasDiscard = infos.contains { $0.name == "Discard changes" }
    if hasDiscard, saveTarget == nil, let match = found.first(where: { $0.1.name == "Save changes" && $0.1.enabled }) {
      saveTarget = match.0
    }
  }
  for child in childrenOf(el) {
    walk(child, depth: depth + 1)
  }
}

for w in windows { walk(w) }

var invoked = false
var invokedBtn: String? = nil
var errMsg: String? = nil
if mode == "press-save" || mode == "press-install" {
  let target = mode == "press-install" ? installTarget : saveTarget
  if let btn = target {
    let name = labelOf(btn)
    let actErr = AXUIElementPerformAction(btn, kAXPressAction as CFString)
    if actErr == .success {
      invoked = true
      invokedBtn = name
    } else {
      errMsg = "AXPress failed with error \(actErr.rawValue)"
    }
  } else {
    errMsg = mode == "press-install"
      ? "Enabled Install and Restart button not found"
      : "Save changes button inside ConfirmClose dialog not found"
  }
}
emit(Snap(pid: pid, alive: !appProc.isTerminated, dialogs: dialogs, updaterTexts: texts, invoked: invoked, invokedButton: invokedBtn, error: errMsg,
  installReady: installTarget != nil, visibleElements: visibleElements))
`;

function hasHeldText(snapshot: TA11ySnapshot) {
    return snapshot.updaterTexts.some((text) => HELD_PATTERNS.some((pattern) => pattern.test(text)));
}

function findConfirmCloseSaveButton(snapshot: TA11ySnapshot) {
    for (const dialog of snapshot.dialogs) {
        const hasDiscard = dialog.buttons.some((button) => button.name === DISCARD_CHANGES_LABEL);
        if (!hasDiscard) {
            continue;
        }
        const save = dialog.buttons.find((button) => button.name === SAVE_CHANGES_LABEL && /button/iu.test(button.role) && button.enabled);
        if (save) {
            return { dialog, save };
        }
    }
    return null;
}

function formatA11yDiagnostics(phase: string, last: TA11ySnapshot | null, current: TA11ySnapshot | null) {
    return JSON.stringify({
        phase,
        lastDialogs: last?.dialogs ?? [],
        lastUpdaterTexts: last?.updaterTexts ?? [],
        lastInstallReady: last?.installReady ?? null,
        lastVisibleElements: last?.visibleElements ?? [],
        lastError: last?.error ?? null,
        currentAlive: current?.alive ?? null,
        currentDialogs: current?.dialogs ?? [],
        currentUpdaterTexts: current?.updaterTexts ?? [],
        currentInstallReady: current?.installReady ?? null,
        currentVisibleElements: current?.visibleElements ?? [],
        currentError: current?.error ?? null,
    });
}

async function createPlatformA11yProbe(platform: INativeTarget['platform']): Promise<{ probe: TA11yProbe; cleanup: () => Promise<void> }> {
    if (platform === 'win32') {
        const dir = await mkdtemp(join(tmpdir(), 'evb-rehearsal-a11y-'));
        const scriptPath = join(dir, 'a11y.ps1');
        await writeFile(scriptPath, WINDOWS_A11Y_SCRIPT, 'utf8');
        return {
            probe: async (pid, mode) => {
                const { stdout } = await execFileAsync(
                    'powershell.exe',
                    ['-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-File', scriptPath, String(pid), mode],
                    { timeout: 30_000, windowsHide: true },
                );
                return v.parse(a11ySnapshotSchema, JSON.parse(stdout.trim()));
            },
            cleanup: async () => {
                await rm(dir, { recursive: true, force: true });
            },
        };
    }
    if (platform === 'darwin') {
        const dir = await mkdtemp(join(tmpdir(), 'evb-rehearsal-a11y-'));
        const srcPath = join(dir, 'a11y.swift');
        const binPath = join(dir, 'a11y');
        await writeFile(srcPath, MACOS_A11Y_SWIFT, 'utf8');
        await execFileAsync('swiftc', [srcPath, '-o', binPath], { timeout: 60_000 });
        return {
            probe: async (pid, mode) => {
                const { stdout } = await execFileAsync(binPath, [String(pid), mode], { timeout: 30_000 });
                return v.parse(a11ySnapshotSchema, JSON.parse(stdout.trim()));
            },
            cleanup: async () => {
                await rm(dir, { recursive: true, force: true });
            },
        };
    }
    throw new Error('Accessibility dirty-tab update probe is only supported on Windows and macOS, got ' + platform);
}

export async function installStagedUpdateWithDirtySave(
    reader: TInstalledReader,
    options: {
        readonly platform: INativeTarget['platform'];
        readonly pid: number;
        readonly file: string;
        readonly beforeFingerprint: string;
        readonly expectedNotes: readonly IInstalledNote[];
        readonly probe?: TA11yProbe;
        readonly timeoutMs?: number;
    },
) {
    const owned = options.probe ? null : await createPlatformA11yProbe(options.platform);
    const probe = options.probe ?? owned?.probe;
    assert.ok(probe);
    const timeoutMs = options.timeoutMs ?? 60_000;
    let phase = 'trigger-install';
    let lastSnapshot: TA11ySnapshot | null = null;

    const assertNoHeld = (snap: TA11ySnapshot, stage: string) => {
        if (hasHeldText(snap)) {
            throw new Error(`Updater entered Held state during ${stage}: ${formatA11yDiagnostics(stage, lastSnapshot, snap)}`);
        }
    };

    try {
        if (options.platform === 'darwin') {
            // A staged receipt cannot tell whether the UI has reached Ready or
            // which control the next Tab would focus after the Ready toast.
            await reader.keys('escape', ...SETTINGS_UPDATES_SEARCH);
            phase = 'wait-install-ready';
            await waitUntil(
                'enabled Install and Restart button',
                async () => {
                    const snap = await probe(options.pid, 'inspect');
                    lastSnapshot = snap;
                    assert.ok(snap.alive, 'Reader exited before Install and Restart became available');
                    assertNoHeld(snap, phase);
                    return snap.installReady === true;
                },
                Math.min(timeoutMs, 25_000),
            );

            phase = 'press-install';
            const snap = await probe(options.pid, 'press-install');
            lastSnapshot = snap;
            assert.ok(snap.invoked && snap.invokedButton === INSTALL_LABEL, 'Failed to invoke Install and Restart by role and label');
        } else {
            await installStagedUpdate(reader);
        }

        phase = 'wait-confirm-close';
        await waitUntil(
            'ConfirmClose dialog with Save changes button',
            async () => {
                const snap = await probe(options.pid, 'inspect');
                lastSnapshot = snap;
                if (!snap.alive) {
                    throw new Error('Reader exited before ConfirmClose appeared for dirty tab');
                }
                assertNoHeld(snap, phase);
                return findConfirmCloseSaveButton(snap) !== null;
            },
            Math.min(timeoutMs, 25_000),
        );

        phase = 'press-save-changes';
        let pressed = false;
        let pressError: string | null = null;
        for (let attempt = 0; attempt < 3 && !pressed; attempt += 1) {
            const snap = await probe(options.pid, 'press-save');
            lastSnapshot = snap;
            assertNoHeld(snap, phase);
            if (snap.invoked && snap.invokedButton === SAVE_CHANGES_LABEL) {
                pressed = true;
                break;
            }
            if (!snap.alive) {
                throw new Error(`Reader exited before Save changes could be invoked (earlier attempt: ${pressError ?? 'none'})`);
            }
            pressError = snap.error ?? 'not invoked';
            await delay(400);
        }
        assert.ok(pressed, 'Failed to invoke Save changes button by role and label inside ConfirmClose');

        phase = 'wait-exit-after-save';
        await waitUntil(
            'reader exit after Save changes during update restart',
            async () => {
                const snap = await probe(options.pid, 'inspect');
                lastSnapshot = snap;
                if (!snap.alive) {
                    return true;
                }
                assertNoHeld(snap, phase);
                return false;
            },
            timeoutMs,
        );

        phase = 'verify-saved-pdf';
        assert.notEqual(await fingerprint(options.file), options.beforeFingerprint, 'Dirty PDF bytes must change after Save changes');
        assert.deepEqual(await savedNotes(options.file), options.expectedNotes);
        console.log('Dirty tab saved via ConfirmClose Save changes and exited cleanly without Held');
    } catch (error) {
        let currentSnapshot: TA11ySnapshot | null = null;
        try {
            currentSnapshot = await probe(options.pid, 'inspect');
        } catch {
            // Keep lastSnapshot if the process already exited or probe failed.
        }
        console.error('Dirty-tab update restart failure diagnostics:', formatA11yDiagnostics(phase, lastSnapshot, currentSnapshot));
        throw error;
    } finally {
        if (owned) {
            await owned.cleanup();
        }
    }
}

interface ILeg {
    readonly tag: string;
    readonly version: string;
    readonly stage: string;
}

const firstText = '2';

// Settings opens as a tab page with focus in its search input (Track D #2835).
// Replacing the filter with "updates" isolates the Updates section so one Tab
// reaches its primary action button (Check in Idle, Download in Available,
// Install in Ready, Cancel in Held).
const SETTINGS_UPDATES_SEARCH = ['settings', 'select-all', 'u', 'p', 'd', 'a', 't', 'e', 's'] as const;
export const SETTINGS_UPDATES_ACTION = [...SETTINGS_UPDATES_SEARCH, 'tab', 'enter'] as const;

export async function installStagedUpdate(reader: TInstalledReader) {
    // Dismiss Panel::Updates if manual staging opened it, then trigger Install
    // via Settings -> Updates -> Install and Restart.
    await reader.keys('escape', ...SETTINGS_UPDATES_ACTION);
}

type TStageFeed = Pick<IPrivateFeedHandle, 'requests' | 'setPolicy' | 'asset'>;

function offered(feed: TStageFeed, leg: ILeg) {
    feed.setPolicy({ activeNextTag: leg.tag, publishedNextTags: null, withdrawnTags: [] });
    return feed.requests.length;
}

async function installLocal(reader: TInstalledReader, target: INativeTarget, feed: IPrivateFeedHandle, leg: ILeg) {
    const { primary } = installerFiles(target, leg.tag);
    const digest = feed.asset(leg.tag, primary);
    assert.ok(digest);
    await reader.install(join(leg.stage, primary), digest.sha256, leg.version);
    await reader.verifyNative(leg.version);
}

function requested(feed: TStageFeed, since: number, scheme: 'http' | 'https', name: string) {
    return feed.requests
        .slice(since)
        .some(
            (event) =>
                event.scheme === scheme && event.method === 'GET' && event.status === 200 && event.path.split('?')[0]?.endsWith('/' + name),
        );
}

export async function stageSuccessor(reader: TInstalledReader, target: INativeTarget, feed: TStageFeed, next: ILeg) {
    assert.ok(reader.stage);
    const { primary, other } = installerFiles(target, next.tag);
    const name = target.platform === 'darwin' ? other[0] : primary;
    assert.ok(name);
    const bytes = feed.asset(next.tag, name);
    assert.ok(bytes);
    const cursor = offered(feed, next);
    const releases = () =>
        feed.requests
            .slice(cursor)
            .filter(
                (request) =>
                    request.scheme === 'https' &&
                    request.status === 200 &&
                    request.path === PRIVATE_FEED_ROUTES.githubReleaseByTag + next.tag,
            ).length;
    await reader.keys(...SETTINGS_UPDATES_ACTION);
    await waitUntil('native eligibility and release metadata', async () => releases() > 0, 30_000);
    const receipt = join(reader.stage, 'stage.json');
    const lock = join(reader.stage, '.lock');
    const reuse = existsSync(receipt);
    // Manual check opens Panel::Updates on row 0 (Check) once Available settles.
    // Row 1 is Download; triggering it closes the modal so later idle ticks are inert.
    await delay(1_000);
    await reader.keys('down', 'enter');
    let retry = Date.now() + 3_000;
    await waitUntil(
        'verified successor stage',
        async () => {
            const downloadStarted = reuse
                ? releases() >= 2 || !(await reader.stageIdle())
                : requested(feed, cursor, 'https', name) || releases() >= 2 || existsSync(lock);
            if (!downloadStarted && Date.now() >= retry) {
                // If Panel::Updates opened after the initial Down+Enter, dismiss it
                // and trigger Download directly from Settings -> Updates.
                await reader.keys('escape', ...SETTINGS_UPDATES_ACTION);
                retry = Date.now() + 3_000;
            }
            // stage.json is written before the second eligibility check and
            // the publisher verification. It can survive a previous launch.
            if (releases() < 2 || !(await reader.stageIdle())) {
                return false;
            }
            const raw = await readRecord(receipt);
            if (!raw) {
                return false;
            }
            const stage = v.parse(v.object({ tag: v.string(), artifact: v.string(), sha256: v.string(), size: v.number() }), raw);
            assert.deepEqual(stage, { tag: next.tag.slice('next-'.length), artifact: name, sha256: bytes.sha256, size: bytes.size });
            return true;
        },
        120_000,
    );
    if (!reuse) {
        assert.ok(requested(feed, cursor, 'https', name));
    }
    // Allow Event::Ready to finish opening Panel::Updates on the UI thread before callers continue.
    await delay(800);
    console.log('Native client verified the private successor', next.tag, name, bytes.sha256);
}

export async function cancelFailedRestart(reader: TInstalledReader, file: string, expected: string, annotation: string) {
    const original = await fingerprint(file);
    const draft = await waitForComposition(reader.profile, file, expected);
    assert.equal(draft.annotation, annotation);
    const pid = await reader.keys();
    assert.ok(pid);
    // Dismiss Panel::Updates and close the Settings tab so focus returns to the note editor.
    await reader.keys('escape', 'close');
    await withBlockedDraftWrites(draft.directory, async () => {
        await reader.keys('end', 'space', '2');
        // Open Settings -> Updates and trigger Install, which holds on the blocked draft write.
        await reader.keys(...SETTINGS_UPDATES_ACTION);
        await delay(800);
        // Settings remains reachable while State::Held; trigger Cancel, then close the Settings
        // tab. Closing the tab is blocked by may_close until Cancel clears State::Held, so only
        // a live Cancel returns keyboard focus to the same note editor.
        await reader.keys(...SETTINGS_UPDATES_ACTION);
        await reader.keys('close');
    });
    assert.deepEqual(await waitForComposition(reader.profile, file, expected), draft);
    await reader.keys('end', 'space', '3');
    const text = expected + ' 2 3';
    assert.equal((await waitForComposition(reader.profile, file, text)).annotation, annotation);
    assert.equal(await reader.keys(), pid);
    assert.equal(existsSync(join(reader.profile, 'update-health.json')), false);
    assert.equal(await fingerprint(file), original);
    console.log('Cancelled after a blocked checkpoint. The same editor retained both edits and no install attempt was charged.');
    return text;
}

async function document(directory: string, label: string, markPage = false) {
    const file = join(directory, 'claim #1.pdf');
    const pdf = await PDFDocument.create();
    const page = pdf.addPage([612, 792]);
    page.drawText(label, { x: 40, y: 730, size: 16 });
    if (markPage) {
        // Only the PDF we edit has this mark. installedWindow.c looks for
        // it away from the note editor, including after interrupted recovery.
        page.drawRectangle({ x: 420, y: 690, width: 36, height: 36, color: rgb(1, 0, 1) });
    }
    await writeFile(file, await pdf.save(), { flag: 'wx' });
    return realpath(file);
}

// Use never-opened files so neither a restored tab nor a stale recent entry
// can stand in for delivery of the launch request. Both starts are cold.
async function checkMacColdStarts(reader: TInstalledReader, directory: string) {
    for (const route of ['argv', 'open-file']) {
        await reader.stopped();
        const folder = join(directory, route);
        await mkdir(folder);
        const source = await document(folder, 'Cold start ' + route);
        const original = await fingerprint(source);
        assert.ok(!(await readRecentFiles(reader.profile)).some((entry) => entry.originalPath === source));
        if (route === 'argv') {
            reader.start(source);
        } else {
            await reader.openFile(source);
        }
        await waitUntil('native macOS cold ' + route, async () => (await readRecentFiles(reader.profile))[0]?.originalPath === source);
        await reader.keys('quit');
        await reader.stopped();
        assert.equal(await fingerprint(source), original);
        console.log('Native macOS cold start opened the requested PDF', route);
    }
}

export async function exerciseInstalledUpdates(
    target: INativeTarget,
    directory: string,
    feed: IPrivateFeedHandle,
    builds: readonly ILeg[],
    models: TAccountModels,
) {
    const [candidate, successor, repair] = builds;
    assert.ok(candidate && successor && repair);
    const reader = await installedReader(directory, target);
    const verifyElectron = await seedElectronProfile(reader.profile);
    const earlier = join(directory, 'earlier');
    await mkdir(earlier);
    const verifyAccount = await seedReturningAccount(reader.profile, await document(earlier, 'Previous document'), models);
    const source = await document(directory, 'Private upgrade check', target.platform === 'linux');
    const verifyProfiles = async (version: string) => {
        await verifyAccount();
        await verifyElectron();
        console.log('Preserved settings, recent PDF, pending provider, heb and fra models and separate Electron profile', version);
    };
    const original = await fingerprint(source);
    const direct = target.platform !== 'linux';
    const start = feed.requests.length;
    try {
        offered(feed, candidate);
        await installLocal(reader, target, feed, candidate);
        reader.start(source);
        await opened(reader, candidate.version, source);
        await reader.keys('note', 'place', firstText);
        const note = await waitForComposition(reader.profile, source, firstText);
        await verifyProfiles(candidate.version);
        let text = firstText + ' 2';
        if (direct) {
            await stageSuccessor(reader, target, feed, successor);
            text = await cancelFailedRestart(reader, source, firstText, note.annotation);
        } else {
            await continueDraft(reader, source, note.annotation, firstText, '2');
        }
        assert.equal(await fingerprint(source), original);
        assert.equal(note.kind, 'note');
        const saved = { annotation: note.annotation, kind: note.kind, text };
        const { primary } = installerFiles(target, successor.tag);
        const bytes = feed.asset(successor.tag, primary);
        assert.ok(bytes);
        const installer = join(successor.stage, primary);
        if (target.platform === 'win32') {
            await checkWindowsRefusal(reader, installer, bytes.sha256, candidate.version);
        }
        await saveAndQuit(reader, source, [saved]);
        let published = await fingerprint(source);
        const expectedSaved: IInstalledNote[] = [saved];
        if (target.platform === 'win32') {
            await checkWindowsNamesake(reader, directory, installer, bytes.sha256, candidate.version);
        }
        if (direct) {
            reader.start(source);
            await opened(reader, candidate.version, source);
            // Leave source open with a committed unsaved edit so Install and Restart exercises
            // ConfirmClose -> Save changes -> post-save reopen -> relaunch without entering Held.
            await reader.keys('note', 'place', '4');
            const dirtyNote = await waitForComposition(reader.profile, source, '4');
            assert.equal(dirtyNote.kind, 'note');
            assert.notEqual(dirtyNote.annotation, note.annotation);
            await reader.keys('commit');
            const dirtySaved: IInstalledNote = { annotation: dirtyNote.annotation, kind: dirtyNote.kind, text: '4' };
            await waitForCheckpoint(reader.profile, source, dirtySaved);
            assert.equal(await fingerprint(source), published);
            await stageSuccessor(reader, target, feed, successor);
            const previous = await reader.keys();
            assert.ok(previous);
            expectedSaved.push(dirtySaved);
            await installStagedUpdateWithDirtySave(reader, {
                platform: target.platform,
                pid: previous,
                file: source,
                beforeFingerprint: published,
                expectedNotes: expectedSaved,
            });
            await opened(reader, successor.version, undefined, previous);
            published = await fingerprint(source);
            assert.deepEqual(await savedNotes(source), expectedSaved);
            console.log('Native updater saved dirty tab and relaunched without installer input', successor.version);
            // The installed launcher owns restart. Forward the PDF to the
            // new reader, then require real paint and a clean second start.
            reader.start(source);
            await painted(reader, successor.version, 1);
            await reader.keys('quit');
            await reader.stopped();
            reader.start(source);
            await painted(reader, successor.version, 2);
        } else {
            offered(feed, successor);
            await installLocal(reader, target, feed, successor);
            reader.start(source);
            await opened(reader, successor.version, source);
        }
        await verifyProfiles(successor.version);
        if (direct) {
            await delay(1_000);
        }
        await reader.keys('note', 'place', '3');
        const second = await waitForComposition(reader.profile, source, '3');
        assert.equal(second.kind, 'note');
        assert.notEqual(second.annotation, note.annotation);
        assert.equal(await fingerprint(source), published);
        await reader.interrupt();
        // Withdraw only `successor` while leaving the earlier `candidate` published in the
        // catalog: Landing must fall back to `candidate` instead of offering `successor` or `repair`.
        feed.setPolicy({
            activeNextTag: null,
            publishedNextTags: [candidate.tag, successor.tag],
            withdrawnTags: [successor.tag],
        });
        const fallbackResponse = await fetch(feed.httpsOrigin + PRIVATE_FEED_ROUTES.landingNext, {
            signal: AbortSignal.timeout(15_000),
        });
        assert.equal(fallbackResponse.status, 200);
        const fallback = v.parse(v.object({ release: v.object({ tag: v.string() }) }), await fallbackResponse.json());
        assert.equal(fallback.release.tag, candidate.tag);
        // When no non-withdrawn Next release remains, Landing refuses with 503.
        feed.setPolicy({ activeNextTag: null, publishedNextTags: null, withdrawnTags: [successor.tag] });
        const response = await fetch(feed.httpsOrigin + PRIVATE_FEED_ROUTES.landingNext, {
            signal: AbortSignal.timeout(15_000),
        });
        assert.equal(response.status, 503);
        await response.arrayBuffer();
        await reader.disable();
        // The higher package was admitted and pinned before withdrawal.
        // Neither the failed executable nor a functioning feed is needed.
        await installLocal(reader, target, feed, repair);
        reader.start();
        await opened(reader, repair.version);
        await verifyProfiles(repair.version);
        if (direct) {
            await delay(1_000);
        }
        assert.equal(await fingerprint(source), published);
        await continueDraft(reader, source, second.annotation, '3', '4');
        await saveAndQuit(reader, source, [...expectedSaved, { annotation: second.annotation, kind: second.kind, text: '3 4' }]);
        const repaired = await fingerprint(source);
        if (target.platform === 'darwin') {
            await checkMacColdStarts(reader, directory);
        }
        await checkLegacyProxy(reader.executable, reader.asar);
        await reader.uninstall();
        await verifyProfiles('uninstalled');
        assert.equal(await fingerprint(source), repaired);
        assert.equal((await savedNotes(source)).length, expectedSaved.length + 1);
        console.log('Electron settings and Local Storage unchanged through Next installation, upgrade, repair and removal.');
        console.log(
            JSON.stringify({
                installed: target,
                versions: builds.map((leg) => leg.version),
                source: original,
                published,
                repaired,
                notes: expectedSaved.length + 1,
                kinds: [...expectedSaved.map((entry) => entry.kind), second.kind],
            }),
        );
    } catch (error) {
        await reader.captureFailure().catch(() => console.warn('Failed to capture rehearsal diagnostics'));
        throw error;
    } finally {
        const requests = feed.requests
            .slice(start)
            .map(({ method, path, scheme, status }) => ({ method, path: path.split('?')[0], scheme, status }));
        console.log(JSON.stringify({ installedRequests: requests.slice(-60) }));
    }
}
