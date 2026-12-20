/** Returning-user data on an empty, disposable runner. Only the installed
 * Electron app creates the live workspace, renderer store and draft. */
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { mkdir, readFile, stat, writeFile } from 'node:fs/promises';
import { basename, join } from 'node:path';
import * as v from 'valibot';
import { getOcrModelDownloadUrl, OCR_LANGUAGE_MODEL_BYTES, OCR_LANGUAGE_MODEL_SHA256 } from '@contracts/ocrLanguages';
import { DEFAULT_SETTINGS } from '@contracts/settings';
import { fingerprint } from './installedProfile';

const settings = {
    ...DEFAULT_SETTINGS,
    authorName: 'Nightly Reader',
    theme: 'dark',
    usageCountEnabled: false,
    // The first-run default-viewer dialog blurs and commits an open editor.
    suppressDefaultViewerPrompt: true,
} as const;
const choices = v.object({
    version: v.literal(settings.version),
    authorName: v.literal(settings.authorName),
    theme: v.literal(settings.theme),
    usageCountEnabled: v.literal(false),
    suppressDefaultViewerPrompt: v.literal(true),
});
const recentFiles = v.object({
    version: v.literal(1),
    files: v.array(
        v.object({
            originalPath: v.string(),
            backend: v.literal('electron'),
            fileName: v.string(),
            timestamp: v.number(),
            fileSize: v.number(),
        }),
    ),
});

// Opaque synthetic safeStorage bytes from the provider migration fixture.
// The user still needs to authorize the provider in the new application.
const pending = JSON.stringify({
    version: 1,
    instances: [
        {
            id: 'codex',
            driver: 'codex',
            displayName: 'Pending setup',
            enabled: false,
            environment: [{ name: 'OPENAI_API_KEY', secret: true, encrypted: 'djEwAAAAopaque==' }],
        },
    ],
});
const models = ['heb', 'fra'] as const;

// Prepare these opt-in downloads before the private feed restricts this
// process to loopback. The installed clients must find both models offline.
export async function fetchAccountModels() {
    return Promise.all(
        models.map(async (code) => {
            const response = await fetch(getOcrModelDownloadUrl(code), { signal: AbortSignal.timeout(90_000) });
            assert.equal(response.status, 200, 'Failed to fetch the pinned ' + code + ' model');
            const bytes = new Uint8Array(await response.arrayBuffer());
            assert.equal(bytes.length, OCR_LANGUAGE_MODEL_BYTES[code]);
            assert.equal(
                createHash('sha256').update(bytes).digest('hex'),
                OCR_LANGUAGE_MODEL_SHA256[code],
                'Wrong model digest for ' + code,
            );
            return { code, bytes };
        }),
    );
}

export type TAccountModels = Awaited<ReturnType<typeof fetchAccountModels>>;

export async function readRecentFiles(profile: string) {
    return v.parse(recentFiles, JSON.parse(await readFile(join(profile, 'recentFiles.json'), 'utf8'))).files;
}

export async function seedReturningAccount(profile: string, earlier: string, downloads: TAccountModels) {
    const preferences = join(profile, 'settings.json');
    const recents = join(profile, 'recentFiles.json');
    const providers = join(profile, 'assistant', 'providers.json');
    const modelPath = (code: string) => join(profile, 'tessdata', code + '.traineddata');
    const original = await fingerprint(earlier);
    const prior = {
        originalPath: earlier,
        backend: 'electron',
        fileName: basename(earlier),
        timestamp: Date.now(),
        fileSize: (await stat(earlier)).size,
    };
    await mkdir(profile);
    await mkdir(join(profile, 'assistant'));
    await mkdir(join(profile, 'tessdata'));
    await writeFile(preferences, JSON.stringify(settings), { flag: 'wx' });
    await writeFile(recents, JSON.stringify({ version: 1, files: [prior] }), { flag: 'wx' });
    await writeFile(providers, pending, { flag: 'wx' });
    for (const { code, bytes } of downloads) {
        await writeFile(modelPath(code), bytes, { flag: 'wx' });
    }
    return async () => {
        v.parse(choices, JSON.parse(await readFile(preferences, 'utf8')));
        const files = await readRecentFiles(profile);
        assert.deepEqual(
            files.filter((file) => file.originalPath === earlier),
            [prior],
        );
        assert.equal(await fingerprint(earlier), original);
        assert.equal(await readFile(providers, 'utf8'), pending);
        for (const code of models) {
            assert.equal(await fingerprint(modelPath(code)), OCR_LANGUAGE_MODEL_SHA256[code]);
        }
    };
}
