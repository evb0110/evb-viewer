import { existsSync } from 'node:fs';
import { join } from 'node:path';
import { GENERATED_NATIVE_TOOL_RESOURCES } from '@scripts/nativeResourceManifest';

/** Native tools the worktree has not staged. Development builds fall back to native/target, which may hold another commit's build. */
export function findMissingNativeTools(root: string = process.cwd()): string[] {
    const suffix = process.platform === 'win32' ? '.exe' : '';
    return GENERATED_NATIVE_TOOL_RESOURCES.map(({ binaryName, stagingName }) =>
        join('.tmp', stagingName, `${process.platform}-${process.arch}`, 'bin', `${binaryName}${suffix}`),
    ).filter((relativePath) => !existsSync(join(root, relativePath)));
}

/** Local runs only: CI jobs stage their own tools and check them. */
export function assertNativeToolsStaged(): void {
    const missing = process.env.CI ? [] : findMissingNativeTools();
    if (missing.length > 0) {
        throw new Error(`Missing native tools (${missing.join(', ')}). Run 'pnpm run build:native' first.`);
    }
}

export default assertNativeToolsStaged;
