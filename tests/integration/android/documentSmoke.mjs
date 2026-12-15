import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { runShareSmoke } from './shareSmoke.mjs';

// A direct OPFS createWritable round trip passes on WebView 124 even though
// worker-owned manifest move() throws. Require an actual workspace import.
export async function runDocumentSmoke(page, serial) {
    await openDocument(page, serial, 'VIEW');
    await openDocument(page, serial, 'SEND');
}

async function openDocument(page, serial, action) {
    assert.match(serial, /^emulator-\d+$/u);
    const fixture = readFileSync(new URL('../../fixtures/release/packaged-core-smoke.pdf', import.meta.url));
    const name = 'EVB-' + randomUUID() + '.pdf';
    const files = 'content://media/external/file';
    const adb = (args, input) => execFileSync('adb', ['-s', serial, ...args], { input, timeout: 30_000 });
    const shell = (command, input) => adb(['shell', command], input).toString();
    shell(
        'content insert --uri ' +
            files +
            ' --bind _display_name:s:' +
            name +
            ' --bind mime_type:s:application/pdf --bind relative_path:s:Download/',
    );
    const row = shell('content query --uri ' + files + ' --projection _id --where "_display_name=\'' + name + '\'"');
    const id = /\b_id=(\d+)\b/u.exec(row)?.[1];
    assert.ok(id, 'Cannot stage the emulator MediaStore PDF fixture');
    const uri = files + '/' + id;
    try {
        shell('content write --uri ' + uri, fixture);
        assert.deepEqual(adb(['exec-out', 'content', 'read', '--uri', uri]), fixture);
        // Unlike Activity.startActivity, adb shell am doesn't copy EXTRA_STREAM to
        // ClipData. Also pass the same data URI so the system grants read access.
        const stream = action === 'SEND' ? ' --eu android.intent.extra.STREAM ' + uri : '';
        shell(
            'am start -W -p com.evbviewer.app -a android.intent.action.' +
                action +
                ' -d ' +
                uri +
                stream +
                ' -t application/pdf --grant-read-uri-permission',
        );
        await page.waitForFunction(
            async ({ fileName, size }) => {
                const root = await navigator.storage.getDirectory();
                const directory = await root.getDirectoryHandle('documents').catch(() => null);
                if (!directory) {
                    return false;
                }
                for await (const entry of directory.values()) {
                    if (entry.kind !== 'directory') {
                        continue;
                    }
                    const handle = await entry.getFileHandle('manifest.json').catch(() => null);
                    if (!handle) {
                        continue;
                    }
                    const manifest = await handle
                        .getFile()
                        .then((file) => file.text())
                        .then(JSON.parse)
                        .catch(() => null);
                    if (manifest?.name === fileName && manifest.current?.length === size) {
                        return true;
                    }
                }
                return false;
            },
            { fileName: name, size: fixture.length },
            { timeout: 60_000, polling: 500 },
        );
        await page.waitForFunction((fileName) => document.title.includes(fileName), name, { timeout: 60_000 });
        await page
            .locator('.editor-pane.is-active .page_container[data-page="1"][data-page-visual="ready"]:visible')
            .first()
            .waitFor({ state: 'visible', timeout: 60_000 });
        if (action === 'SEND') {
            await runShareSmoke(page, adb, name);
        }
        assert.deepEqual(adb(['exec-out', 'content', 'read', '--uri', uri]), fixture);
        console.log('Android ' + action + ' opened the fixture, persisted the document manifest and left the source unchanged.');
    } finally {
        shell('content delete --uri ' + uri);
    }
}
