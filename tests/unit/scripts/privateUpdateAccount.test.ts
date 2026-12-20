import { createHash } from 'node:crypto';
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { basename, join } from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { fetchAccountModels, seedReturningAccount } from '@scripts/release/rehearsal/installedAccount';

vi.mock('@contracts/ocrLanguages', async (importOriginal) => {
    const contracts = await importOriginal<typeof import('@contracts/ocrLanguages')>();
    const digest = (code: string) => createHash('sha256').update(code).digest('hex');
    return {
        ...contracts,
        OCR_LANGUAGE_MODEL_BYTES: { heb: 3, fra: 3 },
        OCR_LANGUAGE_MODEL_SHA256: { heb: digest('heb'), fra: digest('fra') },
    };
});

describe('installed returning account', () => {
    let root: string;
    let profile: string;
    let earlier: string;

    beforeEach(async () => {
        root = await mkdtemp(join(tmpdir(), 'installed-account-'));
        profile = join(root, 'EVB Viewer');
        earlier = join(root, 'earlier', 'claim #1.pdf');
        await mkdir(join(root, 'earlier'));
        await writeFile(earlier, 'untouched');
        vi.stubGlobal('fetch', async (url: string) => new Response(basename(url, '.traineddata')));
    });
    afterEach(async () => {
        vi.unstubAllGlobals();
        await rm(root, { recursive: true, force: true });
    });

    it('seeds and verifies both pinned models and the returning account offline', async () => {
        const models = await fetchAccountModels();
        vi.stubGlobal('fetch', () => {
            throw new Error('Network unavailable during the installed update');
        });
        const verify = await seedReturningAccount(profile, earlier, models);
        await verify();
        await expect(seedReturningAccount(profile, earlier, models)).rejects.toMatchObject({ code: 'EEXIST' });
        const settings = join(profile, 'settings.json');
        const data = JSON.parse(await readFile(settings, 'utf8'));
        expect(data).toMatchObject({ theme: 'dark', usageCountEnabled: false, suppressDefaultViewerPrompt: true });
        await writeFile(settings, JSON.stringify({ ...data, nativeUpdateCohort: 'added by updater' }));
        await verify();
        await writeFile(settings, JSON.stringify({ ...data, usageCountEnabled: true }));
        await expect(verify()).rejects.toThrow();
    });

    it.for(['assistant/providers.json', 'tessdata/heb.traineddata', 'tessdata/fra.traineddata', 'recentFiles.json', 'original'])(
        'detects replacement of %s',
        async (file) => {
            const verify = await seedReturningAccount(profile, earlier, await fetchAccountModels());
            await verify();
            const path = file === 'original' ? earlier : join(profile, file);
            const replacement = file === 'recentFiles.json' ? (await readFile(path, 'utf8')).replace('earlier', 'renamed') : 'bad';
            await writeFile(path, replacement);
            await expect(verify()).rejects.toThrow();
        },
    );

    it('refuses a model with a matching length and incorrect digest', async () => {
        vi.stubGlobal('fetch', async () => new Response('bad'));
        await expect(fetchAccountModels()).rejects.toThrow(/digest/u);
    });
});
