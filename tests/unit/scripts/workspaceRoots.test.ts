import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path, { join, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { describe, expect, it } from 'vitest';

interface IWorkspaceRootsModule {
    getAllArchitectureRoots: (options?: { projectRoot?: string }) => string[];
    getFocusedArchitectureRoots: (options?: { projectRoot?: string }) => string[];
    getWorkspacePackageRoots: (options?: { includeWorkspaceRoot?: boolean; projectRoot?: string }) => string[];
}

const { getAllArchitectureRoots, getFocusedArchitectureRoots, getWorkspacePackageRoots } = (await import(
    pathToFileURL(resolve(process.cwd(), 'scripts/workspace-roots.mjs')).href
)) as IWorkspaceRootsModule;

async function createTempProject() {
    return mkdtemp(join(tmpdir(), 'evb-workspace-roots-'));
}

async function writeProjectFile(projectRoot: string, filePath: string, text = '') {
    const absolutePath = join(projectRoot, filePath);
    await mkdir(path.dirname(absolutePath), { recursive: true });
    await writeFile(absolutePath, text, 'utf8');
}

describe('workspace root helpers', () => {
    it('expands workspace package roots and keeps the workspace root opt-in', async () => {
        const projectRoot = await createTempProject();
        try {
            await writeProjectFile(
                projectRoot,
                'pnpm-workspace.yaml',
                ['packages:', "  - '.'", "  - 'packages/*'", '  - tools/internal'].join('\n'),
            );
            await mkdir(join(projectRoot, 'packages', 'beta'), { recursive: true });
            await mkdir(join(projectRoot, 'packages', 'alpha'), { recursive: true });
            await mkdir(join(projectRoot, 'tools', 'internal'), { recursive: true });

            expect(getWorkspacePackageRoots({ projectRoot })).toEqual(['packages/alpha', 'packages/beta', 'tools/internal']);
            expect(
                getWorkspacePackageRoots({
                    includeWorkspaceRoot: true,
                    projectRoot,
                }),
            ).toEqual(['.', 'packages/alpha', 'packages/beta', 'tools/internal']);
            expect(getFocusedArchitectureRoots({ projectRoot })).toEqual([
                'app',
                'electron',
                'scripts',
                'server',
                'packages/alpha',
                'packages/beta',
                'tools/internal',
            ]);
            expect(getAllArchitectureRoots({ projectRoot })).toEqual([
                'app',
                'electron',
                'landing',
                'scripts',
                'server',
                'packages/alpha',
                'packages/beta',
                'tools/internal',
            ]);
        } finally {
            await rm(projectRoot, {
                force: true,
                recursive: true,
            });
        }
    });
});
