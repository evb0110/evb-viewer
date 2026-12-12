import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path, { resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { describe, expect, it } from 'vitest';

interface IWebDeploySourceStats {
    byteLength: number;
    fileCount: number;
    symlinkPaths: string[];
}

interface IWebDeploySourceModule {
    REQUIRED_VERCELIGNORE_ENTRIES: string[];
    collectWebDeploySourceStats: (options?: { projectRoot?: string; trackedOnly?: boolean }) => Promise<IWebDeploySourceStats>;
    validateVercelIgnoreEntries: (content: string, requiredEntries?: string[]) => unknown;
}

const { REQUIRED_VERCELIGNORE_ENTRIES, collectWebDeploySourceStats, validateVercelIgnoreEntries } = (await import(
    pathToFileURL(resolve(process.cwd(), 'scripts/check-web-deploy-source.mjs')).href
)) as IWebDeploySourceModule;

async function createTempProject() {
    const tempRoot = await mkdtemp(path.join(tmpdir(), 'evb-web-source-'));

    await writeFile(path.join(tempRoot, '.vercelignore'), `${REQUIRED_VERCELIGNORE_ENTRIES.join('\n')}\n`, 'utf8');
    await mkdir(path.join(tempRoot, 'app'), { recursive: true });
    await writeFile(path.join(tempRoot, 'app', 'index.ts'), 'export const app = true;\n', 'utf8');

    return tempRoot;
}

describe('web deploy source policy', () => {
    // localArtifactPolicy.test.ts owns the canonical list; this proves the walker
    // actually skips those names at any depth and in any ASCII case, and that the
    // repository's own .vercelignore still declares them.
    it('keeps local-only artifacts out of the deploy source in any case', async () => {
        const vercelIgnoreContent = await readFile(path.join(process.cwd(), '.vercelignore'), 'utf8');
        expect(() => validateVercelIgnoreEntries(vercelIgnoreContent)).not.toThrow();

        const tempRoot = await createTempProject();
        try {
            await mkdir(path.join(tempRoot, '.agents', 'rules'), { recursive: true });
            await mkdir(path.join(tempRoot, '.devkit', 'plans'), { recursive: true });
            await mkdir(path.join(tempRoot, 'docs-site'), { recursive: true });
            for (const relativePath of [
                path.join('.agents', 'rules', 'review.md'),
                path.join('.devkit', 'plans', 'ledger.md'),
                'AGENTS.MD',
                path.join('app', 'Claude.Md'),
                // Local scratch, excluded at any depth by exact basename even
                // though it is committable.
                path.join('app', 'MEMORIES.md'),
                // Near misses: ordinary documents that only resemble the policy
                // names and must still ship.
                'AGENTS.mdx',
                'MEMORIES.mdx',
                path.join('docs-site', 'memories-overview.md'),
            ]) {
                await writeFile(path.join(tempRoot, relativePath), '# notes\n', 'utf8');
            }

            const stats = await collectWebDeploySourceStats({
                projectRoot: tempRoot,
                trackedOnly: false,
            });

            // .vercelignore, app/index.ts, AGENTS.mdx, MEMORIES.mdx,
            // docs-site/memories-overview.md.
            expect(stats.fileCount).toBe(5);
        } finally {
            await rm(tempRoot, {
                force: true,
                recursive: true,
            });
        }
    });
});
