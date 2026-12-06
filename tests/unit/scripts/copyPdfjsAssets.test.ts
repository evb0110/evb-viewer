import {resolve} from 'node:path';
import {pathToFileURL} from 'node:url';
import {describe, expect, it} from 'vitest';

interface ICopyPdfjsAssetsModule {
    minifyPdfjsWorker: (source: string) => Promise<string>;
    PDFJS_WORKER_MAX_BYTES: number;
    PDFJS_WORKER_MAX_LINES: number;
}

const {minifyPdfjsWorker, PDFJS_WORKER_MAX_BYTES, PDFJS_WORKER_MAX_LINES} = (await import(
    pathToFileURL(resolve(process.cwd(), 'scripts/copy-pdfjs-assets.mjs')).href
)) as ICopyPdfjsAssetsModule;

describe('copy-pdfjs-assets', () => {
    it('minifies the patched worker without dropping its sparse-read behavior', async () => {
        const source = `/** worker license */
/** worker version */
class MissingDataException extends Error {}
class Stream {
    constructor(...args) {
        this.args = args;
    }
}
class ChunkedStream extends Stream {
    _storedChunks = new Map();
    constructor(length, chunkSize, manager) {
        super(new Uint8Array(0), 0, 0, null);
        this.end = length;
        this.chunkSize = chunkSize;
        this.manager = manager;
    }
    _storeBytes(begin, bytes) {
        this._storedChunks.set(begin, bytes);
    }
    _getStoredByte(pos) {
        const bytes = this._storedChunks.get(0);
        if (!bytes) {
            throw new MissingDataException(pos, pos + 1);
        }
        return bytes[pos];
    }
    _getStoredRange(begin, end) {
        const bytes = this._storedChunks.get(0);
        if (!bytes) {
            throw new MissingDataException(begin, end);
        }
        return bytes.subarray(begin, end);
    }
    getByteRange(begin, end) {
        return this._getStoredRange(begin, end);
    }
    discardChunksBefore(position) {
        for (const chunk of this._storedChunks.keys()) {
            if (chunk < position) {
                this._storedChunks.delete(chunk);
            }
        }
    }
    clone() {
        function ChunkedStreamClone() {}
        ChunkedStreamClone.prototype = Object.create(this);
        const clone = new ChunkedStreamClone();
        clone.pos = clone.start = this.start;
        clone.end = this.end;
        return clone;
    }
}
class NetworkPdfManager {}
function indexObjectsBounded(stream, scanWindowBytes) {
    let position = stream.start;
    while (position < stream.end) {
        stream.getByteRange(position, Math.min(position + scanWindowBytes, stream.end));
        stream.discardChunksBefore(position + scanWindowBytes);
        position += scanWindowBytes;
    }
    return true;
}
function sendRange(pdfStream, begin, end) {
    const rangeReader = pdfStream.getRangeReader(begin, end);
    let nextBegin = begin;
    let receivedBytes = 0;
    return rangeReader.read().then(({value, done}) => {
        if (done) {
            return;
        }
        receivedBytes += value.byteLength;
        nextBegin += value.byteLength;
        return {begin: nextBegin, receivedBytes};
    });
}
export {
    ChunkedStream,
    NetworkPdfManager,
    indexObjectsBounded,
    sendRange,
};
`;
        const minifiedSource = await minifyPdfjsWorker(source);
        const minifiedBody = minifiedSource.replace(/^(?:\/\*\*[\s\S]*?\*\/\s*)+/u, '');

        for (const marker of [
            'ChunkedStreamClone',
            '_storedChunks',
            '_storeBytes',
            '_getStoredByte',
            '_getStoredRange',
            'discardChunksBefore',
            'indexObjectsBounded',
            'receivedBytes',
        ]) {
            expect(minifiedSource).toContain(marker);
        }
        expect(minifiedSource).not.toContain('PDF.js xref recovery is disabled for range-backed documents above 16 MiB');
        expect(minifiedSource.startsWith('/** worker license */')).toBe(true);
        for (const polyfilled of ['toHex', 'toBase64', 'fromBase64', 'getOrInsertComputed', 'sumPrecise', 'escape']) {
            expect(minifiedBody).toContain(`"${polyfilled}"`);
        }
        expect(minifiedBody).not.toMatch(/\n\s{2,}/u);
        expect(Buffer.byteLength(minifiedSource, 'utf8')).toBeLessThan(PDFJS_WORKER_MAX_BYTES);
        expect(minifiedSource.split(/\r?\n/u).length).toBeLessThanOrEqual(PDFJS_WORKER_MAX_LINES);
    });
});
