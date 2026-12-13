// fallow-ignore-file unused-file -- bundled by browserStorePortAcceptance.test.ts for every browser engine.

import { createWorkerStorePort, openBrowserStorePort, writeWithCombineScratch } from '@app/platform/browser/browserStorePort';
import { opfsFileHandle } from '@app/platform/browser/opfsFileHandle';
import { contentWitness } from '@document-store/contentWitness';
import { createDocument, forkDocument, type IDocumentStore, openDocument } from '@document-store/documentDirectory';

const encoder = new TextEncoder();
const decoder = new TextDecoder();
const publication: IDocumentStore['publication'] = {
    witness: async () => null,
    source: async () => {
        throw new Error('No destination in this acceptance');
    },
    publish: async () => ({ status: 'published', witness: 'unused' }),
};

function openPort() {
    return createWorkerStorePort(new Worker('/opfs-store-worker.js', { type: 'module' }));
}

const probePaused = Promise.withResolvers<void>();
let pausedWorker: Worker | undefined;

async function probePort(mode: 'normal' | 'pause' | 'denied' | 'crash' | 'move-denied' | 'sync-denied') {
    const faults: string[] = [];
    const { port, durable } = await openBrowserStorePort(
        () => {
            const script = mode === 'move-denied' || mode === 'sync-denied' ? 'android-store-worker.js' : 'opfs-store-worker.js';
            const worker = new Worker(`/${script}?${mode}`, { type: 'module' });
            if (mode === 'pause') {
                pausedWorker = worker;
                worker.addEventListener('message', (event) => {
                    if (event.data === 'probe-paused') {
                        probePaused.resolve();
                    }
                });
            }
            return worker;
        },
        (error) => faults.push(error.name),
    );
    const path = 'acceptance/probe-marker';
    if (mode === 'normal' || mode === 'move-denied' || !durable) {
        await port.writeAtomic(path, Uint8Array.of(57));
    }
    return { durable, marker: Array.from(await port.read(path)), faults };
}

function settle<T>(promise: Promise<T>) {
    return promise.then(
        (value) => ({ ok: true as const, value }),
        (error: unknown) => ({
            ok: false as const,
            name: error instanceof Error ? error.name : 'unknown',
            message: error instanceof Error ? error.message : String(error),
        }),
    );
}

/** Each port operation on the origin private file system, as the core uses them. */
async function portBasics() {
    const port = openPort();
    await port.remove('acceptance');
    await port.writeAtomic('acceptance/doc/manifest.json', encoder.encode('{"v":1}'));
    await port.writeAtomic('acceptance/doc/manifest.json', encoder.encode('{"v":2}'));
    const manifest = decoder.decode(await port.read('acceptance/doc/manifest.json'));
    const afterReplace = (await port.list('acceptance/doc')).sort();
    const file = await port.open('acceptance/doc/r1.bin');
    await file.writeAt(
        0,
        Uint8Array.from({ length: 10 }, (_, index) => index),
    );
    await file.writeAt(10, Uint8Array.of(10, 11, 12));
    const grown = await file.size();
    const middle = Array.from(await file.readAt(5, 4));
    const pastEnd = Array.from(await file.readAt(11, 10));
    await file.truncate(4);
    const truncated = await file.size();
    await file.flush();
    // The core forks a document whose current file it holds open.
    await port.copy('acceptance/doc/r1.bin', 'acceptance/doc/r2.bin');
    await file.close();
    await port.copyIn(new Blob([Uint8Array.of(7, 8, 9)]), 'acceptance/doc/r3.bin');
    const copied = await port.open('acceptance/doc/r2.bin');
    const copiedBytes = Array.from(await copied.readAt(0, 10));
    await copied.close();
    const copiedIn = await port.open('acceptance/doc/r3.bin');
    const copiedInBytes = Array.from(await copiedIn.readAt(0, 10));
    await copiedIn.close();
    const copyOntoExisting = await settle(port.copyIn(new Blob([Uint8Array.of(1)]), 'acceptance/doc/r3.bin'));
    const listed = (await port.list('acceptance/doc')).sort();
    const missingRead = await settle(port.read('acceptance/missing.json'));
    await port.remove('acceptance/doc');
    return {
        manifest,
        afterReplace,
        grown,
        middle,
        pastEnd,
        truncated,
        copiedBytes,
        copiedInBytes,
        copyOntoExisting: copyOntoExisting.ok,
        listed,
        missingList: await port.list('acceptance/missing'),
        missingRead: missingRead.ok,
        afterRemove: await port.list('acceptance'),
    };
}

/** The core's recovery over the port: an unfinished append is cut and unnamed files go; drafts stay. */
async function coreRecovery() {
    const port = openPort();
    const store: IDocumentStore = { port, publication };
    const original = Uint8Array.from({ length: 200_000 }, (_, index) => index % 251);
    const tail = encoder.encode('%appended edit\n');
    const doc = await createDocument(store, { ext: 'pdf', source: new Blob([original]), imported: true });
    const appended = await doc.mutate(1, { kind: 'append', bytes: tail, drafts: 'keep' });
    const drafts = await doc.setDrafts(appended.status === 'committed' ? appended.revision.id : null, { note: 'unsaved note' });
    await doc.close();
    // What a crash leaves: bytes past the committed length, and files no manifest names.
    const dir = `documents/${doc.id}`;
    const file = await port.open(`${dir}/r1.pdf`);
    await file.writeAt(original.byteLength + tail.byteLength, encoder.encode('torn append'));
    await file.close();
    await (await port.open(`${dir}/r9.pdf`)).close();
    await (await port.open(`${dir}/manifest.json.crashed.tmp`)).close();
    const reopened = await openDocument(store, doc.id);
    const state = reopened.state();
    const bytes = await reopened.read(0, state.current!.length);
    const expected = new Uint8Array(original.byteLength + tail.byteLength);
    expected.set(original);
    expected.set(tail, original.byteLength);
    const files = (await port.list(dir)).filter((name) => !name.startsWith('drafts-')).sort();
    await reopened.close();
    await port.remove(dir);
    return {
        appended: appended.status,
        drafts: drafts.status,
        length: state.current?.length,
        expectedLength: expected.byteLength,
        bytesIntact: bytes.every((byte, index) => byte === expected[index]) && bytes.byteLength === expected.byteLength,
        draftsAfter: state.drafts,
        dirty: state.dirty,
        files,
    };
}

/** One writer per file: a second context is refused while the first holds it, and gets it once released. */
async function exclusive() {
    const first = openPort();
    const second = openPort();
    const held = await first.open('acceptance-exclusive/f.bin');
    const otherContext = await settle(second.open('acceptance-exclusive/f.bin'));
    const sameContext = await settle(first.open('acceptance-exclusive/f.bin'));
    await held.close();
    const afterRelease = await settle(second.open('acceptance-exclusive/f.bin'));
    if (afterRelease.ok) {
        await afterRelease.value.close();
    }
    await first.remove('acceptance-exclusive');
    return {
        otherContext: otherContext.ok ? 'opened' : otherContext.name,
        sameContext: sameContext.ok ? 'opened' : 'refused',
        afterRelease: afterRelease.ok,
    };
}

async function forkPrefix(fault: string) {
    const worker = new Worker('/opfs-store-worker.js?fork', { type: 'module' });
    const port = createWorkerStorePort(worker);
    const store: IDocumentStore = { port, publication };
    const reads: number[][] = [];
    worker.addEventListener('message', ({ data }) => {
        if (Array.isArray(data.copyRead)) {
            reads.push(data.copyRead);
        }
    });
    const bytes = Uint8Array.from({ length: 4 * 1024 * 1024 + 17 }, (_, index) => index % 251);
    const tail = encoder.encode('the redo tail must stay in the source');
    const source = await createDocument(store, { ext: 'pdf', source: new Blob([bytes]), imported: true });
    await source.mutate(1, { kind: 'append', bytes: tail, drafts: 'keep' });
    await source.restore(2, 1);
    await source.setDrafts(1, { note: 'keep this draft' });
    const revision = source.state().current!;
    const original = await opfsFileHandle(source.path(revision.file));
    const id = 'fork-prefix';
    worker.postMessage(fault);
    const result = await settle(forkDocument(store, source.id, id));
    worker.postMessage('off');
    const targetExistsAfterFailure = !result.ok && (await port.list('documents')).includes(id);
    const fork = result.ok ? result.value : await forkDocument(store, source.id, id);
    const physicalSize = (await (await opfsFileHandle(fork.path(revision.file))).getFile()).size;
    await fork.close();
    const reopened = await openDocument(store, id);
    const copied = await reopened.read(0, bytes.length);
    const drafts = reopened.state().drafts;
    await reopened.mutate(revision.id, { kind: 'append', bytes: Uint8Array.of(0), drafts: 'keep' });
    await reopened.close();
    const originalBlob = await original.getFile();
    const sourceBytes = await source.read(0, bytes.length);
    const sourceIntact =
        sourceBytes.length === bytes.length &&
        sourceBytes.every((byte, index) => byte === bytes[index]) &&
        decoder.decode(await originalBlob.slice(bytes.length).arrayBuffer()) === decoder.decode(tail) &&
        JSON.stringify(source.state().drafts) === JSON.stringify(drafts);
    await source.close();
    worker.terminate();
    return {
        reads,
        errorName: result.ok ? undefined : result.name,
        targetExistsAfterFailure,
        physicalSize,
        committedBytes: copied.length === bytes.length && copied.every((byte, index) => byte === bytes[index]),
        sourceIntact,
        drafts,
    };
}

async function prefixEdges() {
    const port = openPort();
    await port.writeAtomic('prefix/source', Uint8Array.of(1));
    await port.copyPrefix!('prefix/source', 'prefix/empty', 0);
    const missing = await settle(port.copyPrefix!('prefix/missing', 'prefix/target', 0));
    return {
        empty: (await port.read('prefix/empty')).length,
        missingError: missing.ok ? null : missing.name,
        sourceCreated: (await port.list('prefix')).includes('missing'),
    };
}

async function promoteScratch() {
    const port = openPort();
    await port.writeAtomic('acceptance-promotion/marker', Uint8Array.of(53));
    const output = 'acceptance-promotion/result.pdf';
    await writeWithCombineScratch(port, output, (scratch) => port.copyIn(new Blob(['scratch content']), scratch));
    return { content: decoder.decode(await port.read(output)), scratch: await port.list('combine-scratch') };
}

/** A large document read the way the viewer reads it: page-sized ranges, in order and at random. */
async function largeRead(mib: number) {
    const port = openPort();
    const size = mib * 1024 * 1024;
    const chunk = new Uint8Array(8 * 1024 * 1024);
    const file = await port.open('acceptance-large/f.bin');
    const writeStart = performance.now();
    for (let offset = 0; offset < size; offset += chunk.byteLength) {
        chunk[0] = (offset / chunk.byteLength) % 256;
        await file.writeAt(offset, chunk);
    }
    await file.flush();
    const writeMs = performance.now() - writeStart;
    const page = 256 * 1024;
    const sequentialStart = performance.now();
    let readBytes = 0;
    for (let offset = 0; offset < size; offset += page) {
        readBytes += (await file.readAt(offset, page)).byteLength;
    }
    const sequentialMs = performance.now() - sequentialStart;
    const randomStart = performance.now();
    let randomBytes = 0;
    for (let index = 0; index < 512; index += 1) {
        const offset = Math.floor(Math.random() * (size - page));
        randomBytes += (await file.readAt(offset, page)).byteLength;
    }
    const randomMs = performance.now() - randomStart;
    const firstOfChunk = Array.from(await file.readAt(8 * 1024 * 1024 * 3, 1));
    await file.close();
    await port.remove('acceptance-large');
    const rate = (bytes: number, ms: number) => Math.round(bytes / (1024 * 1024) / (ms / 1000));
    return {
        readBytes,
        randomBytes,
        firstOfChunk,
        writeMiBPerSecond: rate(size, writeMs),
        sequentialMiBPerSecond: rate(readBytes, sequentialMs),
        sequentialPagesPerSecond: Math.round(size / page / (sequentialMs / 1000)),
        randomPagesPerSecond: Math.round(512 / (randomMs / 1000)),
    };
}

/**
 * Hashing where the bytes are: a store file's witness and a Blob's come from the store worker, with no read
 * crossing to this window, and equal the witness hashed here, as does the one a Blob's copy in hashes as it writes. A compute worker's own handle on a revision file
 * reads it while the store worker holds it open, as `readableBlob` hands it over.
 */
async function witnessInWorker() {
    const worker = new Worker('/opfs-store-worker.js', { type: 'module' });
    const operations: string[] = [];
    const post = worker.postMessage.bind(worker) as (message: unknown, options?: StructuredSerializeOptions) => void;
    worker.postMessage = ((message: { op: string }, options?: StructuredSerializeOptions) => {
        operations.push(message.op);
        post(message, options);
    }) as Worker['postMessage'];
    const port = createWorkerStorePort(worker);
    const bytes = Uint8Array.from({ length: 5 * 1024 * 1024 + 17 }, (_, index) => (index * 7) % 251);
    await port.remove('acceptance-witness');
    const file = await port.open('acceptance-witness/r1.pdf');
    await file.writeAt(0, bytes);
    await file.flush();
    operations.length = 0;
    const whole = await file.witness(bytes.byteLength);
    const prefix = await file.witness(1000);
    const handed = await (await opfsFileHandle('acceptance-witness/r1.pdf')).getFile();
    const ofBlob = await port.witnessBlob(handed.slice(0, bytes.byteLength));
    const crossed = [...operations];
    const copiedIn = await port.copyIn(new Blob([bytes]), 'acceptance-witness/r2.pdf', true);
    const read = async (offset: number, length: number) => bytes.subarray(offset, offset + length);
    const range = new Uint8Array(await handed.slice(4_000_000, 4_000_100).arrayBuffer());
    const result = {
        whole: whole === (await contentWitness(bytes.byteLength, read)),
        prefix: prefix === (await contentWitness(1000, read)),
        ofBlob: ofBlob === whole,
        copiedIn: copiedIn === whole,
        crossed,
        handedRange: range.every((byte, index) => byte === bytes[4_000_000 + index]) && range.byteLength === 100,
    };
    await file.close();
    await port.remove('acceptance-witness');
    worker.terminate();
    return result;
}

Reflect.set(globalThis, '__evbStorePortAcceptance', {
    portBasics,
    coreRecovery,
    exclusive,
    forkPrefix,
    prefixEdges,
    promoteScratch,
    largeRead,
    witnessInWorker,
    probePort,
    waitForProbe: () => probePaused.promise,
    releaseProbe: () => pausedWorker!.postMessage('resume-probe'),
    rootNames: () => openPort().list(''),
});
