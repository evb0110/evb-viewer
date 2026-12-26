import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import { cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { classifyChangedFiles } from '../../scripts/ci/classify-changed-areas.mjs';

const root = fileURLToPath(new URL('../../', import.meta.url));

function fixture(t) {
    const dir = mkdtempSync(join(tmpdir(), 'desktop-build-inputs-'));
    t.after(() => rmSync(dir, { recursive: true, force: true }));
    const desktop = join(dir, 'desktop');
    mkdirSync(join(desktop, 'src'), { recursive: true });
    mkdirSync(join(desktop, 'scripts'));
    for (const path of [
        'desktop-shell-inputs.ts',
        'packages/contracts',
        'packages/i18n-app',
        'packages/i18n-core',
        'desktop/build.rs',
        'desktop/Cargo.lock',
        'desktop/scripts/export-shell.mjs',
        'desktop/src/assistant/mcp/contract.json',
    ]) {
        cpSync(join(root, path), join(dir, path), { recursive: true });
    }
    // build.rs lists the sources of these folders; a file keeps each one in linked Git worktrees.
    for (const folder of ['updater/src', 'vendor']) {
        mkdirSync(join(desktop, folder), { recursive: true });
        writeFileSync(join(desktop, folder, 'lib.rs'), '');
    }
    writeFileSync(join(desktop, 'Cargo.toml'), '[package]\nname="build-inputs-test"\nversion="0.1.0"\nedition="2024"\n');
    writeFileSync(join(desktop, 'src/main.rs'), 'fn main() { println!("{}", env!("EVB_BUILD_COMMIT")); }\n');
    const env = { ...process.env, CARGO_TARGET_DIR: join(dir, 'target') };
    delete env.EVB_BUILD_GIT_SHA;
    delete env.GITHUB_SHA;
    const run = (overrides = {}, cwd = desktop) =>
        spawnSync('cargo', ['run', '--offline', '--quiet'], { cwd, encoding: 'utf8', env: { ...env, ...overrides } });
    return { dir, run };
}

test('changing a transitive export fails the same warm and clean build', (t) => {
    const { dir, run } = fixture(t);
    const initial = run();
    assert.equal(initial.status, 0, initial.stderr);
    const path = join(dir, 'packages/contracts/timestamps.ts');
    writeFileSync(path, readFileSync(path, 'utf8').replace('function requireEpochMs(', 'function removedEpochExport('));
    const warm = run();
    const clean = run({ CARGO_TARGET_DIR: join(dir, 'clean-target') });
    assert.notEqual(clean.status, 0, 'clean build must reject the missing export');
    assert.match(clean.stderr, /requireEpochMs/);
    assert.equal(warm.status, clean.status, 'warm build reused a stale generated shell');
    assert.match(warm.stderr, /requireEpochMs/);
});

test('the planner covers all package modules loaded by the real exporter', (t) => {
    const dir = mkdtempSync(join(tmpdir(), 'shell-input-trace-'));
    t.after(() => rmSync(dir, { recursive: true, force: true }));
    const packages = new URL('../../packages/', import.meta.url).href;
    const preload = `import { registerHooks } from 'node:module';
        registerHooks({ load(url, context, next) {
            if (url.startsWith(${JSON.stringify(packages)})) console.log('loaded:packages/' + url.slice(${packages.length}));
            return next(url, context);
        } });`;
    const result = spawnSync(
        process.execPath,
        ['--import', 'data:text/javascript,' + encodeURIComponent(preload), join(root, 'desktop/scripts/export-shell.mjs'), dir],
        { encoding: 'utf8' },
    );
    assert.equal(result.status, 0, result.stderr);
    const inputs = result.stdout
        .split('\n')
        .filter((line) => line.startsWith('loaded:'))
        .map((line) => line.slice(7));
    assert.ok(inputs.includes('packages/contracts/timestamps.ts'));
    for (const input of inputs) {
        assert.ok(
            classifyChangedFiles([input], { event: 'pull_request', lanes: [], readCargoWorkspace: () => [] }).selected.includes(
                'desktop_native',
            ),
            input,
        );
    }
});

test('individual shell dependencies select desktop CI but unrelated changes do not', () => {
    for (const input of [
        'readerCommands',
        'ocrLanguages',
        'nativePdfMutationAdmission',
        'nativePdfIdentityBindings',
        'timestamps',
        'runtimeGuards',
    ]) {
        assert.ok(
            classifyChangedFiles([`packages/contracts/${input}.ts`], {
                event: 'pull_request',
                lanes: [],
                readCargoWorkspace: () => [],
            }).selected.includes('desktop_native'),
            input,
        );
    }
    for (const file of ['docs/example.md', 'packages/contracts/unrelated.ts']) {
        assert.ok(
            !classifyChangedFiles([file], { event: 'pull_request', lanes: [], readCargoWorkspace: () => [] }).selected.includes(
                'desktop_native',
            ),
            file,
        );
    }
});

test('a warm build never advertises a previous commit', (t) => {
    const { dir, run } = fixture(t);
    const git = (...args) => execFileSync('git', args, { cwd: dir, stdio: ['ignore', 'pipe', 'pipe'], encoding: 'utf8' }).trim();
    const stamp = (env, cwd) => {
        const result = run(env, cwd);
        assert.equal(result.status, 0, result.stderr);
        return result.stdout.trim();
    };
    assert.equal(stamp({}), 'unknown', 'source archive');
    git('init', '-b', 'main');
    git('config', 'user.name', 'Build Test');
    git('config', 'user.email', 'build@example.invalid');
    git('add', 'desktop', 'packages', 'desktop-shell-inputs.ts');
    git('commit', '-m', 'Fixture');
    const target = { CARGO_TARGET_DIR: join(dir, 'git-target') };
    stamp(target);
    git('commit', '--allow-empty', '-m', 'Next commit');
    const warm = stamp(target);
    assert.equal(warm, stamp({ CARGO_TARGET_DIR: join(dir, 'clean-target') }), 'commit-only change must agree with a clean build');
    assert.equal(warm, 'unknown', 'local build without a packager stamp');

    git('pack-refs', '--all');
    assert.equal(stamp(target), 'unknown', 'packed refs');
    git('switch', '--detach');
    assert.equal(stamp(target), 'unknown', 'detached HEAD');
    git('worktree', 'add', '--detach', join(dir, 'linked'));
    assert.equal(stamp({ CARGO_TARGET_DIR: join(dir, 'linked-target') }, join(dir, 'linked/desktop')), 'unknown', 'linked worktree');
    assert.equal(stamp({ ...target, GITHUB_SHA: '123456789abcde' }), '123456789abc');
    assert.equal(stamp({ ...target, EVB_BUILD_GIT_SHA: ' fedcba9876543210 ', GITHUB_SHA: '123456789abcde' }), 'fedcba987654');
});
