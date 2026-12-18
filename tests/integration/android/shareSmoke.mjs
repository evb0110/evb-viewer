import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { PDFDict, PDFDocument, PDFHexString, PDFName, PDFString } from 'pdf-lib';

// Use the stock emulator's accessibility tree rather than fixed Sharesheet coordinates.
// The test-only recipient runs under its own UID; never pick an arbitrary installed app.
function center(node) {
    const bounds = /bounds="\[(\d+),(\d+)\]\[(\d+),(\d+)\]"/u.exec(node);
    assert.ok(bounds, 'Missing Sharesheet target bounds');
    const [left, top, right, bottom] = bounds.slice(1).map(Number);
    return [String(Math.floor((left + right) / 2)), String(Math.floor((top + bottom) / 2))];
}

async function findProbe(adb) {
    let expanded = false;
    const deadline = Date.now() + 60_000;
    while (Date.now() < deadline) {
        // PDF preparation is asynchronous and a translucent chooser can leave
        // document.hasFocus() true. Probing the changing WebView before Android
        // focuses its chooser can crash UIAutomator during Binder teardown.
        const windows = (await adb(['shell', 'dumpsys', 'window', 'displays'])).toString();
        if (!/mCurrentFocus=Window\{[^}\n]*ChooserActivity/u.test(windows)) {
            continue;
        }
        const xml = (await adb(['shell', '-tt', 'uiautomator dump /dev/tty'])).toString();
        const target = xml.match(/<node [^>]*(?:text|content-desc)="EVB Probe"[^>]*>/u)?.[0];
        if (target) {
            assert.doesNotMatch(xml, /(?:text|content-desc)="EVB Viewer"/u, 'EVB must not offer to share to itself');
            return center(target);
        }
        // Some images have more targets than fit in the suggested row.
        const handle = xml.match(/<node [^>]*resource-id="android:id\/drag"[^>]*>/u)?.[0];
        if (handle && !expanded) {
            const [x, y] = center(handle);
            await adb(['shell', 'input', 'swipe', x, y, x, '0']);
            expanded = true;
        }
    }
    throw new Error('Android Sharesheet did not offer the emulator-only EVB Probe recipient');
}

export async function runShareSmoke(page, adb, name) {
    const more = page.getByRole('button', { name: 'More tools', exact: true });
    const menu = (label) => page.getByRole('menuitem', { name: label, exact: true });
    const share = async () => {
        await more.click();
        await menu('Share PDF').click();
        return findProbe(adb);
    };
    const receipt = 'files/' + name;
    const delivered = async () =>
        (await adb(['shell', "run-as com.evbviewer.app.test sh -c 'if test -s " + receipt + "; then echo received; fi'"]))
            .toString()
            .trim() === 'received';
    const expectViewer = async () => {
        await page.waitForFunction(() => document.hasFocus(), undefined, { timeout: 30_000 });
        assert.ok((await page.title()).includes(name));
    };

    // Exercise the real WebView menu and Android Back before sharing the
    // same untouched document. No command should run merely by filtering.
    await more.click();
    await menu('View').click();
    await page.getByRole('dialog', { name: 'View', exact: true }).waitFor();
    await page.getByRole('menuitemradio', { name: 'Single Page', exact: true }).waitFor();
    await adb(['shell', 'input', 'keyevent', 'BACK']);
    await menu('View').waitFor();
    await page.waitForFunction(() => document.activeElement?.getAttribute('data-submenu-id') === 'view');
    const search = page.getByRole('textbox', { name: 'Search tools', exact: true });
    assert.ok((await search.boundingBox()).height >= 48);
    await search.fill('equalize');
    const result = page.getByRole('menuitemcheckbox', { name: 'Equalize page widths' });
    await result.waitFor();
    assert.match(await result.getAttribute('aria-checked'), /^(true|false)$/u);
    await search.press('Enter');
    await page.waitForFunction(() => document.activeElement?.getAttribute('role') === 'menuitemcheckbox');
    await page.keyboard.press('Escape');
    await menu('Share PDF').waitFor();
    await page.keyboard.press('Escape');
    await page.getByRole('dialog', { name: 'More tools', exact: true }).waitFor({ state: 'hidden' });

    await share();
    await adb(['shell', 'input', 'keyevent', 'BACK']);
    await expectViewer();
    assert.equal(await delivered(), false, 'Backing out must not send a document');

    // A fresh, unsaved edit must reach the receiver rather than the imported file.
    const note = 'Share ' + randomUUID();
    await more.click();
    await menu('Annotate').click();
    await page.getByRole('dialog', { name: 'Annotate' }).getByRole('button', { name: 'Add note' }).click();
    await page
        .locator('.editor-pane.is-active .page_container--rendered[data-page="1"]:visible')
        .first()
        .click({ position: { x: 115, y: 115 } });
    const editor = page.getByRole('textbox', { name: 'Write annotation note' });
    await editor.fill(note);
    await editor.press('Escape');
    await editor.waitFor({ state: 'hidden' });
    const [x, y] = await share();
    await adb(['shell', 'input', 'tap', x, y]);
    // Android can briefly refocus the WebView between dismissing the chooser
    // and starting the recipient. Wait for the recipient's copy, not focus alone.
    const deadline = Date.now() + 30_000;
    while (!(await delivered())) {
        assert.ok(Date.now() < deadline, 'Read-only recipient did not receive ' + name);
    }
    await expectViewer();
    const bytes = await adb(['exec-out', 'run-as', 'com.evbviewer.app.test', 'cat', receipt]);
    const pdf = await PDFDocument.load(bytes);
    assert.equal(pdf.getPageCount(), 2);
    const annotations = pdf.getPage(0).node.Annots()?.asArray() ?? [];
    const notes = annotations.map((ref) =>
        pdf.context.lookup(ref, PDFDict).lookupMaybe(PDFName.of('Contents'), PDFString, PDFHexString)?.decodeText(),
    );
    assert.ok(notes.includes(note), 'The read-only shared PDF must include the unsaved note');
    await more.click();
    await page.locator('.compact-save-primary').waitFor({ state: 'visible' });
    await page.keyboard.press('Escape');
    console.log(
        'Android Share PDF cancelled and retried; separate read-only recipient verified the unsaved note in',
        bytes.length,
        'bytes.',
    );
}
