import {spawnSync} from 'node:child_process';
import {createHash} from 'node:crypto';
import {
    lstatSync,
    mkdirSync,
    mkdtempSync,
    readdirSync,
    readFileSync,
    readlinkSync,
    realpathSync,
    rmSync,
    symlinkSync,
    writeFileSync,
} from 'node:fs';
import {tmpdir} from 'node:os';
import {dirname, join} from 'node:path';
import {fileURLToPath} from 'node:url';
import {afterEach, beforeEach, describe, expect, it} from 'vitest';

const script = fileURLToPath(new URL('../../../scripts/installRecordingSkill.mjs', import.meta.url));
const repository = dirname(dirname(script));
const name = 'evb-viewer-recording';
const canonical = join('.agents', 'skills', name);
const skill = join(canonical, 'SKILL.md');
const reference = join(canonical, 'references', 'repository.txt');
const gemini = join('.gemini', 'GEMINI.md');
const loaders = ['.codex/skills', '.claude/skills', '.pi/agent/skills', '.config/opencode/skills', '.gemini/skills'].map((dir) =>
    join(dir, name),
);

describe('installRecordingSkill', () => {
    let home: string;

    beforeEach(() => {
        home = mkdtempSync(join(tmpdir(), 'evb-recording-skill-'));
    });

    afterEach(() => {
        rmSync(home, {recursive: true, force: true});
    });

    function run(...args: string[]) {
        return spawnSync(process.execPath, [script, ...args], {
            encoding: 'utf8',
            env: {...process.env, EVB_SKILL_INSTALL_HOME: home},
        });
    }

    function write(relativePath: string, content: string) {
        const path = join(home, relativePath);
        mkdirSync(dirname(path), {recursive: true});
        writeFileSync(path, content);
    }

    function snapshot() {
        return readdirSync(home, {recursive: true, withFileTypes: true})
            .map((entry) => {
                const path = join(entry.parentPath, entry.name);
                const stats = lstatSync(path, {bigint: true});
                const content = stats.isSymbolicLink() ? readlinkSync(path) : stats.isFile() ? readFileSync(path, 'utf8') : undefined;
                return {path, mtime: stats.mtimeNs, content};
            })
            .sort((left, right) => left.path.localeCompare(right.path));
    }

    it('installs the skill and checks it without making changes', () => {
        const result = run();
        expect(result.stderr).toBe('');
        expect(result.status).toBe(0);
        const content = readFileSync(join(home, skill));
        expect(content.toString()).toContain('pnpm electron:run --help');
        const deployedRepo = readFileSync(join(home, reference), 'utf8').trimEnd();
        expect(JSON.parse(result.stdout)).toEqual({
            repo: repository,
            deployedRepo,
            paths: [canonical, ...loaders].map((path) => join(home, path)),
            sha256: createHash('sha256').update(content).digest('hex'),
        });
        expect(lstatSync(join(deployedRepo, 'scripts', 'electronRun.ts')).isFile()).toBe(true);
        for (const loader of loaders) {
            const path = join(home, loader);
            expect(lstatSync(path).isSymbolicLink()).toBe(true);
            expect(realpathSync(path)).toBe(realpathSync(join(home, canonical)));
        }
        expect(readFileSync(join(home, gemini), 'utf8')).toContain(`~/.agents/skills/${name}/SKILL.md`);

        const installed = snapshot();
        const checked = run('--check');
        expect(checked.stderr).toBe('');
        expect(checked.status).toBe(0);
        expect(JSON.parse(checked.stdout)).toMatchObject({ok: true, sha256: JSON.parse(result.stdout).sha256});
        expect(snapshot()).toEqual(installed);
    });

    it('leaves an existing installation and Gemini instructions intact on repeat install', () => {
        write(gemini, '# Personal instructions\n');
        const first = run();
        expect(first.status).toBe(0);
        expect(readFileSync(join(home, gemini), 'utf8')).toMatch(/^# Personal instructions\n/u);
        const installed = snapshot();

        const second = run();
        expect(second.status).toBe(0);
        expect(second.stdout).toBe(first.stdout);
        expect(snapshot()).toEqual(installed);
    });

    it('leaves the home untouched when the canonical skill is unmanaged', () => {
        write(skill, '# Personal recording skill\n');
        const original = snapshot();

        const result = run();
        expect(result.status).toBe(1);
        expect(result.stderr).toContain('unmanaged skill');
        expect(result.stderr).toContain(join(home, skill));
        expect(snapshot()).toEqual(original);
    });

    it.each(['directory', 'broken symlink'])('leaves the home untouched when a later loader is an unrelated %s', (kind) => {
        const destination = join(home, '.claude', 'skills', name);
        if (kind === 'directory') {
            mkdirSync(destination, {recursive: true});
        } else {
            mkdirSync(dirname(destination), {recursive: true});
            symlinkSync(join(home, 'missing-skill'), destination, 'dir');
        }
        const original = snapshot();

        const result = run();
        expect(result.status).toBe(1);
        expect(snapshot()).toEqual(original);
        expect(result.stderr).toContain('unrelated skill path');
        expect(result.stderr).toContain(destination);
    });

    it('fails check against an empty home without creating anything', () => {
        const result = run('--check');
        expect(result.status).toBe(1);
        expect(result.stderr).toContain(join(home, skill));
        expect(snapshot()).toEqual([]);
    });

    it('leaves the home untouched when the Gemini instructions path is a directory', () => {
        mkdirSync(join(home, gemini), {recursive: true});
        const original = snapshot();

        const result = run();
        expect(result.status).toBe(1);
        expect(result.stderr).toContain(join(home, gemini));
        expect(snapshot()).toEqual(original);
    });

    it.each([skill, reference, gemini])('fails check on drift at %s without repairing it', (relativePath) => {
        expect(run().status).toBe(0);
        const installed = readFileSync(join(home, relativePath), 'utf8');
        write(relativePath, relativePath === gemini ? installed.replace('SKILL.md', 'elsewhere.md') : `${installed}\nchanged`);
        const drifted = snapshot();

        const result = run('--check');
        expect(result.status).toBe(1);
        expect(result.stderr).toContain(join(home, relativePath));
        expect(snapshot()).toEqual(drifted);
    });

    it.each(['missing', 'misdirected'])('fails check on a %s loader without repairing it', (kind) => {
        expect(run().status).toBe(0);
        const destination = join(home, '.gemini', 'skills', name);
        rmSync(destination);
        if (kind === 'misdirected') {
            const other = join(home, 'other-skill');
            mkdirSync(other, {recursive: true});
            symlinkSync(other, destination, 'dir');
        }
        const drifted = snapshot();

        const result = run('--check');
        expect(result.status).toBe(1);
        expect(result.stderr).toContain(destination);
        expect(snapshot()).toEqual(drifted);
    });

    it('recovers when only the canonical skill directory is removed while keeping --check read-only', () => {
        expect(run().status).toBe(0);
        rmSync(join(home, '.agents', 'skills', name), {recursive: true, force: true});
        const broken = snapshot();

        const checkResult = run('--check');
        expect(checkResult.status).toBe(1);
        expect(checkResult.stderr).toContain(join(home, skill));
        expect(snapshot()).toEqual(broken);

        expect(run().status).toBe(0);
        expect(run('--check').status).toBe(0);
    });
});
