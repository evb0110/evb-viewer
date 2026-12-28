import { cast } from '@tests/helpers/cast';
import { getLaneById } from '@scripts/ci/lanes';
import { describe, expect, it } from 'vitest';
import { chmodSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { spawnSync } from 'node:child_process';
import { tmpdir } from 'node:os';
import { pathToFileURL } from 'node:url';
import { parse as parseYaml } from 'yaml';
import { delimiter, dirname, join, resolve } from 'node:path';
interface IWorkflowStep {
    env?: Record<string, string>;
    if?: string;
    name?: string;
    run?: string;
}
type TReleasePlatform = 'linux' | 'mac' | 'win';
type TReleaseEnv = Record<string, string>;
interface IMacUpdaterFileInfo {
    sha512: string;
    size: number;
}
type TRunCommand = (command: string, args: string[], options: IRunCommandOptions) => unknown;

interface IReleaseTarget {
    arch: string;
    expectsUpdaterMetadata?: boolean;
    isPrimaryHostTarget?: boolean;
    platform: string;
}

interface IRunCommandOptions {
    env?: TReleaseEnv;
    stdio?: 'inherit';
}

interface IReleasePolicyModule {
    assertPublishUpdaterMetadataPolicy: (artifactNames: string[], env?: TReleaseEnv) => void;
    detectHostReleasePlatform: (nodePlatform?: string) => TReleasePlatform;
    expectsUpdaterMetadata: (target: IReleaseTarget, env?: TReleaseEnv) => boolean;
    getRequiredArtifactPatterns: (target: IReleaseTarget, env?: TReleaseEnv) => RegExp[];
    parseUpdaterMetadataFileUrls: (metadataFileName: string, metadataText: string) => string[];
    shouldVerifyPackagedStartup: (target: IReleaseTarget, env?: TReleaseEnv) => boolean;
}

interface IReleaseChecksModule {
    assertReleaseVerifySkipAcknowledged: (skippedScripts: string[], options?: { allowSkip?: boolean }) => void;
    isReleaseVerifySkipAcknowledged: (options?: { argv?: string[]; env?: TReleaseEnv }) => boolean;
    runLocalReleaseChecks: (options?: {
        allowSkip?: boolean;
        argv?: string[];
        env?: TReleaseEnv;
        runCommand?: TRunCommand;
        skipList?: string;
        stderr?: { write: (message: string) => void };
        validateBuildReceipt?: (
            receiptPath: string,
            options: { env: TReleaseEnv },
        ) => {
            reason?: string;
            valid: boolean;
        };
        writeBuildReceipt?: (receiptPath: string, options: { env: TReleaseEnv }) => unknown;
    }) => void;
}

interface IReleaseVerifySnapshot {
    stagedDiff: string;
    trackedDiff: string;
    untrackedFiles: string[];
}

interface IReleaseVerifyModule {
    assertReleaseVerifyDidNotMutateWorktree: (before: IReleaseVerifySnapshot, after: IReleaseVerifySnapshot) => void;
}

interface IReleasePackageModule {
    getPackagingArgs: (target: IReleaseTarget, env?: TReleaseEnv) => string[];
}

interface IMacDmgNotarizationModule {
    assertMacUpdaterMetadataHashes: (options: {
        artifactNames: string[];
        readArtifactInfo: (artifactName: string) => IMacUpdaterFileInfo;
        readMetadataText: (fileName: string) => string;
    }) => boolean;
    computeArtifactFileInfo: (filePath: string) => IMacUpdaterFileInfo;
    notarizeMacDmgArtifacts: (options?: {
        arch?: string;
        artifactsDir?: string;
        env?: TReleaseEnv;
        platform?: NodeJS.Platform;
        projectRoot?: string;
    }) => {
        processed: number;
        skipped: boolean;
    };
    parseMacUpdaterFileEntries: (
        metadataFileName: string,
        metadataText: string,
    ) => Array<{
        sha512: string;
        size: number;
        url: string;
    }>;
}

const {
    detectHostReleasePlatform,
    assertPublishUpdaterMetadataPolicy,
    expectsUpdaterMetadata,
    getRequiredArtifactPatterns,
    parseUpdaterMetadataFileUrls,
    shouldVerifyPackagedStartup,
} = (await import(pathToFileURL(resolve(process.cwd(), 'scripts/release/policy.mjs')).href)) as IReleasePolicyModule;
const { assertReleaseVerifySkipAcknowledged, isReleaseVerifySkipAcknowledged, runLocalReleaseChecks } = (await import(
    pathToFileURL(resolve(process.cwd(), 'scripts/release/verify-local-checks.mjs')).href
)) as IReleaseChecksModule;
const { assertReleaseVerifyDidNotMutateWorktree } = (await import(
    pathToFileURL(resolve(process.cwd(), 'scripts/release/verify-local.mjs')).href
)) as IReleaseVerifyModule;
const { getPackagingArgs } = (await import(
    pathToFileURL(resolve(process.cwd(), 'scripts/release/verify-local-package.mjs')).href
)) as IReleasePackageModule;
const { assertMacUpdaterMetadataHashes, computeArtifactFileInfo, notarizeMacDmgArtifacts, parseMacUpdaterFileEntries } = (await import(
    pathToFileURL(resolve(process.cwd(), 'scripts/release/notarize-macos-dmgs.mjs')).href
)) as IMacDmgNotarizationModule;

function writeExecutable(filePath: string, lines: string[]): void {
    writeFileSync(filePath, `${lines.join('\n')}\n`);
    chmodSync(filePath, 0o755);
}

function createFakeDmgNotaryTools(binDir: string): string {
    // Shell fixtures keep the real subprocess boundary without starting a Node
    // runtime for every codesign, notarytool, stapler and blockmap operation.
    writeExecutable(join(binDir, 'codesign'), ['#!/bin/sh', 'if [ "$1" = "-dv" ]; then echo "not signed" >&2; exit 1; fi', 'exit 0']);
    writeExecutable(join(binDir, 'xcrun'), [
        '#!/bin/sh',
        'case "$1 $2" in',
        '  "stapler validate") [ -f "$3.stapled" ] || exit 1; echo valid ;;',
        '  "stapler staple") printf "\\nstapled-ticket\\n" >> "$3"; printf 1 > "$3.stapled" ;;',
        '  "notarytool submit") printf \'{"id":"submission-1"}\' ;;',
        '  "notarytool wait") printf \'{"status":"Accepted"}\' ;;',
        '  *) echo "Unexpected xcrun args: $*" >&2; exit 2 ;;',
        'esac',
    ]);
    writeFileSync(join(binDir, 'package.json'), '{"type": "commonjs"}\n');
    const appBuilderPath = join(binDir, 'app-builder');
    writeExecutable(appBuilderPath, [
        '#!/usr/bin/env node',
        "const { createHash } = require('node:crypto');",
        "const { readFileSync, statSync, writeFileSync } = require('node:fs');",
        'const args = process.argv.slice(2);',
        "if (args[0] !== 'blockmap') process.exit(2);",
        "const inputPath = args[args.indexOf('--input') + 1];",
        "const outputPath = args[args.indexOf('--output') + 1];",
        "writeFileSync(outputPath, 'blockmap');",
        'process.stdout.write(JSON.stringify({',
        "    sha512: createHash('sha512').update(readFileSync(inputPath)).digest('base64'),",
        '    size: statSync(inputPath).size,',
        '}));',
    ]);
    return appBuilderPath;
}

describe('release policy', () => {
    it('keeps updater metadata and startup verification aligned with signing state', () => {
        const macTarget = {
            arch: 'arm64',
            expectsUpdaterMetadata: true,
            isPrimaryHostTarget: true,
            platform: 'mac',
        };
        const unsignedEnv = {};
        const signedEnv = {
            CSC_KEY_PASSWORD: 'secret',
            CSC_LINK: 'base64://cert',
        };

        expect(expectsUpdaterMetadata(macTarget, unsignedEnv)).toBe(false);
        expect(expectsUpdaterMetadata(macTarget, signedEnv)).toBe(true);
        expect(expectsUpdaterMetadata(macTarget, { EVB_RELEASE_HAS_MAC_SIGNING: 'true' })).toBe(true);
        expect(shouldVerifyPackagedStartup(macTarget, unsignedEnv)).toBe(false);
        expect(shouldVerifyPackagedStartup(macTarget, signedEnv)).toBe(true);
    });

    it('reports supported host platforms and required packaged artifacts', () => {
        expect(detectHostReleasePlatform('darwin')).toBe('mac');
        expect(detectHostReleasePlatform('linux')).toBe('linux');
        expect(detectHostReleasePlatform('win32')).toBe('win');
        expect(() => detectHostReleasePlatform('freebsd')).toThrow('Unsupported local release platform "freebsd"');

        expect(
            getRequiredArtifactPatterns(
                {
                    arch: 'arm64',
                    expectsUpdaterMetadata: true,
                    platform: 'mac',
                },
                {
                    CSC_KEY_PASSWORD: 'password',
                    CSC_LINK: 'certificate',
                },
            ).map((pattern: RegExp) => pattern.source),
        ).toEqual(['\\.dmg$', '\\.zip$']);

        expect(
            getRequiredArtifactPatterns(
                {
                    arch: 'arm64',
                    expectsUpdaterMetadata: true,
                    platform: 'mac',
                },
                { EVB_RELEASE_HAS_MAC_SIGNING: 'true' },
            ).map((pattern: RegExp) => pattern.source),
        ).toEqual(['\\.dmg$', '\\.zip$']);

        expect(
            getRequiredArtifactPatterns(
                {
                    arch: 'arm64',
                    expectsUpdaterMetadata: true,
                    platform: 'mac',
                },
                {},
            ).map((pattern: RegExp) => pattern.source),
        ).toEqual(['\\.dmg$']);
    });

    it('rejects publish-time updater metadata that does not match signing policy', () => {
        expect(() =>
            assertPublishUpdaterMetadataPolicy(['EVB Viewer-0.1.0-arm64.dmg', 'latest-mac.yml', 'EVB Viewer-0.1.0-arm64.dmg.blockmap'], {
                EVB_RELEASE_HAS_MAC_SIGNING: 'false',
                EVB_RELEASE_HAS_WINDOWS_SIGNING: 'false',
            }),
        ).toThrow('latest-mac.yml');

        expect(() =>
            assertPublishUpdaterMetadataPolicy(['EVB Viewer Setup 0.1.0.exe', 'latest.yml', 'EVB Viewer Setup 0.1.0.exe.blockmap'], {
                EVB_RELEASE_HAS_MAC_SIGNING: 'false',
                EVB_RELEASE_HAS_WINDOWS_SIGNING: 'false',
            }),
        ).not.toThrow();

        expect(() =>
            assertPublishUpdaterMetadataPolicy(['EVB Viewer-0.1.0.AppImage', 'latest-linux.yml'], {
                EVB_RELEASE_HAS_MAC_SIGNING: 'false',
                EVB_RELEASE_HAS_WINDOWS_SIGNING: 'true',
            }),
        ).toThrow('latest-linux.yml');

        expect(() =>
            assertPublishUpdaterMetadataPolicy(
                [
                    'EVB Viewer-0.1.0-arm64.dmg',
                    'latest-mac.yml',
                    'EVB Viewer-0.1.0-arm64.dmg.blockmap',
                    'EVB Viewer Setup 0.1.0.exe',
                    'latest.yml',
                    'EVB Viewer Setup 0.1.0.exe.blockmap',
                ],
                {
                    EVB_RELEASE_HAS_MAC_SIGNING: 'true',
                    EVB_RELEASE_HAS_WINDOWS_SIGNING: 'true',
                },
            ),
        ).not.toThrow();
    });

    describe('updater metadata file url validation', () => {
        it('rejects unsafe url entries', () => {
            expect(() => parseUpdaterMetadataFileUrls('latest-mac.yml', 'files:\n  - url: ../evil.zip\n')).toThrow(/Unsafe path entry/u);
        });

        it('rejects stale macOS updater metadata hashes and sizes', () => {
            const macMetadata = [
                'version: 0.1.0',
                'files:',
                '  - url: EVB-Viewer-0.1.0-arm64.zip',
                '    sha512: zip-hash',
                '    size: 100',
                '  - url: EVB-Viewer-0.1.0-arm64.dmg',
                '    sha512: dmg-hash',
                '    size: 250',
                'path: EVB-Viewer-0.1.0-arm64.zip',
                'sha512: zip-hash',
            ].join('\n');
            const artifactInfo = new Map([
                [
                    'EVB-Viewer-0.1.0-arm64.zip',
                    {
                        sha512: 'zip-hash',
                        size: 100,
                    },
                ],
                [
                    'EVB-Viewer-0.1.0-arm64.dmg',
                    {
                        sha512: 'dmg-hash',
                        size: 250,
                    },
                ],
            ]);
            const readArtifactInfo = (artifactName: string) => {
                const info = artifactInfo.get(artifactName);
                if (!info) {
                    throw new Error(`Missing test artifact info: ${artifactName}`);
                }
                return info;
            };

            expect(
                assertMacUpdaterMetadataHashes({
                    artifactNames: ['EVB-Viewer-0.1.0-arm64.zip', 'EVB-Viewer-0.1.0-arm64.dmg', 'latest-mac.yml'],
                    readArtifactInfo,
                    readMetadataText: () => macMetadata,
                }),
            ).toBe(true);

            artifactInfo.set('EVB-Viewer-0.1.0-arm64.dmg', {
                sha512: 'new-dmg-hash',
                size: 250,
            });
            expect(() =>
                assertMacUpdaterMetadataHashes({
                    artifactNames: ['EVB-Viewer-0.1.0-arm64.zip', 'EVB-Viewer-0.1.0-arm64.dmg', 'latest-mac.yml'],
                    readArtifactInfo,
                    readMetadataText: () => macMetadata,
                }),
            ).toThrow(/hash mismatch/u);

            artifactInfo.set('EVB-Viewer-0.1.0-arm64.dmg', {
                sha512: 'dmg-hash',
                size: 251,
            });
            expect(() =>
                assertMacUpdaterMetadataHashes({
                    artifactNames: ['EVB-Viewer-0.1.0-arm64.zip', 'EVB-Viewer-0.1.0-arm64.dmg', 'latest-mac.yml'],
                    readArtifactInfo,
                    readMetadataText: () => macMetadata,
                }),
            ).toThrow(/size mismatch/u);
        });

        // macOS codesign and xcrun fixtures are POSIX executables; notarization never runs on Windows.
        it.skipIf(process.platform === 'win32')('notarizes and staples DMGs before refreshing macOS updater hashes', () => {
            const projectRoot = mkdtempSync(join(tmpdir(), 'evb-dmg-notary-'));

            try {
                const artifactsDir = join(projectRoot, 'release');
                const binDir = join(projectRoot, 'bin');
                mkdirSync(artifactsDir, { recursive: true });
                mkdirSync(binDir, { recursive: true });

                const appBuilderPath = createFakeDmgNotaryTools(binDir);
                const dmgName = 'EVB-Viewer-0.1.0-arm64.dmg';
                const zipName = 'EVB-Viewer-0.1.0-arm64.zip';
                const dmgPath = join(artifactsDir, dmgName);
                const zipPath = join(artifactsDir, zipName);
                const metadataPath = join(artifactsDir, 'latest-mac.yml');
                writeFileSync(dmgPath, 'dmg-before-staple');
                writeFileSync(zipPath, 'zip-bytes');

                const zipInfo = computeArtifactFileInfo(zipPath);
                writeFileSync(
                    metadataPath,
                    [
                        'version: 0.1.0',
                        'files:',
                        `  - url: ${zipName}`,
                        `    sha512: ${zipInfo.sha512}`,
                        `    size: ${zipInfo.size}`,
                        `  - url: ${dmgName}`,
                        '    sha512: stale-dmg-hash',
                        '    size: 1',
                        `path: ${zipName}`,
                        `sha512: ${zipInfo.sha512}`,
                    ].join('\n'),
                );

                expect(
                    notarizeMacDmgArtifacts({
                        arch: 'arm64',
                        artifactsDir: 'release',
                        env: {
                            APP_BUILDER_BINARY: appBuilderPath,
                            APPLE_API_ISSUER: 'issuer',
                            APPLE_API_KEY: '/tmp/AuthKey_Test.p8',
                            APPLE_API_KEY_ID: 'key-id',
                            CSC_NAME: 'Developer ID Application: Example (TEAMID)',
                            PATH: `${binDir}${delimiter}${process.env.PATH ?? ''}`,
                        },
                        platform: 'darwin',
                        projectRoot,
                    }),
                ).toEqual({
                    processed: 1,
                    skipped: false,
                });

                const updatedMetadata = readFileSync(metadataPath, 'utf8');
                const dmgInfo = computeArtifactFileInfo(dmgPath);
                expect(readFileSync(`${dmgPath}.blockmap`, 'utf8')).toBe('blockmap');
                expect(readFileSync(`${dmgPath}.stapled`, 'utf8')).toBe('1');
                expect(parseMacUpdaterFileEntries('latest-mac.yml', updatedMetadata)).toEqual([
                    {
                        sha512: zipInfo.sha512,
                        size: zipInfo.size,
                        url: zipName,
                    },
                    {
                        sha512: dmgInfo.sha512,
                        size: dmgInfo.size,
                        url: dmgName,
                    },
                ]);
                expect(updatedMetadata.split(/\r?\n/u).slice(-2)).toEqual([`path: ${zipName}`, `sha512: ${zipInfo.sha512}`]);
            } finally {
                rmSync(projectRoot, {
                    force: true,
                    recursive: true,
                });
            }
        });

        it.skipIf(process.platform === 'win32')(
            'inserts the stapled DMG entry into latest-mac.yml when dmg.writeUpdateInfo is false',
            () => {
                const projectRoot = mkdtempSync(join(tmpdir(), 'evb-dmg-notary-insert-'));

                try {
                    const artifactsDir = join(projectRoot, 'release');
                    const binDir = join(projectRoot, 'bin');
                    mkdirSync(artifactsDir, { recursive: true });
                    mkdirSync(binDir, { recursive: true });

                    const appBuilderPath = createFakeDmgNotaryTools(binDir);
                    const dmgName = 'EVB-Viewer-0.1.0-arm64.dmg';
                    const zipName = 'EVB-Viewer-0.1.0-arm64.zip';
                    const dmgPath = join(artifactsDir, dmgName);
                    const zipPath = join(artifactsDir, zipName);
                    const metadataPath = join(artifactsDir, 'latest-mac.yml');
                    writeFileSync(dmgPath, 'dmg-before-staple');
                    writeFileSync(zipPath, 'zip-bytes');

                    const zipInfo = computeArtifactFileInfo(zipPath);
                    writeFileSync(
                        metadataPath,
                        [
                            'version: 0.1.0',
                            'files:',
                            `  - url: ${zipName}`,
                            `    sha512: ${zipInfo.sha512}`,
                            `    size: ${zipInfo.size}`,
                            `path: ${zipName}`,
                            `sha512: ${zipInfo.sha512}`,
                            "releaseDate: '2026-12-12T00:00:00.000Z'",
                        ].join('\n'),
                    );

                    expect(
                        notarizeMacDmgArtifacts({
                            arch: 'arm64',
                            artifactsDir: 'release',
                            env: {
                                APP_BUILDER_BINARY: appBuilderPath,
                                APPLE_API_ISSUER: 'issuer',
                                APPLE_API_KEY: '/tmp/AuthKey_Test.p8',
                                APPLE_API_KEY_ID: 'key-id',
                                CSC_NAME: 'Developer ID Application: Example (TEAMID)',
                                PATH: `${binDir}${delimiter}${process.env.PATH ?? ''}`,
                            },
                            platform: 'darwin',
                            projectRoot,
                        }),
                    ).toEqual({
                        processed: 1,
                        skipped: false,
                    });

                    const updatedMetadata = readFileSync(metadataPath, 'utf8');
                    const dmgInfo = computeArtifactFileInfo(dmgPath);
                    expect(readFileSync(`${dmgPath}.blockmap`, 'utf8')).toBe('blockmap');
                    expect(parseMacUpdaterFileEntries('latest-mac.yml', updatedMetadata)).toEqual([
                        {
                            sha512: zipInfo.sha512,
                            size: zipInfo.size,
                            url: zipName,
                        },
                        {
                            sha512: dmgInfo.sha512,
                            size: dmgInfo.size,
                            url: dmgName,
                        },
                    ]);
                    expect(updatedMetadata).toContain(`path: ${zipName}\nsha512: ${zipInfo.sha512}`);
                } finally {
                    rmSync(projectRoot, {
                        force: true,
                        recursive: true,
                    });
                }
            },
        );
    });

    it.skipIf(process.platform === 'win32')('requires packaging credentials only when the gate builds packages', () => {
        const workflowSource = readFileSync(resolve(process.cwd(), '.github/workflows/release.yml'), 'utf8');
        const workflow = parseYaml(workflowSource) as {
            jobs: { gate: { steps: Array<Pick<IWorkflowStep, keyof IWorkflowStep>> } };
        };
        const gateStep = (name: string) => {
            const step = workflow.jobs.gate.steps.find((candidate) => candidate.name === name);
            if (!step?.run) {
                throw new Error(`The gate has no ${name} step.`);
            }
            return step;
        };
        // A public release is resumed without packaging, so it skips the signing step.
        const finalize = cast<{ jobs: { finalize: { steps: IWorkflowStep[] } } }>(parseYaml(workflowSource)).jobs.finalize;
        const validate = finalize.steps.find((step) => step.name === 'Validate final updater artifacts');
        expect(validate?.env?.EVB_RELEASE_HAS_MAC_SIGNING).toBe(
            "${{ needs.gate.outputs.public_release == 'true' || (secrets.CSC_LINK != '' && secrets.CSC_KEY_PASSWORD != '') }}",
        );
        const signing = gateStep('Validate signing credentials');
        expect(signing.if).toBe("${{ steps.published.outputs.public != 'true' }}");
        const mirror = gateStep('Validate mirror credentials');
        expect(mirror.if).toBe("${{ steps.resolve.outputs.complete == 'true' }}");

        const mirrorOnly = {
            MIRROR_S3_ENDPOINT: 'https://example.invalid',
            MIRROR_S3_BUCKET: 'fixture',
            MIRROR_S3_ACCESS_KEY_ID: 'fixture',
            MIRROR_S3_SECRET_KEY: 'fixture',
        };
        const runStep = (step: IWorkflowStep, env: Record<string, string>) =>
            spawnSync('bash', ['-c', step.run ?? ''], {
                encoding: 'utf8',
                env: {
                    PATH: process.env.PATH ?? '',
                    ...env,
                },
            }).status;
        expect(runStep(mirror, mirrorOnly)).toBe(0);
        expect(
            runStep(mirror, {
                ...mirrorOnly,
                MIRROR_S3_SECRET_KEY: '',
            }),
        ).toBe(1);
        expect(runStep(signing, mirrorOnly)).toBe(1);
    });

    it.skipIf(process.platform === 'win32')('isolates Next rehearsals, public Next and Electron', ({ onTestFinished }) => {
        interface IJob {
            readonly steps: Array<IWorkflowStep & { id?: string; uses?: string; with?: Record<string, unknown> }>;
            readonly needs?: string[];
            readonly if?: string;
            readonly env?: Record<string, string>;
            readonly permissions?: Record<string, string>;
            readonly environment?: string;
            readonly strategy?: { matrix: unknown };
            readonly outputs?: unknown;
        }
        const source = readFileSync('.github/workflows/release.yml', 'utf8');
        const workflow = cast<{
            on: {
                workflow_dispatch: {
                    inputs: { native_drill: unknown; native_nightly: unknown; platforms: unknown; publish_next: unknown; desktop: unknown };
                };
            };
            jobs: {
                gate: IJob;
                package: IJob;
                package_native: IJob;
                build_mac_parts: IJob;
                package_mac_stable: IJob;
                check_mac_stable: IJob;
                reserve_next_tag: IJob;
                draft_next: IJob;
                check_mac_nightly: IJob & { name: string };
                native_release: IJob;
                package_android: IJob;
                prepare_shared: IJob;
                desktop_packages: IJob;
                finalize: IJob;
            };
        }>(parseYaml(source));
        expect(workflow.on.workflow_dispatch.inputs.native_drill).toMatchObject({ type: 'boolean', default: false });
        expect(workflow.on.workflow_dispatch.inputs.native_nightly).toMatchObject({ type: 'boolean', default: false });
        expect(workflow.on.workflow_dispatch.inputs.platforms).toMatchObject({ options: ['mac', 'all'], default: 'mac' });
        expect(workflow.on.workflow_dispatch.inputs.publish_next).toMatchObject({ type: 'boolean', default: false });
        const {
            gate,
            package_native: native,
            package: shipping,
            finalize,
            reserve_next_tag: reserveNextTag,
            draft_next: next,
            native_release: nativeRelease,
        } = workflow.jobs;
        expect(workflow.jobs).not.toHaveProperty('finalize_next');
        expect(native.permissions).toEqual({ contents: 'read' });
        expect(native.environment).toEqual("${{ needs.gate.outputs.channel == 'nightly' && 'nightly' || 'release' }}");
        expect(workflow.jobs).not.toHaveProperty('prepare_predecessor');
        expect(native.needs).toEqual(['gate']);
        expect(native.if).toContain("!cancelled() && needs.gate.result == 'success'");
        expect(native.if).toContain('!inputs.android');
        expect(native.if).toContain("!inputs.publish_next && needs.gate.outputs.drill == 'true'");
        expect(native.if).toContain(
            "needs.gate.outputs.desktop == 'native' && (inputs.publish_next || inputs.native_nightly) && !inputs.native_drill",
        );
        expect(native.if).toContain("!inputs.dry_run && needs.gate.outputs.drill == 'false'");
        expect(JSON.stringify(native)).not.toMatch(/predecessor|release-shared-build|download-artifact|stable-return/u);
        const uploads = native.steps.filter((step) => step.uses?.startsWith('actions/upload-artifact@'));
        expect(uploads).toHaveLength(2);
        const diagnostics = uploads.find((step) => step.id === 'linux_reader_diagnostics');
        expect(diagnostics?.if).toContain(
            "failure() && runner.os == 'Linux' && inputs.native_drill && inputs.dry_run && !inputs.publish_next && needs.gate.outputs.desktop == 'rehearsal'",
        );
        expect(diagnostics?.with).toMatchObject({
            path: '${{ runner.temp }}/next-linux-reader/reader.stderr.log\n${{ runner.temp }}/next-linux-reader/reader.png',
            'retention-days': 1,
        });
        const packages = uploads.find((step) => step.id === 'upload_native');
        expect(packages?.if).toBe("${{ needs.gate.outputs.desktop == 'native' }}");
        expect(packages?.with?.path).toBe('native-nightly-assets/');
        expect(reserveNextTag.needs).toEqual(['gate']);
        expect(reserveNextTag.permissions).toEqual({ actions: 'read', contents: 'write' });
        expect(reserveNextTag.environment).toBe('nightly');
        expect(reserveNextTag.if).toContain(
            '(inputs.publish_next || inputs.native_nightly) && !inputs.native_drill && !inputs.dry_run && !inputs.android',
        );
        expect(reserveNextTag.if).toContain("needs.gate.outputs.desktop == 'native' && needs.gate.outputs.channel == 'nightly'");
        expect(reserveNextTag.if).toContain('github.ref_protected && github.sha == needs.gate.outputs.target_sha');
        expect(reserveNextTag.if).toContain("needs.gate.outputs.drill == 'false'");
        expect(reserveNextTag.steps[0]?.run).toContain('git/ref/heads/main');
        expect(reserveNextTag.steps[0]?.run).toContain('git/refs');
        expect(JSON.stringify(reserveNextTag)).not.toMatch(/MIRROR_|secrets\.|package_android|shared-build|npm install/u);
        expect(next.needs).toEqual(['gate', 'reserve_next_tag', 'package_native']);
        expect(next.permissions).toEqual({ actions: 'read', contents: 'write' });
        expect(next.environment).toBe('nightly');
        expect(next.if).toContain(
            '(inputs.publish_next || inputs.native_nightly) && !inputs.native_drill && !inputs.dry_run && !inputs.android',
        );
        expect(next.if).toContain("needs.gate.outputs.desktop == 'native' && needs.gate.outputs.channel == 'nightly'");
        expect(next.if).toContain('github.ref_protected && github.sha == needs.gate.outputs.target_sha');
        expect(next.if).toContain("needs.reserve_next_tag.result == 'success'");
        expect(next.if).toContain("needs.package_native.result == 'success'");
        expect(next.steps.find((step) => step.uses?.startsWith('actions/download-artifact@'))?.with).toMatchObject({
            path: "${{ runner.temp }}/next-release/legs${{ inputs.native_nightly && inputs.platforms == 'mac' && '/native-mac-arm64-single' || '' }}",
            'artifact-ids': '${{ steps.select.outputs.ids }}',
            'merge-multiple': false,
            'digest-mismatch': 'error',
        });
        expect(next.steps.at(-2)?.run).toBe('node scripts/release/publish-next.mjs');
        expect(next.steps.at(-1)?.uses).toMatch(/^actions\/upload-artifact@/u);
        expect(next.steps.at(-1)?.with).toMatchObject({
            name: "${{ inputs.native_nightly && 'native' || 'next' }}-release-${{ needs.gate.outputs.version }}",
            path: "${{ runner.temp }}/next-release/${{ inputs.native_nightly && 'native' || 'next' }}-release-${{ needs.gate.outputs.version }}.json",
            'retention-days': 30,
            'if-no-files-found': 'error',
        });
        expect(JSON.stringify(next)).not.toMatch(/MIRROR_|secrets\.|package_android|shared-build|npm install/u);
        // The tester gets the draft first; a failed check still fails the run that publishing needs.
        const { check_mac_nightly: check } = workflow.jobs;
        expect(readFileSync('scripts/release/cut-next.mjs', 'utf8')).toContain(`'${check.name}'`);
        expect(check.needs).toEqual(['gate', 'package_native', 'draft_next']);
        expect(check.if).toBe("${{ success() && inputs.native_nightly && inputs.platforms == 'mac' }}");
        expect(check.permissions).toEqual({ actions: 'read', contents: 'read' });
        expect(JSON.stringify(check)).not.toMatch(/secrets\.|continue-on-error/u);
        expect(native.steps.some((step) => step.run?.includes('xvfb-run'))).toBe(true);
        const include = cast<{ include: string }>(native.strategy?.matrix).include;
        expect(include).toContain("inputs.native_nightly && inputs.platforms == 'mac'");
        const choices = [...include.matchAll(/'(\[.*?\])'/gsu)].map((match) => JSON.parse(match[1] ?? ''));
        expect(choices[0]).toEqual([{ os: 'macos-15', platform: 'mac', arch: 'arm64' }]);
        expect({ include: choices[2] }).toEqual(shipping.strategy?.matrix);
        expect(choices[1]).toEqual(choices[2].slice(1));
        const { build_mac_parts: builders, package_mac_stable: packer, check_mac_stable: signed } = workflow.jobs;
        expect(builders.needs).toEqual(['gate']);
        expect(builders.if).toContain("github.ref == 'refs/heads/main' && github.ref_protected");
        expect(builders.strategy?.matrix).toMatchObject({ part: ['app', 'engine'] });
        expect(packer.needs).toEqual(['gate', 'build_mac_parts']);
        expect(signed.needs).toEqual(['gate', 'package_mac_stable']);
        expect(signed.outputs).toEqual({
            mac_arm64: signed.steps.find((step) => step.uses?.startsWith('actions/download-artifact@'))?.with?.['artifact-ids'],
        });
        expect(nativeRelease.steps.find((step) => step.id === 'select')?.env?.MAC_ID).toContain('check_mac_stable');
        expect(JSON.stringify([builders, signed])).not.toMatch(/CSC_LINK|APPLE_API_KEY|import-macos-codesign/u);
        expect(packer.steps[0]?.with?.ref).toBe('${{ github.sha }}');
        expect(packer.steps.flatMap((step) => (step.uses ? [step.uses.split('@')[0]] : []))).toEqual([
            'actions/checkout',
            'actions/setup-node',
            'pnpm/action-setup',
            'actions/download-artifact',
            'actions/download-artifact',
            'actions/upload-artifact',
        ]);
        expect(packer.steps.find((step) => step.uses?.startsWith('actions/setup-node@'))?.with?.['package-manager-cache']).toBe(false);
        expect(packer.steps.find((step) => step.uses?.startsWith('pnpm/action-setup@'))?.with).toEqual({
            cache: false,
            run_install: false,
        });
        const commands = packer.steps.flatMap((step) => (step.run ? [step.run.trim()] : []));
        expect(commands).toContain('node scripts/ci-install-dependencies.mjs --frozen-lockfile --ignore-scripts');
        expect(commands.join('\n')).not.toMatch(
            /cargo|build-payload|build\.rs|git (?:checkout|switch)|--build-info|mac-release-parts\.mjs signed/u,
        );
        expect(packer.steps.find((step) => step.run?.includes('nativeDrill.ts'))?.env?.EVB_MAC_VERIFIED_PARTS).toBe('true');
        expect(packer.steps.find((step) => step.run?.includes('mac-release-parts.mjs assemble'))?.env).toEqual({
            MAC_APP_DIGEST: "${{ needs[format('{0}build_mac_parts', env.JOB_PREFIX)].outputs.app }}",
            MAC_ENGINE_DIGEST: "${{ needs[format('{0}build_mac_parts', env.JOB_PREFIX)].outputs.engine }}",
        });
        const assemble = packer.steps.findIndex((step) => step.run?.includes('mac-release-parts.mjs assemble'));
        const retry = packer.steps.find((step) => step.run?.includes('re-run all jobs'));
        for (const id of ['fetch_app', 'fetch_engine', 'verify_parts']) {
            expect(packer.steps.some((step) => step.id === id)).toBe(true);
            expect(retry?.if).toContain('steps.' + id + ".outcome == 'failure'");
        }
        expect(retry?.if).toContain('failure()');
        expect(assemble).toBeGreaterThan(0);
        expect(packer.steps.findIndex((step) => step.run?.includes('import-macos-codesign'))).toBeGreaterThan(assemble);
        expect(signed.steps.some((step) => step.run?.includes('mac-release-parts.mjs signed'))).toBe(true);
        const { desktop_packages: selected, prepare_shared: shared } = workflow.jobs;
        expect(native.steps[0]?.with).toEqual({ ref: '${{ needs.gate.outputs.target_sha }}', 'persist-credentials': false });
        const toolchainsStep = native.steps.find((step) => step.id === 'toolchains');
        expect(toolchainsStep?.run).toContain('cd native && rustc -Vv');
        expect(toolchainsStep?.run).toContain('cd desktop && rustc -Vv');
        expect(toolchainsStep?.run).toContain('profile=release');
        const rustCacheStep = native.steps.find((step) => step.uses?.startsWith('Swatinem/rust-cache@'));
        expect(rustCacheStep?.with?.['shared-key']).toBe('release-deps-v1-release-${{ steps.toolchains.outputs.triple }}');
        expect(rustCacheStep?.with?.['env-vars']).toContain('EVB_RELEASE_CACHE_FINGERPRINT');
        expect(rustCacheStep?.with?.['env-vars']).toContain('EVB_CARGO_RUSTFLAGS');
        expect(rustCacheStep?.with?.['cache-directories']).toBe('.tmp/cargo-wrapper-flags');
        expect(rustCacheStep?.env?.EVB_RELEASE_CACHE_FINGERPRINT).toContain('profile=release');
        expect(rustCacheStep?.env?.EVB_RELEASE_CACHE_FINGERPRINT).toContain('${{ steps.toolchains.outputs.triple }}');
        expect(rustCacheStep?.env?.EVB_RELEASE_CACHE_FINGERPRINT).toContain('${{ steps.toolchains.outputs.fingerprint }}');
        expect(rustCacheStep?.env?.EVB_RELEASE_CACHE_FINGERPRINT).toContain("hashFiles('scripts/lib/cargo-rustc-*')");
        expect(native.env?.EVB_WRAPPER_FLAGS_MIRROR_DIR).toBe('.tmp/cargo-wrapper-flags');
        expect(String(rustCacheStep?.with?.['cache-all-crates'])).toBe('false');
        expect(String(rustCacheStep?.with?.['save-if'])).toContain(
            "github.ref == 'refs/heads/main' && github.ref_protected && github.event_name == 'workflow_dispatch' && github.event_name != 'pull_request'",
        );
        expect(workflow.on).not.toHaveProperty('pull_request');
        expect(workflow.on).not.toHaveProperty('pull_request_target');
        expect(native.steps.some((step) => step.run?.includes('scripts/release/rehearsal/nativeDrill.ts'))).toBe(true);
        expect(native.if).toContain("github.event_name == 'workflow_dispatch' && github.ref == 'refs/heads/main'");
        expect(native.if).toContain('github.ref_protected');
        expect(native.if).toContain("needs.gate.outputs.channel == 'nightly' && github.sha == needs.gate.outputs.target_sha");
        expect(native.if).toContain("needs.gate.outputs.channel == 'stable' && needs.gate.outputs.desktop == 'native'");
        expect(native.if).toContain("needs.gate.outputs.desktop == 'rehearsal' && inputs.native_drill && inputs.dry_run");
        expect(selected.needs).toEqual(['gate', 'package', 'native_release', 'promote_native']);
        for (const producer of [native, builders]) {
            expect(producer.if).toContain("inputs.promote_run == ''");
        }
        expect(selected.steps[0]?.env?.NATIVE_RESULT).toContain('inputs.promote_run && needs.promote_native.result');
        expect(selected.steps[0]?.env?.NATIVE_ID).toContain('inputs.promote_run && needs.promote_native.outputs.artifact_id');
        expect(shipping.if).toContain("needs.gate.outputs.desktop == 'electron'");
        for (const job of [shared, selected, workflow.jobs.package_android, finalize]) {
            expect(job.if).toContain("needs.gate.outputs.complete == 'true'");
        }
        for (const name of ['Select Android packaging', 'Validate mirror credentials']) {
            expect(gate.steps.find((step) => step.name === name)?.if).toContain("steps.resolve.outputs.complete == 'true'");
        }
        expect(finalize.if).toContain('!inputs.native_drill');
        expect(finalize.needs).toContain('desktop_packages');
        expect(finalize.needs).not.toContain('package_native');
        expect(finalize.needs).not.toContain('package');
        expect(finalize.steps.find((step) => step.name === 'Download package matrix')?.with?.['artifact-ids']).toBe(
            '${{ needs.desktop_packages.outputs.ids }},${{ needs.package_android.outputs.artifact_id }}',
        );
        expect(JSON.stringify(finalize)).not.toMatch(/verifyNativeMatrix|native-build-binding|native-nightly-assets/u);
        const resolve = gate.steps.find((step) => step.name === 'Resolve and validate tag');
        expect(resolve?.env?.NATIVE_DRILL).toBe('${{ inputs.native_drill }}');
        expect(resolve?.env?.PUBLISH_NEXT).toBe('${{ inputs.publish_next }}');
        expect(resolve?.run).toContain('node scripts/release/cut-next.mjs --assert-candidate "$TARGET_SHA" "$INPUT_VERSION"');
        expect(resolve?.env?.NIGHTLY_DESKTOP).toBe('electron');
        const root = mkdtempSync(join(tmpdir(), 'native-gate-'));
        onTestFinished(() => rmSync(root, { recursive: true, force: true }));
        const output = join(root, 'output');
        const run = (patch: Record<string, string>) =>
            spawnSync(
                'bash',
                [
                    '-c',
                    `
          git() { if [[ "$1" == rev-parse ]]; then echo "$GITHUB_SHA"; fi; }
          node() { :; }
          : > "$GITHUB_OUTPUT"
          ${resolve?.run}
          cat "$GITHUB_OUTPUT"
        `,
                ],
                {
                    encoding: 'utf8',
                    env: {
                        GITHUB_EVENT_NAME: 'workflow_dispatch',
                        GITHUB_REF_PROTECTED: 'true',
                        REF: 'refs/heads/main',
                        GITHUB_SHA: '1'.repeat(40),
                        GITHUB_OUTPUT: output,
                        RUN_ID: '42',
                        NATIVE_DRILL: 'true',
                        NIGHTLY_DESKTOP: 'electron',
                        NIGHTLY_READY: 'true',
                        EVB_RELEASE_CHANNEL: 'nightly',
                        DRY_RUN: 'true',
                        INPUT_TAG: '',
                        INPUT_VERSION: '',
                        INPUT_CANDIDATE_SHA: '',
                        ...patch,
                    },
                },
            );
        expect(run({}).stdout).toContain('tag=v0.0.0-nightly.drill.42');
        expect(run({}).stdout).toContain('desktop=rehearsal');
        const live = {
            NATIVE_DRILL: 'false',
            DRY_RUN: 'false',
            INPUT_CANDIDATE_SHA: '1'.repeat(40),
            INPUT_VERSION: '0.1.632-nightly.20261220.1',
        };
        expect(run(live).stdout).toContain('desktop=electron');
        const nightly = { ...live, NATIVE_NIGHTLY: 'true', PLATFORMS: 'mac' };
        for (const platforms of ['mac', 'all']) {
            const draft = run({ ...nightly, PLATFORMS: platforms });
            expect(draft.status).toBe(0);
            expect(draft.stdout).toContain('complete=false');
            expect(draft.stdout).toContain('desktop=native');
            expect(draft.stdout).toContain('tag=native-v' + live.INPUT_VERSION);
            expect(draft.stdout).toContain('version=' + live.INPUT_VERSION);
        }
        expect(run({ ...nightly, PUBLISH_NEXT: 'true' }).status).toBe(1);
        expect(run({ ...nightly, PLATFORMS: 'unknown' }).status).toBe(1);
        const publish = { ...live, PUBLISH_NEXT: 'true' };
        const published = run(publish);
        expect(published.status).toBe(0);
        expect(published.stdout).toContain('desktop=native');
        expect(published.stdout).toContain('tag=next-v' + live.INPUT_VERSION);
        expect(published.stdout).toContain('version=' + live.INPUT_VERSION);
        for (const patch of [
            { NATIVE_DRILL: 'true' },
            { DRY_RUN: 'true' },
            { ANDROID_DRILL: 'true' },
            { INPUT_VERSION: '' },
            { INPUT_TAG: 'v1.2.3' },
            { INPUT_CANDIDATE_SHA: '' },
            { INPUT_CANDIDATE_SHA: '2'.repeat(40) },
            { EVB_RELEASE_CHANNEL: 'stable' },
            { GITHUB_REF_PROTECTED: 'false' },
            { REF: 'refs/heads/other' },
            { GITHUB_EVENT_NAME: 'push' },
            { NIGHTLY_READY: 'false' },
        ]) {
            expect(run({ ...publish, ...patch }).status, JSON.stringify(patch)).toBe(1);
            expect(run({ ...nightly, ...patch }).status, JSON.stringify(patch)).toBe(1);
        }
        expect(run({ ...live, NIGHTLY_DESKTOP: 'native' }).status).toBe(1);
        expect(run({ ANDROID_DRILL: 'true' }).status).toBe(1);
        expect(run({ INPUT_VERSION: live.INPUT_VERSION }).status).toBe(1);
        expect(run({ ...live, NIGHTLY_DESKTOP: 'unknown' }).status).toBe(1);
        expect(run({ NATIVE_DRILL: 'false', NIGHTLY_DESKTOP: 'native', EVB_RELEASE_CHANNEL: 'stable' }).stdout).toContain(
            'desktop=electron',
        );
        expect(run({ NATIVE_DRILL: 'false', NIGHTLY_DESKTOP: 'native' }).stdout).toContain('desktop=electron');
        for (const patch of [
            { EVB_RELEASE_CHANNEL: 'stable' },
            { DRY_RUN: 'false' },
            { GITHUB_REF_PROTECTED: 'false' },
            { GITHUB_EVENT_NAME: 'push' },
            { REF: 'refs/heads/other' },
            { INPUT_CANDIDATE_SHA: '2'.repeat(40) },
        ]) {
            expect(run(patch).status).toBe(1);
        }
        expect(run({ EVB_RELEASE_CHANNEL: 'stable', NATIVE_DRILL: 'false' }).stdout).toContain('tag=v0.0.0-drill.42');

        // A stable release selects its desktop app. A native dry run packages the
        // version an installed app is offered and never reaches publication.
        expect(workflow.on.workflow_dispatch.inputs.desktop).toMatchObject({ default: 'electron', options: ['electron', 'native'] });
        const stable = {
            EVB_RELEASE_CHANNEL: 'stable',
            GITHUB_REF: 'refs/heads/main',
            NATIVE_DRILL: 'false',
            STABLE_DESKTOP: 'native',
            INPUT_VERSION: '1.2.4',
        };
        const contract = gate.steps.find((step) => step.name === 'Require compatible Mac builders for a new Stable package');
        expect(gate.steps.findIndex((step) => step.id === 'published')).toBeLessThan(gate.steps.findIndex((step) => step === contract));
        expect(contract?.if).toBe(
            "${{ steps.published.outputs.public != 'true' && steps.resolve.outputs.channel == 'stable' && steps.resolve.outputs.desktop == 'native' }}",
        );
        expect(resolve?.run).not.toContain('mac-release-parts.mjs');
        const publicationCheck = gate.steps.find((step) => step.id === 'published');
        writeFileSync(output, '');
        const resume = spawnSync(
            'bash',
            [
                '-c',
                `gh() { echo '{"isDraft":false,"isPrerelease":false}'; }
${publicationCheck?.run}`,
            ],
            {
                encoding: 'utf8',
                env: { ...process.env, EVB_RELEASE_CHANNEL: 'stable', TAG: 'v0.2.1', GITHUB_OUTPUT: output },
            },
        );
        expect(resume.status, resume.stderr).toBe(0);
        expect(readFileSync(output, 'utf8').trim()).toBe('public=true');
        expect(builders.if).toContain("needs.gate.outputs.public_release != 'true'");
        const mismatch = spawnSync('bash', ['-c', 'git() { return 1; }\n' + contract?.run], { encoding: 'utf8' });
        expect(mismatch.status).toBe(1);
        expect(mismatch.stdout).toContain('lacks the current Mac split-build contract');
        const outputs = (patch: Record<string, string>) => {
            const { status, stdout } = run({ ...stable, ...patch });
            return status === 0
                ? stdout
                      .split('\n')
                      .filter((line) => /^(?:desktop|complete|tag|version|drill)=/u.test(line))
                      .join(' ')
                : 'refused';
        };
        const promotion = { DRY_RUN: 'false', PROMOTE_RUN: '42', INPUT_CANDIDATE_SHA: '1'.repeat(40) };
        expect(outputs(promotion)).toBe('desktop=native complete=true tag=v1.2.4 version=1.2.4 drill=false');
        for (const patch of [
            { DRY_RUN: 'true' },
            { PROMOTE_RUN: '42/1' },
            { MAC_COMMON: 'v0.2.2' },
            { STABLE_DESKTOP: 'electron' },
            { INPUT_CANDIDATE_SHA: '' },
            { PAIRED_STABLE: 'true' },
            { EVB_RELEASE_CHANNEL: 'nightly' },
            { GITHUB_REF_PROTECTED: 'false' },
        ]) {
            expect(outputs({ ...promotion, ...patch }), JSON.stringify(patch)).toBe('refused');
        }
        const pair = { PAIRED_STABLE: 'true', INPUT_CANDIDATE_SHA: '1'.repeat(40) };
        for (const version of ['0.1.1000', '0.2.0']) {
            expect(outputs({ ...pair, INPUT_VERSION: version })).toContain('version=' + version);
        }
        expect(outputs(pair)).toBe('desktop=native complete=false tag=v0.0.0-drill.42 version=1.2.4 drill=true');
        for (const patch of [
            { DRY_RUN: 'false' },
            { STABLE_DESKTOP: 'electron' },
            { MAC_COMMON: 'v0.2.2' },
            { INPUT_CANDIDATE_SHA: '2'.repeat(40) },
            { INPUT_VERSION: '0.0.1000' },
            { INPUT_VERSION: '0.1.998' },
            { INPUT_VERSION: '0.1.999' },
            { INPUT_CANDIDATE_SHA: '' },
            { GITHUB_REF_PROTECTED: 'false' },
            { EVB_RELEASE_CHANNEL: 'nightly' },
        ]) {
            expect(outputs({ ...pair, ...patch }), JSON.stringify(patch)).toBe('refused');
        }
        const jobs = cast<{ jobs: Record<string, IJob> }>(parseYaml(source)).jobs;
        for (const id of ['package_native', 'build_mac_parts', 'package_mac_stable', 'check_mac_stable', 'native_release']) {
            const normal = jobs[id]!;
            const low = jobs['low_' + id]!;
            expect(low.steps).toEqual(normal.steps);
            expect(low.permissions).toEqual(normal.permissions);
            expect(low.strategy).toEqual(normal.strategy);
            expect(low.environment).toBe(id.startsWith('package_') ? 'release' : undefined);
            expect(low.needs).toEqual(normal.needs?.map((key) => (key === 'gate' ? key : 'low_' + key)));
            expect(low.env).toEqual({ ...normal.env, JOB_PREFIX: 'low_', EVB_RELEASE_VERSION: '0.1.999' });
            if (normal.needs?.length === 1) {
                expect(low.if).toContain('inputs.paired_stable');
                expect(low.if).toContain('github.ref_protected');
            }
        }
        expect(packages?.with?.name).toContain('${{ env.JOB_PREFIX }}${{ github.run_attempt }}');
        expect(nativeRelease.steps.find((step) => step.id === 'upload')?.with?.name).toContain('${{ env.EVB_RELEASE_VERSION }}');
        expect(outputs({})).toBe('desktop=native complete=false tag=v0.0.0-drill.42 version=1.2.4 drill=true');
        expect(outputs({ MAC_COMMON: 'v1.2.3' })).toBe('desktop=native complete=false tag=v0.0.0-drill.42 version=1.2.4 drill=true');
        expect(outputs({ MAC_COMMON: 'v1.2.3', DRY_RUN: 'false', INPUT_CANDIDATE_SHA: '1'.repeat(40) })).toBe('refused');
        expect(outputs({ MAC_COMMON: 'v1.2.3', STABLE_DESKTOP: 'electron' })).toBe('refused');
        expect(outputs({ MAC_COMMON: 'latest' })).toBe('refused');
        expect(outputs({ DRY_RUN: 'false', INPUT_CANDIDATE_SHA: '1'.repeat(40) })).toBe(
            'desktop=native complete=true tag=v1.2.4 version=1.2.4 drill=false',
        );
        expect(outputs({ DRY_RUN: 'false', INPUT_CANDIDATE_SHA: '1'.repeat(40), STABLE_DESKTOP: 'electron' })).toBe(
            'desktop=electron complete=true tag=v1.2.4 version=1.2.4 drill=false',
        );
        for (const patch of [
            { INPUT_VERSION: '' },
            { INPUT_VERSION: '1.2.4-nightly.20261225.1' },
            { ANDROID_DRILL: 'true' },
            { STABLE_DESKTOP: 'other' },
            { EVB_RELEASE_CHANNEL: 'nightly' },
            { NATIVE_DRILL: 'true' },
            { PUBLISH_NEXT: 'true' },
            { REF: 'refs/heads/other' },
            { GITHUB_REF_PROTECTED: 'false' },
        ]) {
            expect(outputs(patch), JSON.stringify(patch)).toBe('refused');
        }
        expect(nativeRelease.needs).toEqual(['gate', 'package_native', 'package_mac_stable', 'check_mac_stable']);
        expect(nativeRelease.permissions).toEqual({ actions: 'read', contents: 'read' });
        expect(nativeRelease.if).toContain("needs.gate.outputs.channel == 'stable' && needs.gate.outputs.desktop == 'native'");
        expect(JSON.stringify(nativeRelease)).not.toMatch(/MIRROR_|secrets\.|gh release|git\/refs/u);

        const ids = { mac_arm64: '10', win_x64: '11', win_arm64: '12', linux_x64: '13', linux_arm64: '14' };
        expect(native.if).toContain("inputs.stable_mac_common == ''");
        expect(nativeRelease.if).toContain(
            "inputs.dry_run && needs.gate.outputs.drill == 'true' && needs.package_native.result == 'skipped'",
        );
        const selectLegs = (common: string, mac: string, matrix: Record<string, string>) => {
            writeFileSync(output, '');
            const result = spawnSync('bash', ['-ec', nativeRelease.steps.find((step) => step.id === 'select')?.run ?? ''], {
                encoding: 'utf8',
                env: {
                    PATH: process.env.PATH ?? '',
                    GITHUB_OUTPUT: output,
                    EVB_STABLE_MAC_COMMON: common,
                    MAC_ID: mac,
                    MATRIX: JSON.stringify(matrix),
                },
            });
            return result.status === 0 ? readFileSync(output, 'utf8').trim() : 'failed';
        };
        expect(selectLegs('v1.2.3', '10', {})).toBe('ids=10');
        expect(selectLegs('v1.2.3', '', ids)).toBe('failed');
        expect(selectLegs('', '10', {})).toBe('failed');
        expect(selectLegs('', '10', ids)).toBe('ids=10,11,12,13,14');
        expect(selectLegs('', '11', ids)).toBe('failed');
        const select = (desktop: string, electron: string, matrix = ids, nativeId = '') => {
            writeFileSync(output, '');
            const result = spawnSync('bash', ['-c', selected.steps[0]?.run ?? ''], {
                encoding: 'utf8',
                env: {
                    PATH: process.env.PATH ?? '',
                    GITHUB_OUTPUT: output,
                    DESKTOP: desktop,
                    ELECTRON_RESULT: electron,
                    MATRIX: JSON.stringify(matrix),
                    NATIVE_RESULT: nativeId ? 'success' : 'skipped',
                    NATIVE_ID: nativeId,
                },
            });
            return result.status === 0 ? readFileSync(output, 'utf8').trim() : 'failed';
        };
        expect(select('electron', 'success')).toBe('ids=10,11,12,13,14');
        expect(select('electron', 'success', { ...ids, win_x64: '12' })).toBe('failed');
        expect(select('electron', 'success', { ...ids, linux_x64: '' })).toBe('failed');
        expect(select('electron', 'failure')).toBe('failed');
        expect(select('native', 'success')).toBe('failed');
        expect(select('native', 'skipped', ids, '20')).toBe('ids=20');
        expect(select('rehearsal', 'success')).toBe('failed');
    });

    it.skipIf(process.platform === 'win32')('keeps drill draft targets separate from verified release tags', () => {
        const source = readFileSync('.github/workflows/release.yml', 'utf8');
        const workflow = cast<{ jobs: { finalize: { steps: IWorkflowStep[] } } }>(parseYaml(source));
        const step = workflow.jobs.finalize.steps.find((item) => item.name?.startsWith('Create or reuse draft release'));
        const createDraft = (drill: boolean) => {
            const result = spawnSync(
                'bash',
                [
                    '-c',
                    `
                gh() { [[ "$2" != view ]] || return 1; printf '%s\\n' "$@"; }
                node() { :; }
                ${step?.run}
            `,
                ],
                {
                    encoding: 'utf8',
                    env: { DRILL: String(drill), TAG: drill ? 'v0.0.0-drill.42' : 'v1.2.3', TARGET_SHA: 'tested-commit' },
                },
            );
            expect(result.status, result.stderr).toBe(0);
            return result.stdout.trim().split('\n');
        };
        const drill = createDraft(true);
        expect(drill).toContain('--prerelease');
        expect(drill[drill.indexOf('--target') + 1]).toBe('main');
        expect(drill.join(' ')).toContain('tested-commit');
        const production = createDraft(false);
        expect(production).toContain('--verify-tag');
        expect(production).not.toContain('--target');
    });

    it.skipIf(process.platform === 'win32')('refuses to reuse public or wrong-channel drafts before touching release assets', () => {
        const source = readFileSync('.github/workflows/release.yml', 'utf8');
        const workflow = cast<{ jobs: { finalize: { steps: IWorkflowStep[] } } }>(parseYaml(source));
        const step = workflow.jobs.finalize.steps.find((item) => item.name === 'Create or reuse draft release');
        const reuse = (channel: string, drill: boolean, draft: boolean, prerelease: boolean) =>
            spawnSync(
                'bash',
                [
                    '-c',
                    `
                gh() { [[ "$2" == view ]] || return 2; printf '%s\n' "$FIXTURE"; }
                ${step?.run}
            `,
                ],
                {
                    encoding: 'utf8',
                    env: {
                        PATH: process.env.PATH ?? '',
                        EVB_RELEASE_CHANNEL: channel,
                        DRILL: String(drill),
                        TAG: 'fixture-tag',
                        FIXTURE: JSON.stringify({ isDraft: draft, isPrerelease: prerelease }),
                    },
                },
            ).status;
        expect(reuse('stable', false, true, false)).toBe(0);
        expect(reuse('nightly', false, true, true)).toBe(0);
        expect(reuse('stable', true, true, true)).toBe(0);
        expect(reuse('nightly', true, true, true)).toBe(0);
        expect(reuse('stable', false, true, true)).toBe(1);
        expect(reuse('nightly', false, true, false)).toBe(1);
        expect(reuse('stable', true, true, false)).toBe(1);
        expect(reuse('nightly', true, false, true)).toBe(1);
    });

    it('fails closed instead of rebuilding when an all-gates receipt is stale', () => {
        expect(() =>
            runLocalReleaseChecks({
                env: {
                    CI: 'true',
                    EVB_RELEASE_BUILD_RECEIPT: '/tmp/stale-release-build-receipt.json',
                    EVB_RELEASE_VERIFY_REUSE_BUILD_RECEIPT: '1',
                },
                stderr: { write: () => {} },
                validateBuildReceipt: () => ({
                    reason: 'outputs-changed',
                    valid: false,
                }),
            }),
        ).toThrow('Cannot reuse strict-build receipt /tmp/stale-release-build-receipt.json: outputs-changed');
    });

    it('requires explicit acknowledgement before release verification skips gates', () => {
        expect(
            isReleaseVerifySkipAcknowledged({
                argv: [],
                env: {},
            }),
        ).toBe(false);
        expect(
            isReleaseVerifySkipAcknowledged({
                argv: ['--allow-skip'],
                env: {},
            }),
        ).toBe(true);
        expect(
            isReleaseVerifySkipAcknowledged({
                argv: [],
                env: { EVB_RELEASE_VERIFY_SKIP_ACK: '1' },
            }),
        ).toBe(true);
        expect(() => assertReleaseVerifySkipAcknowledged(['check:electron:install'], { allowSkip: false })).toThrow(
            /without explicit acknowledgement/u,
        );
        expect(() =>
            runLocalReleaseChecks({
                runCommand: () => {},
                skipList: 'check:electron:install',
                stderr: { write: () => {} },
            }),
        ).toThrow(/EVB_RELEASE_VERIFY_SKIP was set without explicit acknowledgement/u);
    });

    it('fails standalone release verification when the worktree snapshot changes', () => {
        expect(() =>
            assertReleaseVerifyDidNotMutateWorktree(
                {
                    stagedDiff: '',
                    trackedDiff: '',
                    untrackedFiles: [],
                },
                {
                    stagedDiff: '',
                    trackedDiff: 'diff --git a/package.json b/package.json',
                    untrackedFiles: [],
                },
            ),
        ).toThrow('tracked diff');
    });

    it('lets either macOS job prove a Mac Nightly because both run the same Clippy and tests', () => {
        interface IDesktopJob {
            name: string;
            env: Record<string, string>;
            steps: Array<IWorkflowStep & { env?: Record<string, string> }>;
        }
        const step = (file: string, id: string, name: string) => {
            const job = cast<{ jobs: Record<string, IDesktopJob> }>(parseYaml(readFileSync(`.github/workflows/${file}`, 'utf8'))).jobs[id];
            const found = job?.steps.find((item) => item.name === name);
            const commands = (found?.run ?? '')
                .replaceAll('"${pkg_args[@]}"', '--workspace')
                .split('\n')
                .map((line) => line.trim().replace(/ \|\| failed=1$/u, ''))
                .filter((line) => /^cargo (?:build|clippy|test) /u.test(line));
            return { commands, env: found?.env };
        };
        for (const name of ['Clippy', 'Tests']) {
            const breakpoint = step('platform-breakpoint.yml', 'macos_desktop_native', name);
            const push = step('ci.yml', 'desktop_native', name);
            expect(breakpoint.commands).not.toEqual([]);
            expect(push.commands).toEqual(expect.arrayContaining(breakpoint.commands));
            // The gate reads this list in the push job's log.
            expect(push.env).toHaveProperty('DESKTOP_CRATES');
        }
        const gate = readFileSync('scripts/release/cut-next.mjs', 'utf8');
        expect(gate).toContain(`'${getLaneById('desktop_native_macos').matrix?.label}'`);
    });

    it('keeps ZIP generation for signed macOS arm64 builds with updater metadata', () => {
        expect(
            getPackagingArgs(
                {
                    arch: 'arm64',
                    expectsUpdaterMetadata: true,
                    platform: 'mac',
                },
                {
                    CSC_KEY_PASSWORD: 'password',
                    CSC_LINK: 'certificate',
                },
            ),
        ).toEqual(['exec', 'electron-builder', '--publish', 'never', '--mac', '--arm64']);
    });

    it('keeps setup-ci-env WASM cache shared between CI and release and saves pnpm toolchain before store restore', () => {
        const setupSource = readFileSync(resolve(process.cwd(), '.github/actions/setup-ci-env/action.yml'), 'utf8');
        const setupAction = cast<{
            runs: {
                steps: Array<{
                    id?: string;
                    if?: string;
                    name?: string;
                    run?: string;
                    uses?: string;
                    with?: Record<string, string>;
                }>;
            };
        }>(parseYaml(setupSource));
        const steps = setupAction.runs.steps;

        const wasmCache = steps.find((step) => step.id === 'wasm-cache');
        const wasmOracleCache = steps.find((step) => step.id === 'wasm-simd-oracle-cache');
        expect(wasmCache?.uses).toContain('actions/cache/restore@');
        expect(wasmCache?.with?.key).not.toContain('simd-oracle');
        expect(wasmCache?.with?.path).not.toContain('.tmp/wasm-tests');
        expect(wasmOracleCache?.with?.path).toBe('.tmp/wasm-tests');
        expect(wasmOracleCache?.if).toContain("inputs.scan-simd-oracle == 'true'");

        const saveToolchainIndex = steps.findIndex((step) => step.name === 'Save the pinned pnpm installation on main');
        const locateStoreStep = steps.find((step) => step.id === 'pnpm-store');
        const restoreStoreIndex = steps.findIndex((step) => step.id === 'pnpm-store-cache');
        const pruneStoreStep = steps.find((step) => step.name === 'Prune unreferenced packages from the pnpm store on main');
        const storeReadyStep = steps.find((step) => step.id === 'pnpm-store-ready');
        const saveStoreStep = steps.find((step) => step.name === 'Save the pnpm store on main');
        expect(saveToolchainIndex).toBeGreaterThan(-1);
        expect(restoreStoreIndex).toBeGreaterThan(saveToolchainIndex);
        expect(locateStoreStep?.run).toContain('if [ "$RUNNER_OS" != Windows ]; then');
        expect(locateStoreStep?.run).toContain('npm_config_store_dir=');
        expect(steps[restoreStoreIndex]?.with?.key).toContain('pnpm-store-v2-');
        expect(pruneStoreStep?.if).toContain("runner.os == 'Linux'");
        expect(storeReadyStep?.run).toContain('hasRegularFile(filesDir)');
        expect(saveStoreStep?.if).toContain("steps.pnpm-store-ready.outputs.populated == 'true'");
    });

    it('keeps release workflow lean finalization, tag cache cleanup, macOS notarization join, and protected cut-release dispatch', () => {
        const releaseSource = readFileSync(resolve(process.cwd(), '.github/workflows/release.yml'), 'utf8');
        const releaseWorkflow = cast<{
            'run-name'?: string;
            jobs: {
                cleanup_tag_caches: { steps: IWorkflowStep[] };
                finalize: {
                    env?: Record<string, string>;
                    permissions?: Record<string, string>;
                    steps: Array<IWorkflowStep & { id?: string; uses?: string; with?: Record<string, unknown> }>;
                };
                gate: { steps: Array<IWorkflowStep & { with?: Record<string, string> }> };
                package: {
                    needs?: string[];
                    permissions?: Record<string, string>;
                    steps: Array<IWorkflowStep & { id?: string; uses?: string; with?: Record<string, unknown> }>;
                };
                prepare_shared: {
                    steps: Array<IWorkflowStep & { id?: string; uses?: string; with?: Record<string, unknown> }>;
                };
            };
        }>(parseYaml(releaseSource));

        expect(releaseWorkflow['run-name']).toBe(
            "${{ inputs.native_nightly && 'Native Nightly' || inputs.publish_next && 'Next' || inputs.channel == 'nightly' && 'Nightly' || 'Release' }}${{ inputs.dry_run && ' drill' || '' }} ${{ inputs.tag || (inputs.version && format('v{0}', inputs.version)) || github.ref_name }}",
        );

        const gateCheckout = releaseWorkflow.jobs.gate.steps[0];
        expect(gateCheckout?.with?.filter).toBe('blob:none');
        expect(releaseWorkflow.jobs.gate.steps.some((step) => step.name === 'Require exact-SHA push CI verdict')).toBe(false);

        // prepare_shared builds desktop-only renderer and defers Sentry upload
        // until after release-shared-build.tar is uploaded.
        const prepareSharedSteps = releaseWorkflow.jobs.prepare_shared.steps;
        const buildSharedStep = prepareSharedSteps.find((step) => step.name === 'Build shared renderer and Electron bundles');
        expect(buildSharedStep?.env?.EVB_DESKTOP_ONLY_BUILD).toBe('1');
        expect(buildSharedStep?.env?.EVB_SENTRY_SOURCEMAPS_STAGE_DIR).toBe('.tmp/sentry-renderer-maps');
        const injectDebugIdsIdx = prepareSharedSteps.findIndex((step) => step.name === 'Inject Sentry Debug IDs');
        const uploadSharedIdx = prepareSharedSteps.findIndex((step) => step.name === 'Upload shared build');
        const uploadSentryIdx = prepareSharedSteps.findIndex((step) => step.name === 'Upload Sentry source maps');
        expect(injectDebugIdsIdx).toBeGreaterThan(-1);
        expect(uploadSharedIdx).toBeGreaterThan(injectDebugIdsIdx);
        expect(uploadSentryIdx).toBeGreaterThan(uploadSharedIdx);
        expect(prepareSharedSteps[injectDebugIdsIdx]?.run).toContain('--inject-only');
        expect(prepareSharedSteps[uploadSentryIdx]?.run).toContain('--upload-only');

        // Zero-pnpm finalize: plain setup-node, full ancestry checkout, no tsx, and
        // concurrent GitHub draft + S3 mirror staging before atomic promotion.
        expect(releaseWorkflow.jobs.finalize.env?.TSX_TSCONFIG_PATH).toBeUndefined();
        expect(releaseWorkflow.jobs.finalize.permissions).toMatchObject({
            actions: 'read',
            contents: 'write',
        });
        const finalizeCheckout = releaseWorkflow.jobs.finalize.steps[0];
        expect(finalizeCheckout?.with?.['fetch-depth']).toBe(0);
        const finalizeSetup = releaseWorkflow.jobs.finalize.steps.find((step) => step.name === 'Setup finalize environment');
        expect(finalizeSetup?.uses).toMatch(/^actions\/setup-node@[0-9a-f]{40}$/u);
        const legacyFinalizeSetup = releaseWorkflow.jobs.finalize.steps.find((step) => step.uses === './.github/actions/setup-ci-env');
        expect(legacyFinalizeSetup?.if).toBe("steps.finalize_caps.outputs.zero_dep != 'true'");

        const finalizeSteps = releaseWorkflow.jobs.finalize.steps;
        const verdictStartIdx = finalizeSteps.findIndex((step) => step.name === 'Start exact-SHA push CI verdict lookup');
        const validateIdx = finalizeSteps.findIndex((step) => step.name === 'Validate final updater artifacts');
        const verdictIdx = finalizeSteps.findIndex((step) => step.name === 'Require exact-SHA push CI verdict before publication');
        const createTagIdx = finalizeSteps.findIndex((step) => step.name === 'Create release tag for the verified candidate');
        const checksumsIdx = finalizeSteps.findIndex((step) => step.name === 'Generate and verify checksums');
        const createDraftIdx = finalizeSteps.findIndex((step) => step.name === 'Create or reuse draft release');
        const mirrorStartIdx = finalizeSteps.findIndex((step) => step.name === 'Start mirror staging');
        const uploadAssetsIdx = finalizeSteps.findIndex((step) => step.name === 'Upload immutable assets to draft release');
        const attestIdx = finalizeSteps.findIndex((step) => step.name === 'Attest final release assets');
        const mirrorWaitIdx = finalizeSteps.findIndex((step) => step.name === 'Wait for mirror staging');
        const androidProbeIdx = finalizeSteps.findIndex((step) => step.name === 'Probe staged Android CAS over public HTTP');
        const promoteIdx = finalizeSteps.findIndex((step) => step.name === 'Promote real release draft');
        const activateIdx = finalizeSteps.findIndex((step) => step.name === 'Activate mirror transaction');
        expect(verdictStartIdx).toBeGreaterThan(-1);
        expect(validateIdx).toBeGreaterThan(verdictStartIdx);
        expect(verdictIdx).toBeGreaterThan(validateIdx);
        expect(finalizeSteps[verdictIdx + 1]?.id).toBe('stable_witness');
        expect(finalizeSteps[verdictIdx + 2]?.id).toBe('frontier');
        expect(createTagIdx).toBe(verdictIdx + 3);
        expect(checksumsIdx).toBeGreaterThan(createTagIdx);
        expect(createDraftIdx).toBeGreaterThan(checksumsIdx);
        expect(mirrorStartIdx).toBeGreaterThan(createDraftIdx);
        expect(uploadAssetsIdx).toBeGreaterThan(mirrorStartIdx);
        expect(attestIdx).toBeGreaterThan(uploadAssetsIdx);
        expect(mirrorWaitIdx).toBeGreaterThan(attestIdx);
        expect(androidProbeIdx).toBeGreaterThan(mirrorWaitIdx);
        expect(finalizeSteps[androidProbeIdx]?.if).toContain("needs.gate.outputs.android == 'true'");
        expect(finalizeSteps[androidProbeIdx]?.if).toContain("needs.gate.outputs.drill != 'true'");
        expect(promoteIdx).toBeGreaterThan(androidProbeIdx);
        expect(activateIdx).toBeGreaterThan(promoteIdx);
        expect(finalizeSteps[verdictStartIdx]?.if).toBe(
            "${{ needs.desktop_packages.result == 'success' || needs.gate.outputs.public_release == 'true' }}",
        );
        expect(finalizeSteps[verdictStartIdx]?.run).toContain('wait-for-exact-sha-ci.mjs');
        expect(finalizeSteps[checksumsIdx]?.run).toContain('release-checksums.mjs generate artifacts --verify');
        expect(finalizeSteps[mirrorStartIdx]?.run).toContain('--stage');
        expect(finalizeSteps[activateIdx]?.run).toContain('--activate-only --transaction');
        expect(finalizeSteps[createTagIdx]?.if).toBe(
            "${{ steps.resume_nightly.outputs.public != 'true' && inputs.candidate_sha != '' && needs.desktop_packages.result == 'success' && needs.gate.outputs.drill != 'true' }}",
        );
        expect(finalizeSteps[createTagIdx]?.run).toContain('repos/${GITHUB_REPOSITORY}/git/refs');

        const cleanupRun = releaseWorkflow.jobs.cleanup_tag_caches.steps[0]?.run ?? '';
        expect(cleanupRun).toContain('refs/heads/$REF');

        expect(releaseWorkflow.jobs.package.needs).toEqual(['gate']);
        expect(releaseWorkflow.jobs.package.permissions).toEqual({
            actions: 'read',
            attestations: 'read',
            contents: 'read',
        });

        const packageSteps = releaseWorkflow.jobs.package.steps;
        const expectedPackagePrefix = [
            'Checkout',
            'Setup release environment',
            'Set application version from release tag',
            'Identify macOS PDF print dialog cache key',
            'Cache macOS PDF print dialog helper',
            'Build macOS PDF print dialog helper',
            'Cache native tools',
            'Build native tools',
            'Upload strict build log on failure',
            'Wait for shared build',
            'Download shared build',
            'Verify and restore shared build',
        ];
        expect(packageSteps.slice(0, expectedPackagePrefix.length).map((step) => step.name)).toEqual(expectedPackagePrefix);

        const configureMacSigningIdx = packageSteps.findIndex((step) => step.name === 'Configure optional macOS signing and notarization');
        expect(configureMacSigningIdx).toBe(expectedPackagePrefix.length);

        const linuxPackageStep = packageSteps.find((step) => step.name === 'Package installer (Linux)');
        expect(linuxPackageStep?.env?.XZ_OPT).toBe("${{ matrix.arch == 'x64' && '-T0 --x86 --lzma2=preset=7' || '-T0 -7' }}");
        const winPackageStep = packageSteps.find((step) => step.name === 'Package installer (Windows)');
        expect(winPackageStep?.env?.ELECTRON_BUILDER_COMPRESSION_LEVEL).toBe('5');
        expect(packageSteps.some((step) => step.name === 'Verify packaged startup')).toBe(false);

        const waitSharedStep = packageSteps.find((step) => step.name === 'Wait for shared build');
        expect(waitSharedStep?.id).toBe('shared-build');
        expect(waitSharedStep?.run).toContain('wait-for-shared-build.mjs');
        expect(waitSharedStep?.env).toMatchObject({
            GH_TOKEN: '${{ github.token }}',
            GITHUB_REPOSITORY: '${{ github.repository }}',
            GITHUB_RUN_ATTEMPT: '${{ github.run_attempt }}',
            GITHUB_RUN_ID: '${{ github.run_id }}',
        });

        const downloadSharedStep = packageSteps.find((step) => step.name === 'Download shared build');
        expect(downloadSharedStep?.with).toEqual({
            'artifact-ids': '${{ steps.shared-build.outputs.artifact_id }}',
            'github-token': '${{ github.token }}',
        });

        const recordBindingStep = packageSteps.find((step) => step.name === 'Record verified shared build binding');
        expect(recordBindingStep?.env).toMatchObject({
            BINDING_ATTEMPT: '${{ steps.shared-build.outputs.attempt }}',
            BINDING_SHA256: '${{ steps.shared-build.outputs.sha256 }}',
        });
        const verifyStoreStep = finalizeSteps.find((step) => step.name === 'Verify shared Store inputs before publication');
        expect(verifyStoreStep?.env).toMatchObject({
            PREPARE_SHARED_RESULT: '${{ needs.prepare_shared.result }}',
        });
        expect(verifyStoreStep?.run).toContain('shared-build-binding-');

        const startNotarizeIdx = packageSteps.findIndex((step) => step.name === 'Start macOS DMG notarization and stapling');
        const appSmokeIdx = packageSteps.findIndex((step) => step.name === 'Verify packaged macOS arm64 core PDF journey');
        const waitNotarizeIdx = packageSteps.findIndex((step) => step.name === 'Wait for macOS DMG notarization');
        const dmgVerifyIdx = packageSteps.findIndex((step) => step.name === 'Verify macOS DMG signature and staple');
        const launchServicesIdx = packageSteps.findIndex((step) => step.name === 'Verify signed bundle through LaunchServices');
        expect(startNotarizeIdx).toBeGreaterThan(-1);
        expect(appSmokeIdx).toBeGreaterThan(startNotarizeIdx);
        expect(waitNotarizeIdx).toBeGreaterThan(appSmokeIdx);
        expect(dmgVerifyIdx).toBeGreaterThan(waitNotarizeIdx);
        expect(launchServicesIdx).toBeGreaterThan(dmgVerifyIdx);

        const cutSource = readFileSync(resolve(process.cwd(), '.github/workflows/cut-release.yml'), 'utf8');
        const cutWorkflow = cast<{
            permissions?: Record<string, string>;
            jobs: { cut: { environment?: unknown; steps: IWorkflowStep[] } };
        }>(parseYaml(cutSource));
        expect(cutWorkflow.permissions).toEqual({
            actions: 'write',
            contents: 'read',
        });
        expect(cutWorkflow.jobs.cut.environment).toBeUndefined();
        expect(cutWorkflow.jobs.cut.steps.some((step) => (step.run ?? '').includes('refs/heads/main'))).toBe(true);
        expect(cutWorkflow.jobs.cut.steps.some((step) => (step.run ?? '').includes('--candidate --plan-json'))).toBe(true);
        expect(cutWorkflow.jobs.cut.steps.some((step) => (step.run ?? '').includes('gh workflow run release.yml'))).toBe(true);
        expect(cutWorkflow.jobs.cut.steps.some((step) => (step.run ?? '').includes('git/refs'))).toBe(false);
    });

    it('requires the complete read-only installed-update matrix beside paired attestation', () => {
        interface IJob {
            needs?: string[];
            if?: string;
            environment?: string;
            permissions?: Record<string, string>;
            'timeout-minutes'?: number;
            strategy?: { 'fail-fast': boolean; matrix: { include: Array<{ system: string; os: string; suffix: string }> } };
            steps: Array<IWorkflowStep & { uses?: string; id?: string; with?: Record<string, unknown> }>;
        }
        const jobs = cast<{ jobs: Record<string, IJob> }>(parseYaml(readFileSync('.github/workflows/release.yml', 'utf8'))).jobs;
        const installed = jobs.installed_update;
        expect(installed?.needs).toEqual(jobs.attest_pair?.needs);
        expect(installed?.if).toEqual(jobs.low_package_native?.if);
        expect(installed?.if).toContain('inputs.paired_stable');
        expect(installed?.permissions).toEqual({ actions: 'read', contents: 'read' });
        expect(installed?.environment).toBeUndefined();
        expect(installed?.['timeout-minutes']).toBe(75);
        expect(installed?.strategy).toEqual({
            'fail-fast': false,
            matrix: {
                include: [
                    { system: 'mac-arm64', os: 'macos-15', suffix: 'arm64.dmg' },
                    { system: 'win-x64', os: 'windows-2022', suffix: 'x64-setup.exe' },
                    { system: 'win-arm64', os: 'windows-11-arm', suffix: 'arm64-setup.exe' },
                    { system: 'linux-x64', os: 'ubuntu-22.04', suffix: 'amd64.deb' },
                    { system: 'linux-arm64', os: 'ubuntu-22.04-arm', suffix: 'arm64.deb' },
                ],
            },
        });
        expect(JSON.stringify(installed)).not.toContain('secrets.');
        expect(installed?.steps[0]?.with).toEqual({
            ref: '${{ needs.gate.outputs.target_sha }}',
            'persist-credentials': false,
        });
        const inputs = installed?.steps.find((step) => step.id === 'inputs');
        expect(inputs?.env).toEqual({
            GH_TOKEN: '${{ github.token }}',
            OUTGOING_ID: '${{ needs.low_native_release.outputs.artifact_id }}',
            OUTGOING_DIGEST: '${{ needs.low_native_release.outputs.archive_digest }}',
            INCOMING_ID: '${{ needs.native_release.outputs.artifact_id }}',
            INCOMING_DIGEST: '${{ needs.native_release.outputs.archive_digest }}',
        });
        expect(inputs?.run).toContain('scripts/release/rehearsal/installedInputs.py');
        const check = installed?.steps.find((step) => step.name === 'Check installed updates on a fresh account');
        expect(check?.env?.GH_TOKEN).toBeUndefined();
        expect(check?.env?.GITHUB_TOKEN).toBeUndefined();
        expect(check?.env).toMatchObject({
            OUTGOING_VERSION: '${{ steps.inputs.outputs.outgoing }}',
            PUBLIC_VERSION: '${{ steps.inputs.outputs.public }}',
        });
        expect(check?.run).toContain('scripts/release/rehearsal/installedUpdate.mjs');
        expect(check?.run).not.toMatch(/\b\d+\.\d+\.\d+\b/u);
        expect(installed?.steps.at(-1)?.with).toEqual({
            name: 'installed-update-${{ matrix.system }}-${{ github.run_attempt }}',
            path: 'evidence/${{ matrix.system }}.json',
            'if-no-files-found': 'error',
            'retention-days': 7,
        });
        expect(installed?.steps.at(-1)?.if).toBeUndefined();
        expect(jobs.promote_native?.steps.some((step) => step.run === 'bash scripts/release/paired-stable.sh promote')).toBe(true);
    });

    it('pins the shared build to its producer digest and attests it once with the final release assets', () => {
        interface IJob {
            needs?: string | string[];
            outputs?: Record<string, string>;
            permissions?: Record<string, string>;
            steps: Array<IWorkflowStep & { id?: string; uses?: string; with?: Record<string, unknown> }>;
        }
        const releaseWorkflow = cast<{ jobs: Record<string, IJob> }>(
            parseYaml(readFileSync(resolve(process.cwd(), '.github/workflows/release.yml'), 'utf8')),
        );
        const { prepare_shared: prepareShared, package: packageJob, package_android: packageAndroid, finalize } = releaseWorkflow.jobs;
        expect(prepareShared?.permissions).toEqual({ contents: 'read' });
        expect(prepareShared?.outputs).toMatchObject({
            artifact_id: '${{ steps.upload_shared.outputs.artifact-id }}',
            sha256: '${{ steps.pack.outputs.sha256 }}',
        });
        expect(prepareShared?.steps.find((step) => step.id === 'pack')?.run).toContain('sha256sum release-shared-build.tar');
        expect(prepareShared?.steps.find((step) => step.name === 'Upload shared build')?.with).toEqual({
            archive: false,
            path: 'release-shared-build-${{ github.run_attempt }}.tar',
            'if-no-files-found': 'error',
        });

        const waitStep = packageJob?.steps.find((step) => step.name === 'Wait for shared build');
        expect(waitStep?.run).toContain('git archive "$GITHUB_WORKFLOW_SHA"');
        expect(waitStep?.run).toContain('node "$helper_dir/scripts/release/wait-for-shared-build.mjs"');
        // The poller runs from a sparse archive of the workflow revision, so
        // every relative import of an archived file has to be archived too.
        const archived = (waitStep?.run ?? '')
            .split('git archive "$GITHUB_WORKFLOW_SHA"')[1]
            ?.split('| tar')[0]
            ?.split(/[\s\\]+/u)
            .filter((path) => /\.(?:mjs|js|ts)$/u.test(path));
        expect(archived).toContain('scripts/release/wait-for-shared-build.mjs');
        for (const file of archived ?? []) {
            const source = readFileSync(resolve(process.cwd(), file), 'utf8');
            for (const [, specifier] of source.matchAll(/(?:from|import\()\s*['"](\.{1,2}\/[^'"]+)['"]/gu)) {
                const target = join(dirname(file), specifier ?? '');
                expect(archived, `${file} imports ${target}`).toContain(target);
            }
        }

        expect(packageJob?.steps.find((step) => step.name === 'Verify and restore shared build')?.env).toMatchObject({
            EVB_WASM_ARCHIVE_SHA256: '${{ steps.shared-build.outputs.sha256 }}',
            EVB_WASM_PRODUCER_ATTEMPT: '${{ steps.shared-build.outputs.attempt }}',
        });

        expect(packageAndroid?.needs).toEqual(['gate', 'prepare_shared']);
        const androidPackage = packageAndroid?.steps.find((step) => step.id === 'android_package');
        expect(androidPackage?.env).toMatchObject({
            EVB_RELEASE_TARGET_SHA: '${{ needs.gate.outputs.target_sha }}',
            EVB_WASM_ARCHIVE_SHA256: '${{ needs.prepare_shared.outputs.sha256 }}',
            EVB_WASM_PRODUCER_ATTEMPT: '${{ needs.prepare_shared.outputs.attempt }}',
        });
        for (const id of ['android_drill', 'android_restore']) {
            expect(packageAndroid?.steps.find((step) => step.id === id)?.env).toMatchObject({
                EVB_RELEASE_TARGET_SHA: '${{ needs.gate.outputs.target_sha }}',
                EVB_WASM_ARCHIVE_SHA256: '${{ needs.prepare_shared.outputs.sha256 }}',
                EVB_WASM_PRODUCER_ATTEMPT: '${{ needs.prepare_shared.outputs.attempt }}',
            });
        }
        expect(packageAndroid?.steps.find((step) => step.id === 'android_restore')?.run).toContain(
            'run-wasm-transfer.mjs restore release release-shared-build.tar',
        );
        // A rerun keeps the failed attempt's same-named archive. Selecting by
        // name restored that stale archive and failed the producer digest pin.
        expect(packageAndroid?.steps.find((step) => step.name === 'Download canonical shared build')?.with).toEqual({
            'artifact-ids': '${{ needs.prepare_shared.outputs.artifact_id }}',
            'github-token': '${{ github.token }}',
        });
        expect(finalize?.needs).toEqual(['gate', 'desktop_packages', 'prepare_shared', 'package_android']);
        expect(finalize?.steps[1]?.name).toBe('Require selected Android package before any publication');
        expect(finalize?.steps[1]?.if).toContain("needs.package_android.result != 'success'");
        expect(finalize?.steps.find((step) => step.name === 'Download shared Store inputs')?.with).toEqual({
            'artifact-ids': '${{ needs.prepare_shared.outputs.artifact_id }}',
            'github-token': '${{ github.token }}',
            path: 'artifacts',
        });
        expect(finalize?.steps.find((step) => step.name === 'Verify shared Store inputs before publication')?.env).toMatchObject({
            EVB_WASM_ARCHIVE_SHA256: '${{ needs.prepare_shared.outputs.sha256 }}',
            EVB_WASM_PRODUCER_ATTEMPT: '${{ needs.prepare_shared.outputs.attempt }}',
        });

        const attestSteps = Object.entries(releaseWorkflow.jobs).flatMap(([jobName, { steps }]) =>
            steps.filter((step) => step.uses?.startsWith('actions/attest-build-provenance@')).map((step) => ({ jobName, step })),
        );
        expect(attestSteps.map(({ jobName, step }) => `${jobName}: ${step.name}`)).toEqual([
            'attest_pair: Attest paired desktop archive digests',
            'finalize: Attest final release assets',
        ]);
        expect(releaseWorkflow.jobs.attest_pair?.needs).toEqual(['gate', 'native_release', 'low_native_release']);
        expect(releaseWorkflow.jobs.promote_native?.permissions).toEqual({ actions: 'read', contents: 'read', attestations: 'read' });
        expect(attestSteps[0]?.step.with).toEqual({ 'subject-path': '${{ runner.temp }}/paired-stable.json' });
        expect(attestSteps[1]?.step.with).toEqual({ 'subject-path': 'artifacts/*' });
        expect(finalize?.permissions).toMatchObject({ attestations: 'write', 'id-token': 'write' });

        const gateResolveRun = releaseWorkflow.jobs.gate?.steps.find((step) => step.name === 'Resolve and validate tag')?.run ?? '';
        expect(gateResolveRun).toContain('if [[ "$complete" == true && "$drill" != true ]]; then');
        expect(gateResolveRun).toContain('requireFullCiForDesktopFocus');
        const cutSource = readFileSync(resolve(process.cwd(), '.github/workflows/cut-release.yml'), 'utf8');
        expect(cutSource).toContain('requireFullCiForDesktopFocus');
    });
});
