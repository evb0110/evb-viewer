import { describe, expect, it } from 'vitest';
import {
    BROWSER_QPDF_COMPACT_INTERLEAVE_COMMAND,
    BROWSER_QPDF_MAX_INPUT_BYTES,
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
    it('refuses an optimize rewrite without its flags or with anything else in them', () => {
        for (const optimize of [
            undefined,
            { compressStreams: true },
            { compressStreams: 'yes', linearize: false },
            { compressStreams: true, linearize: false, args: ['--decrypt'] },
            ['--stream-data=compress'],
        ]) {
            expect(parseBrowserQpdfEngineRequest(runRequest({ command: 'optimize-rewrite', optimize }))).toBeNull();
        }
    });

    it('never takes a command line: raw qpdf flags are not commands', () => {
        for (const command of ['--stream-data=compress', '--recompress-flate', '--compression-level=9', 'optimize', '']) {
            expect(parseBrowserQpdfEngineRequest(runRequest({ command }))).toBeNull();
        }
    });
});

function bytesOfLength(byteLength: number) {
    return Object.defineProperty(new Uint8Array(4), 'byteLength', { value: byteLength });
}

describe('browser qpdf engine input admission', () => {
    const overCeiling = BROWSER_QPDF_MAX_INPUT_BYTES + 1;

    it('keeps the contiguous ceiling on bytes, whatever the command', () => {
        for (const command of ['check', 'page-count', 'rewrite']) {
            expect(parseBrowserQpdfEngineRequest(runRequest({ command, input: bytesOfLength(overCeiling) }))).toBeNull();
            expect(
                parseBrowserQpdfEngineRequest(runRequest({ command, input: bytesOfLength(overCeiling), outputFile: 'scratch/out.pdf' })),
            ).toBeNull();
        }
    });
});

describe('browser qpdf compact-interleave request', () => {
    const primaryInput = new Uint8Array([0x25, 0x50, 0x44, 0x46, 0x31]);
    const secondaryInput = new Blob(['%PDF-2']);
    const runs = [
        { source: 'primary', firstPage: 1, lastPage: 1 },
        { source: 'secondary', firstPage: 2, lastPage: 4 },
        { source: 'primary', firstPage: 2, lastPage: 3 },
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

    it('refuses runs that are not positive inclusive page ranges of the two inputs', () => {
        for (const badRuns of [
            [],
            [{ source: 'primary', firstPage: 0, lastPage: 1 }],
            [{ source: 'primary', firstPage: -1, lastPage: 1 }],
            [{ source: 'primary', firstPage: 1.5, lastPage: 2 }],
            [{ source: 'primary', firstPage: 3, lastPage: 2 }],
            [{ source: 'primary', firstPage: 1, lastPage: Number.POSITIVE_INFINITY }],
            [{ source: 'primary', firstPage: '1', lastPage: 2 }],
            [{ source: 'tertiary', firstPage: 1, lastPage: 1 }],
            [{ source: '.', firstPage: 1, lastPage: 1 }],
            [{ source: 'secondary', firstPage: 1 }],
            [{ source: 'secondary', firstPage: 1, lastPage: 1, range: '1-z' }],
            [{ source: 'secondary', firstPage: 1, lastPage: 1, args: ['--decrypt'] }],
            ['/work/secondary.pdf', '1-z'],
            '1-2',
        ]) {
            expect(parseBrowserQpdfEngineRequest(interleaveRequest({ runs: badRuns }))).toBeNull();
        }
    });

    it("builds desktop's command line: the primary first, `.` for its pages, N or N-M per run", () => {
        expect(
            getBrowserQpdfCompactInterleaveArgs('/work/input.pdf', '/work/secondary.pdf', '/work/output.pdf', [
                { source: 'primary', firstPage: 1, lastPage: 1 },
                { source: 'secondary', firstPage: 2, lastPage: 4 },
                { source: 'primary', firstPage: 2, lastPage: 3 },
                { source: 'secondary', firstPage: 7, lastPage: 7 },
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
