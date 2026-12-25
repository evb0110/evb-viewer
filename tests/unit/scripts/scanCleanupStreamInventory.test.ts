import { describe, expect, it } from 'vitest';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createHash } from 'node:crypto';
import { collectLevel3StreamHashes } from '../../../scripts/scan-cleanup-regress.mjs';

describe('Scan Cleanup stream evidence', () => {
    it('does not count extracted files from an earlier run', async () => {
        const root = await mkdtemp(join(tmpdir(), 'evb-stream-inventory-'));
        const extract = (two: boolean) => async (_pdf: string, prefix: string) => {
            await writeFile(prefix + '-000.bin', 'known stream');
            if (two) {
                await writeFile(prefix + '-001.bin', 'only in first run');
            }
        };
        try {
            const first = await collectLevel3StreamHashes('synthetic.pdf', root, {}, extract(true));
            expect(first).toHaveLength(2);
            const second = await collectLevel3StreamHashes('synthetic.pdf', root, {}, extract(false));
            expect(second).toEqual([{ bytes: 12, sha256: createHash('sha256').update('known stream').digest('hex') }]);
        } finally {
            await rm(root, { force: true, recursive: true });
        }
    });
});
