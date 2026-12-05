import {describe, expect, it} from 'vitest';
import {
    BROWSER_QPDF_COMMANDS,
    BROWSER_QPDF_COMPACT_INTERLEAVE_COMMAND,
    BROWSER_QPDF_MAX_INPUT_BYTES,
    BROWSER_QPDF_OPTIMIZE_COMMAND,
    getBrowserQpdfCompactInterleaveArgs,
    parseBrowserQpdfEngineRequest,
} from '@contracts/browserQpdfEngine';

const input = new Uint8Array([0x25, 0x50, 0x44, 0x46]);

function runRequest(payload: Record<string, unknown>) {
    return {
        id: 7,
        type: 'run',
        payload: {
            input,
            ...payload,
        },
    };
}

describe('browser qpdf engine request allowlist', () => {
    it('admits the optimize rewrite by name, with its two flags', () => {
        expect(BROWSER_QPDF_COMMANDS).toContain(BROWSER_QPDF_OPTIMIZE_COMMAND);
        for (const optimize of [
            {compressStreams: true, linearize: false},
            {compressStreams: false, linearize: true},
        ]) {
            expect(parseBrowserQpdfEngineRequest(runRequest({command: 'optimize-rewrite', optimize}))).toEqual({
                id: 7,
                type: 'run',
                payload: {
                    command: 'optimize-rewrite',
                    input,
                    optimize,
                },
            });
        }
    });

    it('refuses an optimize rewrite without its flags or with anything else in them', () => {
        for (const optimize of [
            undefined,
            {compressStreams: true},
            {compressStreams: 'yes', linearize: false},
            {compressStreams: true, linearize: false, args: ['--decrypt']},
            ['--stream-data=compress'],
        ]) {
            expect(parseBrowserQpdfEngineRequest(runRequest({command: 'optimize-rewrite', optimize}))).toBeNull();
        }
    });

    it('never takes a command line: raw qpdf flags are not commands', () => {
        for (const command of ['--stream-data=compress', '--recompress-flate', '--compression-level=9', 'optimize', '']) {
            expect(parseBrowserQpdfEngineRequest(runRequest({command}))).toBeNull();
        }
    });

    it('keeps the fixed commands as they were, dropping optimize flags they do not read', () => {
        for (const command of ['check', 'page-count', 'rewrite', 'lossless-rewrite', 'conformance-repair']) {
            expect(parseBrowserQpdfEngineRequest(runRequest({command, optimize: {compressStreams: true, linearize: true}}))).toEqual({
                id: 7,
                type: 'run',
                payload: {
                    command,
                    input,
                },
            });
        }
    });
});

/** A Blob that reports `size` without holding it, as a store file past the contiguous ceiling would. */
function blobOfSize(size: number) {
    return Object.defineProperty(new Blob(['%PDF']), 'size', {value: size});
}

function bytesOfLength(byteLength: number) {
    return Object.defineProperty(new Uint8Array(4), 'byteLength', {value: byteLength});
}

describe('browser qpdf engine input admission', () => {
    const overCeiling = BROWSER_QPDF_MAX_INPUT_BYTES + 1;
    const fourGiB = 4 * 1024 ** 3 + 17;

    it('reads Blobs past the contiguous ceiling for check and page-count, as desktop does', () => {
        for (const command of ['check', 'page-count']) {
            for (const size of [overCeiling, fourGiB]) {
                const blob = blobOfSize(size);
                expect(parseBrowserQpdfEngineRequest(runRequest({command, input: blob}))?.payload).toEqual({command, input: blob});
            }
        }
    });

    it('keeps the contiguous ceiling on bytes, whatever the command', () => {
        for (const command of ['check', 'page-count', 'rewrite']) {
            expect(parseBrowserQpdfEngineRequest(runRequest({command, input: bytesOfLength(overCeiling)}))).toBeNull();
            expect(
                parseBrowserQpdfEngineRequest(runRequest({command, input: bytesOfLength(overCeiling), outputFile: 'scratch/out.pdf'})),
            ).toBeNull();
        }
    });

    it('rewrites a Blob past the ceiling only into a store file, never back as bytes', () => {
        for (const command of ['rewrite', 'lossless-rewrite', 'conformance-repair']) {
            const input = blobOfSize(fourGiB);
            expect(parseBrowserQpdfEngineRequest(runRequest({command, input}))).toBeNull();
            expect(parseBrowserQpdfEngineRequest(runRequest({command, input, outputFile: 'scratch/out.pdf'}))?.payload).toEqual({
                command,
                input,
                outputFile: 'scratch/out.pdf',
            });
        }
        const optimize = {compressStreams: true, linearize: false};
        expect(parseBrowserQpdfEngineRequest(runRequest({command: 'optimize-rewrite', input: blobOfSize(fourGiB), optimize}))).toBeNull();
        expect(
            parseBrowserQpdfEngineRequest(
                runRequest({command: 'optimize-rewrite', input: blobOfSize(fourGiB), optimize, outputFile: 'scratch/out.pdf'}),
            ),
        ).not.toBeNull();
    });

    it('refuses empty inputs and an empty store path', () => {
        expect(parseBrowserQpdfEngineRequest(runRequest({command: 'check', input: new Blob([])}))).toBeNull();
        expect(parseBrowserQpdfEngineRequest(runRequest({command: 'check', input: new Uint8Array()}))).toBeNull();
        expect(parseBrowserQpdfEngineRequest(runRequest({command: 'rewrite', outputFile: ''}))).toBeNull();
    });
});

describe('browser qpdf compact-interleave request', () => {
    const primaryInput = new Uint8Array([0x25, 0x50, 0x44, 0x46, 0x31]);
    const secondaryInput = new Blob(['%PDF-2']);
    const runs = [
        {source: 'primary', firstPage: 1, lastPage: 1},
        {source: 'secondary', firstPage: 2, lastPage: 4},
        {source: 'primary', firstPage: 2, lastPage: 3},
    ];

    function interleaveRequest(payload: Record<string, unknown>) {
        return {
            id: 3,
            type: 'run',
            payload: {
                command: BROWSER_QPDF_COMPACT_INTERLEAVE_COMMAND,
                primaryInput,
                secondaryInput,
                runs,
                ...payload,
            },
        };
    }

    it('admits two inputs and page runs by name, never argv', () => {
        expect(BROWSER_QPDF_COMMANDS).toContain(BROWSER_QPDF_COMPACT_INTERLEAVE_COMMAND);
        expect(parseBrowserQpdfEngineRequest(interleaveRequest({}))?.payload).toEqual({
            command: 'compact-interleave',
            primaryInput,
            secondaryInput,
            runs,
        });
        expect(parseBrowserQpdfEngineRequest(interleaveRequest({outputFile: 'scratch/compact.pdf'}))?.payload).toMatchObject({
            outputFile: 'scratch/compact.pdf',
        });
    });

    it('refuses runs that are not positive inclusive page ranges of the two inputs', () => {
        for (const badRuns of [
            [],
            [{source: 'primary', firstPage: 0, lastPage: 1}],
            [{source: 'primary', firstPage: -1, lastPage: 1}],
            [{source: 'primary', firstPage: 1.5, lastPage: 2}],
            [{source: 'primary', firstPage: 3, lastPage: 2}],
            [{source: 'primary', firstPage: 1, lastPage: Number.POSITIVE_INFINITY}],
            [{source: 'primary', firstPage: '1', lastPage: 2}],
            [{source: 'tertiary', firstPage: 1, lastPage: 1}],
            [{source: '.', firstPage: 1, lastPage: 1}],
            [{source: 'secondary', firstPage: 1}],
            [{source: 'secondary', firstPage: 1, lastPage: 1, range: '1-z'}],
            [{source: 'secondary', firstPage: 1, lastPage: 1, args: ['--decrypt']}],
            ['/work/secondary.pdf', '1-z'],
            '1-2',
        ]) {
            expect(parseBrowserQpdfEngineRequest(interleaveRequest({runs: badRuns}))).toBeNull();
        }
    });

    it('refuses a request missing an input, or raw qpdf flags in place of the command', () => {
        expect(parseBrowserQpdfEngineRequest(interleaveRequest({secondaryInput: undefined}))).toBeNull();
        expect(parseBrowserQpdfEngineRequest(interleaveRequest({primaryInput: 'input.pdf'}))).toBeNull();
        for (const command of ['--coalesce-contents', '--pages', 'interleave']) {
            expect(parseBrowserQpdfEngineRequest(interleaveRequest({command}))).toBeNull();
        }
    });

    it('returns a Blob past the ceiling as bytes never, and into a store file always', () => {
        const large = blobOfSize(BROWSER_QPDF_MAX_INPUT_BYTES + 1);
        expect(parseBrowserQpdfEngineRequest(interleaveRequest({secondaryInput: large}))).toBeNull();
        expect(parseBrowserQpdfEngineRequest(interleaveRequest({secondaryInput: large, outputFile: 'scratch/compact.pdf'}))).not.toBeNull();
    });

    it("builds desktop's command line: the primary first, `.` for its pages, N or N-M per run", () => {
        expect(
            getBrowserQpdfCompactInterleaveArgs('/work/input.pdf', '/work/secondary.pdf', '/work/output.pdf', [
                {source: 'primary', firstPage: 1, lastPage: 1},
                {source: 'secondary', firstPage: 2, lastPage: 4},
                {source: 'primary', firstPage: 2, lastPage: 3},
                {source: 'secondary', firstPage: 7, lastPage: 7},
            ]),
        ).toEqual([
            '/work/input.pdf',
            '--coalesce-contents',
            '--pages',
            '.',
            '1',
            '/work/secondary.pdf',
            '2-4',
            '.',
            '2-3',
            '/work/secondary.pdf',
            '7',
            '--',
            '/work/output.pdf',
        ]);
    });
});
