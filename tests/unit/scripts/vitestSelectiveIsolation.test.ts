import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, describe, expect, it } from 'vitest';
import { fileRequiresIsolation } from '../../../vitest.shared.config.ts';

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '../../..');
const require = createRequire(import.meta.url);
const tempDirs: string[] = [];

function createTempDir(): string {
    const dir = mkdtempSync(join(tmpdir(), 'evb-vitest-isolation-'));
    tempDirs.push(dir);
    return dir;
}

afterEach(() => {
    while (tempDirs.length > 0) {
        const dir = tempDirs.pop();
        if (dir) {
            rmSync(dir, { recursive: true, force: true });
        }
    }
});

describe('fileRequiresIsolation', () => {
    it('isolates tests that call vi.mock, vi.doUnmock, or vi.resetModules directly or via @tests helpers', () => {
        const tempDir = createTempDir();
        const doUnmockSpec = join(tempDir, 'doUnmock.test.ts');
        const cleanSpec = join(tempDir, 'clean.test.ts');
        const helperImporterSpec = join(tempDir, 'helperImporter.test.ts');

        writeFileSync(doUnmockSpec, "import { vi } from 'vitest';\nvi.doUnmock('vue-i18n');\n");
        writeFileSync(cleanSpec, "import { expect, it } from 'vitest';\nit('ok', () => expect(1).toBe(1));\n");
        writeFileSync(
            helperImporterSpec,
            "import { resetPageShortcutsTest } from '@tests/helpers/usePageShortcutsTestFixtures';\nvoid resetPageShortcutsTest;\n",
        );

        expect(fileRequiresIsolation(doUnmockSpec)).toBe(true);
        expect(fileRequiresIsolation(cleanSpec)).toBe(false);
        expect(fileRequiresIsolation(helperImporterSpec)).toBe(true);
        expect(fileRequiresIsolation(undefined)).toBe(true);
        expect(fileRequiresIsolation(join(tempDir, 'missing.test.ts'))).toBe(true);
    });

    it('classifies real unit-app helper-mocking specs as isolated while keeping clean specs reusable', () => {
        expect(
            fileRequiresIsolation(resolve(REPO_ROOT, 'tests/unit/app/modules/workspace-shell/composables/usePageShortcuts.test.ts')),
        ).toBe(true);
        expect(
            fileRequiresIsolation(resolve(REPO_ROOT, 'tests/unit/app/modules/workspace-shell/composables/usePageShortcutsPaging.test.ts')),
        ).toBe(true);
        expect(fileRequiresIsolation(resolve(REPO_ROOT, 'tests/unit/app/modules/pdf-viewer/components/pdfToolbarLayout.test.ts'))).toBe(
            false,
        );
        expect(
            fileRequiresIsolation(resolve(REPO_ROOT, 'tests/unit/app/modules/pdf-viewer/composables/usePdfOutlineEditing.test.ts')),
        ).toBe(false);
    });

    it('keeps the Vitest 5.0.5 patch active for --changed URL normalization and setupFile invalidation by module id', () => {
        const vitestRoot = dirname(require.resolve('vitest/package.json'));
        const serverChunk = readFileSync(join(vitestRoot, 'dist/chunks/index.1TqnEahn.js'), 'utf8');
        const runnerChunk = readFileSync(join(vitestRoot, 'dist/chunks/index.CK-t0WMg.js'), 'utf8');

        expect(serverChunk).toContain('const url = normalizeResolvedIdToUrl(environment, id);');
        expect(runnerChunk).toContain(
            'this.evaluatedModules.getModuleByUrl(url) ?? (resolved ? this.evaluatedModules.getModuleById(resolved.id) : void 0)',
        );
    });
});
