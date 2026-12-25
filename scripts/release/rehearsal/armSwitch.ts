/** One hosted Windows ARM64 run of the switch of Stable from Electron 0.1.637 to native:
 * real setups, the real profile of a throwaway runner, one draft that has to survive. */
import assert from 'node:assert/strict';
import { execFile, spawn } from 'node:child_process';
import { existsSync } from 'node:fs';
import { mkdir, open, readFile, readdir, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { promisify } from 'node:util';
import { PDFDocument, StandardFonts } from 'pdf-lib';
import { createCanonicalTextBoxWithPointer } from '@tests/e2e/electron/helpers/viewerAnnotations';
import { withInstalledElectron } from './installedElectron';
import { fingerprint, waitForCheckpoint } from './installedProfile';
import { savedNotes } from './installedProof';
import { waitUntil } from './installedReader';

const run = promisify(execFile);
const [oldSetup, newSetup, version, work] = process.argv.slice(2);
assert.ok(oldSetup && newSetup && version && work);
// Only a throwaway runner: this installs and removes the app of the signed-in user.
assert.equal(process.env.RUNNER_ENVIRONMENT, 'github-hosted');
assert.equal(process.platform, 'win32');
assert.equal(process.arch, 'arm64');

const local = process.env.LOCALAPPDATA!;
const profile = join(process.env.APPDATA!, 'EVB Viewer');
const state = join(local, 'evb-viewer-state');
const app = join(local, 'Programs', 'EVB Viewer');
const executable = join(app, 'EVB Viewer.exe');
const shots = join(work, 'shots');
const text = 'Draft of the old version';

async function powershell(script: string) {
    const result = await run('powershell.exe', ['-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-Command', script + '; exit 0'], {
        timeout: 120_000,
        maxBuffer: 16 * 1024 * 1024,
        encoding: 'utf8',
    });
    return result.stdout.trim();
}
const ok = (message: string) => console.log('ok: ' + message);

async function setup(file: string, args: string[]) {
    const start = Date.now();
    // NSIS takes the folder after _?= without quotes.
    await run(file, args, { timeout: 300_000, windowsVerbatimArguments: true });
    console.log(`setup ${args.join(' ')} ended with 0 after ${Math.round((Date.now() - start) / 1000)} s`);
}

async function shot(name: string) {
    await powershell(
        `Add-Type -AssemblyName System.Windows.Forms,System.Drawing; $b=[Windows.Forms.Screen]::PrimaryScreen.Bounds; ` +
            `$i=New-Object Drawing.Bitmap $b.Width,$b.Height; $g=[Drawing.Graphics]::FromImage($i); ` +
            `$g.CopyFromScreen($b.Location,[Drawing.Point]::Empty,$b.Size); $i.Save('${join(shots, name + '.png')}')`,
    ).catch((error: unknown) => console.log('no picture', name, String(error).slice(0, 300)));
}

async function machine(file: string) {
    const handle = await open(file);
    try {
        const head = Buffer.alloc(4096);
        await handle.read(head, 0, head.length, 0);
        return head.readUInt16LE(head.readUInt32LE(0x3c) + 4).toString(16);
    } finally {
        await handle.close();
    }
}

const registered = () =>
    powershell(
        `Get-ItemProperty 'HKCU:\\Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\*','HKLM:\\Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\*' ` +
            `-ErrorAction SilentlyContinue | Where-Object DisplayName -Match 'EVB' | ForEach-Object { $_.DisplayVersion }`,
    );
const processes = () => powershell(`(Get-Process 'EVB Viewer','evb-engine' -ErrorAction SilentlyContinue | Measure-Object).Count`);
const tree = async (folder: string) =>
    new Map(
        await Promise.all(
            (await readdir(folder, { withFileTypes: true, recursive: true }))
                .filter((entry) => entry.isFile())
                .map(async (entry) => {
                    const file = join(entry.parentPath, entry.name);
                    return [file, await fingerprint(file)] as const;
                }),
        ),
    );
const changed = (before: Map<string, string>, after: Map<string, string>) =>
    [...before].filter(([file, hash]) => after.get(file) !== hash).map(([file]) => file);

await mkdir(shots, { recursive: true });
const source = join(work, 'switch.pdf');
const pdf = await PDFDocument.create();
const font = await pdf.embedFont(StandardFonts.Helvetica);
for (let page = 1; page <= 3; page += 1) {
    pdf.addPage([595, 842]).drawText('ARM64 switch, page ' + page, { x: 60, y: 760, size: 28, font });
}
await writeFile(source, await pdf.save());
const original = await fingerprint(source);

assert.equal(await registered(), '');
await setup(oldSetup, ['/S', '/currentuser']);
assert.equal(await registered(), '0.1.637');
assert.equal(await machine(executable), 'aa64');
ok('0.1.637 for ARM64 installed');

const annotation = await withInstalledElectron({ executable } as Parameters<typeof withInstalledElectron>[0], source, async (page) => {
    try {
        const id = await createCanonicalTextBoxWithPointer(page, text, { x: 0.4, y: 0.4 });
        const [namespace, ...more] = await readdir(state);
        assert.ok(namespace && !more.length, 'one document store expected');
        await waitForCheckpoint(join(state, namespace), source, { annotation: id, kind: 'text-box', text });
        return id;
    } finally {
        await shot('1-old');
    }
});
await powershell(`Get-Process 'EVB Viewer' -ErrorAction SilentlyContinue | Stop-Process -Force; Start-Sleep 3`);
assert.equal(await fingerprint(source), original);
ok('0.1.637 kept a text box as a draft and was ended; the PDF is unchanged');

const profileBefore = await tree(profile);
const stateBefore = await tree(state);
await setup(newSetup, ['/S', '/currentuser']);
assert.equal(await registered(), version);
assert.equal(await machine(executable), 'aa64');
assert.equal(await machine(join(app, 'evb-engine.exe')), 'aa64');
assert.ok(!existsSync(join(app, 'resources', 'app.asar')), 'the old version is still there');
assert.deepEqual(changed(profileBefore, await tree(profile)), []);
assert.deepEqual(changed(stateBefore, await tree(state)), []);
console.log('files of the app:', (await readdir(app, { recursive: true })).join(', '));
console.log('version:', await powershell(`(Get-Item '${executable}').VersionInfo.ProductVersion; (Get-AuthenticodeSignature '${executable}').Status`));
ok(`${version} for ARM64 installed; ${profileBefore.size} profile files and ${stateBefore.size} document files unchanged`);

const log = join(work, 'view-check.jsonl');
const check = await run(executable, ['--view-check', source, log], { timeout: 300_000 }).then(
    () => 'passed',
    (error: unknown) => 'FAILED ' + String(error).slice(0, 500),
);
console.log('view check', check, existsSync(log) ? (await readFile(log, 'utf8')).slice(0, 3000) : 'no log');
await run(executable, ['--inspect-profile', profile, state], { timeout: 60_000, maxBuffer: 64 * 1024 * 1024 }).then(
    ({ stdout }) => console.log('profile check', stdout.trim().split('\n').at(-1)),
    (error: unknown) => console.log('profile check failed', String(error).slice(0, 500)),
);

const child = spawn(executable, [], { stdio: 'ignore', detached: true });
child.unref();
await waitUntil('window of the native app', async () => (await powershell(`(Get-Process -Id ${child.pid} -ErrorAction Stop).MainWindowHandle`)) !== '0', 120_000);
await delay(25_000);
await shot('2-native');
assert.equal(child.exitCode, null);
const health = join(profile, 'update-candidate-health.json');
console.log('start record:', existsSync(health) ? await readFile(health, 'utf8') : 'none');
ok('native started from the taken-over profile');

// Real key presses in the foreground window.
const keys = async (send: string) =>
    console.log(
        'keys',
        send,
        await powershell(
            `Add-Type 'using System; using System.Runtime.InteropServices; public static class F { [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h); [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow(); }'; ` +
                `$p=Get-Process -Id ${child.pid}; $null=(New-Object -ComObject WScript.Shell).AppActivate($p.Id); $null=[F]::SetForegroundWindow($p.MainWindowHandle); Start-Sleep 1; ` +
                `"in front: $([F]::GetForegroundWindow() -eq $p.MainWindowHandle)"; Add-Type -AssemblyName System.Windows.Forms; [Windows.Forms.SendKeys]::SendWait('${send}')`,
        ),
    );
try {
    await keys('^s');
    await waitUntil('the draft in the PDF', async () => (await fingerprint(source)) !== original, 40_000);
} finally {
    await shot('3-saved');
}
assert.deepEqual(await savedNotes(source), [{ annotation, kind: 'text-box', text }]);
ok('native took the draft over and Save wrote it into the PDF');
await keys('^q');
await waitUntil('a normal end', async () => (await processes()) === '0', 60_000);
ok('native ended, no process left');

const saved = await fingerprint(source);
const profileLast = await tree(profile);
await setup(join(app, 'Uninstall EVB Viewer.exe'), ['/S', '/currentuser', '_?=' + app]);
assert.equal(await registered(), '');
assert.ok(!existsSync(executable));
assert.deepEqual(changed(profileLast, await tree(profile)), []);
assert.equal(await fingerprint(source), saved);
console.log('left in the app folder:', existsSync(app) ? (await readdir(app)).join(', ') : 'no folder');
ok('uninstalled; profile and PDF are unchanged');
