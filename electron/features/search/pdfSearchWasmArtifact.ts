import { existsSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const APP_ASAR_SEGMENT_PATTERN = /(^|[\\/])app\.asar(?=[\\/]|$)/u;

/**
 * Resolves the physical path to `evb-pdf-search.wasm`. Packaged builds unpack
 * the asset into `app.asar.unpacked` so the Search utility host can stat and
 * verify it directly without ASAR-aware FS hooks; Node tests resolve the source
 * asset under `public/wasm`.
 */
export function resolvePdfSearchWasmPath(
    options: {
        currentDir?: string;
        isPackaged?: boolean;
        resourcesPath?: string;
    } = {},
) {
    const currentDir = options.currentDir ?? __dirname;
    const isPackaged = options.isPackaged ?? currentDir.includes('app.asar');
    if (isPackaged) {
        const resourcesPath = options.resourcesPath ?? process.resourcesPath;
        const unpackedPath = join(resourcesPath, 'app.asar.unpacked', 'nuxt-output', 'public', 'wasm', 'evb-pdf-search.wasm');
        if (existsSync(unpackedPath)) {
            return unpackedPath;
        }
        const siblingUnpacked = join(currentDir, '..', 'nuxt-output', 'public', 'wasm', 'evb-pdf-search.wasm').replace(
            APP_ASAR_SEGMENT_PATTERN,
            '$1app.asar.unpacked',
        );
        if (existsSync(siblingUnpacked)) {
            return siblingUnpacked;
        }
        return unpackedPath;
    }
    const candidates = [
        join(currentDir, '..', 'public', 'wasm', 'evb-pdf-search.wasm'),
        join(currentDir, '..', '..', '..', 'public', 'wasm', 'evb-pdf-search.wasm'),
        join(process.cwd(), 'public', 'wasm', 'evb-pdf-search.wasm'),
    ];
    return candidates.find((candidate) => existsSync(candidate)) ?? candidates.at(-1)!;
}
