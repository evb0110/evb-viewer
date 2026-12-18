import { execFile } from 'node:child_process';
import { resolve } from 'node:path';
import { promisify } from 'node:util';
import { describe, expect, it } from 'vitest';
import {
    expandUnitAppShardMatrix,
    listUnitAppTestFiles,
    partitionUnitAppTestFiles,
    selectUnitAppShardFiles,
    UNIT_APP_SHARD_COUNT,
} from '@scripts/lib/unit-app-shards.mjs';

interface ICollectedFile {
    file: string;
    projectName: string;
}

const exec = promisify(execFile);

async function listProjectFiles(projects: readonly string[], shard?: number) {
    const vitest = resolve(process.cwd(), 'node_modules/vitest/vitest.mjs');
    const projectArgs = projects.flatMap((project) => ['--project', project]);
    const env = { ...process.env };
    if (shard === undefined) {
        delete env.EVB_UNIT_APP_SHARD;
    } else {
        env.EVB_UNIT_APP_SHARD = String(shard);
    }
    const { stdout } = await exec(process.execPath, [vitest, 'list', '--filesOnly', ...projectArgs, '--json'], { env });
    return JSON.parse(stdout) as ICollectedFile[];
}

describe('unit-app shards', () => {
    it('covers the exact unit-core, unit-app, and unit-policy file multiset with zero duplicates or omissions', async () => {
        const matrix = expandUnitAppShardMatrix(true);
        expect(matrix).toEqual([
            { shard: 1, projects: ['unit-core', 'unit-app', 'unit-policy'] },
            { shard: 2, projects: ['unit-app'] },
        ]);

        const [full, shardOne, shardTwo] = await Promise.all([
            listProjectFiles(['unit-core', 'unit-app', 'unit-policy']),
            listProjectFiles(matrix[0]!.projects, matrix[0]!.shard),
            listProjectFiles(matrix[1]!.projects, matrix[1]!.shard),
        ]);

        const toKey = ({ file, projectName }: ICollectedFile) => `${projectName}:${file}`;
        const combinedKeys = [...shardOne, ...shardTwo].map(toKey).sort();
        const fullKeys = full.map(toKey).sort();

        expect(shardOne.length).toBeGreaterThan(0);
        expect(shardTwo.length).toBeGreaterThan(0);
        expect(combinedKeys).toEqual(fullKeys);
        expect(new Set(combinedKeys).size).toBe(fullKeys.length);

        const shardOneProjects = new Set(shardOne.map(({ projectName }) => projectName));
        const shardTwoProjects = new Set(shardTwo.map(({ projectName }) => projectName));
        expect(shardOneProjects).toEqual(new Set(['unit-core', 'unit-app', 'unit-policy']));
        expect(shardTwoProjects).toEqual(new Set(['unit-app']));

        const fullCoreAndPolicy = full
            .filter(({ projectName }) => projectName !== 'unit-app')
            .map(toKey)
            .sort();
        const shardOneCoreAndPolicy = shardOne
            .filter(({ projectName }) => projectName !== 'unit-app')
            .map(toKey)
            .sort();
        expect(shardOneCoreAndPolicy).toEqual(fullCoreAndPolicy);
    });

    it('spreads the heaviest unit-app files across both shards and balances total weight', () => {
        const partitions = partitionUnitAppTestFiles();
        expect(partitions).toHaveLength(UNIT_APP_SHARD_COUNT);

        const [first, second] = partitions;
        expect(first!.files.length).toBeGreaterThan(0);
        expect(second!.files.length).toBeGreaterThan(0);
        expect(Math.abs(first!.totalWeight - second!.totalWeight)).toBeLessThanOrEqual(2);

        const heavyTopFive = [
            'tests/unit/app/platform/browserWindowTabs.test.ts',
            'tests/unit/app/platform/browserDocumentsFileCapability.test.ts',
            'tests/unit/app/modules/pdf-viewer/runtime/sessions/pdfViewportSessionBehavior.test.ts',
            'tests/unit/app/platform/browserPdfValidation.test.ts',
            'tests/unit/app/platform/searchCapability.test.ts',
        ];
        const firstHeavy = heavyTopFive.filter((file) => first!.files.includes(file));
        const secondHeavy = heavyTopFive.filter((file) => second!.files.includes(file));
        expect(firstHeavy.length + secondHeavy.length).toBe(heavyTopFive.length);
        expect(firstHeavy.length).toBeGreaterThanOrEqual(2);
        expect(secondHeavy.length).toBeGreaterThanOrEqual(2);
        expect(first!.files.includes('tests/unit/app/platform/browserWindowTabs.test.ts')).not.toBe(
            first!.files.includes('tests/unit/app/platform/browserDocumentsFileCapability.test.ts'),
        );
    });

    it('is deterministic across input orders and automatically includes newly added unit-app test files', () => {
        const discovered = listUnitAppTestFiles();
        const futureFiles = ['tests/unit/app/future/newFeatureAlpha.test.ts', 'tests/unit/app/future/newFeatureBeta.test.ts'];
        const withFuture = [...discovered, ...futureFiles];

        const forward = partitionUnitAppTestFiles(withFuture);
        const reversed = partitionUnitAppTestFiles([...withFuture].reverse());
        expect(reversed).toEqual(forward);

        const assigned = forward.flatMap((partition) => partition.files).sort();
        expect(assigned).toEqual([...withFuture].sort());
        expect(new Set(assigned).size).toBe(withFuture.length);
        for (const futureFile of futureFiles) {
            expect(assigned).toContain(futureFile);
        }
        expect(Math.abs(forward[0]!.totalWeight - forward[1]!.totalWeight)).toBeLessThanOrEqual(2);
    });

    it('expands an empty matrix when unit_app is unselected and rejects invalid shard inputs', () => {
        expect(expandUnitAppShardMatrix(false)).toEqual([]);
        expect(selectUnitAppShardFiles(1)).toEqual(selectUnitAppShardFiles('1'));
        expect(selectUnitAppShardFiles(2)).toEqual(selectUnitAppShardFiles('2'));

        for (const invalidShard of ['', '0', '3', 'abc', 0, 3, 1.5, Number.NaN]) {
            expect(() => selectUnitAppShardFiles(invalidShard)).toThrow('Expected a unit-app shard number from 1 to 2');
        }
        expect(() => partitionUnitAppTestFiles(['tests/unit/app/a.test.ts', 'tests/unit/app/a.test.ts'])).toThrow('unique');
    });
});
