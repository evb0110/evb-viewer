import { describe, expect, it } from 'vitest';
import { readdir, stat } from 'node:fs/promises';
import { join, relative, sep } from 'node:path';
import { sessionDir } from '@scripts/electron-run/electronRunSessionPaths';
import { assertE2ESessionName, isE2ESessionName, selectStaleE2ESessionDirs } from '@scripts/electron-run/electronRunE2ESessionPrune';
import { prunePreservedSessionArtifacts } from '@tests/e2e/electron/helpers/startElectronE2ESession';

const ELECTRON_FIXTURE_ROOT = join(process.cwd(), 'tests/fixtures/electron');
const MAX_TRACKED_ELECTRON_BINARY_FIXTURE_BYTES = 2 * 1024 * 1024;

async function collectFiles(directory: string): Promise<string[]> {
    const entries = await readdir(directory, { withFileTypes: true });
    const files = await Promise.all(
        entries.map(async (entry) => {
            const path = join(directory, entry.name);
            if (entry.isDirectory()) {
                return collectFiles(path);
            }
            return entry.isFile() ? [path] : [];
        }),
    );
    return files.flat();
}

describe('Electron E2E fixture policy', () => {
    it('keeps native-preview and DjVu fixture binaries out of tracked oversized fixtures', async () => {
        const files = await collectFiles(ELECTRON_FIXTURE_ROOT);
        const offenders: string[] = [];

        for (const file of files) {
            const relativePath = relative(ELECTRON_FIXTURE_ROOT, file).split(sep).join('/');
            const size = (await stat(file)).size;
            if (/\.(?:pdf|djvu|djv)$/i.test(relativePath) && size > MAX_TRACKED_ELECTRON_BINARY_FIXTURE_BYTES) {
                offenders.push(`${relativePath} (${size} bytes)`);
            }
            if (/\.(?:djvu|djv)$/i.test(relativePath) && !relativePath.startsWith('djvu-fixtures/')) {
                offenders.push(`${relativePath} (DjVu fixtures must live under djvu-fixtures/)`);
            }
            if (relativePath.startsWith('large-pdf-fixtures/') && !relativePath.endsWith('.md')) {
                offenders.push(`${relativePath} (large native-preview PDFs must stay local-only)`);
            }
        }

        expect(offenders).toEqual([]);
    });
});

describe('Electron E2E deterministic isolation policy', () => {
    it('never selects default developer artifacts for stale E2E pruning', () => {
        const selected = selectStaleE2ESessionDirs(
            [
                {
                    name: 'default',
                    path: sessionDir('default'),
                    mtimeMs: 0,
                },
                {
                    name: 'e2e-old-run-viewer-smoke',
                    path: sessionDir('e2e-old-run-viewer-smoke'),
                    mtimeMs: 0,
                },
            ],
            {
                maxAgeMs: 1,
                nowMs: 10,
            },
        );

        expect(selected.map((candidate) => candidate.name)).toEqual(['e2e-old-run-viewer-smoke']);
    });

    it('refuses cleanup against the default developer session', () => {
        expect(() => assertE2ESessionName('default')).toThrow(/refused non-isolated session/u);
        expect(() => prunePreservedSessionArtifacts('default')).toThrow(/refused non-isolated session/u);
        expect(isE2ESessionName('e2e-')).toBe(false);
    });
});
