/** Evidence from the installed client's on-disk contracts, independently of
 * input delivery. No process is credited merely for exiting or spawning. */
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { PDFDict, PDFDocument, PDFHexString, PDFName, PDFString } from 'pdf-lib';
import { fingerprint, type IInstalledNote, waitForCheckpoint } from './installedProfile';
import { waitUntil } from './installedReader';

export async function savedNotes(file: string) {
    const pdf = await PDFDocument.load(await readFile(file));
    const notes: IInstalledNote[] = [];
    for (const page of pdf.getPages()) {
        for (const reference of page.node.Annots()?.asArray() ?? []) {
            const annotation = pdf.context.lookup(reference, PDFDict);
            const subtype = annotation.lookup(PDFName.of('Subtype'));
            if (subtype !== PDFName.of('FreeText') && subtype !== PDFName.of('Text')) {
                continue;
            }
            const text = (key: string) => {
                const value = annotation.lookup(PDFName.of(key));
                assert.ok(value instanceof PDFString || value instanceof PDFHexString);
                return value.decodeText();
            };
            notes.push({ annotation: text('NM'), kind: subtype === PDFName.of('FreeText') ? 'text-box' : 'note', text: text('Contents') });
        }
    }
    return notes;
}

export async function saveAndQuit(
    reader: { keys(...names: string[]): Promise<unknown>; profile: string; stopped(): Promise<void> },
    file: string,
    expected: readonly IInstalledNote[],
) {
    const before = await fingerprint(file);
    await reader.keys('commit');
    // The editor commits asynchronously. Retrying Save could cause a second
    // publication and conceal a missed first input.
    const added = expected.at(-1);
    assert.ok(added);
    await waitForCheckpoint(reader.profile, file, added);
    await reader.keys('save');
    await waitUntil('publication', async () => (await fingerprint(file)) !== before);
    assert.deepEqual(await savedNotes(file), expected);
    await reader.keys('quit');
    await reader.stopped();
    assert.deepEqual(await savedNotes(file), expected);
    console.log('Independent PDF readback after save and exit', expected.length, 'notes');
}
