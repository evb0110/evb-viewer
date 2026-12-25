import { existsSync } from 'node:fs';
import { join } from 'node:path';

export function findMissingUnitElectronPrerequisites(
    root: string = process.cwd(),
    platform: NodeJS.Platform = process.platform,
    arch: string = process.arch,
): string[] {
    const required = ['dist-electron/main.js'];
    if (platform === 'darwin' || platform === 'win32') {
        const exeSuffix = platform === 'win32' ? '.exe' : '';
        required.push(`.tmp/windows-job-launcher/${platform}-${arch}/bin/evb-windows-job-launcher${exeSuffix}`);
    }
    return required.filter((relativePath) => !existsSync(join(root, relativePath)));
}

export default function setupUnitElectronGlobal(): void {
    if (process.env.CI === 'true' || process.env.CI === '1') {
        return;
    }
    const missing = findMissingUnitElectronPrerequisites();
    if (missing.length > 0) {
        throw new Error(
            `Missing unit-electron prerequisites (${missing.join(', ')}). Run 'node scripts/build-native-tool.mjs windows-job-launcher && pnpm run build:electron' first.`,
        );
    }
}
