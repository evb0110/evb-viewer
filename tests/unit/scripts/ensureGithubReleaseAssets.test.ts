import {afterEach, describe, expect, it} from 'vitest';
import {join} from 'node:path';
import {mkdtemp, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {assertImmutableAsset} from '@scripts/release/ensure-github-release-assets.mjs';

const directories: string[] = [];

afterEach(async () =>
    Promise.all(
        directories.splice(0).map((directory) =>
            rm(directory, {
                force: true,
                recursive: true,
            }),
        ),
    ),
);

describe('immutable GitHub release assets', () => {
    it('rejects a same-name replacement with different bytes', async () => {
        const directory = await mkdtemp(join(tmpdir(), 'evb-immutable-assets-'));
        directories.push(directory);
        const localPath = join(directory, 'local.zip');
        const remotePath = join(directory, 'remote.zip');
        await writeFile(localPath, 'new release bytes\n');
        await writeFile(remotePath, 'old release bytes\n');

        await expect(assertImmutableAsset(localPath, remotePath)).rejects.toThrow('Immutable release asset mismatch');
    });
});
