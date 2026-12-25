import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import test from 'node:test';
import { defaultVerifyDisjointMainMerge } from './exact-head-receipt.mjs';

for (const docsOnly of [false, true]) {
    test(
        docsOnly ? 'a concurrent guide edit can reuse the desktop result' : 'a changed generator input requires a new desktop result',
        (t) => {
            const dir = mkdtempSync(join(tmpdir(), 'generator-merge-'));
            const previous = process.cwd();
            process.chdir(dir);
            t.after(() => {
                process.chdir(previous);
                rmSync(dir, { recursive: true, force: true });
            });
            /** @param {string[]} args */
            const git = (...args) => execFileSync('git', args, { cwd: dir, stdio: ['ignore', 'pipe', 'pipe'], encoding: 'utf8' }).trim();
            /** @param {string} file @param {string} value */
            const write = (file, value) => {
                mkdirSync(dirname(file), { recursive: true });
                writeFileSync(file, value);
            };
            const contract = 'packages/contracts/nativePdfMutationAdmission.ts';
            const exporter = 'desktop/scripts/export-shell.mjs';
            /** @param {string} name */
            const consume = (name) => `import { ${name} } from '../../${contract}'; console.log(${name});\n`;
            const run = () => spawnSync(process.execPath, [exporter], { encoding: 'utf8' });
            git('init', '-b', 'main');
            git('config', 'user.name', 'Build Test');
            git('config', 'user.email', 'build@example.invalid');
            // This temporary repository must not inherit workstation signing or hooks.
            git('config', 'commit.gpgsign', 'false');
            const hooks = join(dir, '.git', 'test-empty-hooks');
            mkdirSync(hooks);
            git('config', 'core.hooksPath', hooks);
            write(contract, 'export const limit = 1; export const oldLimit = 2;\n');
            write(exporter, consume('limit'));
            git('add', '.');
            git('commit', '-m', 'Initial contract');
            const baseSha = git('rev-parse', 'HEAD');
            git('switch', '-c', 'desktop-change');
            write(exporter, consume('oldLimit'));
            git('commit', '-am', 'Read the second limit');
            assert.equal(run().stdout.trim(), '2');
            const prHeadSha = git('rev-parse', 'HEAD');
            const testedTreeSha = git('rev-parse', 'HEAD^{tree}');
            git('switch', 'main');
            if (docsOnly) {
                write('docs/guide.md', 'A guide\n');
            } else {
                write(contract, 'export const limit = 1;\n');
            }
            git('add', '.');
            git('commit', '-m', 'Concurrent edit');
            assert.equal(run().stdout.trim(), '1');
            git('merge', '--no-ff', '--no-edit', 'desktop-change');
            const result = run();
            if (docsOnly) {
                assert.equal(result.stdout.trim(), '2');
            } else {
                assert.notEqual(result.status, 0);
                assert.match(result.stderr, /oldLimit/);
            }
            assert.equal(
                defaultVerifyDisjointMainMerge({
                    baseSha,
                    prHeadSha,
                    testedTreeSha,
                    headSha: git('rev-parse', 'HEAD'),
                    headTreeSha: git('rev-parse', 'HEAD^{tree}'),
                }),
                docsOnly,
            );
        },
    );
}
