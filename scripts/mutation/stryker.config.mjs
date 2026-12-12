/**
 * On-demand StrykerJS configuration for EVB Viewer (#2106, PR-G).
 *
 * Scoped strictly to Vitest `unit-core` (see vitest.shared.config.ts).
 * Invoked via `node scripts/mutation/run.mjs --ts <file>` using pinned
 * `pnpm dlx` packages (@stryker-mutator/core@10.1.1 and
 * @stryker-mutator/vitest-runner@10.1.1) with zero package.json changes.
 *
 * Advisory report only: `thresholds.break` is intentionally `null`.
 */

import process from 'node:process';

const rawMutate = process.env.EVB_MUTATION_MUTATE?.trim() ?? '';
const mutateTargets = rawMutate
    ? rawMutate
          .split(',')
          .map((entry) => entry.trim())
          .filter(Boolean)
    : [];

const parsedConcurrency = Number.parseInt(process.env.EVB_MUTATION_CONCURRENCY ?? '', 10);
const concurrency = Number.isInteger(parsedConcurrency) && parsedConcurrency > 0 ? parsedConcurrency : 2;

const parsedTimeoutMs = Number.parseInt(process.env.EVB_MUTATION_TIMEOUT_MS ?? '', 10);
const timeoutMS = Number.isInteger(parsedTimeoutMs) && parsedTimeoutMs > 0 ? parsedTimeoutMs : 15_000;

const reportJsonPath = process.env.EVB_MUTATION_REPORT_JSON?.trim() || undefined;
const tempDirName = process.env.EVB_MUTATION_TEMP_DIR?.trim() || undefined;
const vitestConfigFile = process.env.EVB_MUTATION_VITEST_CONFIG?.trim() || 'vitest.config.ts';

/** @type {Record<string, unknown>} */
const config = {
    packageManager: 'pnpm',
    testRunner: 'vitest',
    plugins: ['@stryker-mutator/vitest-runner'],
    vitest: {
        configFile: vitestConfigFile,
        related: false,
    },
    mutate: mutateTargets,
    coverageAnalysis: 'perTest',
    checkers: [],
    tsconfigFile: '',
    reporters: reportJsonPath ? ['json', 'clear-text'] : ['clear-text'],
    ...(reportJsonPath ? { jsonReporter: { fileName: reportJsonPath } } : {}),
    ...(tempDirName ? { tempDirName } : {}),
    cleanTempDir: 'always',
    concurrency,
    timeoutMS,
    timeoutFactor: 2.5,
    thresholds: {
        high: 80,
        low: 60,
        break: null,
    },
    ignorePatterns: [
        '.git',
        '.devkit',
        '.nuxt/**',
        '!.nuxt/tsconfig.json',
        '.output',
        'coverage',
        'dist',
        'dist-electron',
        'landing',
        'native',
        'public',
        'resources',
        'tests/e2e',
        'tests/fixtures/electron',
        'tests/fixtures/release',
        'tests/integration',
    ],
};

export default config;
