import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { describe, expect, it } from 'vitest';

const repoRoot = fileURLToPath(new URL('../../../', import.meta.url));

interface IHostResourceBudget {
    cargoBuildJobs: number | null;
    cpuCount: number;
    isCgroupConstrained: boolean;
    memoryLimitMb: number;
    nativeIntegrationMaxWorkers: number;
    rustTestThreads: number | null;
    strictBuildNodeHeapMb: number;
    strictBuildParallelPhase2: boolean;
    ts7Checkers: number | null;
    ts7GoGc: string | null;
    ts7Workers: number;
    typecheckNodeHeapMb: number;
    typecheckParallelPhases: boolean;
    verifySerializeHeavyChecks: boolean;
    vitestMaxWorkers: number;
}

interface IHostResourceBudgetModule {
    parsePositiveInteger: (raw: string | undefined) => number | null;
    parseVitestMaxWorkersArg: (cliArgs: readonly string[]) => number | null;
    readCgroupMemoryLimitBytes: (options?: {
        cgroupProcPath?: string;
        cgroupRoot?: string;
        platform?: NodeJS.Platform;
        readText?: (filePath: string) => string;
        totalMemoryBytes?: number;
    }) => number | null;
    resolveHostResourceBudget: (options?: {
        availableParallelism?: number;
        cgroupMemoryLimitBytes?: number | null;
        constrainedMemoryBytes?: number;
        env?: NodeJS.ProcessEnv;
        memoryBudgetMb?: number;
        platform?: NodeJS.Platform;
        totalMemoryBytes?: number;
    }) => IHostResourceBudget;
}

interface ITs7TypecheckModule {
    resolveTs7ExecutionConfig: (options: { budget?: IHostResourceBudget; env?: NodeJS.ProcessEnv; projectCount: number }) => {
        checkersArgs: string[];
        childEnv: NodeJS.ProcessEnv;
        workerCount: number;
    };
}

interface ITypecheckNodeEnvModule {
    withNodeHeap: (env?: NodeJS.ProcessEnv, heapMb?: number) => NodeJS.ProcessEnv;
}

interface IStrictBuildModule {
    getStrictBuildEnv: (env?: NodeJS.ProcessEnv) => NodeJS.ProcessEnv;
}

const budgetModule = (await import(
    pathToFileURL(path.resolve(repoRoot, 'scripts/lib/host-resource-budget.mjs')).href
)) as IHostResourceBudgetModule;
const ts7Module = (await import(pathToFileURL(path.resolve(repoRoot, 'scripts/run-ts7-typecheck.mjs')).href)) as ITs7TypecheckModule;
const typecheckNodeEnvModule = (await import(
    pathToFileURL(path.resolve(repoRoot, 'scripts/typecheckNodeEnv.mjs')).href
)) as ITypecheckNodeEnvModule;
const strictBuildModule = (await import(pathToFileURL(path.resolve(repoRoot, 'scripts/run-build-strict.mjs')).href)) as IStrictBuildModule;

const GIB = 1024 * 1024 * 1024;

describe('host resource budget detection and tiering', () => {
    it('walks Linux cgroup v2 ancestors and returns the tightest finite memory.max or memory.high limit', () => {
        const files: Record<string, string> = {
            '/proc/self/cgroup': '0::/user.slice/user-1000.slice/agent-lane.scope\n',
            '/sys/fs/cgroup/user.slice/user-1000.slice/agent-lane.scope/memory.max': `${6 * GIB}\n`,
            '/sys/fs/cgroup/user.slice/user-1000.slice/agent-lane.scope/memory.high': 'max\n',
            '/sys/fs/cgroup/user.slice/user-1000.slice/memory.max': `${12 * GIB}\n`,
            '/sys/fs/cgroup/user.slice/user-1000.slice/memory.high': `${5 * GIB}\n`,
            '/sys/fs/cgroup/memory.max': 'max\n',
        };
        const readText = (filePath: string) => {
            const value = files[filePath];
            if (value === undefined) {
                throw new Error(`ENOENT: ${filePath}`);
            }
            return value;
        };

        expect(
            budgetModule.readCgroupMemoryLimitBytes({
                platform: 'linux',
                readText,
                totalMemoryBytes: 32 * GIB,
            }),
        ).toBe(5 * GIB);

        expect(
            budgetModule.readCgroupMemoryLimitBytes({
                platform: 'darwin',
                readText,
                totalMemoryBytes: 32 * GIB,
            }),
        ).toBeNull();
    });

    it('falls back to Linux cgroup v1 memory.limit_in_bytes and ignores unlimited sentinels', () => {
        const files: Record<string, string> = {
            '/proc/self/cgroup': '4:memory:/docker/abc123\n',
            '/sys/fs/cgroup/memory/docker/abc123/memory.limit_in_bytes': `${6 * GIB}\n`,
            '/sys/fs/cgroup/memory/memory.limit_in_bytes': '9223372036854771712\n',
        };
        const readText = (filePath: string) => {
            const value = files[filePath];
            if (value === undefined) {
                throw new Error(`ENOENT: ${filePath}`);
            }
            return value;
        };

        expect(
            budgetModule.readCgroupMemoryLimitBytes({
                platform: 'linux',
                readText,
                totalMemoryBytes: 32 * GIB,
            }),
        ).toBe(6 * GIB);
    });

    it('scales concurrency down cleanly for 6 GiB containers on high-core hosts', () => {
        const sixGbContainer = budgetModule.resolveHostResourceBudget({
            availableParallelism: 16,
            cgroupMemoryLimitBytes: 6 * GIB,
            constrainedMemoryBytes: 6 * GIB,
            env: {},
            platform: 'linux',
            totalMemoryBytes: 32 * GIB,
        });

        expect(sixGbContainer).toEqual({
            cargoBuildJobs: 2,
            cpuCount: 16,
            isCgroupConstrained: true,
            memoryLimitMb: 6_144,
            nativeIntegrationMaxWorkers: 2,
            rustTestThreads: 2,
            strictBuildNodeHeapMb: 4_096,
            strictBuildParallelPhase2: false,
            ts7Checkers: 1,
            ts7GoGc: '50',
            ts7Workers: 1,
            typecheckNodeHeapMb: 3_584,
            typecheckParallelPhases: false,
            verifySerializeHeavyChecks: true,
            vitestMaxWorkers: 2,
        });
    });

    it('keeps agent-env --mem 6G (9 GiB cgroup cap) serialized and within budget', () => {
        const agentEnv6G = budgetModule.resolveHostResourceBudget({
            availableParallelism: 12,
            cgroupMemoryLimitBytes: 9 * GIB,
            constrainedMemoryBytes: 9 * GIB,
            env: {},
            platform: 'linux',
            totalMemoryBytes: 32 * GIB,
        });

        expect(agentEnv6G.memoryLimitMb).toBe(9_216);
        expect(agentEnv6G.verifySerializeHeavyChecks).toBe(true);
        expect(agentEnv6G.typecheckParallelPhases).toBe(false);
        expect(agentEnv6G.ts7Workers).toBe(1);
        expect(agentEnv6G.ts7Checkers).toBe(1);
        expect(agentEnv6G.ts7GoGc).toBe('50');
        expect(agentEnv6G.vitestMaxWorkers).toBe(3);
        expect(agentEnv6G.cargoBuildJobs).toBe(3);
        expect(agentEnv6G.rustTestThreads).toBe(3);
    });

    it('preserves GitHub Actions 16 GiB 4-core parallelism and workstation speed', () => {
        const githubRunner = budgetModule.resolveHostResourceBudget({
            availableParallelism: 4,
            cgroupMemoryLimitBytes: null,
            constrainedMemoryBytes: 0,
            env: {},
            platform: 'linux',
            totalMemoryBytes: 16 * GIB,
        });

        expect(githubRunner.vitestMaxWorkers).toBe(3);
        expect(githubRunner.nativeIntegrationMaxWorkers).toBe(3);
        expect(githubRunner.verifySerializeHeavyChecks).toBe(false);
        expect(githubRunner.typecheckParallelPhases).toBe(true);
        expect(githubRunner.ts7Workers).toBe(2);
        expect(githubRunner.ts7Checkers).toBe(2);
        expect(githubRunner.typecheckNodeHeapMb).toBe(4_096);
        expect(githubRunner.strictBuildNodeHeapMb).toBe(6_144);
        expect(githubRunner.strictBuildParallelPhase2).toBe(true);
        expect(githubRunner.cargoBuildJobs).toBeNull();
        expect(githubRunner.rustTestThreads).toBeNull();

        const largeWorkstation = budgetModule.resolveHostResourceBudget({
            availableParallelism: 16,
            cgroupMemoryLimitBytes: null,
            constrainedMemoryBytes: 0,
            env: {},
            platform: 'darwin',
            totalMemoryBytes: 36 * GIB,
        });

        expect(largeWorkstation.vitestMaxWorkers).toBe(8);
        expect(largeWorkstation.ts7Workers).toBe(4);
        expect(largeWorkstation.ts7Checkers).toBeNull();
        expect(largeWorkstation.ts7GoGc).toBeNull();
    });

    it('shares one agent reservation across TypeScript projects, including explicit worker requests', () => {
        const budget = budgetModule.resolveHostResourceBudget({
            availableParallelism: 16,
            env: {},
            memoryBudgetMb: 36_864,
        });
        for (const [slots, projects, workers, perProject] of [
            [1, 6, 1, 1],
            [2, 6, 2, 1],
            [5, 2, 2, 2],
            [4, 1, 1, 4],
        ] as const) {
            const env = { AGENT_ENV_BOOKED: '1', GOMAXPROCS: String(slots), EVB_TYPECHECK_WORKERS: '4' };
            const config = ts7Module.resolveTs7ExecutionConfig({ budget, env, projectCount: projects });
            expect(config.workerCount).toBe(workers);
            expect(config.childEnv.GOMAXPROCS).toBe(String(perProject));
            expect(env.GOMAXPROCS).toBe(String(slots));
        }
        const standalone = ts7Module.resolveTs7ExecutionConfig({ budget, env: { GOMAXPROCS: '2' }, projectCount: 6 });
        expect(standalone.workerCount).toBe(4);
        expect(standalone.childEnv.GOMAXPROCS).toBe('2');
    });

    it('respects EVB_MEMORY_BUDGET_MB across ts7, typecheck heap, and strict build env helpers', () => {
        const sixGbBudget = budgetModule.resolveHostResourceBudget({
            availableParallelism: 12,
            cgroupMemoryLimitBytes: null,
            constrainedMemoryBytes: 0,
            env: { EVB_MEMORY_BUDGET_MB: '6144' },
            totalMemoryBytes: 32 * GIB,
        });

        expect(sixGbBudget.memoryLimitMb).toBe(6_144);
        expect(
            ts7Module.resolveTs7ExecutionConfig({
                budget: sixGbBudget,
                env: {},
                projectCount: 12,
            }),
        ).toEqual({
            checkersArgs: ['--checkers', '1'],
            childEnv: { GOGC: '50' },
            workerCount: 1,
        });

        // Explicit user env overrides remain respected.
        expect(
            ts7Module.resolveTs7ExecutionConfig({
                budget: sixGbBudget,
                env: { EVB_TYPECHECK_WORKERS: '3', GOGC: '100' },
                projectCount: 12,
            }),
        ).toEqual({
            checkersArgs: ['--checkers', '1'],
            childEnv: { EVB_TYPECHECK_WORKERS: '3', GOGC: '100' },
            workerCount: 3,
        });

        expect(typecheckNodeEnvModule.withNodeHeap({ EVB_MEMORY_BUDGET_MB: '6144' }).NODE_OPTIONS).toBe('--max-old-space-size=3584');
        expect(strictBuildModule.getStrictBuildEnv({ EVB_MEMORY_BUDGET_MB: '6144' }).NODE_OPTIONS).toBe('--max-old-space-size=4096');
        expect(
            strictBuildModule.getStrictBuildEnv({
                EVB_MEMORY_BUDGET_MB: '6144',
                NODE_OPTIONS: '--max-old-space-size=5120',
            }).NODE_OPTIONS,
        ).toBe('--max-old-space-size=5120');

        expect(budgetModule.parseVitestMaxWorkersArg(['--maxWorkers=4'])).toBe(4);
        expect(budgetModule.parseVitestMaxWorkersArg(['--max-workers', '2'])).toBe(2);
        expect(budgetModule.parseVitestMaxWorkersArg(['--maxWorkers=1foo'])).toBeNull();
        expect(budgetModule.parseVitestMaxWorkersArg(['--max-workers', '0'])).toBeNull();
    });
});
