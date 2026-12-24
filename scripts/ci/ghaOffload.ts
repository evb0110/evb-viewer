#!/usr/bin/env node

import { assertNever } from '@contracts/assertNever';
import { getErrorMessage } from '@contracts/getErrorMessage';
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { chmodSync, existsSync, mkdirSync, readdirSync, readFileSync, statSync } from 'node:fs';
import path from 'node:path';
import process from 'node:process';
import { fileURLToPath } from 'node:url';
import * as v from 'valibot';

export const CANONICAL_REPOSITORY = 'evb0110/evb-viewer';
export const OFFLOAD_WORKFLOW_FILE = 'offload.yml';
export const OFFLOAD_WORKFLOW_PATH = '.github/workflows/offload.yml';
export const ALLOWED_PULL_WORKFLOW_PATHS = ['.github/workflows/offload.yml', '.github/workflows/ci.yml'] as const;

export const GITHUB_PRO_CONCURRENCY_BUDGET = {
    accountTotalCap: 40,
    accountMacosCap: 5,
    // Conservative evb-viewer repository-level ceilings so at least half of
    // Pro slots and 3 of 5 macOS slots stay reserved for merge-blocking PR CI.
    offloadMaxActiveTotalJobs: 20,
    offloadMaxActiveMacosJobs: 2,
} as const satisfies {
    readonly accountTotalCap: number;
    readonly accountMacosCap: number;
    readonly offloadMaxActiveTotalJobs: number;
    readonly offloadMaxActiveMacosJobs: number;
};

export const OFFLOAD_LANES = ['rust-native', 'desktop-build', 'windows-check', 'android-build', 'e2e-targeted', 'macos-headless'] as const;

export type TOffloadLane = (typeof OFFLOAD_LANES)[number];

export const OFFLOAD_TARGETS = ['default', 'linux-x64', 'linux-arm64', 'macos-arm64', 'win-x64', 'win-arm64'] as const;

export type TOffloadTarget = (typeof OFFLOAD_TARGETS)[number];
export type TResolvedTarget = Exclude<TOffloadTarget, 'default'>;

export const OFFLOAD_SUITES = [
    'default',
    'electron-e2e',
    'browser-integration',
    'scan-cleanup-export',
    'scan-cleanup-native',
    'macos-print-dialog',
    'macos-hidden-bundle',
] as const;

export type TOffloadSuite = (typeof OFFLOAD_SUITES)[number];

export type TRouteAction = 'local' | 'gha' | 'wait';

export interface ICommandResult {
    readonly status: number;
    readonly stdout: string;
    readonly stderr: string;
}

export type TCommandRunner = (
    command: string,
    args: readonly string[],
    options?: { readonly cwd?: string; readonly stdio?: 'pipe' | 'inherit' },
) => ICommandResult;

interface ILaneMetadata {
    readonly allowedTargets: readonly TOffloadTarget[];
    readonly allowedSuites: readonly TOffloadSuite[];
    readonly defaultTarget: TResolvedTarget;
    readonly peakJobs: number;
    readonly supportsEmulator: boolean;
}

export const OFFLOAD_LANE_METADATA = {
    'rust-native': {
        allowedTargets: ['default', 'linux-x64', 'linux-arm64'],
        allowedSuites: ['default'],
        defaultTarget: 'linux-x64',
        peakJobs: 1,
        supportsEmulator: false,
    },
    'desktop-build': {
        allowedTargets: ['default', 'linux-x64', 'linux-arm64', 'macos-arm64', 'win-x64', 'win-arm64'],
        allowedSuites: ['default'],
        defaultTarget: 'linux-x64',
        peakJobs: 1,
        supportsEmulator: false,
    },
    'windows-check': {
        allowedTargets: ['default', 'win-x64'],
        allowedSuites: ['default'],
        defaultTarget: 'win-x64',
        peakJobs: 1,
        supportsEmulator: false,
    },
    'android-build': {
        allowedTargets: ['default', 'linux-x64'],
        allowedSuites: ['default'],
        defaultTarget: 'linux-x64',
        peakJobs: 1,
        supportsEmulator: true,
    },
    'e2e-targeted': {
        allowedTargets: ['default', 'linux-x64'],
        allowedSuites: ['electron-e2e', 'browser-integration', 'scan-cleanup-export', 'scan-cleanup-native'],
        defaultTarget: 'linux-x64',
        peakJobs: 1,
        supportsEmulator: false,
    },
    'macos-headless': {
        allowedTargets: ['default', 'macos-arm64'],
        allowedSuites: ['default', 'macos-print-dialog', 'macos-hidden-bundle'],
        defaultTarget: 'macos-arm64',
        peakJobs: 1,
        supportsEmulator: false,
    },
} as const satisfies Record<TOffloadLane, ILaneMetadata>;

export const DESKTOP_TARGET_TRIPLES = {
    'linux-x64': 'x86_64-unknown-linux-gnu',
    'linux-arm64': 'aarch64-unknown-linux-gnu',
    'macos-arm64': 'aarch64-apple-darwin',
    'win-x64': 'x86_64-pc-windows-msvc',
    'win-arm64': 'aarch64-pc-windows-msvc',
} as const satisfies Record<TResolvedTarget, string>;

export interface IValidatedLaneRequest {
    readonly lane: TOffloadLane;
    readonly target: TOffloadTarget;
    readonly resolvedTarget: TResolvedTarget;
    readonly suite: TOffloadSuite;
    readonly filter: string;
    readonly runEmulator: boolean;
    readonly peakJobs: number;
    readonly isMacos: boolean;
    readonly expectedArtifactName: string | null;
}

export interface ILocalHostCapacity {
    readonly host: string;
    readonly admitHeavy: boolean;
    readonly lanes: number;
    readonly laneLimit: number | null;
    readonly load: number;
    readonly cpus: number;
    readonly headroomGib: number;
    readonly reasons: readonly string[];
}

export interface IFleetHostPolicy {
    readonly mode: string;
    readonly policyMode: string;
    readonly cap: number | null;
    readonly availability: string;
    readonly heavyPaused: boolean;
}

export interface IFleetPolicySnapshot {
    readonly heavyPaused: boolean;
    readonly hosts: Readonly<Record<string, IFleetHostPolicy>>;
}

export interface IFleetPlacementPlan {
    readonly hosts: readonly string[];
    readonly detail: string;
}

export interface IGhaConcurrencySnapshot {
    readonly repository: string;
    readonly scope: 'repository-heuristic';
    readonly activeRuns: number;
    readonly activeTotalJobs: number;
    readonly activeMacosJobs: number;
    readonly runningTotalJobs: number;
    readonly queuedTotalJobs: number;
    readonly accountTotalCap: number;
    readonly accountMacosCap: number;
    readonly offloadMaxActiveTotalJobs: number;
    readonly offloadMaxActiveMacosJobs: number;
}

export interface IRouteDecision {
    readonly action: TRouteAction;
    readonly budgetOk: boolean;
    readonly reasons: readonly string[];
    readonly suggestedCommand: string;
    readonly scopeCaveat: string;
}

export interface IGitOffloadState {
    readonly branch: string;
    readonly headSha: string;
    readonly remoteSha: string;
}

export interface IDispatchResult {
    readonly repository: string;
    readonly workflow: string;
    readonly ref: string;
    readonly headSha: string;
    readonly runId: number;
    readonly runUrl: string;
    readonly lane: TOffloadLane;
    readonly target: TResolvedTarget;
    readonly suite: TOffloadSuite;
    readonly filter: string;
    readonly expectedArtifactName: string | null;
}

export interface IDownloadedArtifactFile {
    readonly path: string;
    readonly sizeBytes: number;
    readonly sha256: string;
    readonly chmodApplied: boolean;
}

export interface IPullResult {
    readonly repository: string;
    readonly runId: number;
    readonly runUrl: string;
    readonly workflowPath: string;
    readonly headSha: string;
    readonly artifactName: string;
    readonly outputDir: string;
    readonly files: readonly IDownloadedArtifactFile[];
    readonly companionNote: string | null;
}

export type TGhaOffloadCommand =
    | {
          readonly kind: 'status';
          readonly json: boolean;
      }
    | {
          readonly kind: 'recommend';
          readonly lane: TOffloadLane;
          readonly target: TOffloadTarget;
          readonly suite: TOffloadSuite;
          readonly filter: string;
          readonly runEmulator: boolean;
          readonly benchmark: boolean;
          readonly visibleUi: boolean;
          readonly privateData: boolean;
          readonly json: boolean;
      }
    | {
          readonly kind: 'dispatch';
          readonly lane: TOffloadLane;
          readonly target: TOffloadTarget;
          readonly suite: TOffloadSuite;
          readonly filter: string;
          readonly runEmulator: boolean;
          readonly ref: string | null;
          readonly wait: boolean;
          readonly downloadDir: string | null;
          readonly json: boolean;
      }
    | {
          readonly kind: 'pull';
          readonly runId: number;
          readonly artifactName: string | null;
          readonly expectedSha: string | null;
          readonly outDir: string | null;
          readonly json: boolean;
      };

const SHA_40_PATTERN = /^[0-9a-f]{40}$/u;
const CRATE_NAME_PATTERN = /^[a-z0-9][a-z0-9_-]*$/u;
const WINDOWS_TEST_FILTER_PATTERN = /^tests\/(?:unit|integration\/native)\/[A-Za-z0-9._/-]+\.test\.ts$/u;
const E2E_FILTER_PATTERN = /^[A-Za-z0-9._/-]+$/u;

const laneSchema = v.picklist(OFFLOAD_LANES);
const targetSchema = v.picklist(OFFLOAD_TARGETS);
const suiteSchema = v.picklist(OFFLOAD_SUITES);

const agentEnvStatusSchema = v.object({
    host: v.string(),
    admit_heavy: v.boolean(),
    lanes: v.number(),
    lane_limit: v.optional(v.nullable(v.number())),
    load: v.number(),
    cpus: v.number(),
    headroom_gib: v.number(),
    reasons: v.optional(v.array(v.string())),
});

const fleetPlaceHostSchema = v.object({
    mode: v.string(),
    policyMode: v.string(),
    cap: v.nullable(v.number()),
    availability: v.string(),
    heavyPaused: v.boolean(),
});

const fleetPlaceStatusSchema = v.object({
    heavyPaused: v.boolean(),
    hosts: v.record(v.string(), fleetPlaceHostSchema),
});

const fleetPlanSchema = v.object({
    hosts: v.array(v.string()),
    detail: v.string(),
});

const workflowRunSummarySchema = v.object({
    id: v.pipe(v.number(), v.safeInteger(), v.minValue(1)),
    status: v.string(),
    conclusion: v.nullable(v.string()),
    head_sha: v.string(),
    html_url: v.string(),
    path: v.optional(v.string()),
    head_branch: v.optional(v.nullable(v.string())),
    event: v.optional(v.string()),
    created_at: v.optional(v.string()),
});

const workflowRunsResponseSchema = v.object({
    workflow_runs: v.array(workflowRunSummarySchema),
});

const workflowJobSchema = v.object({
    id: v.pipe(v.number(), v.safeInteger(), v.minValue(1)),
    name: v.string(),
    status: v.string(),
    labels: v.optional(v.array(v.string())),
    runner_name: v.optional(v.nullable(v.string())),
});

const workflowJobsResponseSchema = v.object({
    jobs: v.array(workflowJobSchema),
});

const dispatchDetailsSchema = v.object({
    workflow_run_id: v.pipe(v.number(), v.safeInteger(), v.minValue(1)),
    html_url: v.optional(v.string()),
});

const runProvenanceSchema = v.object({
    id: v.pipe(v.number(), v.safeInteger(), v.minValue(1)),
    status: v.string(),
    conclusion: v.nullable(v.string()),
    head_sha: v.pipe(v.string(), v.regex(SHA_40_PATTERN)),
    html_url: v.string(),
    path: v.string(),
    repository: v.object({
        full_name: v.string(),
    }),
    head_repository: v.nullable(
        v.object({
            full_name: v.string(),
        }),
    ),
});

const artifactEntrySchema = v.object({
    id: v.pipe(v.number(), v.safeInteger(), v.minValue(1)),
    name: v.string(),
    expired: v.boolean(),
    size_in_bytes: v.number(),
});

const artifactsResponseSchema = v.object({
    artifacts: v.array(artifactEntrySchema),
});

export function defaultRunCommand(
    command: string,
    args: readonly string[],
    options?: { readonly cwd?: string; readonly stdio?: 'pipe' | 'inherit' },
): ICommandResult {
    const result = spawnSync(command, [...args], {
        cwd: options?.cwd ?? process.cwd(),
        encoding: 'utf8',
        stdio: options?.stdio === 'inherit' ? 'inherit' : ['ignore', 'pipe', 'pipe'],
    });
    if (result.error) {
        return {
            status: 127,
            stdout: '',
            stderr: getErrorMessage(result.error),
        };
    }
    return {
        status: result.status ?? 1,
        stdout: result.stdout ?? '',
        stderr: result.stderr ?? '',
    };
}

/**
 * Parses paginated JSON output produced by `gh api --paginate`, which emits
 * one JSON object per page separated by whitespace/newlines.
 */
export function parsePaginatedJsonObjects(raw: string): unknown[] {
    const trimmed = raw.trim();
    if (!trimmed) {
        return [];
    }
    try {
        const parsed: unknown = JSON.parse(trimmed);
        return Array.isArray(parsed) ? parsed : [parsed];
    } catch {
        // Multi-page `gh api --paginate` concatenates JSON objects across pages.
    }

    const objects: unknown[] = [];
    let depth = 0;
    let inString = false;
    let escaped = false;
    let start = -1;

    for (let index = 0; index < trimmed.length; index += 1) {
        const ch = trimmed[index];
        if (inString) {
            if (escaped) {
                escaped = false;
            } else if (ch === '\\') {
                escaped = true;
            } else if (ch === '"') {
                inString = false;
            }
            continue;
        }
        if (ch === '"') {
            inString = true;
            continue;
        }
        if (ch === '{') {
            if (depth === 0) {
                start = index;
            }
            depth += 1;
        } else if (ch === '}') {
            depth -= 1;
            if (depth === 0 && start >= 0) {
                objects.push(JSON.parse(trimmed.slice(start, index + 1)));
                start = -1;
            } else if (depth < 0) {
                throw new Error('Malformed paginated JSON output from GitHub API.');
            }
        }
    }
    if (depth !== 0) {
        throw new Error('Incomplete paginated JSON output from GitHub API.');
    }
    return objects;
}

export function validateLaneRequest(input: {
    readonly lane: TOffloadLane;
    readonly target: TOffloadTarget;
    readonly suite: TOffloadSuite;
    readonly filter: string;
    readonly runEmulator: boolean;
}): IValidatedLaneRequest {
    const meta = OFFLOAD_LANE_METADATA[input.lane];
    const allowedTargets: readonly string[] = meta.allowedTargets;
    if (!allowedTargets.includes(input.target)) {
        if (input.lane === 'windows-check' && input.target === 'win-arm64') {
            throw new Error(
                'windows-check runs on windows-latest (win-x64); use --lane desktop-build --target win-arm64 for Windows ARM64 desktop builds.',
            );
        }
        throw new Error(
            `Target "${input.target}" is not supported by lane "${input.lane}". Allowed targets: ${meta.allowedTargets.join(', ')}.`,
        );
    }
    const allowedSuites: readonly string[] = meta.allowedSuites;
    if (!allowedSuites.includes(input.suite)) {
        throw new Error(
            `Suite "${input.suite}" is not supported by lane "${input.lane}". Allowed suites: ${meta.allowedSuites.join(', ')}.`,
        );
    }
    if (input.runEmulator && !meta.supportsEmulator) {
        throw new Error(`--run-emulator is only supported with --lane android-build (got --lane ${input.lane}).`);
    }

    const filter = input.filter.trim();
    if (filter.includes('..') || filter.startsWith('-')) {
        throw new Error(`Invalid filter "${filter}": path traversal and leading flags are forbidden.`);
    }

    const resolvedTarget: TResolvedTarget = input.target === 'default' ? meta.defaultTarget : input.target;
    let expectedArtifactName: string | null = null;
    let isMacos = false;

    switch (input.lane) {
        case 'rust-native':
            if (filter && !CRATE_NAME_PATTERN.test(filter)) {
                throw new Error(`rust-native --filter must be a single Cargo package name (got "${filter}").`);
            }
            break;
        case 'desktop-build':
            if (filter) {
                throw new Error(`desktop-build does not accept --filter (got "${filter}").`);
            }
            isMacos = resolvedTarget === 'macos-arm64';
            expectedArtifactName = `offload-desktop-${DESKTOP_TARGET_TRIPLES[resolvedTarget]}`;
            break;
        case 'windows-check':
            if (filter && !WINDOWS_TEST_FILTER_PATTERN.test(filter)) {
                throw new Error(
                    `windows-check --filter must be a test path under tests/unit/ or tests/integration/native/ ending in .test.ts (got "${filter}").`,
                );
            }
            break;
        case 'android-build':
            if (filter) {
                throw new Error(`android-build does not accept --filter (got "${filter}").`);
            }
            expectedArtifactName = 'offload-android-apks';
            break;
        case 'e2e-targeted':
            if (input.suite === 'electron-e2e' || input.suite === 'browser-integration') {
                if (!filter) {
                    throw new Error(`e2e-targeted with --suite ${input.suite} requires --filter (registered lane or spec path).`);
                }
                if (!E2E_FILTER_PATTERN.test(filter)) {
                    throw new Error(`Invalid filter "${filter}" for e2e-targeted --suite ${input.suite}.`);
                }
                if (filter === 'e2e-visible-window' || filter.includes('/nightly/')) {
                    throw new Error('Visible-window and nightly E2E specs are not permitted in offload.yml; run those locally on BGK.');
                }
            } else if (filter) {
                throw new Error(`e2e-targeted with --suite ${input.suite} does not accept --filter.`);
            }
            break;
        case 'macos-headless':
            if (filter) {
                throw new Error(`macos-headless uses allowlisted suites only and does not accept --filter (got "${filter}").`);
            }
            isMacos = true;
            break;
        default:
            assertNever(input.lane);
    }

    return {
        lane: input.lane,
        target: input.target,
        resolvedTarget,
        suite: input.suite,
        filter,
        runEmulator: input.runEmulator,
        peakJobs: meta.peakJobs,
        isMacos,
        expectedArtifactName,
    };
}

export function parseGhaOffloadArgs(argv: readonly string[]): TGhaOffloadCommand {
    const args = [...argv];
    if (args[0] === '--') {
        args.shift();
    }
    const subcommand = args.shift();
    if (!subcommand || subcommand === '--help' || subcommand === '-h') {
        throw new Error(formatUsage());
    }

    let laneRaw: string | null = null;
    let targetRaw = 'default';
    let suiteRaw = 'default';
    let filter = '';
    let runEmulator = false;
    let benchmark = false;
    let visibleUi = false;
    let privateData = false;
    let ref: string | null = null;
    let wait = false;
    let downloadDir: string | null = null;
    let runIdRaw: string | null = null;
    let artifactName: string | null = null;
    let expectedSha: string | null = null;
    let outDir: string | null = null;
    let json = false;

    const readValue = (flag: string, index: number): { readonly value: string; readonly nextIndex: number } => {
        const current = args[index] ?? '';
        const eqIndex = current.indexOf('=');
        if (eqIndex !== -1) {
            const value = current.slice(eqIndex + 1);
            if (!value) {
                throw new Error(`Missing value for ${flag}.`);
            }
            return { value, nextIndex: index };
        }
        const next = args[index + 1];
        if (!next || next.startsWith('-')) {
            throw new Error(`Missing value for ${flag}.`);
        }
        return { value: next, nextIndex: index + 1 };
    };

    for (let index = 0; index < args.length; index += 1) {
        const arg = args[index] ?? '';
        if (arg === '--json') {
            json = true;
        } else if (arg === '--run-emulator') {
            runEmulator = true;
        } else if (arg === '--benchmark') {
            benchmark = true;
        } else if (arg === '--visible-ui') {
            visibleUi = true;
        } else if (arg === '--private') {
            privateData = true;
        } else if (arg === '--wait') {
            wait = true;
        } else if (arg === '--lane' || arg.startsWith('--lane=')) {
            const parsed = readValue('--lane', index);
            laneRaw = parsed.value;
            index = parsed.nextIndex;
        } else if (arg === '--target' || arg.startsWith('--target=')) {
            const parsed = readValue('--target', index);
            targetRaw = parsed.value;
            index = parsed.nextIndex;
        } else if (arg === '--suite' || arg.startsWith('--suite=')) {
            const parsed = readValue('--suite', index);
            suiteRaw = parsed.value;
            index = parsed.nextIndex;
        } else if (arg === '--filter' || arg.startsWith('--filter=')) {
            const parsed = readValue('--filter', index);
            filter = parsed.value;
            index = parsed.nextIndex;
        } else if (arg === '--ref' || arg.startsWith('--ref=')) {
            const parsed = readValue('--ref', index);
            ref = parsed.value;
            index = parsed.nextIndex;
        } else if (arg === '--download' || arg.startsWith('--download=')) {
            const parsed = readValue('--download', index);
            downloadDir = parsed.value;
            wait = true;
            index = parsed.nextIndex;
        } else if (arg === '--run' || arg.startsWith('--run=')) {
            const parsed = readValue('--run', index);
            runIdRaw = parsed.value;
            index = parsed.nextIndex;
        } else if (arg === '--artifact' || arg.startsWith('--artifact=')) {
            const parsed = readValue('--artifact', index);
            artifactName = parsed.value;
            index = parsed.nextIndex;
        } else if (arg === '--sha' || arg.startsWith('--sha=')) {
            const parsed = readValue('--sha', index);
            expectedSha = parsed.value.toLowerCase();
            index = parsed.nextIndex;
        } else if (arg === '--out' || arg.startsWith('--out=')) {
            const parsed = readValue('--out', index);
            outDir = parsed.value;
            index = parsed.nextIndex;
        } else {
            throw new Error(`Unknown argument "${arg}".\n\n${formatUsage()}`);
        }
    }

    if (subcommand === 'status') {
        return { kind: 'status', json };
    }

    if (subcommand === 'recommend' || subcommand === 'dispatch') {
        if (!laneRaw) {
            throw new Error(`"${subcommand}" requires --lane <${OFFLOAD_LANES.join('|')}>.`);
        }
        const lane = v.parse(laneSchema, laneRaw);
        const target = v.parse(targetSchema, targetRaw);
        const suite = v.parse(suiteSchema, suiteRaw);
        validateLaneRequest({ lane, target, suite, filter, runEmulator });
        if (subcommand === 'recommend') {
            return {
                kind: 'recommend',
                lane,
                target,
                suite,
                filter,
                runEmulator,
                benchmark,
                visibleUi,
                privateData,
                json,
            };
        }
        return {
            kind: 'dispatch',
            lane,
            target,
            suite,
            filter,
            runEmulator,
            ref,
            wait,
            downloadDir,
            json,
        };
    }

    if (subcommand === 'pull') {
        if (!runIdRaw || !/^[1-9]\d*$/u.test(runIdRaw)) {
            throw new Error('pull requires --run <positive-integer-run-id>.');
        }
        if (expectedSha && !SHA_40_PATTERN.test(expectedSha)) {
            throw new Error(`Invalid --sha "${expectedSha}": expected a 40-character lowercase hex commit SHA.`);
        }
        return {
            kind: 'pull',
            runId: Number(runIdRaw),
            artifactName,
            expectedSha,
            outDir,
            json,
        };
    }

    throw new Error(`Unknown subcommand "${subcommand}".\n\n${formatUsage()}`);
}

export function formatUsage(): string {
    return [
        'Usage: pnpm run ci:offload <subcommand> [options]',
        '',
        'Subcommands (scoped strictly to evb0110/evb-viewer SDLC workflows):',
        '  status [--json]',
        '  recommend --lane <lane> [--target <target>] [--suite <suite>] [--filter <value>]',
        '            [--run-emulator] [--benchmark] [--visible-ui] [--private] [--json]',
        '  dispatch  --lane <lane> [--target <target>] [--suite <suite>] [--filter <value>]',
        '            [--run-emulator] [--ref <branch>] [--wait] [--download <dir>] [--json]',
        '  pull      --run <run-id> [--artifact <name>] [--sha <40-hex>] [--out <dir>] [--json]',
        '',
        `Lanes:   ${OFFLOAD_LANES.join(', ')}`,
        `Targets: ${OFFLOAD_TARGETS.join(', ')}`,
        `Suites:  ${OFFLOAD_SUITES.join(', ')}`,
    ].join('\n');
}

export function probeLocalHostCapacity(runCommand: TCommandRunner = defaultRunCommand): ILocalHostCapacity | null {
    const result = runCommand('agent-env', ['status', '--json', '--resources-only']);
    if (result.status !== 0 || !result.stdout.trim()) {
        return null;
    }
    try {
        const parsed = v.parse(agentEnvStatusSchema, JSON.parse(result.stdout));
        return {
            host: parsed.host,
            admitHeavy: parsed.admit_heavy,
            lanes: parsed.lanes,
            laneLimit: parsed.lane_limit ?? null,
            load: parsed.load,
            cpus: parsed.cpus,
            headroomGib: parsed.headroom_gib,
            reasons: parsed.reasons ?? [],
        };
    } catch {
        return null;
    }
}

export function probeFleetPolicy(runCommand: TCommandRunner = defaultRunCommand): IFleetPolicySnapshot | null {
    const result = runCommand('fleet-place', ['status']);
    if (result.status !== 0 || !result.stdout.trim()) {
        return null;
    }
    try {
        const parsed = v.parse(fleetPlaceStatusSchema, JSON.parse(result.stdout));
        return {
            heavyPaused: parsed.heavyPaused,
            hosts: parsed.hosts,
        };
    } catch {
        return null;
    }
}

export function probeFleetPlacementPlan(
    options: { readonly mem?: string; readonly require?: readonly string[]; readonly cwd?: string } = {},
    runCommand: TCommandRunner = defaultRunCommand,
): IFleetPlacementPlan | null {
    const args = ['plan', '--allow-dirty', '--raw', '--portable', '--mem', options.mem ?? '6G'];
    for (const tool of options.require ?? []) {
        args.push('--require', tool);
    }
    const result = runCommand('fleet-place', args, options.cwd ? { cwd: options.cwd } : undefined);
    if (result.status !== 0 || !result.stdout.trim()) {
        return null;
    }
    const jsonLine = result.stdout
        .split('\n')
        .map((line) => line.trim())
        .find((line) => line.startsWith('{'));
    if (!jsonLine) {
        return null;
    }
    try {
        const parsed = v.parse(fleetPlanSchema, JSON.parse(jsonLine));
        return {
            hosts: parsed.hosts,
            detail: parsed.detail,
        };
    } catch {
        return null;
    }
}

function isMacosJob(job: v.InferOutput<typeof workflowJobSchema>): boolean {
    const labels = job.labels ?? [];
    if (labels.some((label) => label.toLowerCase().includes('macos'))) {
        return true;
    }
    const runnerName = (job.runner_name ?? '').toLowerCase();
    if (runnerName.includes('macos')) {
        return true;
    }
    return job.name.toLowerCase().includes('macos');
}

export function probeRepoActionsConcurrency(runCommand: TCommandRunner = defaultRunCommand): IGhaConcurrencySnapshot {
    const runIds = new Set<number>();
    for (const status of ['in_progress', 'queued'] as const) {
        const res = runCommand('gh', ['api', '--paginate', `repos/${CANONICAL_REPOSITORY}/actions/runs?status=${status}&per_page=100`]);
        if (res.status !== 0) {
            throw new Error(`Failed to query GitHub Actions ${status} runs: ${res.stderr.trim() || `exit ${res.status}`}`);
        }
        for (const page of parsePaginatedJsonObjects(res.stdout)) {
            const parsed = v.parse(workflowRunsResponseSchema, page);
            for (const run of parsed.workflow_runs) {
                if (run.status === 'in_progress' || run.status === 'queued') {
                    runIds.add(run.id);
                }
            }
        }
    }

    let runningTotalJobs = 0;
    let queuedTotalJobs = 0;
    let activeMacosJobs = 0;

    for (const runId of runIds) {
        const res = runCommand('gh', ['api', '--paginate', `repos/${CANONICAL_REPOSITORY}/actions/runs/${runId}/jobs?per_page=100`]);
        if (res.status !== 0) {
            throw new Error(`Failed to query jobs for run ${runId}: ${res.stderr.trim() || `exit ${res.status}`}`);
        }
        let activeJobsInRun = 0;
        for (const page of parsePaginatedJsonObjects(res.stdout)) {
            const parsed = v.parse(workflowJobsResponseSchema, page);
            for (const job of parsed.jobs) {
                if (job.status === 'in_progress') {
                    runningTotalJobs += 1;
                    activeJobsInRun += 1;
                    if (isMacosJob(job)) {
                        activeMacosJobs += 1;
                    }
                } else if (job.status === 'queued' || job.status === 'waiting' || job.status === 'pending') {
                    queuedTotalJobs += 1;
                    activeJobsInRun += 1;
                    if (isMacosJob(job)) {
                        activeMacosJobs += 1;
                    }
                }
            }
        }
        // A freshly dispatched run can briefly report 0 expanded jobs while queued.
        if (activeJobsInRun === 0) {
            queuedTotalJobs += 1;
        }
    }

    return {
        repository: CANONICAL_REPOSITORY,
        scope: 'repository-heuristic',
        activeRuns: runIds.size,
        activeTotalJobs: runningTotalJobs + queuedTotalJobs,
        activeMacosJobs,
        runningTotalJobs,
        queuedTotalJobs,
        accountTotalCap: GITHUB_PRO_CONCURRENCY_BUDGET.accountTotalCap,
        accountMacosCap: GITHUB_PRO_CONCURRENCY_BUDGET.accountMacosCap,
        offloadMaxActiveTotalJobs: GITHUB_PRO_CONCURRENCY_BUDGET.offloadMaxActiveTotalJobs,
        offloadMaxActiveMacosJobs: GITHUB_PRO_CONCURRENCY_BUDGET.offloadMaxActiveMacosJobs,
    };
}

export function formatDispatchCommand(request: IValidatedLaneRequest): string {
    const parts = ['pnpm', 'run', 'ci:offload', '--', 'dispatch', '--lane', request.lane];
    if (request.target !== 'default') {
        parts.push('--target', request.target);
    }
    if (request.suite !== 'default') {
        parts.push('--suite', request.suite);
    }
    if (request.filter) {
        parts.push('--filter', request.filter);
    }
    if (request.runEmulator) {
        parts.push('--run-emulator');
    }
    parts.push('--wait');
    return parts.join(' ');
}

function formatLocalSuggestion(request: IValidatedLaneRequest): string {
    switch (request.lane) {
        case 'rust-native':
            return request.filter
                ? `agent-env run --mem 6G --workers 4 -- node scripts/test-rust.mjs --cargo-profile test-fast -p ${request.filter}`
                : 'agent-env run --mem 6G --workers 4 -- pnpm run test:rust';
        case 'desktop-build':
            return 'agent-env run --mem 6G --workers 4 -- bash -ec "cd desktop && cargo fmt --check && cargo clippy --locked --all-targets -- -D warnings && cargo test --locked"';
        case 'windows-check':
            return 'fleet-preland --prepush --skip-linux --skip-android --skip-macos';
        case 'android-build':
            return request.runEmulator
                ? 'fleet-preland --prepush --skip-linux --skip-windows --skip-macos'
                : 'agent-env run --mem 6G --workers 4 -- pnpm run android:build';
        case 'e2e-targeted':
            if (request.suite === 'browser-integration') {
                return `fleet-preland -- node scripts/run-browser-integration.mjs ${request.filter}`;
            }
            if (request.suite === 'electron-e2e') {
                return `fleet-preland -- bash scripts/test-electron-e2e-headless.sh --no-build ${request.filter}`;
            }
            if (request.suite === 'scan-cleanup-export') {
                return 'fleet-preland -- scripts/ci/scan-cleanup-oracles.sh export';
            }
            return 'agent-env run --mem 6G --workers 4 -- scripts/ci/scan-cleanup-oracles.sh native';
        case 'macos-headless':
            return 'agent-env run --local platform --mem 4G --workers 2 -- pnpm exec vitest run --project unit-scripts tests/unit/scripts/macosPdfPrintDialogCli.test.ts tests/unit/scripts/macOSHiddenAppBundle.test.ts';
        default:
            assertNever(request.lane);
    }
}

export function decideOffloadRoute(input: {
    readonly request: IValidatedLaneRequest;
    readonly flags: {
        readonly benchmark: boolean;
        readonly visibleUi: boolean;
        readonly privateData: boolean;
    };
    readonly localHost: ILocalHostCapacity | null;
    readonly fleetPolicy: IFleetPolicySnapshot | null;
    readonly fleetPlan?: IFleetPlacementPlan | null;
    readonly concurrency: IGhaConcurrencySnapshot;
}): IRouteDecision {
    const { request, flags, localHost, fleetPolicy, fleetPlan = null, concurrency } = input;
    const scopeCaveat =
        'Concurrency check is a conservative evb0110/evb-viewer repository-level heuristic against GitHub Pro caps (40 total, 5 macOS); other repos or simultaneous dispatches are outside this snapshot.';
    const localCmd = formatLocalSuggestion(request);
    const ghaCmd = formatDispatchCommand(request);

    const projectedTotal = concurrency.activeTotalJobs + request.peakJobs;
    const projectedMacos = concurrency.activeMacosJobs + (request.isMacos ? request.peakJobs : 0);
    const totalBudgetOk = projectedTotal <= concurrency.offloadMaxActiveTotalJobs;
    const macosBudgetOk = projectedMacos <= concurrency.offloadMaxActiveMacosJobs;
    const budgetOk = totalBudgetOk && macosBudgetOk;

    const reasons: string[] = [];
    if (flags.privateData) {
        return {
            action: 'local',
            budgetOk,
            reasons: ['Private fixtures or credentials cannot run on public GitHub Actions runners; keep this check on the local fleet.'],
            suggestedCommand: localCmd,
            scopeCaveat,
        };
    }
    if (flags.benchmark) {
        return {
            action: 'local',
            budgetOk,
            reasons: [
                'Multi-tenant GitHub Actions VMs have high CPU/IO variance; run microbenchmarks and A/B timing comparisons on dedicated local/BGK hardware.',
            ],
            suggestedCommand: localCmd,
            scopeCaveat,
        };
    }
    if (flags.visibleUi) {
        return {
            action: 'local',
            budgetOk,
            reasons: [
                'Real GPU/Vulkan X11/Wayland rendering and hidden real-app visual proofs require local or BGK (`bgk-visible-run`) hardware.',
            ],
            suggestedCommand: localCmd,
            scopeCaveat,
        };
    }

    if (!totalBudgetOk) {
        reasons.push(
            `evb-viewer has ${concurrency.activeTotalJobs} active/queued Actions jobs (projected ${projectedTotal} > offload ceiling ${concurrency.offloadMaxActiveTotalJobs}/${concurrency.accountTotalCap}).`,
        );
    }
    if (!macosBudgetOk) {
        reasons.push(
            `evb-viewer has ${concurrency.activeMacosJobs} active/queued macOS Actions jobs (projected ${projectedMacos} > offload ceiling ${concurrency.offloadMaxActiveMacosJobs}/${concurrency.accountMacosCap}).`,
        );
    }

    const hostMissingToolchain = request.resolvedTarget === 'win-arm64' || request.resolvedTarget === 'linux-arm64';
    if (hostMissingToolchain) {
        if (budgetOk) {
            return {
                action: 'gha',
                budgetOk: true,
                reasons: [
                    `Target ${request.resolvedTarget} lacks a native toolchain on the local fleet (e.g. bgk-win11 has no ARM64 linker).`,
                    `Actions offload budget has headroom (${concurrency.activeTotalJobs}/${concurrency.offloadMaxActiveTotalJobs} total jobs).`,
                ],
                suggestedCommand: ghaCmd,
                scopeCaveat,
            };
        }
        return {
            action: 'wait',
            budgetOk: false,
            reasons: [`Target ${request.resolvedTarget} requires GitHub Actions, and the offload budget is currently full.`, ...reasons],
            suggestedCommand: ghaCmd,
            scopeCaveat,
        };
    }

    const fleetHeavyPaused = fleetPolicy?.heavyPaused === true;
    const localSaturated = localHost !== null && !localHost.admitHeavy;
    const localHasHeadroom = localHost !== null && localHost.admitHeavy;

    if (request.resolvedTarget === 'win-x64') {
        const winPolicy = fleetPolicy?.hosts['bgk-win11'];
        const winUnavailable = !winPolicy || winPolicy.mode !== 'auto' || winPolicy.availability !== 'online';
        if (fleetHeavyPaused || winUnavailable || localSaturated) {
            if (budgetOk) {
                reasons.push(
                    winUnavailable
                        ? `bgk-win11 is not in auto/online state (${winPolicy ? `${winPolicy.mode}/${winPolicy.availability}` : 'status unknown'}).`
                        : 'Local fleet is under heavy pressure or paused; offloading avoids queuing on serialized bgk-win11 (cap: 1).',
                );
                return {
                    action: 'gha',
                    budgetOk: true,
                    reasons,
                    suggestedCommand: ghaCmd,
                    scopeCaveat,
                };
            }
            return {
                action: winUnavailable || fleetHeavyPaused ? 'wait' : 'local',
                budgetOk: false,
                reasons,
                suggestedCommand: winUnavailable || fleetHeavyPaused ? ghaCmd : localCmd,
                scopeCaveat,
            };
        }
        return {
            action: 'local',
            budgetOk,
            reasons: [
                'bgk-win11 policy is auto/online and local host has headroom (note: fleet-place status does not report live VM queue occupancy; prefer ci:offload if bgk-win11 is busy with another task).',
            ],
            suggestedCommand: localCmd,
            scopeCaveat,
        };
    }

    if (request.isMacos) {
        const isLocalMac = localHost?.host === 'macos';
        if (isLocalMac && localHasHeadroom && !fleetHeavyPaused) {
            return {
                action: 'local',
                budgetOk,
                reasons: [
                    `Local Mac has headroom (load ${localHost.load.toFixed(2)}/${localHost.cpus} CPUs, ${localHost.headroomGib} GiB free); keep precious macOS Actions slots (5 account-wide) for CI and releases.`,
                ],
                suggestedCommand: localCmd,
                scopeCaveat,
            };
        }
        if (budgetOk) {
            reasons.push(
                isLocalMac
                    ? `Local Mac cannot admit heavy work (${localHost.reasons.join(', ') || 'saturated'}).`
                    : 'Not running on an idle Mac host; macOS Actions offload budget has headroom.',
            );
            return {
                action: 'gha',
                budgetOk: true,
                reasons,
                suggestedCommand: ghaCmd,
                scopeCaveat,
            };
        }
        return {
            action: 'wait',
            budgetOk: false,
            reasons: ['Local Mac is unavailable/saturated and macOS Actions offload cap is reached.', ...reasons],
            suggestedCommand: ghaCmd,
            scopeCaveat,
        };
    }

    // Linux / portable lanes (rust-native, desktop-build linux-x64, android-build, e2e-targeted)
    if (fleetPlan !== null) {
        if (!fleetHeavyPaused && fleetPlan.hosts.length > 0) {
            return {
                action: 'local',
                budgetOk,
                reasons: [
                    `Live fleet placement found eligible host(s): ${fleetPlan.hosts.join(', ')} (${fleetPlan.detail}).`,
                    'Automatic fleet placement preserves incremental caches and avoids cold GitHub Actions startup.',
                ],
                suggestedCommand: localCmd,
                scopeCaveat,
            };
        }
        if (budgetOk) {
            return {
                action: 'gha',
                budgetOk: true,
                reasons: [
                    fleetHeavyPaused
                        ? 'Fleet heavy pause is active.'
                        : `Live fleet placement found no eligible hosts (${fleetPlan.detail}).`,
                    `evb-viewer Actions offload budget has headroom (${concurrency.activeTotalJobs}/${concurrency.offloadMaxActiveTotalJobs} jobs).`,
                ],
                suggestedCommand: ghaCmd,
                scopeCaveat,
            };
        }
        return {
            action: 'wait',
            budgetOk: false,
            reasons: [
                fleetHeavyPaused ? 'Fleet heavy pause is active.' : `Live fleet placement found no eligible hosts (${fleetPlan.detail}).`,
                ...reasons,
            ],
            suggestedCommand: ghaCmd,
            scopeCaveat,
        };
    }

    const linuxHostNames = ['bgk', 'vps', 'kubuntu'] as const;
    const onlineAutoLinuxHosts = fleetPolicy
        ? linuxHostNames.filter((name) => {
              const host = fleetPolicy.hosts[name];
              return host !== undefined && host.mode === 'auto' && host.availability === 'online';
          })
        : null;

    if (fleetHeavyPaused || localSaturated || (onlineAutoLinuxHosts !== null && onlineAutoLinuxHosts.length === 0)) {
        if (budgetOk) {
            if (fleetHeavyPaused) {
                reasons.push('Fleet heavy pause is active.');
            } else if (localSaturated) {
                reasons.push(
                    `Local host ${localHost.host} cannot admit heavy work (${localHost.reasons.join(', ') || `load ${localHost.load.toFixed(2)}`}); remote Linux capacity was not probed.`,
                );
            } else {
                reasons.push('No Linux fleet hosts (bgk/vps/kubuntu) are currently online in auto mode.');
            }
            reasons.push(
                `evb-viewer Actions offload budget has headroom (${concurrency.activeTotalJobs}/${concurrency.offloadMaxActiveTotalJobs} jobs).`,
            );
            return {
                action: 'gha',
                budgetOk: true,
                reasons,
                suggestedCommand: ghaCmd,
                scopeCaveat,
            };
        }
        return {
            action: fleetHeavyPaused ? 'wait' : 'local',
            budgetOk: false,
            reasons: ['Fleet is pressured and Actions offload budget is currently full.', ...reasons],
            suggestedCommand: fleetHeavyPaused ? ghaCmd : localCmd,
            scopeCaveat,
        };
    }

    if (localHasHeadroom) {
        return {
            action: 'local',
            budgetOk,
            reasons: [
                `Local host ${localHost.host} admits heavy work (load ${localHost.load.toFixed(2)}/${localHost.cpus} CPUs, ${localHost.headroomGib} GiB free); incremental local/fleet placement is faster than cold Actions startup.`,
            ],
            suggestedCommand: localCmd,
            scopeCaveat,
        };
    }

    // Local capacity unknown (e.g. agent-env not installed on this machine)
    if (budgetOk) {
        return {
            action: 'gha',
            budgetOk: true,
            reasons: [
                'Local host capacity could not be probed (agent-env status unavailable); evb-viewer Actions offload budget has headroom.',
            ],
            suggestedCommand: ghaCmd,
            scopeCaveat,
        };
    }
    return {
        action: 'local',
        budgetOk: false,
        reasons: ['Local host capacity is unknown and evb-viewer Actions offload budget is currently full.', ...reasons],
        suggestedCommand: localCmd,
        scopeCaveat,
    };
}

export function verifyGitReadyForOffload(
    cwd: string,
    requestedRef: string | null,
    runCommand: TCommandRunner = defaultRunCommand,
): IGitOffloadState {
    const status = runCommand('git', ['status', '--porcelain'], { cwd });
    if (status.status !== 0) {
        throw new Error(`git status failed: ${status.stderr.trim()}`);
    }
    if (status.stdout.trim()) {
        throw new Error(
            'Working tree has uncommitted edits. Commit and push cleanly with `git-publish --branch <branch>` before dispatching offload.yml so hosted results match an exact commit.',
        );
    }

    const branchResult = runCommand('git', ['branch', '--show-current'], { cwd });
    const currentBranch = branchResult.status === 0 ? branchResult.stdout.trim() : '';
    const branch = requestedRef?.trim() || currentBranch;
    if (!branch) {
        throw new Error('Cannot infer branch on detached HEAD; pass --ref <pushed-topic-branch>.');
    }
    if (branch === 'main' || branch === 'master') {
        throw new Error('offload.yml refuses main/master to protect main caches. Dispatch from a pushed topic branch.');
    }

    const headResult = runCommand('git', ['rev-parse', '--verify', `${requestedRef ? `refs/heads/${branch}` : 'HEAD'}^{commit}`], { cwd });
    if (headResult.status !== 0 || !SHA_40_PATTERN.test(headResult.stdout.trim())) {
        throw new Error(`Cannot resolve local commit for branch "${branch}": ${headResult.stderr.trim()}`);
    }
    const headSha = headResult.stdout.trim();

    const remoteLs = runCommand('git', ['ls-remote', '--heads', 'origin', `refs/heads/${branch}`], { cwd });
    if (remoteLs.status !== 0) {
        throw new Error(`Failed to inspect origin/${branch}: ${remoteLs.stderr.trim()}`);
    }
    const remoteLine = remoteLs.stdout
        .split('\n')
        .map((line) => line.trim())
        .find((line) => line.endsWith(`\trefs/heads/${branch}`));
    const remoteSha = remoteLine?.split('\t')[0] ?? '';
    if (!SHA_40_PATTERN.test(remoteSha)) {
        throw new Error(`Branch "${branch}" is not pushed to origin. Publish it first with \`git-publish --create --branch ${branch}\`.`);
    }
    if (remoteSha !== headSha) {
        throw new Error(
            `Local ${branch} (${headSha.slice(0, 10)}) does not match origin/${branch} (${remoteSha.slice(0, 10)}). Push cleanly with \`git-publish --branch ${branch}\` before dispatching.`,
        );
    }

    const mainWorkflowCheck = runCommand('git', ['cat-file', '-e', `origin/main:${OFFLOAD_WORKFLOW_PATH}`], { cwd });
    if (mainWorkflowCheck.status !== 0) {
        throw new Error(
            `${OFFLOAD_WORKFLOW_PATH} is not yet present on origin/main. GitHub only enables workflow_dispatch after the workflow file lands on the default branch.`,
        );
    }
    const headWorkflowCheck = runCommand('git', ['cat-file', '-e', `${headSha}:${OFFLOAD_WORKFLOW_PATH}`], { cwd });
    if (headWorkflowCheck.status !== 0) {
        throw new Error(`${OFFLOAD_WORKFLOW_PATH} is missing at ${branch} (${headSha.slice(0, 10)}); merge or rebase origin/main first.`);
    }

    return { branch, headSha, remoteSha };
}

export function dispatchOffloadWorkflow(input: {
    readonly request: IValidatedLaneRequest;
    readonly gitState: IGitOffloadState;
    readonly concurrency: IGhaConcurrencySnapshot;
    readonly runCommand?: TCommandRunner;
}): IDispatchResult {
    const runCommand = input.runCommand ?? defaultRunCommand;
    const { request, gitState, concurrency } = input;

    const projectedTotal = concurrency.activeTotalJobs + request.peakJobs;
    const projectedMacos = concurrency.activeMacosJobs + (request.isMacos ? request.peakJobs : 0);
    if (projectedTotal > concurrency.offloadMaxActiveTotalJobs) {
        throw new Error(
            `Refusing offload dispatch: ${CANONICAL_REPOSITORY} already has ${concurrency.activeTotalJobs} active/queued jobs (projected ${projectedTotal} > offload cap ${concurrency.offloadMaxActiveTotalJobs}/${concurrency.accountTotalCap}). Wait for PR CI headroom or run locally.`,
        );
    }
    if (projectedMacos > concurrency.offloadMaxActiveMacosJobs) {
        throw new Error(
            `Refusing macOS offload dispatch: ${CANONICAL_REPOSITORY} already has ${concurrency.activeMacosJobs} active/queued macOS jobs (projected ${projectedMacos} > offload cap ${concurrency.offloadMaxActiveMacosJobs}/${concurrency.accountMacosCap}).`,
        );
    }

    const apiArgs = [
        'api',
        '-X',
        'POST',
        `repos/${CANONICAL_REPOSITORY}/actions/workflows/${OFFLOAD_WORKFLOW_FILE}/dispatches`,
        '-f',
        `ref=${gitState.branch}`,
        '-f',
        `inputs[lane]=${request.lane}`,
        '-f',
        `inputs[target]=${request.target}`,
        '-f',
        `inputs[suite]=${request.suite}`,
        '-f',
        `inputs[filter]=${request.filter}`,
        '-f',
        `inputs[run_emulator]=${request.runEmulator ? 'true' : 'false'}`,
        '-F',
        'return_run_details=true',
    ];

    const dispatchRes = runCommand('gh', apiArgs);
    if (dispatchRes.status !== 0) {
        throw new Error(`Failed to dispatch ${OFFLOAD_WORKFLOW_FILE}: ${dispatchRes.stderr.trim() || `exit ${dispatchRes.status}`}`);
    }

    let runId = 0;
    let runUrl = '';
    if (dispatchRes.stdout.trim()) {
        const parsed = v.parse(dispatchDetailsSchema, JSON.parse(dispatchRes.stdout));
        runId = parsed.workflow_run_id;
        runUrl = parsed.html_url || `https://github.com/${CANONICAL_REPOSITORY}/actions/runs/${runId}`;
    } else {
        throw new Error(
            `GitHub workflow dispatch API returned no run details for ${OFFLOAD_WORKFLOW_FILE}. Inspect recent runs with \`gh run list --workflow ${OFFLOAD_WORKFLOW_FILE} --branch ${gitState.branch}\`.`,
        );
    }

    // Recheck the dispatched run's commit SHA so we fail closed if branch moved during dispatch.
    const verifyRes = runCommand('gh', ['api', `repos/${CANONICAL_REPOSITORY}/actions/runs/${runId}`]);
    if (verifyRes.status === 0 && verifyRes.stdout.trim()) {
        const verified = v.parse(workflowRunSummarySchema, JSON.parse(verifyRes.stdout));
        if (verified.head_sha !== gitState.headSha) {
            throw new Error(
                `Dispatched run ${runId} targeted commit ${verified.head_sha.slice(0, 10)} instead of expected ${gitState.headSha.slice(0, 10)}.`,
            );
        }
        runUrl = verified.html_url;
    }

    return {
        repository: CANONICAL_REPOSITORY,
        workflow: OFFLOAD_WORKFLOW_FILE,
        ref: gitState.branch,
        headSha: gitState.headSha,
        runId,
        runUrl,
        lane: request.lane,
        target: request.resolvedTarget,
        suite: request.suite,
        filter: request.filter,
        expectedArtifactName: request.expectedArtifactName,
    };
}

function collectFilesRecursively(dir: string): string[] {
    const entries = readdirSync(dir, { withFileTypes: true });
    const files: string[] = [];
    for (const entry of entries) {
        const fullPath = path.join(dir, entry.name);
        if (entry.isDirectory()) {
            files.push(...collectFilesRecursively(fullPath));
        } else if (entry.isFile()) {
            files.push(fullPath);
        }
    }
    return files.sort();
}

export function pullVerifiedArtifact(input: {
    readonly runId: number;
    readonly artifactName: string | null;
    readonly expectedSha: string | null;
    readonly outDir: string | null;
    readonly cwd?: string;
    readonly runCommand?: TCommandRunner;
}): IPullResult {
    const runCommand = input.runCommand ?? defaultRunCommand;
    const cwd = input.cwd ?? process.cwd();

    const runRes = runCommand('gh', ['api', `repos/${CANONICAL_REPOSITORY}/actions/runs/${input.runId}`], { cwd });
    if (runRes.status !== 0) {
        throw new Error(`Failed to fetch run ${input.runId}: ${runRes.stderr.trim() || `exit ${runRes.status}`}`);
    }
    const run = v.parse(runProvenanceSchema, JSON.parse(runRes.stdout));

    if (run.repository.full_name !== CANONICAL_REPOSITORY) {
        throw new Error(`Refusing artifact from unexpected repository: ${run.repository.full_name}`);
    }
    if (!run.head_repository || run.head_repository.full_name !== CANONICAL_REPOSITORY) {
        throw new Error(
            `Refusing fork-produced artifact: head_repository is ${run.head_repository?.full_name ?? 'unknown'} (expected ${CANONICAL_REPOSITORY}).`,
        );
    }
    const allowedPaths: readonly string[] = ALLOWED_PULL_WORKFLOW_PATHS;
    if (!allowedPaths.includes(run.path)) {
        throw new Error(
            `Refusing artifact from workflow "${run.path}". Allowed producer workflows: ${ALLOWED_PULL_WORKFLOW_PATHS.join(', ')}.`,
        );
    }
    if (run.status !== 'completed' || run.conclusion !== 'success') {
        throw new Error(
            `Refusing artifact from run ${input.runId}: status=${run.status}, conclusion=${run.conclusion ?? 'none'} (requires completed/success).`,
        );
    }
    if (input.expectedSha && run.head_sha !== input.expectedSha) {
        throw new Error(`Commit mismatch for run ${input.runId}: expected ${input.expectedSha}, got ${run.head_sha}.`);
    }

    const artRes = runCommand(
        'gh',
        ['api', '--paginate', `repos/${CANONICAL_REPOSITORY}/actions/runs/${input.runId}/artifacts?per_page=100`],
        {
            cwd,
        },
    );
    if (artRes.status !== 0) {
        throw new Error(`Failed to list artifacts for run ${input.runId}: ${artRes.stderr.trim() || `exit ${artRes.status}`}`);
    }
    const availableArtifacts: Array<v.InferOutput<typeof artifactEntrySchema>> = [];
    for (const page of parsePaginatedJsonObjects(artRes.stdout)) {
        const parsed = v.parse(artifactsResponseSchema, page);
        for (const artifact of parsed.artifacts) {
            if (!artifact.expired) {
                availableArtifacts.push(artifact);
            }
        }
    }

    let selectedArtifact: v.InferOutput<typeof artifactEntrySchema> | undefined;
    if (input.artifactName) {
        selectedArtifact = availableArtifacts.find((entry) => entry.name === input.artifactName);
        if (!selectedArtifact) {
            const names = availableArtifacts.map((entry) => entry.name).join(', ') || 'none';
            throw new Error(`Artifact "${input.artifactName}" not found (or expired) on run ${input.runId}. Available: ${names}`);
        }
    } else if (availableArtifacts.length === 1) {
        selectedArtifact = availableArtifacts[0];
    } else {
        const names = availableArtifacts.map((entry) => entry.name).join(', ') || 'none';
        throw new Error(`Run ${input.runId} has ${availableArtifacts.length} non-expired artifacts (${names}); specify --artifact <name>.`);
    }
    if (!selectedArtifact) {
        throw new Error(`Unable to select artifact on run ${input.runId}.`);
    }

    const outputDir = path.resolve(cwd, input.outDir ?? path.join('.devkit', 'offload', `run-${input.runId}-${selectedArtifact.name}`));
    mkdirSync(outputDir, { recursive: true });

    const dlRes = runCommand(
        'gh',
        ['run', 'download', String(input.runId), '-R', CANONICAL_REPOSITORY, '-n', selectedArtifact.name, '-D', outputDir],
        { cwd },
    );
    if (dlRes.status !== 0) {
        throw new Error(`gh run download failed: ${dlRes.stderr.trim() || `exit ${dlRes.status}`}`);
    }

    const downloadedPaths = existsSync(outputDir) ? collectFilesRecursively(outputDir) : [];
    const files: IDownloadedArtifactFile[] = [];
    let hasDesktopBinary = false;
    for (const filePath of downloadedPaths) {
        const base = path.basename(filePath);
        let chmodApplied = false;
        if (base === 'evb-viewer-next') {
            hasDesktopBinary = true;
            if (process.platform !== 'win32') {
                chmodSync(filePath, 0o755);
                chmodApplied = true;
            }
        } else if (base === 'evb-viewer-next.exe') {
            hasDesktopBinary = true;
        }
        const bytes = readFileSync(filePath);
        const sha256 = createHash('sha256').update(bytes).digest('hex');
        files.push({
            path: filePath,
            sizeBytes: statSync(filePath).size,
            sha256,
            chmodApplied,
        });
    }

    const companionNote = hasDesktopBinary
        ? 'Note: evb-viewer-next spawns an adjacent evb-engine binary (plus evb-windows-job-launcher.exe on Windows) for document probes; stage those beside it before running document tests.'
        : null;

    return {
        repository: CANONICAL_REPOSITORY,
        runId: input.runId,
        runUrl: run.html_url,
        workflowPath: run.path,
        headSha: run.head_sha,
        artifactName: selectedArtifact.name,
        outputDir,
        files,
        companionNote,
    };
}

function main(): number {
    const parsed = parseGhaOffloadArgs(process.argv.slice(2));
    const cwd = process.cwd();

    switch (parsed.kind) {
        case 'status': {
            const localHost = probeLocalHostCapacity();
            const fleetPolicy = probeFleetPolicy();
            const concurrency = probeRepoActionsConcurrency();
            const payload = { localHost, fleetPolicy, concurrency };
            if (parsed.json) {
                process.stdout.write(`${JSON.stringify(payload, null, 2)}\n`);
                return 0;
            }
            process.stdout.write(`Repository: ${concurrency.repository} (${concurrency.scope})\n`);
            process.stdout.write(
                `GitHub Actions (Pro caps ${concurrency.accountTotalCap} total / ${concurrency.accountMacosCap} macOS; offload ceiling ${concurrency.offloadMaxActiveTotalJobs} / ${concurrency.offloadMaxActiveMacosJobs}): ` +
                    `${concurrency.activeTotalJobs} active jobs (${concurrency.runningTotalJobs} running, ${concurrency.queuedTotalJobs} queued across ${concurrency.activeRuns} run(s)), ${concurrency.activeMacosJobs} macOS.\n`,
            );
            if (localHost) {
                process.stdout.write(
                    `Local host (${localHost.host}): admit_heavy=${localHost.admitHeavy}, load=${localHost.load.toFixed(2)}/${localHost.cpus} CPUs, lanes=${localHost.lanes}${localHost.laneLimit === null ? '' : `/${localHost.laneLimit}`}, headroom=${localHost.headroomGib} GiB${localHost.reasons.length ? ` (${localHost.reasons.join(', ')})` : ''}.\n`,
                );
            } else {
                process.stdout.write('Local host: agent-env status unavailable.\n');
            }
            if (fleetPolicy) {
                const hostSummary = Object.entries(fleetPolicy.hosts)
                    .map(([name, info]) => `${name}=${info.mode}/${info.availability}`)
                    .join(', ');
                process.stdout.write(`Fleet policy: heavyPaused=${fleetPolicy.heavyPaused} (${hostSummary}).\n`);
            } else {
                process.stdout.write('Fleet policy: fleet-place status unavailable.\n');
            }
            return 0;
        }
        case 'recommend': {
            const request = validateLaneRequest({
                lane: parsed.lane,
                target: parsed.target,
                suite: parsed.suite,
                filter: parsed.filter,
                runEmulator: parsed.runEmulator,
            });
            const localHost = probeLocalHostCapacity();
            const fleetPolicy = probeFleetPolicy();
            const fleetPlan =
                request.resolvedTarget === 'linux-x64'
                    ? probeFleetPlacementPlan({
                          mem: '6G',
                          require: request.lane === 'rust-native' || request.lane === 'desktop-build' ? ['cargo'] : ['pnpm'],
                          cwd,
                      })
                    : null;
            const concurrency = probeRepoActionsConcurrency();
            const decision = decideOffloadRoute({
                request,
                flags: {
                    benchmark: parsed.benchmark,
                    visibleUi: parsed.visibleUi,
                    privateData: parsed.privateData,
                },
                localHost,
                fleetPolicy,
                fleetPlan,
                concurrency,
            });
            const payload = { request, decision, localHost, fleetPolicy, fleetPlan, concurrency };
            if (parsed.json) {
                process.stdout.write(`${JSON.stringify(payload, null, 2)}\n`);
                return 0;
            }
            process.stdout.write(`Recommendation: ${decision.action.toUpperCase()}\n`);
            for (const reason of decision.reasons) {
                process.stdout.write(`- ${reason}\n`);
            }
            process.stdout.write(`Command: ${decision.suggestedCommand}\n`);
            process.stdout.write(`Caveat: ${decision.scopeCaveat}\n`);
            return 0;
        }
        case 'dispatch': {
            const request = validateLaneRequest({
                lane: parsed.lane,
                target: parsed.target,
                suite: parsed.suite,
                filter: parsed.filter,
                runEmulator: parsed.runEmulator,
            });
            const gitState = verifyGitReadyForOffload(cwd, parsed.ref);
            const concurrency = probeRepoActionsConcurrency();
            const result = dispatchOffloadWorkflow({ request, gitState, concurrency });
            if (!parsed.json) {
                process.stdout.write(
                    `Dispatched ${result.workflow} (${result.lane} / ${result.target}) on ${result.ref} @ ${result.headSha.slice(0, 10)}\n`,
                );
                process.stdout.write(`Run ${result.runId}: ${result.runUrl}\n`);
            }
            if (parsed.wait) {
                const waitRes = defaultRunCommand('ci-wait', ['-R', CANONICAL_REPOSITORY, '-r', String(result.runId)], {
                    cwd,
                    stdio: parsed.json ? 'pipe' : 'inherit',
                });
                if (waitRes.status !== 0) {
                    if (parsed.json) {
                        process.stdout.write(`${JSON.stringify({ dispatch: result, waitExitCode: waitRes.status }, null, 2)}\n`);
                    }
                    return waitRes.status;
                }
            }
            let pullResult: IPullResult | null = null;
            if (parsed.downloadDir !== null) {
                pullResult = pullVerifiedArtifact({
                    runId: result.runId,
                    artifactName: result.expectedArtifactName,
                    expectedSha: result.headSha,
                    outDir: parsed.downloadDir,
                    cwd,
                });
                if (!parsed.json) {
                    process.stdout.write(`Downloaded artifact ${pullResult.artifactName} -> ${pullResult.outputDir}\n`);
                    for (const file of pullResult.files) {
                        process.stdout.write(`- ${file.path} (${file.sizeBytes} bytes, sha256=${file.sha256})\n`);
                    }
                    if (pullResult.companionNote) {
                        process.stdout.write(`${pullResult.companionNote}\n`);
                    }
                }
            }
            if (parsed.json) {
                process.stdout.write(`${JSON.stringify({ dispatch: result, pull: pullResult }, null, 2)}\n`);
            }
            return 0;
        }
        case 'pull': {
            const pullResult = pullVerifiedArtifact({
                runId: parsed.runId,
                artifactName: parsed.artifactName,
                expectedSha: parsed.expectedSha,
                outDir: parsed.outDir,
                cwd,
            });
            if (parsed.json) {
                process.stdout.write(`${JSON.stringify(pullResult, null, 2)}\n`);
                return 0;
            }
            process.stdout.write(
                `Verified ${pullResult.artifactName} from ${pullResult.workflowPath} run ${pullResult.runId} (${pullResult.headSha.slice(0, 10)})\n`,
            );
            process.stdout.write(`Output: ${pullResult.outputDir}\n`);
            for (const file of pullResult.files) {
                process.stdout.write(
                    `- ${file.path} (${file.sizeBytes} bytes, sha256=${file.sha256}${file.chmodApplied ? ', chmod +x' : ''})\n`,
                );
            }
            if (pullResult.companionNote) {
                process.stdout.write(`${pullResult.companionNote}\n`);
            }
            return 0;
        }
        default:
            assertNever(parsed);
    }
}

const isDirectRun = process.argv[1] !== undefined && path.resolve(process.argv[1]) === path.resolve(fileURLToPath(import.meta.url));

if (isDirectRun) {
    try {
        process.exitCode = main();
    } catch (error) {
        process.stderr.write(`${getErrorMessage(error)}\n`);
        process.exitCode = 1;
    }
}
