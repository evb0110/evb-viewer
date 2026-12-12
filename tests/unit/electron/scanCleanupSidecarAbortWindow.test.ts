import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';
import { replayScanCleanupPublicationJournal } from '@electron/features/scan-cleanup/worker/runScanCleanupSidecar';

describe('scan-cleanup publication recovery journal replay', () => {
    it('finishes discarding backups when a committed publication journal was left behind', async () => {
        const directory = await mkdtemp(join(tmpdir(), 'evb-scan-cleanup-committed-recovery-'));
        const manifestPath = join(directory, 'manifest.json');
        const journalPath = `${manifestPath}.evb-publication-journal.json`;
        const original = join(directory, 'page.png');
        const backup = join(directory, 'page.png.evb-tmp-recovery');
        try {
            await writeFile(original, 'new destination');
            await writeFile(backup, 'previous destination');
            await writeFile(
                journalPath,
                JSON.stringify({
                    version: 1,
                    manifestPath,
                    committed: true,
                    entries: [
                        {
                            original,
                            backup,
                            remove: false,
                        },
                    ],
                }),
            );

            await expect(replayScanCleanupPublicationJournal(manifestPath)).resolves.toBe(true);
            await expect(readFile(original, 'utf8')).resolves.toBe('new destination');
            await expect(readFile(backup)).rejects.toMatchObject({ code: 'ENOENT' });
            await expect(readFile(journalPath)).rejects.toMatchObject({ code: 'ENOENT' });
        } finally {
            await rm(directory, {
                recursive: true,
                force: true,
            });
        }
    });

    it('restores original destinations from backups when an uncommitted publication journal was left behind', async () => {
        const directory = await mkdtemp(join(tmpdir(), 'evb-scan-cleanup-uncommitted-recovery-'));
        const manifestPath = join(directory, 'manifest.json');
        const journalPath = `${manifestPath}.evb-publication-journal.json`;
        const original = join(directory, 'page.png');
        const backup = join(directory, 'page.png.evb-tmp-recovery');
        try {
            await writeFile(original, 'partial destination');
            await writeFile(backup, 'previous destination');
            await writeFile(
                journalPath,
                JSON.stringify({
                    version: 1,
                    manifestPath,
                    committed: false,
                    entries: [
                        {
                            original,
                            backup,
                            remove: false,
                        },
                    ],
                }),
            );

            await expect(replayScanCleanupPublicationJournal(manifestPath)).resolves.toBe(true);
            await expect(readFile(original, 'utf8')).resolves.toBe('previous destination');
            await expect(readFile(backup)).rejects.toMatchObject({ code: 'ENOENT' });
            await expect(readFile(journalPath)).rejects.toMatchObject({ code: 'ENOENT' });
        } finally {
            await rm(directory, {
                recursive: true,
                force: true,
            });
        }
    });

    it('removes outputs for destinations that were absent before an interrupted publication', async () => {
        const directory = await mkdtemp(join(tmpdir(), 'evb-scan-cleanup-absent-recovery-'));
        const manifestPath = join(directory, 'manifest.json');
        const journalPath = `${manifestPath}.evb-publication-journal.json`;
        const output = join(directory, 'page.png');
        try {
            await writeFile(output, 'partial destination');
            await writeFile(
                journalPath,
                JSON.stringify({
                    version: 1,
                    manifestPath,
                    committed: false,
                    entries: [
                        {
                            original: output,
                            backup: null,
                            remove: true,
                        },
                    ],
                }),
            );

            await expect(replayScanCleanupPublicationJournal(manifestPath)).resolves.toBe(true);
            await expect(readFile(output)).rejects.toMatchObject({ code: 'ENOENT' });
            await expect(readFile(journalPath)).rejects.toMatchObject({ code: 'ENOENT' });
        } finally {
            await rm(directory, {
                recursive: true,
                force: true,
            });
        }
    });
});
