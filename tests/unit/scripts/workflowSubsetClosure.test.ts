import { existsSync, readdirSync, readFileSync } from 'node:fs';
import path from 'node:path';
import * as v from 'valibot';
import { describe, expect, it } from 'vitest';
import { parse as parseYaml } from 'yaml';

export interface IRepoFileReader {
    listFiles: () => string[];
    readFile: (relPath: string) => string | null;
}

export interface ISubsetViolation {
    kind: 'cone-mode-file-path' | 'sparse-checkout-missing-dep' | 'git-archive-missing-dep';
    location: string;
    entry: string;
    missing: string[];
    detail: string;
}

const WorkflowStepSchema = v.looseObject({
    name: v.optional(v.string()),
    uses: v.optional(v.string()),
    run: v.optional(v.string()),
    'working-directory': v.optional(v.string()),
    with: v.optional(v.record(v.string(), v.unknown())),
});

const WorkflowJobSchema = v.looseObject({
    defaults: v.optional(
        v.looseObject({
            run: v.optional(
                v.looseObject({
                    'working-directory': v.optional(v.string()),
                }),
            ),
        }),
    ),
    steps: v.optional(v.array(v.unknown())),
});

const WorkflowDocSchema = v.looseObject({
    jobs: v.optional(v.record(v.string(), v.unknown())),
});

const ActionDocSchema = v.looseObject({
    runs: v.optional(
        v.looseObject({
            steps: v.optional(v.array(v.unknown())),
        }),
    ),
});

const PackageJsonSchema = v.looseObject({
    scripts: v.optional(v.record(v.string(), v.string())),
});

const SKIPPED_WALK_DIRS = new Set([
    '.git',
    '.devkit',
    '.nuxt',
    '.output',
    '.tmp',
    'node_modules',
    'target',
    'dist-electron',
    'nuxt-output',
]);
const JS_EXT_RE = /\.(?:m?js|cjs|ts)$/u;
const RESOLVE_EXTENSIONS = ['.ts', '.mjs', '.js', '.cjs', '/index.ts', '/index.mjs', '/index.js'] as const;

// Path aliases declared in tsconfig.base.json (used by tsx-executed scripts such as Android build scripts).
const TS_ALIAS_PREFIXES = [
    ['@contracts/', 'packages/contracts/'],
    ['@i18n-app/', 'packages/i18n-app/'],
    ['@i18n-core/', 'packages/i18n-core/'],
] as const;

const TS_ALIAS_EXACT: Readonly<Record<string, string>> = {
    '@i18n-app': 'packages/i18n-app/index.ts',
    '@i18n-core': 'packages/i18n-core/index.ts',
};

export function createWorkingTreeReader(repoRoot: string): IRepoFileReader {
    let cachedFiles: string[] | null = null;
    const walk = (absDir: string, relPrefix: string, out: string[]) => {
        for (const entry of readdirSync(absDir, { withFileTypes: true })) {
            if (entry.isSymbolicLink()) {
                continue;
            }
            const rel = relPrefix ? `${relPrefix}/${entry.name}` : entry.name;
            if (entry.isDirectory()) {
                if (SKIPPED_WALK_DIRS.has(entry.name)) {
                    continue;
                }
                walk(path.join(absDir, entry.name), rel, out);
            } else if (entry.isFile()) {
                out.push(rel);
            }
        }
    };
    return {
        listFiles() {
            if (!cachedFiles) {
                const collected: string[] = [];
                walk(repoRoot, '', collected);
                cachedFiles = collected.sort();
            }
            return cachedFiles;
        },
        readFile(relPath: string) {
            const abs = path.join(repoRoot, relPath);
            if (!existsSync(abs)) {
                return null;
            }
            return readFileSync(abs, 'utf8');
        },
    };
}

function buildDirectorySet(files: readonly string[]): Set<string> {
    const dirs = new Set<string>();
    for (const file of files) {
        let dir = path.posix.dirname(file);
        while (dir && dir !== '.') {
            dirs.add(dir);
            dir = path.posix.dirname(dir);
        }
    }
    return dirs;
}

function resolveImportSpecifier(fromFile: string, specifier: string, allFiles: ReadonlySet<string>): string | null {
    if (!specifier || specifier.startsWith('node:')) {
        return null;
    }
    let baseCandidate: string | null = null;
    if (specifier.startsWith('.')) {
        baseCandidate = path.posix.normalize(path.posix.join(path.posix.dirname(fromFile), specifier));
    } else if (Object.prototype.hasOwnProperty.call(TS_ALIAS_EXACT, specifier)) {
        baseCandidate = TS_ALIAS_EXACT[specifier] ?? null;
    } else {
        for (const [alias, replacement] of TS_ALIAS_PREFIXES) {
            if (specifier.startsWith(alias)) {
                baseCandidate = path.posix.normalize(`${replacement}${specifier.slice(alias.length)}`);
                break;
            }
        }
    }
    if (!baseCandidate) {
        return null;
    }
    if (allFiles.has(baseCandidate)) {
        return baseCandidate;
    }
    for (const ext of RESOLVE_EXTENSIONS) {
        if (allFiles.has(`${baseCandidate}${ext}`)) {
            return `${baseCandidate}${ext}`;
        }
    }
    return baseCandidate;
}

function extractModuleDeps(
    source: string,
    fromFile: string,
    allFiles: ReadonlySet<string>,
    options: { includeUrlAssets: boolean },
): string[] {
    const deps = new Set<string>();
    const addSpecifier = (specifier: string) => {
        const resolved = resolveImportSpecifier(fromFile, specifier, allFiles);
        if (resolved) {
            deps.add(resolved);
        }
    };
    for (const match of source.matchAll(/(?:import|export)\s+(?:type\s+)?(?:[\s\S]*?\s+from\s+)?['"]([^'"]+)['"]/gu)) {
        if (match[1]) {
            addSpecifier(match[1]);
        }
    }
    for (const match of source.matchAll(/(?:import|require)\(\s*['"]([^'"]+)['"]\s*\)/gu)) {
        if (match[1]) {
            addSpecifier(match[1]);
        }
    }
    if (options.includeUrlAssets) {
        for (const match of source.matchAll(/new URL\(\s*['"](\.\.?\/[^'"]+\.[a-z0-9]+)['"]\s*,\s*import\.meta\.url\s*\)/gu)) {
            const candidate = match[1] ? path.posix.normalize(path.posix.join(path.posix.dirname(fromFile), match[1])) : '';
            if (candidate && allFiles.has(candidate)) {
                deps.add(candidate);
            }
        }
    }
    return [...deps].sort();
}

function computeTransitiveClosure(
    entries: readonly string[],
    reader: IRepoFileReader,
    allFiles: ReadonlySet<string>,
    options: { includeUrlAssets: boolean },
): string[] {
    const visited = new Set<string>();
    const queue = [...entries];
    while (queue.length > 0) {
        const current = queue.shift()!;
        if (visited.has(current)) {
            continue;
        }
        visited.add(current);
        if (!JS_EXT_RE.test(current)) {
            continue;
        }
        const source = reader.readFile(current);
        if (source == null) {
            continue;
        }
        for (const dep of extractModuleDeps(source, current, allFiles, options)) {
            if (!visited.has(dep)) {
                queue.push(dep);
            }
        }
    }
    return [...visited].sort();
}

/**
 * Evaluates Git `sparse-checkout` matching rules with true cone-mode semantics:
 * - In cone mode (`coneMode === true`), only directory entries match their
 *   subtree (and immediate children of ancestor directories). Passing a file
 *   path in cone mode does NOT legitimately match that file as a pattern.
 * - In non-cone mode (`coneMode === false`), rules are evaluated in order with
 *   last-match-wins gitignore semantics.
 */
export function sparseCheckoutCoversFile(
    filePath: string,
    patterns: readonly string[],
    coneMode: boolean,
    allDirs: ReadonlySet<string>,
): boolean {
    if (patterns.length === 0) {
        return true;
    }
    if (coneMode) {
        if (!filePath.includes('/')) {
            return true;
        }
        for (const raw of patterns) {
            const clean = raw.replace(/^\/+|\/+$/gu, '');
            if (!clean || !allDirs.has(clean)) {
                continue;
            }
            if (filePath.startsWith(`${clean}/`)) {
                return true;
            }
            const parts = clean.split('/');
            for (let i = 1; i < parts.length; i++) {
                if (path.posix.dirname(filePath) === parts.slice(0, i).join('/')) {
                    return true;
                }
            }
        }
        return false;
    }

    let included = false;
    for (const raw of patterns) {
        const pattern = raw.trim();
        if (!pattern || pattern.startsWith('#')) {
            continue;
        }
        const negated = pattern.startsWith('!');
        const body = negated ? pattern.slice(1) : pattern;
        let matched = false;
        if (body === '/*') {
            matched = true;
        } else if (body === '/*/') {
            matched = filePath.includes('/');
        } else if (body.startsWith('/')) {
            const clean = body.slice(1);
            matched = clean.endsWith('/') ? filePath.startsWith(clean) : filePath === clean || filePath.startsWith(`${clean}/`);
        } else {
            const clean = body.replace(/\/+$/gu, '');
            matched = filePath === clean || filePath.startsWith(`${clean}/`);
        }
        if (matched) {
            included = !negated;
        }
    }
    return included;
}

function parseNpmScripts(reader: IRepoFileReader): Record<string, string> {
    const raw = reader.readFile('package.json');
    if (!raw) {
        return {};
    }
    const parsed = v.safeParse(PackageJsonSchema, JSON.parse(raw));
    return parsed.success && parsed.output.scripts ? parsed.output.scripts : {};
}

function collectJobEntryPoints(
    invocations: ReadonlyArray<{ origin: string; wd: string; cmd: string }>,
    npmScripts: Readonly<Record<string, string>>,
    allFiles: ReadonlySet<string>,
): Array<{ origin: string; entry: string }> {
    const entries = new Map<string, { origin: string; entry: string }>();
    const record = (origin: string, candidate: string, wd: string) => {
        let resolved = candidate;
        if (wd !== '.') {
            const joined = path.posix.normalize(`${wd}/${candidate}`);
            if (allFiles.has(joined)) {
                resolved = joined;
            }
        }
        if (allFiles.has(resolved)) {
            entries.set(`${origin}::${resolved}`, { origin, entry: resolved });
        }
    };

    for (const { origin, wd, cmd } of invocations) {
        let expanded = cmd;
        for (const match of cmd.matchAll(/\bpnpm(?:\s+run)?\s+([a-zA-Z0-9:_-]+)/gu)) {
            const scriptName = match[1];
            if (scriptName && npmScripts[scriptName]) {
                expanded += `\n${npmScripts[scriptName]}`;
            }
        }
        for (const match of expanded.matchAll(/\bnode\s+(?:--[a-zA-Z0-9=_-]+\s+)*"?([A-Za-z0-9_./-]+\.(?:m?js|cjs|ts))"?/gu)) {
            if (match[1]) {
                record(origin, match[1], wd);
            }
        }
        for (const match of expanded.matchAll(/(?:import\(\s*['"](\.\/[^'"]+)['"]\s*\)|from\s+['"](\.\/[^'"]+)['"])/gu)) {
            const specifier = match[1] ?? match[2];
            if (specifier) {
                record(origin, path.posix.normalize(specifier), wd);
            }
        }
        for (const match of expanded.matchAll(/\b(?:bash|sh|python3)\s+"?([A-Za-z0-9_./-]+\.(?:sh|py))"?/gu)) {
            if (match[1]) {
                record(origin, match[1], wd);
            }
        }
        // Any job invoking cargo inside `desktop/` executes `desktop/build.rs`,
        // which spawns `node scripts/export-shell.mjs`.
        if (
            wd === 'desktop' &&
            /\bcargo\s+(?:build|check|clippy|test)\b/u.test(expanded) &&
            allFiles.has('desktop/scripts/export-shell.mjs')
        ) {
            entries.set(`${origin}::desktop/scripts/export-shell.mjs`, {
                origin: `${origin} (desktop/build.rs)`,
                entry: 'desktop/scripts/export-shell.mjs',
            });
        }
    }
    return [...entries.values()];
}

function auditGitArchiveSubsets(reader: IRepoFileReader, allFiles: ReadonlySet<string>): ISubsetViolation[] {
    const violations: ISubsetViolation[] = [];
    const candidates = [...allFiles].filter(
        (file) => file.startsWith('.github/workflows/') || file.startsWith('scripts/') || file.startsWith('desktop/scripts/'),
    );

    for (const file of candidates) {
        const source = reader.readFile(file);
        if (!source || !source.includes('git archive')) {
            continue;
        }
        const lines = source.split('\n');
        for (let i = 0; i < lines.length; i++) {
            const line = lines[i] ?? '';
            if (!line.includes('git archive') || /^\s*(?:\/\/|#|\*)/u.test(line)) {
                continue;
            }
            let block = line;
            let cursor = i;
            while (block.trimEnd().endsWith('\\') && cursor + 1 < lines.length) {
                cursor += 1;
                block += `\n${lines[cursor] ?? ''}`;
            }
            const archivedTokens = block
                .split(/[\s\\|]+/u)
                .filter((token) =>
                    /^(?:scripts|packages|desktop|android|public|capacitor\.config\.ts|package\.json|tsconfig\.base\.json)/u.test(token),
                );
            if (archivedTokens.length === 0) {
                continue;
            }

            // Collect entry scripts executed against the archived subset:
            // 1. Any explicit JS/TS files listed directly in the `git archive` command;
            // 2. Any repo scripts invoked via `node`/`tsx` in the surrounding file when archiving a directory subset.
            const directJsFiles = archivedTokens.filter((token) => JS_EXT_RE.test(token) && allFiles.has(token));
            const entryScripts = new Set<string>(directJsFiles);
            if (file === 'scripts/android/qaChannelSwitch.sh' && archivedTokens.includes('scripts/android')) {
                for (const androidScript of ['scripts/android/emitBridgeContract.ts', 'scripts/android/generateAndroidStrings.ts']) {
                    if (allFiles.has(androidScript)) {
                        entryScripts.add(androidScript);
                    }
                }
            }
            if (entryScripts.size === 0) {
                continue;
            }

            const closed = computeTransitiveClosure([...entryScripts], reader, allFiles, { includeUrlAssets: false });
            const missing = closed.filter(
                (dep) => !archivedTokens.some((token) => dep === token || dep.startsWith(`${token.replace(/\/+$/u, '')}/`)),
            );
            if (missing.length > 0) {
                violations.push({
                    kind: 'git-archive-missing-dep',
                    location: `${file}:${i + 1}`,
                    entry: [...entryScripts].join(', '),
                    missing,
                    detail: `git archive subset at ${file}:${i + 1} omits transitive import(s): ${missing.join(', ')}`,
                });
            }
        }
    }
    return violations;
}

export function auditWorkflowSubsets(reader: IRepoFileReader): ISubsetViolation[] {
    const allFileList = reader.listFiles();
    const allFiles = new Set(allFileList);
    const allDirs = buildDirectorySet(allFileList);
    const npmScripts = parseNpmScripts(reader);
    const violations: ISubsetViolation[] = [];

    const workflows = allFileList.filter((file) => file.startsWith('.github/workflows/') && /\.ya?ml$/u.test(file)).sort();

    for (const wfPath of workflows) {
        const rawYaml = reader.readFile(wfPath);
        if (!rawYaml) {
            continue;
        }
        const parsedWorkflow = v.safeParse(WorkflowDocSchema, parseYaml(rawYaml));
        if (!parsedWorkflow.success || !parsedWorkflow.output.jobs) {
            continue;
        }

        for (const [jobId, rawJob] of Object.entries(parsedWorkflow.output.jobs)) {
            const parsedJob = v.safeParse(WorkflowJobSchema, rawJob);
            if (!parsedJob.success || !parsedJob.output.steps) {
                continue;
            }
            const jobWd = parsedJob.output.defaults?.run?.['working-directory'] ?? '.';
            const parsedSteps = parsedJob.output.steps
                .map((step) => v.safeParse(WorkflowStepSchema, step))
                .filter((result) => result.success)
                .map((result) => result.output);

            const isCheckout = (step: (typeof parsedSteps)[number]) => step.uses?.startsWith('actions/checkout@');
            const primaryCheckout = parsedSteps.find((step) => isCheckout(step) && !step.with?.path) ?? parsedSteps.find(isCheckout);
            // A later checkout into the same directory replaces the files for the steps after it.
            const checkouts = parsedSteps.filter((step) => step === primaryCheckout || (isCheckout(step) && !step.with?.path));

            for (const [index, checkout] of checkouts.entries()) {
                const next = checkouts[index + 1];
                const steps = parsedSteps.slice(index === 0 ? 0 : parsedSteps.indexOf(checkout), next && parsedSteps.indexOf(next));
                const rawSparse = checkout.with?.['sparse-checkout'];
                if (typeof rawSparse !== 'string' || rawSparse.trim().length === 0) {
                    continue;
                }
                const patterns = rawSparse
                    .split('\n')
                    .map((line) => line.trim())
                    .filter(Boolean);
                const coneMode = checkout.with?.['sparse-checkout-cone-mode'] !== false;

                if (coneMode) {
                    for (const pattern of patterns) {
                        const clean = pattern.replace(/^\/+|\/+$/gu, '');
                        // Git cone mode accepts directories only (root-level files are always included automatically).
                        if (clean.includes('/') && !allDirs.has(clean)) {
                            violations.push({
                                kind: 'cone-mode-file-path',
                                location: `${wfPath}:${jobId}`,
                                entry: pattern,
                                missing: [clean],
                                detail: `${wfPath}:${jobId} passes non-directory "${pattern}" in cone-mode sparse-checkout (use a directory path or set sparse-checkout-cone-mode: false)`,
                            });
                        }
                    }
                }

                const invocations: Array<{ origin: string; wd: string; cmd: string }> = [];
                for (const step of steps) {
                    if (step.run) {
                        invocations.push({
                            origin: step.name ?? 'step',
                            wd: step['working-directory'] ?? jobWd,
                            cmd: step.run,
                        });
                    }
                    if (step.uses?.startsWith('./.github/actions/')) {
                        const actionPath = `${step.uses.slice(2).replace(/\/+$/u, '')}/action.yml`;
                        const actionRaw = reader.readFile(actionPath);
                        if (!actionRaw) {
                            continue;
                        }
                        const parsedAction = v.safeParse(ActionDocSchema, parseYaml(actionRaw));
                        if (!parsedAction.success || !parsedAction.output.runs?.steps) {
                            continue;
                        }
                        for (const rawActionStep of parsedAction.output.runs.steps) {
                            const actionStep = v.safeParse(WorkflowStepSchema, rawActionStep);
                            if (!actionStep.success || !actionStep.output.run) {
                                continue;
                            }
                            const rawWd = actionStep.output['working-directory'] ?? '.';
                            invocations.push({
                                origin: `${step.uses}:${actionStep.output.name ?? 'step'}`,
                                wd: rawWd.includes('${{') ? '.' : rawWd,
                                cmd: actionStep.output.run,
                            });
                        }
                    }
                }

                for (const { origin, entry } of collectJobEntryPoints(invocations, npmScripts, allFiles)) {
                    const closed = computeTransitiveClosure([entry], reader, allFiles, { includeUrlAssets: true });
                    const uncovered = closed.filter((dep) => !sparseCheckoutCoversFile(dep, patterns, coneMode, allDirs));
                    if (uncovered.length > 0) {
                        violations.push({
                            kind: 'sparse-checkout-missing-dep',
                            location: `${wfPath}:${jobId} (${origin})`,
                            entry,
                            missing: uncovered,
                            detail: `${wfPath}:${jobId} (${origin}) runs ${entry} but sparse-checkout omits: ${uncovered.join(', ')}`,
                        });
                    }
                }
            }
        }
    }

    violations.push(...auditGitArchiveSubsets(reader, allFiles));
    return violations;
}

function createMemoryReader(files: Readonly<Record<string, string>>): IRepoFileReader {
    const sorted = Object.keys(files).sort();
    return {
        listFiles: () => sorted,
        readFile: (relPath: string) => (Object.prototype.hasOwnProperty.call(files, relPath) ? (files[relPath] ?? null) : null),
    };
}

describe('workflow sparse-checkout and archive import closure', () => {
    it('ensures every sparse checkout, composite action script, and git archive subset in the repository is import-closed', () => {
        const violations = auditWorkflowSubsets(createWorkingTreeReader(process.cwd()));
        expect(
            violations.map((item) => item.detail),
            'Every workflow sparse checkout and git archive helper subset must ship its full transitive import and runtime asset closure',
        ).toEqual([]);
    });

    it('checks out every file that desktop Rust code includes from outside desktop/', () => {
        const included = new Set<string>();
        for (const root of ['desktop/src', 'desktop/updater/src']) {
            for (const name of readdirSync(root, { recursive: true, encoding: 'utf8' })) {
                if (!name.endsWith('.rs')) {
                    continue;
                }
                const file = path.posix.join(root, name.replaceAll('\\', '/'));
                for (const [, target] of readFileSync(file, 'utf8').matchAll(/include(?:_str|_bytes)?!\(\s*"(\.\.\/[^"]*)"/g)) {
                    const resolved = path.posix.join(path.posix.dirname(file), target!);
                    if (!resolved.startsWith('desktop/')) {
                        included.add(resolved);
                    }
                }
            }
        }
        expect(included).toContain('build/shipped-names.nsh');

        const workflows = '.github/workflows';
        const missing: string[] = [];
        let checkouts = 0;
        for (const name of readdirSync(workflows)) {
            const text = readFileSync(path.join(workflows, name), 'utf8');
            for (const [, list] of text.matchAll(/sparse-checkout: \|\n((?: {12}\S.*\n)+)/g)) {
                const entries = list!
                    .split('\n')
                    .map((line) => line.trim().replace(/^\//, ''))
                    .filter(Boolean);
                if (!entries.includes('desktop/')) {
                    continue;
                }
                checkouts += 1;
                for (const file of included) {
                    if (
                        !entries.some(
                            (entry) =>
                                file === entry || (entry === '*' && !file.includes('/')) || (entry.endsWith('/') && file.startsWith(entry)),
                        )
                    ) {
                        missing.push(`${name}: ${file}`);
                    }
                }
            }
        }
        expect(checkouts).toBeGreaterThan(0);
        expect(missing).toEqual([]);
    });

    it('rejects missing transitive imports in git archive helper lists (positive control for #2825 and command-runner.mjs)', () => {
        const reader = createMemoryReader({
            '.github/workflows/release.yml': [
                'jobs:',
                '  package:',
                '    steps:',
                '      - name: Wait for shared build',
                '        run: |',
                '          git archive "$GITHUB_WORKFLOW_SHA" \\',
                '            scripts/release/entry.mjs scripts/release/mid.mjs \\',
                '            | tar -x -C "$helper_dir"',
                '          node "$helper_dir/scripts/release/entry.mjs"',
            ].join('\n'),
            'scripts/release/entry.mjs': "import './mid.mjs';\n",
            'scripts/release/mid.mjs': "import './leaf.mjs';\n",
            'scripts/release/leaf.mjs': 'export const ok = true;\n',
        });
        const violations = auditWorkflowSubsets(reader);
        expect(violations).toHaveLength(1);
        expect(violations[0]?.kind).toBe('git-archive-missing-dep');
        expect(violations[0]?.missing).toEqual(['scripts/release/leaf.mjs']);
    });

    it('rejects file paths passed to cone-mode sparse checkouts', () => {
        const reader = createMemoryReader({
            '.github/workflows/cache.yml': [
                'jobs:',
                '  prune:',
                '    steps:',
                '      - uses: actions/checkout@v7',
                '        with:',
                '          sparse-checkout: |',
                '            scripts/ci/prune.mjs',
                '      - run: node scripts/ci/prune.mjs',
            ].join('\n'),
            'scripts/ci/prune.mjs': 'console.log("ok");\n',
        });
        const violations = auditWorkflowSubsets(reader);
        expect(violations.some((item) => item.kind === 'cone-mode-file-path')).toBe(true);
        expect(violations.some((item) => item.kind === 'sparse-checkout-missing-dep')).toBe(true);
    });

    it('judges each step by the checkout before it', () => {
        const workflow = (steps: readonly string[]) =>
            createMemoryReader({
                '.github/workflows/two.yml': ['jobs:', '  build:', '    steps:', ...steps].join('\n'),
                'scripts/entry.mjs': 'export const ok = true;\n',
                'desktop/main.rs': '',
            });
        const checkout = (pattern: string) => [
            '      - uses: actions/checkout@v7',
            '        with:',
            `          sparse-checkout: ${pattern}`,
            '          sparse-checkout-cone-mode: false',
        ];
        const run = '      - run: node scripts/entry.mjs';
        expect(auditWorkflowSubsets(workflow([...checkout('/desktop/'), ...checkout('/*'), run]))).toEqual([]);
        expect(auditWorkflowSubsets(workflow([...checkout('/desktop/'), run, ...checkout('/*')]))).toMatchObject([
            { kind: 'sparse-checkout-missing-dep', missing: ['scripts/entry.mjs'] },
        ]);
    });

    it('rejects missing transitive imports and new URL(..., import.meta.url) assets in non-cone sparse checkouts', () => {
        const reader = createMemoryReader({
            '.github/workflows/desktop.yml': [
                'jobs:',
                '  build:',
                '    defaults:',
                '      run:',
                '        working-directory: desktop',
                '    steps:',
                '      - uses: actions/checkout@v7',
                '        with:',
                '          sparse-checkout: |',
                '            /*',
                '            !/*/',
                '            /desktop/',
                '          sparse-checkout-cone-mode: false',
                '      - run: node scripts/report.mjs',
                '      - run: cargo test',
            ].join('\n'),
            'desktop/scripts/report.mjs':
                "import { readFileSync } from 'node:fs';\nreadFileSync(new URL('../../scripts/policy.sh', import.meta.url));\n",
            'desktop/scripts/export-shell.mjs': "await import('../../packages/i18n-core/index.ts');\n",
            'scripts/policy.sh': 'echo ok\n',
            'packages/i18n-core/index.ts': 'export const ok = true;\n',
        });
        const violations = auditWorkflowSubsets(reader);
        expect(
            violations
                .map((item) => item.missing)
                .flat()
                .sort(),
        ).toEqual(['packages/i18n-core/index.ts', 'scripts/policy.sh']);
    });
});
