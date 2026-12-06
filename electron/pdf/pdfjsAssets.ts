import {join} from 'node:path';
import {config, resolveIsPackaged} from '@electron/config';
import {readPdfjsSnapshot, type IPdfjsSnapshot} from '@electron/pdf/pdfjsSnapshot';

export type {IPdfjsSnapshot} from '@electron/pdf/pdfjsSnapshot';

/**
 * Where this process runs from. Each mode names exactly one `pdf/` directory.
 * Packaged and built-renderer runs never depend on the working directory:
 * Finder and launchers start packaged apps with `cwd` `/`, and installers
 * with any other directory.
 */
export type TPdfjsRuntimeLocation =
    | {readonly mode: 'packaged'; readonly resourcesPath: string}
    | {readonly mode: 'built-renderer'; readonly staticRoot: string}
    | {readonly mode: 'dev'; readonly projectRoot: string};

export function resolvePdfjsBaseDir(location: TPdfjsRuntimeLocation): string {
    switch (location.mode) {
        case 'packaged':
            return join(location.resourcesPath, 'app.asar', 'nuxt-output', 'public', 'pdf');
        case 'built-renderer':
            return join(location.staticRoot, 'pdf');
        case 'dev':
            return join(location.projectRoot, 'public', 'pdf');
    }
}

function resolveRuntimePdfjsLocation(): TPdfjsRuntimeLocation {
    if (resolveIsPackaged()) {
        const {resourcesPath} = process as NodeJS.Process & {resourcesPath?: unknown};
        if (typeof resourcesPath !== 'string' || resourcesPath.length === 0) {
            throw new Error('Packaged app has no process.resourcesPath to locate PDF.js assets');
        }
        return {mode: 'packaged', resourcesPath};
    }
    if (!config.isDev) {
        return {mode: 'built-renderer', staticRoot: config.renderer.staticRoot};
    }
    // A dev run (Nuxt dev server) serves `<checkout>/public`. Dev Electron,
    // Vitest and the hidden-Electron harnesses all start in the checkout, while
    // harness bundles live outside it, so the checkout is the working directory
    // here and only here; packaged and built-renderer runs never read cwd.
    return {mode: 'dev', projectRoot: process.cwd()};
}

let bundledSnapshot: IPdfjsSnapshot | null = null;

/**
 * The one main-process owner of the PDF.js snapshot every Node consumer uses:
 * search and OCR-probe workers (through `workerData.pdfjsAssetRoot`), the
 * isolated raster host, and OCR and Scan Cleanup checkpoint identities.
 * Resolved once from the runtime mode and validated; failures throw.
 */
export function getBundledPdfjsSnapshot(): IPdfjsSnapshot {
    bundledSnapshot ??= readPdfjsSnapshot(resolvePdfjsBaseDir(resolveRuntimePdfjsLocation()));
    return bundledSnapshot;
}
