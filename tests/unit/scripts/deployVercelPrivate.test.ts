import { appendFileSync, cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createHash } from 'node:crypto';
import { homedir, tmpdir } from 'node:os';
import path, { resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { execFileSync } from 'node:child_process';
import { getNativeExternalBuildInputs } from '../../../scripts/native-build-id.mjs';
import { computeWasmBuildIdentity } from '../../../scripts/ensure-wasm-artifacts.mjs';
import {
    BROWSER_WASM_PUBLIC_PATHS,
    getPrebuiltWasmPublicPaths,
    PREBUILT_WASM_FILES,
    WASM_ARTIFACTS,
} from '../../../scripts/wasm-artifacts.mjs';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';

interface IPreparedPrivateDeploySource {
    cleanup: () => void;
    scratchRoot: string;
    sourceRoot: string;
}

interface IPrivateDeployModule {
    buildPrivateDeployArgs: (
        sourceRoot: string,
        rawArgs?: string[],
        options?: { appVersion?: string; buildEnv?: Record<string, string | undefined>; prebuilt?: boolean },
    ) => string[];
    parsePrivateDeployOptions: (rawArgs?: string[]) => {
        deployArgs: string[];
        deployTarget: string;
        prebuilt: boolean;
        skipCiWasmPromote: boolean;
    };
    preparePrivateDeploySource: (options?: {
        deployTarget?: string;
        env?: NodeJS.ProcessEnv;
        prebuilt?: boolean;
        projectRoot?: string;
    }) => IPreparedPrivateDeploySource;
    resolveProductionAcceptanceUrls: (options: { deployTarget: string; env: NodeJS.ProcessEnv }) => string[];
}

const { buildPrivateDeployArgs, parsePrivateDeployOptions, preparePrivateDeploySource, resolveProductionAcceptanceUrls } = (await import(
    pathToFileURL(resolve(process.cwd(), 'scripts/deployVercelPrivate.mjs')).href
)) as IPrivateDeployModule;

function restoreEnv(name: 'CARGO_HOME' | 'HOME' | 'RUSTUP_HOME' | 'TMPDIR' | 'USERPROFILE', value: string | undefined) {
    if (value === undefined) {
        Reflect.deleteProperty(process.env, name);
    } else {
        process.env[name] = value;
    }
}

let projectFixtureTemplate = '';
let wasmFixtureRoot = '';
let savedHome: string | undefined;
let savedUserProfile: string | undefined;
let savedCargoHome: string | undefined;
let savedRustupHome: string | undefined;
let lockHome: string | undefined;

function writeProjectFixture(projectRoot: string) {
    mkdirSync(path.join(projectRoot, '.vercel'), { recursive: true });
    mkdirSync(path.join(projectRoot, 'app'), { recursive: true });
    mkdirSync(path.join(projectRoot, 'landing', '.vercel'), { recursive: true });
    mkdirSync(path.join(projectRoot, 'landing', 'app'), { recursive: true });
    mkdirSync(path.join(projectRoot, 'native'), { recursive: true });
    mkdirSync(path.join(projectRoot, 'packages', 'contracts'), { recursive: true });
    mkdirSync(path.join(projectRoot, 'scripts', 'lib'), { recursive: true });
    mkdirSync(path.join(projectRoot, 'scripts', 'release'), { recursive: true });
    writeFileSync(
        path.join(projectRoot, '.gitignore'),
        '.vercel/\n.tmp/\n.env.local\n.devkit/\nMEMORIES.md\n/public/wasm/\n/resources/wasm/\n',
    );
    writeFileSync(path.join(projectRoot, '.env.local'), 'SECRET=value\n');
    writeFileSync(path.join(projectRoot, '.env.example'), 'SAFE=value\n');
    writeFileSync(path.join(projectRoot, '.vercel', 'project.json'), '{"projectId":"project","projectName":"fixture-project"}\n');
    writeFileSync(path.join(projectRoot, 'package.json'), '{"name":"fixture","version":"1.2.3","scripts":{"build":"viewer-build"}}\n');
    writeFileSync(path.join(projectRoot, 'app', 'index.ts'), 'export const app = true;\n');
    writeFileSync(
        path.join(projectRoot, 'landing', '.vercel', 'project.json'),
        '{"projectId":"landing-project","projectName":"fixture-landing"}\n',
    );
    writeFileSync(path.join(projectRoot, 'landing', 'app', 'index.ts'), 'export const landing = true;\n');
    writeFileSync(path.join(projectRoot, 'landing', 'package.json'), '{"name":"landing"}\n');
    writeFileSync(path.join(projectRoot, 'native', 'binary'), 'local-only\n');
    mkdirSync(path.join(projectRoot, 'public', 'wasm'), { recursive: true });
    for (const artifact of WASM_ARTIFACTS) {
        mkdirSync(path.dirname(path.join(projectRoot, artifact.publicRelativePath)), { recursive: true });
        writeFileSync(path.join(projectRoot, artifact.publicRelativePath), 'wasm\n');
    }
    // The pinned D9 PDF readers are checked by their digests, so the fixture
    // carries the fetched files (`pnpm test:unit` runs ensure-wasm-artifacts first).
    for (const publicRelativePath of PREBUILT_WASM_FILES.flatMap(getPrebuiltWasmPublicPaths)) {
        cpSync(resolve(publicRelativePath), path.join(projectRoot, publicRelativePath));
    }
    writeFileSync(path.join(projectRoot, 'packages', 'contracts', 'index.ts'), 'export const contract = true;\n');
    writeFileSync(
        path.join(projectRoot, 'scripts', 'check-electron-install.mjs'),
        "import {getCliErrorMessage} from './lib/cli-error.mjs';\n",
    );
    writeFileSync(path.join(projectRoot, 'scripts', 'lib', 'cli-error.mjs'), 'export const getCliErrorMessage = String;\n');
    writeFileSync(
        path.join(projectRoot, 'scripts', 'stageDesktopRendererSourcemaps.mjs'),
        'export const stageDesktopRendererSourcemapsIfEnabled = () => null;\n',
    );
    writeFileSync(
        path.join(projectRoot, 'scripts', 'promoteLandingVercelOutput.mjs'),
        readFileSync(path.resolve(process.cwd(), 'scripts', 'promoteLandingVercelOutput.mjs'), 'utf8'),
    );
    writeFileSync(
        path.join(projectRoot, 'scripts', 'release', 'stage-desktop-renderer-sourcemaps.mjs'),
        'export const stageDesktopRendererSourcemaps = () => null;\n',
    );
    writeFileSync(
        path.join(projectRoot, 'pnpm-workspace.yaml'),
        ['packages:', "  - '.'", "  - 'landing'", "  - 'packages/*'", '', 'ignoredBuiltDependencies:', "  - '@parcel/watcher'", ''].join(
            '\n',
        ),
    );
    writeFileSync(path.join(projectRoot, '.vercelignore'), 'native/\napp/keep.txt\n# comment\n');

    execFileSync('git', ['init', '--quiet'], { cwd: projectRoot });
    appendFileSync(path.join(projectRoot, '.git', 'config'), '\n[user]\n\temail = deploy-test@example.test\n\tname = Deploy Test\n');
    execFileSync('git', ['add', '--all'], { cwd: projectRoot });
    execFileSync('git', ['-c', 'commit.gpgSign=false', 'commit', '--quiet', '-m', 'fixture'], { cwd: projectRoot });
    execFileSync('git', ['tag', 'v1.2.3'], { cwd: projectRoot });
    // The version resolver reads release tags from origin; the fixture is its own.
    execFileSync('git', ['remote', 'add', 'origin', '.'], { cwd: projectRoot });
}

function createProjectFixture() {
    const projectRoot = mkdtempSync(path.join(tmpdir(), 'evb-private-deploy-fixture-'));
    cpSync(projectFixtureTemplate, projectRoot, { recursive: true });
    return projectRoot;
}

// Minimal native sources for the browser WASM crates.
function writeNativeSources(projectRoot: string) {
    const nativeRoot = path.join(projectRoot, 'native');
    const crateNames = [...new Set(WASM_ARTIFACTS.map((artifact) => artifact.crateName))];
    writeFileSync(path.join(nativeRoot, 'Cargo.toml'), `[workspace]\nmembers = ${JSON.stringify(crateNames)}\n`);
    writeFileSync(path.join(nativeRoot, 'Cargo.lock'), 'version = 4\n');
    writeFileSync(path.join(nativeRoot, 'rust-toolchain.toml'), '[toolchain]\nchannel = "stable"\n');
    for (const crateName of crateNames) {
        mkdirSync(path.join(nativeRoot, crateName, 'src'), { recursive: true });
        writeFileSync(path.join(nativeRoot, crateName, 'Cargo.toml'), `[package]\nname = "${crateName}"\n`);
        writeFileSync(path.join(nativeRoot, crateName, 'src', 'lib.rs'), 'pub fn version() -> u32 { 1 }\n');
    }
    const iw44 = path.join(nativeRoot, 'evb-djvu', 'vendor', 'djvu-iw44');
    mkdirSync(iw44, { recursive: true });
    writeFileSync(path.join(iw44, 'Cargo.toml'), '[package]\nname = "djvu-iw44"\n');
    for (const input of new Set(crateNames.flatMap((crateName) => getNativeExternalBuildInputs(crateName)))) {
        mkdirSync(path.dirname(path.join(projectRoot, input)), { recursive: true });
        writeFileSync(path.join(projectRoot, input), 'font\n');
    }
}

function stampWasmFixture(projectRoot: string) {
    mkdirSync(path.join(projectRoot, '.tmp'), { recursive: true });
    writeFileSync(
        path.join(projectRoot, '.tmp', 'wasm-build-ids.json'),
        `${JSON.stringify(
            Object.fromEntries(
                WASM_ARTIFACTS.map((artifact) => [
                    artifact.id,
                    {
                        buildId: computeWasmBuildIdentity(projectRoot, artifact),
                        sha256: createHash('sha256')
                            .update(readFileSync(path.join(projectRoot, artifact.publicRelativePath)))
                            .digest('hex'),
                    },
                ]),
            ),
            null,
            2,
        )}\n`,
    );
}

const wasmFixture = (name: 'current' | 'changed-source') => path.join(wasmFixtureRoot, name);

function commitFixtureChanges(projectRoot: string) {
    execFileSync('git', ['add', '--all'], { cwd: projectRoot });
    execFileSync('git', ['-c', 'commit.gpgSign=false', 'commit', '--quiet', '-m', 'fixture update'], { cwd: projectRoot });
}

// The deploy lock helper runs python3 with fcntl, which Windows lacks; deploys run from macOS and Linux.
describe.skipIf(process.platform === 'win32')('private Vercel deployment source', () => {
    beforeAll(() => {
        savedHome = process.env.HOME;
        savedUserProfile = process.env.USERPROFILE;
        savedCargoHome = process.env.CARGO_HOME;
        savedRustupHome = process.env.RUSTUP_HOME;
        // Build one clean, tagged repository to copy in tests that edit it.
        projectFixtureTemplate = mkdtempSync(path.join(tmpdir(), 'evb-private-deploy-template-'));
        writeProjectFixture(projectFixtureTemplate);
        lockHome = mkdtempSync(path.join(tmpdir(), 'evb-deploy-lock-home-'));
        // The WASM build identity asks rustc for its sysroot: keep the installed
        // toolchain visible, or rustup downloads one into the moved home.
        process.env.CARGO_HOME ??= path.join(homedir(), '.cargo');
        process.env.RUSTUP_HOME ??= path.join(homedir(), '.rustup');
        process.env.HOME = lockHome;
        process.env.USERPROFILE = lockHome;

        wasmFixtureRoot = mkdtempSync(path.join(tmpdir(), 'evb-deploy-wasm-fixtures-'));
        const current = wasmFixture('current');
        cpSync(projectFixtureTemplate, current, { recursive: true });
        writeNativeSources(current);
        commitFixtureChanges(current);
        stampWasmFixture(current);
        // The stamp includes the checkout's path. Record it before changing the tracked input.
        const variant = wasmFixture('changed-source');
        cpSync(current, variant, { recursive: true });
        stampWasmFixture(variant);
        writeFileSync(path.join(variant, 'native', 'evb-engine', 'src', 'lib.rs'), 'pub fn version() -> u32 { 2 }\n');
        commitFixtureChanges(variant);
    });

    afterAll(() => {
        restoreEnv('HOME', savedHome);
        restoreEnv('USERPROFILE', savedUserProfile);
        restoreEnv('CARGO_HOME', savedCargoHome);
        restoreEnv('RUSTUP_HOME', savedRustupHome);
        for (const directory of [projectFixtureTemplate, wasmFixtureRoot, lockHome]) {
            if (directory) {
                rmSync(directory, { recursive: true, force: true });
            }
        }
    });

    it('removes Git identity and local secrets while preserving project linkage', () => {
        const projectRoot = createProjectFixture();
        let prepared: IPreparedPrivateDeploySource | undefined;

        try {
            prepared = preparePrivateDeploySource({ projectRoot });

            expect(existsSync(path.join(prepared.sourceRoot, '.git'))).toBe(false);
            expect(existsSync(path.join(prepared.sourceRoot, '.env.local'))).toBe(false);
            expect(existsSync(path.join(prepared.sourceRoot, 'landing'))).toBe(false);
            expect(existsSync(path.join(prepared.sourceRoot, 'native'))).toBe(false);
            expect(existsSync(path.join(prepared.sourceRoot, '.env.example'))).toBe(true);
            expect(existsSync(path.join(prepared.sourceRoot, 'app', 'index.ts'))).toBe(true);
            expect(existsSync(path.join(prepared.sourceRoot, 'packages', 'contracts', 'index.ts'))).toBe(true);
            const electronInstallCheckPath = path.join(prepared.sourceRoot, 'scripts', 'check-electron-install.mjs');
            const electronInstallCheck = readFileSync(electronInstallCheckPath, 'utf8');
            const importedRelativePath = electronInstallCheck.match(/from '([^']+)'/u)?.[1];

            expect(importedRelativePath).toBe('./lib/cli-error.mjs');
            expect(existsSync(path.join(prepared.sourceRoot, 'scripts', 'lib', 'cli-error.mjs'))).toBe(true);
            expect(existsSync(path.join(prepared.sourceRoot, 'scripts', 'stageDesktopRendererSourcemaps.mjs'))).toBe(true);
            expect(existsSync(path.join(prepared.sourceRoot, 'scripts', 'promoteLandingVercelOutput.mjs'))).toBe(true);
            expect(existsSync(path.join(prepared.sourceRoot, 'scripts', 'release', 'stage-desktop-renderer-sourcemaps.mjs'))).toBe(false);
            expect(readFileSync(path.join(prepared.sourceRoot, 'pnpm-workspace.yaml'), 'utf8')).toBe(
                ['packages:', "  - '.'", "  - 'packages/*'", '', 'ignoredBuiltDependencies:', "  - '@parcel/watcher'", ''].join('\n'),
            );
            expect(BROWSER_WASM_PUBLIC_PATHS).toHaveLength(6);
            for (const publicRelativePath of BROWSER_WASM_PUBLIC_PATHS) {
                expect(existsSync(path.join(prepared.sourceRoot, publicRelativePath))).toBe(true);
            }
            expect(readFileSync(path.join(prepared.sourceRoot, '.vercel', 'project.json'), 'utf8')).toContain('projectId');
            expect(readFileSync(path.join(prepared.sourceRoot, '.vercelignore'), 'utf8')).toBe('app/keep.txt\n# comment\n');
        } finally {
            prepared?.cleanup();
            rmSync(projectRoot, {
                force: true,
                maxRetries: 5,
                recursive: true,
                retryDelay: 20,
            });
        }
    });

    // The copy filter shares its entry predicate with check-web-deploy-source.mjs,
    // so a case variant an editor produced is excluded here exactly as it is from
    // the measured deploy source.
    it('never copies local-only artifacts in any case, while near misses ship', () => {
        const projectRoot = createProjectFixture();
        let prepared: IPreparedPrivateDeploySource | undefined;

        try {
            mkdirSync(path.join(projectRoot, '.devkit', 'plans'), { recursive: true });
            writeFileSync(path.join(projectRoot, '.devkit', 'plans', 'ledger.md'), '# local\n');
            writeFileSync(path.join(projectRoot, 'AGENTS.MD'), '# instructions\n');
            writeFileSync(path.join(projectRoot, 'Claude.Md'), '# instructions\n');
            writeFileSync(path.join(projectRoot, 'app', 'gemini.md'), '# instructions\n');
            writeFileSync(path.join(projectRoot, 'app', 'MEMORIES.md'), '# local scratch\n');
            writeFileSync(path.join(projectRoot, 'AGENTS.mdx'), '# ordinary document\n');
            writeFileSync(path.join(projectRoot, 'app', 'memories-overview.md'), '# ordinary document\n');
            commitFixtureChanges(projectRoot);

            prepared = preparePrivateDeploySource({ projectRoot });

            for (const relativePath of [
                '.devkit',
                'AGENTS.MD',
                'Claude.Md',
                path.join('app', 'gemini.md'),
                path.join('app', 'MEMORIES.md'),
            ]) {
                expect(existsSync(path.join(prepared.sourceRoot, relativePath))).toBe(false);
            }
            for (const relativePath of ['AGENTS.mdx', path.join('app', 'memories-overview.md')]) {
                expect(existsSync(path.join(prepared.sourceRoot, relativePath))).toBe(true);
            }
        } finally {
            prepared?.cleanup();
            rmSync(projectRoot, {
                force: true,
                maxRetries: 5,
                recursive: true,
                retryDelay: 20,
            });
        }
    });

    it('refuses to upload browser WASM built from older native sources', () => {
        expect(() => preparePrivateDeploySource({ projectRoot: wasmFixture('changed-source') })).toThrow(
            /evb-engine\.wasm.*evb-engine-threads\.wasm.*ensure-wasm-artifacts\.mjs/su,
        );
    });

    it('isolates viewer-nightly linkage from production project.json and forwards nightly build env', () => {
        const projectRoot = createProjectFixture();
        let prepared: IPreparedPrivateDeploySource | undefined;

        try {
            // Never falls back to root .vercel/project.json when project.nightly.json and env vars are absent.
            expect(() => preparePrivateDeploySource({ deployTarget: 'viewer-nightly', env: {}, projectRoot })).toThrow(
                /project\.nightly\.json/u,
            );

            // Rejects a nightly link pointing to the wrong Vercel project.
            writeFileSync(
                path.join(projectRoot, '.vercel', 'project.nightly.json'),
                '{"projectId":"wrong","projectName":"evb-viewer-web"}\n',
            );
            expect(() => preparePrivateDeploySource({ deployTarget: 'viewer-nightly', env: {}, projectRoot })).toThrow(
                /expected evb-viewer-nightly/u,
            );

            // Accepts explicit evb-viewer-nightly linkage and writes it as .vercel/project.json in scratch.
            writeFileSync(
                path.join(projectRoot, '.vercel', 'project.nightly.json'),
                '{"projectId":"prj_nightly","orgId":"team_1","projectName":"evb-viewer-nightly"}\n',
            );
            prepared = preparePrivateDeploySource({ deployTarget: 'viewer-nightly', env: {}, projectRoot });
            expect(JSON.parse(readFileSync(path.join(prepared.sourceRoot, '.vercel', 'project.json'), 'utf8'))).toMatchObject({
                projectId: 'prj_nightly',
                projectName: 'evb-viewer-nightly',
            });
            prepared.cleanup();
            prepared = undefined;

            // Synthesizes linkage from VERCEL_ORG_ID + VERCEL_PROJECT_ID when project.nightly.json is absent.
            rmSync(path.join(projectRoot, '.vercel', 'project.nightly.json'));
            prepared = preparePrivateDeploySource({
                deployTarget: 'viewer-nightly',
                env: { VERCEL_ORG_ID: 'team_ci', VERCEL_PROJECT_ID: 'prj_ci_nightly' },
                projectRoot,
            });
            expect(JSON.parse(readFileSync(path.join(prepared.sourceRoot, '.vercel', 'project.json'), 'utf8'))).toEqual({
                orgId: 'team_ci',
                projectId: 'prj_ci_nightly',
                projectName: 'evb-viewer-nightly',
            });

            expect(parsePrivateDeployOptions(['--target=viewer-nightly', '--skip-ci-wasm-promote', '--prod'])).toEqual({
                deployArgs: ['--prod'],
                deployTarget: 'viewer-nightly',
                prebuilt: false,
                skipCiWasmPromote: true,
            });
            expect(resolveProductionAcceptanceUrls({ deployTarget: 'viewer-nightly', env: {} })).toEqual([
                'https://nightly.web.evb-viewer.com/',
            ]);
            expect(
                buildPrivateDeployArgs('/tmp/src', ['--prod'], {
                    appVersion: '0.1.618-nightly.20261217.1',
                    buildEnv: {
                        EVB_NOINDEX: '1',
                        EVB_SENTRY_ENVIRONMENT: 'nightly',
                        NUXT_PUBLIC_SITE_URL: 'https://nightly.web.evb-viewer.com',
                    },
                }),
            ).toEqual([
                'deploy',
                '/tmp/src',
                '--yes',
                '--archive=tgz',
                '--build-env',
                'EVB_APP_VERSION=0.1.618-nightly.20261217.1',
                '--build-env',
                'EVB_NOINDEX=1',
                '--build-env',
                'EVB_SENTRY_ENVIRONMENT=nightly',
                '--build-env',
                'NUXT_PUBLIC_SITE_URL=https://nightly.web.evb-viewer.com',
                '--skip-domain',
                '--prod',
            ]);
        } finally {
            prepared?.cleanup();
            rmSync(projectRoot, {
                force: true,
                maxRetries: 5,
                recursive: true,
                retryDelay: 20,
            });
        }
    });
});
