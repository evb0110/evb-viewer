import { execFile, spawn } from 'node:child_process';
import { appendFile, cp, mkdir, mkdtemp, readFile, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path, { join } from 'node:path';
import { pathToFileURL } from 'node:url';
import { promisify } from 'node:util';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { removeTemporaryDirectory } from '@tests/helpers/removeTemporaryDirectory';

const execFileAsync = promisify(execFile);

interface IViolation {
    matches: string[];
    subject: string;
}

interface IPrePushWork {
    commits: string[];
    nestedTagRefs: string[];
    rejectedRefs: string[];
}

interface IPublicationPolicyModule {
    collectPrePushWork: (input: string, remoteTargets: string[], cwd?: string) => IPrePushWork;
    collectPushedRangeCommits: (beforeOid: string, headOid: string, cwd?: string) => string[];
    findPushPolicyViolations: (commits: string[], cwd?: string, work?: Partial<IPrePushWork>) => IViolation[];
    findStagedArtifactViolations: (cwd?: string) => string[];
}

const policyScript = path.resolve('scripts/check-publication-policy.mjs');
const checker = (await import(pathToFileURL(policyScript).href)) as IPublicationPolicyModule;

const ZERO_OID = '0'.repeat(40);
const UNREACHABLE_OID = 'f'.repeat(40);

async function runGit(cwd: string, arguments_: string[], input?: string | Buffer): Promise<string> {
    if (input === undefined) {
        const { stdout } = await execFileAsync('git', arguments_, {
            cwd,
            encoding: 'utf8',
            maxBuffer: 16 * 1024 * 1024,
        });
        return stdout.trim();
    }
    return new Promise<string>((resolveOutput, reject) => {
        const child = spawn('git', arguments_, {
            cwd,
            stdio: ['pipe', 'pipe', 'pipe'],
        });
        const stdoutChunks: Buffer[] = [];
        const stderrChunks: Buffer[] = [];
        child.stdout.on('data', (chunk: Buffer) => stdoutChunks.push(chunk));
        child.stderr.on('data', (chunk: Buffer) => stderrChunks.push(chunk));
        child.on('error', reject);
        child.on('close', (code) => {
            if (code !== 0) {
                reject(new Error(`git ${arguments_.join(' ')} failed: ${Buffer.concat(stderrChunks).toString('utf8')}`));
                return;
            }
            resolveOutput(Buffer.concat(stdoutChunks).toString('utf8').trim());
        });
        child.stdin.end(input);
    });
}

let repositoryTemplate: string | undefined;
let bareRepositoryTemplate: string | undefined;

beforeAll(async () => {
    [repositoryTemplate, bareRepositoryTemplate] = await Promise.all([
        createRepository('evb-policy-template-'),
        createRepository('evb-policy-bare-template-', ['--bare']),
    ]);
});

afterAll(async () => {
    await Promise.all(
        [repositoryTemplate, bareRepositoryTemplate].map(async (repository) => {
            if (repository) {
                await removeRepository(repository);
            }
        }),
    );
});

async function createRepository(prefix: string, extraArguments: string[] = []): Promise<string> {
    const repository = await mkdtemp(join(getAbsoluteOsTemporaryDirectory(), prefix));
    const template = extraArguments.includes('--bare') ? bareRepositoryTemplate : repositoryTemplate;
    if (template) {
        await cp(template, repository, { recursive: true });
        return repository;
    }
    await runGit(repository, ['init', '--initial-branch=main', ...extraArguments, '.']);
    await appendFile(
        join(repository, extraArguments.includes('--bare') ? 'config' : '.git/config'),
        '\n[user]\n\tname = Test User\n\temail = test@example.test\n',
    );
    return repository;
}

function getAbsoluteOsTemporaryDirectory() {
    const configuredDirectory = tmpdir();
    if (path.isAbsolute(configuredDirectory)) {
        return configuredDirectory;
    }

    if (process.platform === 'win32') {
        const systemRoot = process.env.SystemRoot;
        return join(systemRoot && path.isAbsolute(systemRoot) ? systemRoot : 'C:\\Windows', 'Temp');
    }

    return '/tmp';
}

async function removeRepository(repository: string) {
    await removeTemporaryDirectory(repository);
}

async function writeFiles(repository: string, files: Record<string, string>) {
    for (const [filePath, contents] of Object.entries(files)) {
        const absolutePath = join(repository, filePath);
        await mkdir(path.dirname(absolutePath), { recursive: true });
        await writeFile(absolutePath, contents, 'utf8');
    }
}

async function commit(repository: string, message: string, files: Record<string, string> = {}) {
    await writeFiles(repository, files);
    await runGit(repository, ['add', '--all']);
    await runGit(repository, ['commit', '--allow-empty', '-m', message]);
    const headRef = (await readFile(join(repository, '.git/HEAD'), 'utf8')).trim().slice('ref: '.length);
    return (await readFile(join(repository, '.git', headRef), 'utf8')).trim();
}

function updateLine(remoteRef: string, localOid: string, remoteOid = ZERO_OID, localRef = remoteRef) {
    return `${localRef} ${localOid} ${remoteRef} ${remoteOid}\n`;
}

function violationSubjects(violations: IViolation[]) {
    return violations.map(({ subject }) => subject);
}

async function runPolicyCli(
    arguments_: string[],
    cwd: string,
    privateDenylistPath = join(cwd, '.git', 'no-private-denylist'),
): Promise<number | null> {
    try {
        await execFileAsync(process.execPath, [policyScript, ...arguments_], {
            cwd,
            env: { ...process.env, EVB_PRIVATE_DENYLIST: privateDenylistPath },
        });
        return 0;
    } catch (error) {
        const code = (error as { code?: unknown }).code;
        return typeof code === 'number' ? code : 1;
    }
}

describe('publication policy', () => {
    it.concurrent('checks every commit in a range, not only the tip', async () => {
        const repository = await createRepository('evb-attribution-repo-');
        try {
            const base = await commit(repository, 'Clean base');
            const middle = await commit(repository, 'Add harness notes', { 'docs/AGENTS.md': '# local rules\n' });
            const head = await commit(repository, 'Clean tip');

            const commits = checker.collectPushedRangeCommits(base, head, repository);

            expect(commits).toHaveLength(2);
            expect(checker.findPushPolicyViolations(commits, repository)).toEqual([
                {
                    matches: ['agent instruction file AGENTS.md at docs/AGENTS.md'],
                    subject: middle,
                },
            ]);
        } finally {
            await removeRepository(repository);
        }
    });

    // Every check above is reachable only through a hook. A hook that lost its
    // invocation, or kept it in the wrong mode, disables the gate silently: the
    // commit or push simply succeeds. Assert the exact wiring per hook.
    it.each([
        ['pre-commit', '--staged'],
        ['pre-push', '--pre-push'],
    ])('wires the %s hook to the publication check with %s', async (hook, mode) => {
        const script = await readFile(path.join(process.cwd(), '.husky', hook), 'utf8');
        const invocations = script
            .split(/\r?\n/u)
            .map((line) => line.trim())
            .filter((line) => line.includes('check-publication-policy.mjs'));

        expect(invocations).toHaveLength(1);
        expect(invocations[0]).toMatch(new RegExp(`^node scripts/check-publication-policy\\.mjs ${mode}(\\s|$)`, 'u'));
    });

    it('keeps pre-push focused on publication policy without redundant typecheck', async () => {
        const script = await readFile(path.join(process.cwd(), '.husky', 'pre-push'), 'utf8');
        expect(script).not.toContain('pnpm typecheck');
    });
});

describe('forbidden artifact detection in history', () => {
    it.concurrent('detects a non-ASCII path that the default quoted output would hide', async () => {
        const repository = await createRepository('evb-artifact-unicode-');
        try {
            const introducing = await commit(repository, 'Add localized harness notes', {
                'docs/тест/AGENTS.md': '# local rules\n',
                'docs/тест/overview.md': '# overview\n',
            });

            // Reproduces the evasion: git quotes the path unless asked for NUL
            // separated output, so basename matching sees `AGENTS.md"`.
            expect(await runGit(repository, ['show', '--name-only', '--format=', introducing])).toContain('\\321');

            expect(checker.findPushPolicyViolations([introducing], repository)).toEqual([
                {
                    matches: ['agent instruction file AGENTS.md at docs/тест/AGENTS.md'],
                    subject: introducing,
                },
            ]);
        } finally {
            await removeRepository(repository);
        }
    });

    it.concurrent('flags the root commit of an orphan history', async () => {
        const repository = await createRepository('evb-artifact-root-');
        try {
            const root = await commit(repository, 'Initial harness setup', { '.claude/settings.json': '{}\n' });

            expect(violationSubjects(checker.findPushPolicyViolations([root], repository))).toEqual([root]);
        } finally {
            await removeRepository(repository);
        }
    });

    it.concurrent('flags an artifact introduced by the merge commit itself', async () => {
        const repository = await createRepository('evb-artifact-merge-');
        try {
            await commit(repository, 'Clean base', { 'app/index.ts': 'export const app = true;\n' });
            await runGit(repository, ['checkout', '-q', '-b', 'side']);
            const side = await commit(repository, 'Clean side work', { 'app/side.ts': 'export const side = 1;\n' });
            await runGit(repository, ['checkout', '-q', 'main']);
            await runGit(repository, ['merge', '--no-ff', '--no-commit', side]);
            const merge = await commit(repository, 'Merge side work');
            await writeFiles(repository, { 'docs/AGENTS.md': '# local rules\n' });
            await runGit(repository, ['add', '--all']);
            await runGit(repository, ['commit', '--amend', '--no-edit']);
            const evilMerge = await runGit(repository, ['rev-parse', 'HEAD']);

            expect(merge).not.toBe(evilMerge);
            expect(checker.findPushPolicyViolations([side, evilMerge], repository)).toEqual([
                {
                    matches: ['agent instruction file AGENTS.md at docs/AGENTS.md'],
                    subject: evilMerge,
                },
            ]);
        } finally {
            await removeRepository(repository);
        }
    });

    it.concurrent('allows a purge commit that only deletes the artifacts', async () => {
        const repository = await createRepository('evb-artifact-purge-');
        try {
            await commit(repository, 'Legacy history with harness notes', {
                'docs/AGENTS.md': '# local rules\n',
                'app/index.ts': 'export const app = true;\n',
            });
            await runGit(repository, ['rm', '--quiet', 'docs/AGENTS.md']);
            const purge = await commit(repository, 'Remove local harness notes');

            expect(checker.findPushPolicyViolations([purge], repository)).toEqual([]);
        } finally {
            await removeRepository(repository);
        }
    });

    // `.devkit/` is ignored working material, so entering the index at all takes a
    // forced add. The gate has to reject it deterministically anyway, and must not
    // catch similarly named product paths.
    it.concurrent('rejects a forced add of local working material', async () => {
        const repository = await createRepository('evb-artifact-devkit-');
        try {
            await commit(repository, 'Clean base', { 'app/index.ts': 'export const app = true;\n' });
            await writeFiles(repository, {
                '.devkit/plans/ledger.md': '# ledger\n',
                'docs/devkit-notes.md': '# notes\n',
            });
            await runGit(repository, ['add', '--force', '--all']);

            expect(checker.findStagedArtifactViolations(repository)).toEqual([
                'local working directory .devkit/ at .devkit/plans/ledger.md',
            ]);
            expect(await runPolicyCli(['--staged'], repository)).toBe(1);
        } finally {
            await removeRepository(repository);
        }
    });

    // The first commit of a repository has no HEAD to diff against; `git diff
    // --cached` compares with the empty tree there, so the gate still applies.
    it.concurrent('rejects staged artifacts in a repository with no commits yet', async () => {
        const repository = await createRepository('evb-artifact-unborn-');
        try {
            await writeFiles(repository, {
                'docs/AGENTS.md': '# local rules\n',
                'app/index.ts': 'export const app = true;\n',
            });
            await runGit(repository, ['add', '--force', '--all']);

            expect(checker.findStagedArtifactViolations(repository)).toEqual(['agent instruction file AGENTS.md at docs/AGENTS.md']);
            expect(await runPolicyCli(['--staged'], repository)).toBe(1);
        } finally {
            await removeRepository(repository);
        }
    });
});

describe('pre-push publication scope', () => {
    async function createRemoteAndWorkspace() {
        const [remote, workspace] = await Promise.all([
            createRepository('evb-push-remote-', ['--bare']),
            createRepository('evb-push-work-'),
        ]);
        await runGit(workspace, ['remote', 'add', 'origin', remote]);
        return {
            remote,
            workspace,
        };
    }

    it.concurrent('scans history the remote no longer advertises, ignoring stale tracking refs', async () => {
        const { remote, workspace } = await createRemoteAndWorkspace();
        try {
            const root = await commit(workspace, 'Legacy harness setup', { '.codex/config.toml': 'x = 1\n' });
            const tip = await commit(workspace, 'Legacy work', { 'app/index.ts': 'export const app = true;\n' });
            await runGit(workspace, ['push', '--quiet', 'origin', 'main:refs/heads/legacy']);
            await runGit(workspace, ['fetch', '--quiet', 'origin']);
            // Purge the branch on the remote without letting the client prune
            // its tracking ref, exactly as a force history rewrite leaves it.
            await runGit(remote, ['update-ref', '-d', 'refs/heads/legacy']);

            // The stale tracking ref still names the purged history.
            expect(await runGit(workspace, ['rev-parse', 'refs/remotes/origin/legacy'])).toBe(tip);

            const work = checker.collectPrePushWork(updateLine('refs/heads/resurrected', tip), [remote], workspace);

            expect(work.commits).toEqual([root, tip]);
            expect(checker.findPushPolicyViolations(work.commits, workspace, work)).toEqual([
                {
                    matches: ['agent harness directory .codex/ at .codex/config.toml'],
                    subject: root,
                },
            ]);
        } finally {
            await removeRepository(remote);
            await removeRepository(workspace);
        }
    });

    it.concurrent('skips commits the remote already advertises', async () => {
        const { remote, workspace } = await createRemoteAndWorkspace();
        try {
            const base = await commit(workspace, 'Clean base', { 'app/index.ts': 'export const app = true;\n' });
            await runGit(workspace, ['push', '--quiet', 'origin', 'main']);
            const head = await commit(workspace, 'Clean follow-up', { 'app/next.ts': 'export const next = 1;\n' });

            const work = checker.collectPrePushWork(updateLine('refs/heads/main', head, base), [remote], workspace);

            expect(work.commits).toEqual([head]);
            expect(checker.findPushPolicyViolations(work.commits, workspace, work)).toEqual([]);
        } finally {
            await removeRepository(remote);
            await removeRepository(workspace);
        }
    });

    // `--not A --not B` toggles the sense of every later revision instead of
    // repeating the exclusion, so the second advertised head came back as a
    // positive tip and dragged its already-public history into the scan.
    it.concurrent('excludes every advertised head when the remote advertises disjoint histories', async () => {
        const { remote, workspace } = await createRemoteAndWorkspace();
        try {
            await commit(workspace, 'Clean base', { 'app/index.ts': 'export const app = true;\n' });
            await runGit(workspace, ['checkout', '-q', '--orphan', 'detached-history']);
            await runGit(workspace, ['rm', '-rq', '--cached', '.']);
            // Published on an unrelated root, so it shares no ancestry with the
            // branch being pushed and can only be excluded by name.
            const publicOrphan = await commit(workspace, 'Published orphan work', { 'app/orphan.ts': 'export const orphan = 1;\n' });
            await runGit(workspace, ['push', '--quiet', 'origin', 'main', 'detached-history']);
            await runGit(workspace, ['checkout', '-q', 'main']);
            const head = await commit(workspace, 'Clean follow-up', { 'app/next.ts': 'export const next = 1;\n' });

            const advertised = checker.collectPrePushWork(updateLine('refs/heads/feature', head), [remote], workspace);

            expect(advertised.commits).toEqual([head]);
            expect(advertised.commits).not.toContain(publicOrphan);
        } finally {
            await removeRepository(remote);
            await removeRepository(workspace);
        }
    });

    it.concurrent('fails closed when the remote advertisement cannot be read', async () => {
        const workspace = await createRepository('evb-push-noremote-');
        try {
            const head = await commit(workspace, 'Clean base');

            expect(() =>
                checker.collectPrePushWork(updateLine('refs/heads/main', head), [join(workspace, 'missing-remote.git')], workspace),
            ).toThrow(/remote ref advertisement/u);
        } finally {
            await removeRepository(workspace);
        }
    });

    it.concurrent('rejects destinations outside refs/heads and refs/tags', async () => {
        const { remote, workspace } = await createRemoteAndWorkspace();
        try {
            const head = await commit(workspace, 'Clean base');

            const work = checker.collectPrePushWork(updateLine('refs/notes/commits', head), [remote], workspace);

            expect(work.commits).toEqual([]);
            expect(checker.findPushPolicyViolations(work.commits, workspace, work)).toEqual([
                {
                    matches: ['destination outside refs/heads/* and refs/tags/*'],
                    subject: 'refs/notes/commits',
                },
            ]);
        } finally {
            await removeRepository(remote);
            await removeRepository(workspace);
        }
    });

    // A tag of a tag is legal in Git but this project never publishes one, and
    // the inner objects would go unscanned. Reject it rather than walking a
    // chain that only an evasion would produce.
    it.concurrent('rejects a tag that points at another tag instead of scanning past it', async () => {
        const { remote, workspace } = await createRemoteAndWorkspace();
        try {
            await commit(workspace, 'Clean base');
            await runGit(workspace, ['push', '--quiet', 'origin', 'main']);
            await runGit(workspace, ['tag', '--annotate', 'inner', '-m', 'Inner tag']);
            await runGit(workspace, ['tag', '--annotate', 'outer', 'inner', '-m', 'Outer tag']);
            const outerOid = await runGit(workspace, ['rev-parse', 'refs/tags/outer']);

            const work = checker.collectPrePushWork(updateLine('refs/tags/outer', outerOid), [remote], workspace);

            expect(work.nestedTagRefs).toEqual(['refs/tags/outer']);
            expect(checker.findPushPolicyViolations(work.commits, workspace, work)).toEqual([
                {
                    matches: ['tag object points at another tag; this project publishes tags of commits only'],
                    subject: 'refs/tags/outer',
                },
            ]);
        } finally {
            await removeRepository(remote);
            await removeRepository(workspace);
        }
    });

    it.concurrent('scans an updated annotated tag and the commits it newly publishes', async () => {
        const { remote, workspace } = await createRemoteAndWorkspace();
        try {
            await commit(workspace, 'Clean base');
            await runGit(workspace, ['tag', '--annotate', 'v1.0.0', '-m', 'Release 1.0.0']);
            await runGit(workspace, ['push', '--quiet', 'origin', 'main', 'refs/tags/v1.0.0']);
            const publishedTagOid = await runGit(workspace, ['rev-parse', 'refs/tags/v1.0.0']);
            const retagged = await commit(workspace, 'Add harness notes', { 'docs/AGENTS.md': '# local rules\n' });
            await runGit(workspace, ['tag', '--annotate', '--force', 'v1.0.0', '-m', 'Release 1.0.0 rebuilt']);
            const movedTagOid = await runGit(workspace, ['rev-parse', 'refs/tags/v1.0.0']);

            const work = checker.collectPrePushWork(updateLine('refs/tags/v1.0.0', movedTagOid, publishedTagOid), [remote], workspace);

            expect(work.commits).toEqual([retagged]);
            expect(checker.findPushPolicyViolations(work.commits, workspace, work)).toEqual([
                {
                    matches: ['agent instruction file AGENTS.md at docs/AGENTS.md'],
                    subject: retagged,
                },
            ]);
        } finally {
            await removeRepository(remote);
            await removeRepository(workspace);
        }
    });
});

describe('pushed range resolution for CI', () => {
    it.concurrent.each([
        ['an unreachable before SHA left by a force history rewrite', UNREACHABLE_OID],
        ['an empty before SHA', ''],
    ])('falls back to the complete head history for %s', async (_label, beforeOid) => {
        const repository = await createRepository('evb-pushed-range-rewrite-');
        try {
            const root = await commit(repository, 'Rewritten root', { 'docs/AGENTS.md': '# local rules\n' });
            const head = await commit(repository, 'Rewritten tip', { 'app/index.ts': 'export const app = true;\n' });

            expect(checker.collectPushedRangeCommits(beforeOid, head, repository)).toEqual([root, head]);
            expect(await runPolicyCli(['--pushed-range', beforeOid, head], repository)).toBe(1);
        } finally {
            await removeRepository(repository);
        }
    });

    it.concurrent('scans only commits beyond origin/main when the before SHA is zero', async () => {
        const repository = await createRepository('evb-pushed-range-new-branch-');
        try {
            const main = await commit(repository, 'Published main fix', { 'app/index.ts': 'export const app = true;\n' });
            await runGit(repository, ['update-ref', 'refs/remotes/origin/main', main]);

            expect(checker.collectPushedRangeCommits(ZERO_OID, main, repository)).toEqual([]);
            expect(await runPolicyCli(['--pushed-range', ZERO_OID, main], repository)).toBe(0);

            const head = await commit(repository, 'Add unpublished change', { 'docs/agents-overview.md': '# Agents\n' });
            expect(checker.collectPushedRangeCommits(ZERO_OID, head, repository)).toEqual([head]);
        } finally {
            await removeRepository(repository);
        }
    });
});

describe('fuzz corpus gitattributes protection', () => {
    it.concurrent('disables text line-ending conversion for every tracked fuzz corpus seed', async () => {
        const { stdout: listedStdout } = await execFileAsync('git', ['ls-files', '-z', 'native/*/fuzz/corpus/**'], { encoding: 'utf8' });
        const corpusFiles = listedStdout.split('\0').filter(Boolean);
        expect(corpusFiles.length).toBeGreaterThan(0);

        const checkedStdout = await runGit(process.cwd(), ['check-attr', '--stdin', '-z', 'text'], `${corpusFiles.join('\0')}\0`);

        const fields = checkedStdout.split('\0');
        const nonBinarySeeds: string[] = [];
        for (let index = 0; index + 2 < fields.length; index += 3) {
            const filePath = fields[index];
            const attribute = fields[index + 1];
            const value = fields[index + 2];
            if (attribute === 'text' && value !== 'unset') {
                nonBinarySeeds.push(`${filePath}: text=${value}`);
            }
        }
        expect(nonBinarySeeds).toEqual([]);
    });
});

describe('private denylist', () => {
    it.concurrent('blocks staged paths and added lines that name a private term, and allows removing it', async () => {
        const repository = await createRepository('evb-private-denylist-');
        const denylistPath = join(repository, '.git', 'private-denylist.txt');
        try {
            await writeFile(denylistPath, '# private names\nSecret Lexicon\nhidden-author\n', 'utf8');
            await commit(repository, 'Clean base', { 'app/index.ts': 'export const app = true;\n' });

            await writeFiles(repository, { 'tests/fixtures/hidden-author-p12.png': 'png\n' });
            await runGit(repository, ['add', '--all']);
            expect(await runPolicyCli(['--staged'], repository, denylistPath)).toBe(1);
            await runGit(repository, ['reset', '--quiet']);
            await runGit(repository, ['clean', '-fdq']);

            await writeFiles(repository, { 'app/index.ts': 'export const title = "the secret lexicon";\n' });
            await runGit(repository, ['add', '--all']);
            expect(await runPolicyCli(['--staged'], repository, denylistPath)).toBe(1);
            expect(await runPolicyCli(['--staged'], repository)).toBe(0);

            await runGit(repository, ['commit', '--quiet', '--no-verify', '-m', 'Legacy name']);
            await writeFiles(repository, { 'app/index.ts': 'export const title = "a neutral title";\n' });
            await runGit(repository, ['add', '--all']);
            expect(await runPolicyCli(['--staged'], repository, denylistPath)).toBe(0);

            await writeFiles(repository, { 'tests/fixtures/hidden-author-p12.png': 'png\n' });
            await runGit(repository, ['add', '--all']);
            await runGit(repository, ['commit', '--quiet', '--no-verify', '-m', 'Legacy fixture']);
            await runGit(repository, ['mv', 'tests/fixtures/hidden-author-p12.png', 'tests/fixtures/dense-page.png']);
            expect(await runPolicyCli(['--staged'], repository, denylistPath)).toBe(0);
        } finally {
            await removeRepository(repository);
        }
    });
});
