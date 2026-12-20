/** Evidence from the installed client's on-disk contracts, independently of
 * input delivery. No process is credited merely for exiting or spawning. */
import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { readFile } from 'node:fs/promises';
import { join } from 'node:path';
import { PDFDict, PDFDocument, PDFHexString, PDFName, PDFString } from 'pdf-lib';
import * as v from 'valibot';
import { isErrnoException } from '@contracts/runtimeGuards';
import { excludedRendererPreferences, fingerprint, type IInstalledNote, waitForCheckpoint, waitForComposition } from './installedProfile';
import { type TInstalledReader, waitUntil } from './installedReader';

const activation = v.object({
    schema: v.literal(1),
    version: v.string(),
    product: v.literal('EVB Viewer'),
    channel: v.literal('nightly'),
    exclusive: v.literal(true),
    restoredDocuments: v.nullable(v.number()),
    excludedRendererPreferences: v.optional(v.array(v.string())),
});
const evidence = v.object({ start: v.number() });
const health = v.object({
    candidateVersion: v.string(),
    starts: v.number(),
    failedStarts: v.number(),
    openStart: v.nullable(v.object({ start: v.number(), launched: v.boolean() })),
    sessionInspection: v.nullable(v.object({ start: v.number(), documents: v.number() })),
    launch: v.nullable(evidence),
    cleanStart: v.nullable(evidence),
});

export async function readRecord(path: string): Promise<unknown> {
    try {
        return JSON.parse(await readFile(path, 'utf8'));
    } catch (error) {
        if (isErrnoException(error) && error.code === 'ENOENT') {
            return undefined;
        }
        throw error;
    }
}

export async function inspected(reader: TInstalledReader, version: string, expected: number) {
    const record = join(reader.profile, 'native-migration', version + '.json');
    await waitUntil(
        'session inspection by ' + version,
        async () => {
            const raw = await readRecord(record);
            if (!raw) {
                return false;
            }
            const result = v.parse(activation, raw);
            assert.equal(result.version, version);
            if (result.restoredDocuments === null) {
                return false;
            }
            assert.equal(result.restoredDocuments, expected);
            assert.deepEqual(result.excludedRendererPreferences, excludedRendererPreferences);
            return true;
        },
        150_000,
    );
    await reader.verifyNative(version);
    console.log('Inspected installed session', version, expected);
}

export async function painted(reader: TInstalledReader, version: string, start: 1 | 2) {
    const path = join(reader.profile, 'update-candidate-health.json');
    await waitUntil('a painted page and session inspection on start ' + start, async () => {
        const raw = await readRecord(path);
        if (!raw) {
            return false;
        }
        const result = v.parse(health, raw);
        if (result.candidateVersion !== version || !result.openStart?.launched || !result.sessionInspection || !result.launch) {
            return false;
        }
        if (result.starts < start || existsSync(join(reader.profile, 'update-health.json'))) {
            return false;
        }
        assert.equal(result.failedStarts, 0);
        assert.equal(result.starts, start);
        assert.equal(result.openStart.start, start);
        assert.equal(result.sessionInspection.start, 1);
        assert.equal(result.launch.start, 1);
        if (start === 2) {
            assert.equal(result.cleanStart?.start, 2);
        }
        console.log('Candidate health', JSON.stringify(result));
        return true;
    });
}

export async function continueDraft(reader: TInstalledReader, file: string, annotation: string, text: string, suffix: '2' | '3' | '4') {
    const before = await fingerprint(file);
    assert.equal((await waitForComposition(reader.profile, file, text)).annotation, annotation);
    await reader.keys('end', 'space', suffix);
    const edited = await waitForComposition(reader.profile, file, text + ' ' + suffix);
    assert.equal(edited.annotation, annotation);
    assert.equal(await fingerprint(file), before);
    console.log('Continued the same open editor on slot', suffix);
}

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

export async function saveAndQuit(reader: TInstalledReader, file: string, expected: readonly IInstalledNote[]) {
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
