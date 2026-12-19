#!/usr/bin/env node
// The old reader opens native-written copies (docs/gpui-migration.md, D14, M12).
//
// Opens every document the Rust store wrote (`cargo test store::tests::writes_copies_for_the_old_reader`
// with EVB_STORE_COPIES_OUT=DIR) through the TypeScript store and the Electron desktop publication, exactly
// as the shipping app's main process does, and checks what each reads: revision, bytes, destination, drafts,
// a settled publish, the signed-original record. Then the old reader saves each dirty document, and
// DIR/returned.json lists the results for `store::tests::reads_copies_the_old_reader_saved`
// (EVB_STORE_COPIES_RETURNED=DIR/returned.json), which opens them natively again.
//
// Run from the repository root, where tsx finds the path aliases:
//   node --import tsx --import ./desktop/scripts/old-reader/register.mjs desktop/scripts/old-reader-check.mjs DIR
// `--witness-goldens DIR` rewrites the content-witness goldens of desktop/src/store/witness.rs instead.
import { createHash } from 'node:crypto';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { isDeepStrictEqual } from 'node:util';

const { contentWitness } = await import('../../packages/document-store/contentWitness.ts');

/** The deterministic bytes the Rust witness test hashes. */
function pattern(length) {
    let state = 0x2545f491 >>> 0;
    const out = new Uint8Array(length);
    for (let i = 0; i < length; i += 1) {
        state = (state ^ (state << 13)) >>> 0;
        state = (state ^ (state >>> 17)) >>> 0;
        state = (state ^ (state << 5)) >>> 0;
        out[i] = state >>> 24;
    }
    return out;
}

if (process.argv[2] === '--witness-goldens') {
    const dir = process.argv[3];
    for (const length of [1, 65536, 65537, 4194311]) {
        const bytes = pattern(length);
        const witness = await contentWitness(length, async (offset, size) => bytes.subarray(offset, offset + size));
        writeFileSync(path.join(dir, `witness-${length}.txt`), `${witness}\n`);
        console.log(length, witness);
    }
    process.exit(0);
}

const dir = process.argv[2];
if (!dir) {
    throw new Error('usage: old-reader-check.mjs COPIES_DIR');
}
process.env.EVB_OLD_READER_USER_DATA = path.join(dir, 'old-reader-user-data');
mkdirSync(process.env.EVB_OLD_READER_USER_DATA, { recursive: true });

const { openDocument } = await import('../../packages/document-store/documentDirectory.ts');
const { createNodeStorePort } = await import('../../packages/document-store/nodeStorePort.ts');
const { createDesktopPublication } = await import('../../electron/file-access/documentPublication.ts');

const sha256 = (bytes) => createHash('sha256').update(bytes).digest('hex');
const cases = JSON.parse(readFileSync(path.join(dir, 'expect.json'), 'utf8'));
const failures = [];
const returned = [];

for (const expected of cases) {
    const fail = (what) => failures.push(`${expected.case}: ${what}`);
    const root = expected.storeRoot;
    const store = {
        port: createNodeStorePort(root),
        publication: createDesktopPublication((storePath) => path.join(root, ...storePath.split('/'))),
    };
    const doc = await openDocument(store, expected.id);
    const readCurrent = async () => {
        const { current } = doc.state();
        return current ? Buffer.from(await doc.read(0, current.length)) : null;
    };
    const state = doc.state();
    if (state.damaged) {
        fail('the old reader finds it damaged');
    }
    if ((state.current?.id ?? null) !== expected.currentId) {
        fail(`current revision ${state.current?.id} instead of ${expected.currentId}`);
    }
    const bytes = await readCurrent();
    if ((bytes && sha256(bytes)) !== expected.currentSha256) {
        fail('the current bytes differ');
    }
    if (state.destination !== expected.destination) {
        fail(`destination ${state.destination} instead of ${expected.destination}`);
    }
    if (!isDeepStrictEqual(state.drafts ?? null, expected.drafts)) {
        fail('the drafts differ');
    }
    if (
        !isDeepStrictEqual(
            state.history.map((revision) => revision.id),
            expected.historyIds,
        )
    ) {
        fail(`history ${JSON.stringify(state.history.map((revision) => revision.id))}`);
    }
    if (expected.pendingPublish) {
        // The native Save replaced the file and stopped before acknowledging: the old reader's recovery adopts it.
        if (state.dirty || doc.snapshot().pendingPublish !== undefined) {
            fail('the unacknowledged publish was not settled');
        }
        if (sha256(readFileSync(state.destination)) !== expected.currentSha256) {
            fail('the destination does not hold the published bytes');
        }
    } else if (state.dirty !== expected.dirty) {
        fail(`dirty ${state.dirty} instead of ${expected.dirty}`);
    }
    if (expected.protectedOriginal) {
        const record = JSON.parse(readFileSync(path.join(root, 'signed-originals', `${expected.id}.json`), 'utf8'));
        if (record.version !== 1 || record.rawPath !== expected.protectedOriginal) {
            fail('the signed-original record is not the one the old app reads');
        }
    }
    // The old reader carries on with the native work: Save (Save As for a protected original).
    if (doc.state().dirty) {
        const saveAs = expected.protectedOriginal
            ? path.join(path.dirname(expected.protectedOriginal), 'Signed saved by the old reader.pdf')
            : undefined;
        const before = doc.state();
        const result = await doc.save({
            expected: before.current?.id ?? null,
            byteRevision: before.byteRevision,
            ...(saveAs ? { saveAs } : {}),
        });
        if (result.status !== 'saved' || result.keptOriginal !== undefined) {
            fail(`the old reader's save returned ${result.status}`);
        }
    }
    const after = doc.state();
    const afterBytes = await readCurrent();
    returned.push({
        case: expected.case,
        storeRoot: root,
        id: expected.id,
        dirty: after.dirty,
        currentId: after.current?.id ?? null,
        currentSha256: afterBytes && sha256(afterBytes),
        destination: after.destination,
        destinationSha256: after.destination ? sha256(readFileSync(after.destination)) : null,
    });
    if (afterBytes && after.destination && sha256(readFileSync(after.destination)) !== sha256(afterBytes)) {
        fail('after the old reader saved, the destination does not hold the document');
    }
    await doc.close();
    console.log(`${expected.case}: ${failures.some((line) => line.startsWith(`${expected.case}:`)) ? 'FAIL' : 'ok'}`);
}

writeFileSync(path.join(dir, 'returned.json'), `${JSON.stringify(returned, null, 2)}\n`);
for (const failure of failures) {
    console.error(failure);
}
console.log(`${cases.length} native copies, ${failures.length} failures`);
process.exit(failures.length === 0 ? 0 : 1);
