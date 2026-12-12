import { copyFile, mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { build } from 'esbuild';
import type { TestProject } from 'vitest/node';
import { WORKER_BUNDLES, WORKER_BUNDLES_BY_ID } from '@electron-worker-bundles/electronWorkerBundles.js';
import { workerBundleBuildOptions } from '@scripts/lib/electron-worker-build.mjs';

const imageCombineWorkerBundles = [
    WORKER_BUNDLES_BY_ID['pdf-image-combine-staged-host'],
    WORKER_BUNDLES_BY_ID['pdf-image-combine-prepare'],
];

const desktopEngineHarnessBundles = [
    WORKER_BUNDLES_BY_ID['desktop-engine-host'],
    WORKER_BUNDLES_BY_ID['pdf-page-ops'],
    ...imageCombineWorkerBundles,
];

export async function copyBuiltImageCombineWorkers(root: string, destination: string) {
    await Promise.all(
        desktopEngineHarnessBundles.map(({ fileName }) => copyFile(join(root, 'dist-electron', fileName), join(destination, fileName))),
    );
}

export async function copyBuiltDesktopEngineWorkers(root: string, destination: string) {
    await Promise.all(WORKER_BUNDLES.map(({ fileName }) => copyFile(join(root, 'dist-electron', fileName), join(destination, fileName))));
}

declare module 'vitest' {
    interface ProvidedContext {
        imageCombineWorkerDir: string;
    }
}

export async function setup(project: TestProject) {
    const dir = await mkdtemp(join(tmpdir(), 'evb-image-combine-workers-'));
    const cleanup = () => rm(dir, { recursive: true, force: true });
    try {
        await writeFile(join(dir, 'package.json'), '{"type":"module"}\n');
        for (const bundle of imageCombineWorkerBundles) {
            await build(workerBundleBuildOptions(bundle, dir));
        }
        project.provide('imageCombineWorkerDir', dir);
    } catch (error) {
        await cleanup();
        throw error;
    }
    return cleanup;
}
