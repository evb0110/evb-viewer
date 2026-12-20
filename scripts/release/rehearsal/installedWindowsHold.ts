import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { constants } from 'node:fs';
import { copyFile, mkdtemp } from 'node:fs/promises';
import { basename, dirname, join } from 'node:path';
import { fingerprint } from './installedProfile';
import type { TInstalledReader } from './installedReader';

/** NSIS must defer while the installed Next reader is active. It must
 * never terminate the reader or another process with the same image name. */
export async function checkWindowsRefusal(
    reader: Pick<TInstalledReader, 'executable' | 'keys' | 'verifyNative'>,
    installer: string,
    sha256: string,
    version: string,
) {
    assert.equal(process.platform, 'win32');

    const pid = await reader.keys();
    assert.ok(pid);
    await refused(reader, installer, sha256, version);
    assert.equal(await reader.keys(), pid);
}

export async function checkWindowsNamesake(
    reader: Pick<TInstalledReader, 'executable' | 'verifyNative'>,
    directory: string,
    installer: string,
    sha256: string,
    version: string,
) {
    assert.equal(process.platform, 'win32');

    // Also check a different process with the same image name outside the
    // install tree. Its only work is to echo stdin until the test sends EOF.
    const other = join(await mkdtemp(join(directory, 'other-')), basename(reader.executable));
    await copyFile(process.execPath, other, constants.COPYFILE_EXCL);
    const processWithSameName = spawn(other, ['-e', 'process.stdin.pipe(process.stdout)'], { windowsHide: true });
    const stopped = once(processWithSameName, 'close');
    try {
        await once(processWithSameName, 'spawn');
        await refused(reader, installer, sha256, version);
        processWithSameName.stdin.end('still here');
        const [reply] = await once(processWithSameName.stdout, 'data', { signal: AbortSignal.timeout(10_000) });
        assert.equal(reply.toString(), 'still here');
    } finally {
        processWithSameName.stdin.end();
        assert.deepEqual(await stopped, [0, null]);
    }
}

async function refused(reader: Pick<TInstalledReader, 'executable' | 'verifyNative'>, installer: string, sha256: string, version: string) {
    const current = await fingerprint(reader.executable);
    const root = dirname(reader.executable);
    assert.equal(await fingerprint(installer), sha256);
    const started = performance.now();
    // Match evb-updater's actual silent update. NSIS parses /D= raw, last.
    const child = spawn(installer, ['--updated', '/S', '/D=' + root], {
        windowsVerbatimArguments: true,
        windowsHide: true,
        stdio: 'ignore',
    });
    const [code, signal] = await once(child, 'close', { signal: AbortSignal.timeout(90_000) });
    assert.equal(signal, null);
    assert.ok(typeof code === 'number' && code !== 0, 'NSIS replaced a running application');
    const elapsed = performance.now() - started;
    assert.ok(elapsed >= 28_000, 'NSIS did not enter the running-app wait');
    assert.equal(await fingerprint(reader.executable), current);
    await reader.verifyNative(version);
    console.log('NSIS left the installed build intact after', Math.round(elapsed), 'ms, exit', code);
}
