import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { describe, expect, it } from 'vitest';

interface IWorkspaceTypecheckModule {
    getWorkspacePackageTypecheckPlan: (options?: { projectRoot?: string }) => {
        command: {
            args: string[];
            command: string;
        };
        skipped: Array<{
            packageRoot: string;
            reason: string;
        }>;
    };
}

const { getWorkspacePackageTypecheckPlan } = (await import(
    pathToFileURL(resolve(process.cwd(), 'scripts/run-workspace-package-typecheck.mjs')).href
)) as IWorkspaceTypecheckModule;

async function createTempProject() {
    return mkdtemp(join(tmpdir(), 'evb-workspace-typecheck-'));
}

async function writeProjectFile(projectRoot: string, filePath: string, text = '') {
    const absolutePath = join(projectRoot, filePath);
    await mkdir(join(absolutePath, '..'), { recursive: true });
    await writeFile(absolutePath, text, 'utf8');
}

describe('workspace package typecheck helper', () => {
    it('fails when a workspace package has no tsconfig and no exemption', async () => {
        const projectRoot = await createTempProject();
        try {
            await writeProjectFile(projectRoot, 'pnpm-workspace.yaml', ['packages:', "  - 'packages/*'"].join('\n'));
            await writeProjectFile(projectRoot, 'packages/new-package/package.json', '{"name":"new-package"}\n');

            expect(() => {
                getWorkspacePackageTypecheckPlan({ projectRoot });
            }).toThrow('packages/new-package is missing tsconfig.json');
        } finally {
            await rm(projectRoot, {
                force: true,
                recursive: true,
            });
        }
    });
});
