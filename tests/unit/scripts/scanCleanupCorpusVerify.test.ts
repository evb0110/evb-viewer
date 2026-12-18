import { spawnSync } from 'node:child_process';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
import { describe, expect, it } from 'vitest';

const {
    collectAutomaticCompactPreservedPages,
    requireFinalPerPageRows,
}: {
    requireFinalPerPageRows: (report: { perPageStreamSizes?: unknown[]; outputMappings?: { outputOrdinal: number | null }[] }) => unknown[];
    collectAutomaticCompactPreservedPages: (
        pages: { representation: string; preserveOriginalQuality?: boolean }[],
    ) => { representation: string; preserveOriginalQuality?: boolean }[];
} = await import(pathToFileURL(path.resolve('scripts/diagnostics/scan-cleanup-corpus-verify.mjs')).href);

describe('scan-cleanup corpus verifier and CLI contract', () => {
    it('rejects missing perPageStreamSizes instead of fabricating compact source retention', () => {
        expect(() =>
            requireFinalPerPageRows({
                outputMappings: [{ outputOrdinal: 1 }, { outputOrdinal: 2 }],
                perPageStreamSizes: [],
            }),
        ).toThrow('emitted 0 perPageStreamSizes row(s) for 2 output page(s)');

        const rows = [
            { sourcePageNumber: 1, outputPageNumber: 1, representation: 'source-preserved' },
            { sourcePageNumber: 2, outputPageNumber: 2, representation: 'source-preserved' },
        ];
        expect(
            requireFinalPerPageRows({
                outputMappings: [{ outputOrdinal: 1 }, { outputOrdinal: 2 }],
                perPageStreamSizes: rows,
            }),
        ).toEqual(rows);
    });

    it('excludes explicit source-preserved lossless rows from automatic compact source-layer retention', () => {
        expect(
            collectAutomaticCompactPreservedPages([
                { representation: 'source-preserved', preserveOriginalQuality: true },
                { representation: 'preserved-compact-source', preserveOriginalQuality: true },
            ]),
        ).toEqual([]);

        expect(
            collectAutomaticCompactPreservedPages([
                { representation: 'preserved-compact-source', preserveOriginalQuality: false },
                { representation: 'bilevel', preserveOriginalQuality: false },
            ]),
        ).toEqual([{ representation: 'preserved-compact-source', preserveOriginalQuality: false }]);
    });

    it('documents --detection-cache as a directory only in scripts/scan.ts --help', () => {
        const result = spawnSync(process.execPath, ['--import', 'tsx', 'scripts/scan.ts', '--help'], {
            encoding: 'utf8',
            env: { ...process.env, TSX_TSCONFIG_PATH: 'tsconfig.base.json' },
        });
        expect(result.status).toBe(0);
        expect(result.stderr).toContain('--detection-cache [<directory>]');
        expect(result.stderr).not.toContain('json-path');
    });
});
