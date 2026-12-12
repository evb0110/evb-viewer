import { existsSync } from 'node:fs';
import { basename, dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

export function resolveImageCombineWorkerPath(fileName: string): string {
    const bundleDir = dirname(fileURLToPath(import.meta.url));
    const archive = dirname(bundleDir);
    if (basename(archive) === 'app.asar') {
        const unpacked = join(archive + '.unpacked', basename(bundleDir), fileName);
        if (existsSync(unpacked)) {
            return unpacked;
        }
    }
    if (basename(bundleDir) === 'node-runtime' && basename(archive) === 'packages') {
        return join(archive, '..', 'dist-electron', fileName);
    }
    return join(bundleDir, fileName);
}
