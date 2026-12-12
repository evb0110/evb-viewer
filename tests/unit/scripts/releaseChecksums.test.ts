import { createHash } from 'node:crypto';
import { lstat, mkdir, readFile, symlink, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';
import {
    generateAndVerifyReleaseChecksums,
    generateReleaseChecksums,
    parseChecksumManifest,
    verifyReleaseChecksums,
} from '@scripts/release/release-checksums.mjs';
import { createTestTemporaryDirectory } from '@tests/helpers/removeTemporaryDirectory';

const sha256 = (contents: string) => createHash('sha256').update(contents).digest('hex');

describe('release checksum manifest', () => {
    it('generates deterministic checksums for the exact release asset set and verifies them', async () => {
        const directory = await createTestTemporaryDirectory('evb-release-checksums-');
        await writeFile(join(directory, 'z archive.zip'), 'zip');
        await writeFile(join(directory, 'EVB Viewer.exe'), 'exe');

        const generated = await generateReleaseChecksums(directory);

        expect(generated.assetNames).toEqual(['EVB Viewer.exe', 'z archive.zip']);
        expect(await readFile(join(directory, 'SHA256SUMS'), 'utf8')).toBe(
            [`${sha256('exe')}  EVB Viewer.exe`, `${sha256('zip')}  z archive.zip`, ''].join('\n'),
        );
        await expect(verifyReleaseChecksums(directory)).resolves.toEqual({ assetNames: ['EVB Viewer.exe', 'z archive.zip'] });
    });

    it('rejects changed bytes and both missing and unlisted release assets', async () => {
        const directory = await createTestTemporaryDirectory('evb-release-checksums-tamper-');
        await writeFile(join(directory, 'asset.zip'), 'original');
        await generateReleaseChecksums(directory);
        await writeFile(join(directory, 'asset.zip'), 'tampered');
        await expect(verifyReleaseChecksums(directory)).rejects.toThrow('Checksum mismatch for release asset: asset.zip');

        await writeFile(join(directory, 'asset.zip'), 'original');
        await writeFile(join(directory, 'extra.dmg'), 'extra');
        await expect(verifyReleaseChecksums(directory)).rejects.toThrow('missing: extra.dmg; unexpected: (none)');

        await writeFile(
            join(directory, 'SHA256SUMS'),
            [`${sha256('original')}  asset.zip`, `${sha256('ghost')}  ghost.AppImage`, ''].join('\n'),
        );
        await expect(verifyReleaseChecksums(directory)).rejects.toThrow('missing: extra.dmg; unexpected: ghost.AppImage');
    });

    it('rejects duplicate, traversing, ambiguous, and malformed manifest basenames', () => {
        expect(() => parseChecksumManifest([`${sha256('a')}  Asset.zip`, `${sha256('b')}  asset.zip`, ''].join('\n'))).toThrow(
            'Duplicate release asset basename',
        );
        expect(() => parseChecksumManifest(`${sha256('a')}  ../asset.zip\n`)).toThrow('Unsafe release asset basename');
        expect(() => parseChecksumManifest(`${sha256('a')}  SHA256sums\n`)).toThrow('Unsafe release asset basename');
        expect(() => parseChecksumManifest(`${sha256('a')} *asset.zip\n`)).toThrow('Invalid SHA256SUMS line');
        expect(() => parseChecksumManifest(`${sha256('a')}  asset.zip`)).toThrow('end with a newline');
    });

    it('rejects non-regular entries in real artifact directories', async () => {
        const nestedDirectory = await createTestTemporaryDirectory('evb-release-checksums-nested-');
        await writeFile(join(nestedDirectory, 'asset.zip'), 'asset');
        await mkdir(join(nestedDirectory, 'nested '));
        await expect(generateReleaseChecksums(nestedDirectory)).rejects.toThrow('Release artifact must be a regular file: "nested "');

        const linkedDirectory = await createTestTemporaryDirectory('evb-release-checksums-link-');
        await writeFile(join(linkedDirectory, 'asset.zip'), 'asset');
        await symlink(join(linkedDirectory, 'asset.zip'), join(linkedDirectory, 'linked.zip '));
        await expect(generateReleaseChecksums(linkedDirectory)).rejects.toThrow('Release artifact must be a regular file: "linked.zip "');
    });

    it('generates and verifies checksums in one fast-path pass across multiple assets', async () => {
        const directory = await createTestTemporaryDirectory('evb-release-checksums-fast-');
        const files = ['d.dmg', 'a.deb', 'c.exe', 'b.zip', 'e.yml', 'f.blockmap', 'g.json'];
        for (const name of files) {
            await writeFile(join(directory, name), `payload-${name}`);
        }

        const result = await generateAndVerifyReleaseChecksums(directory);
        const sortedNames = [...files].sort();
        expect(result.assetNames).toEqual(sortedNames);
        expect(result.hashes.size).toBe(files.length);
        for (const name of sortedNames) {
            expect(result.hashes.get(name)).toBe(sha256(`payload-${name}`));
        }
        expect(await readFile(join(directory, 'SHA256SUMS'), 'utf8')).toBe(
            `${sortedNames.map((name) => `${sha256(`payload-${name}`)}  ${name}`).join('\n')}\n`,
        );

        // Passing a wrong knownHash matching current file stat still rejects a mismatch.
        const aStat = await lstat(join(directory, 'a.deb'));
        await expect(
            verifyReleaseChecksums(directory, {
                knownHashes: new Map([['a.deb', { sha256: '0'.repeat(64), size: aStat.size, mtimeMs: aStat.mtimeMs }]]),
            }),
        ).rejects.toThrow('Checksum mismatch for release asset: a.deb');
    });
});
