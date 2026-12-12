import { existsSync, globSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import ts from 'typescript';
import { describe, expect, it } from 'vitest';

const repoRoot = fileURLToPath(new URL('../../../', import.meta.url));

interface IWorkspaceTypecheckExports {
    FULL_TYPECHECK_PROJECTS: string[];
    TYPECHECK_EXEMPT_WORKSPACE_PACKAGES: Record<string, string>;
    getWorkspacePackageTypecheckPlan: (options?: { projectRoot?: string; projects?: string[] }) => {
        command: {
            args: string[];
            command: string;
        };
        skipped: Array<{
            packageRoot: string;
            reason: string;
        }>;
    };
}

const workspaceTypecheck = (await import(
    pathToFileURL(path.resolve(repoRoot, 'scripts/run-workspace-package-typecheck.mjs')).href
)) as IWorkspaceTypecheckExports;

function readJsonConfig(relativePath: string): {
    compilerOptions?: Record<string, unknown>;
    extends?: string | string[];
    files?: string[];
    include?: string[];
    references?: Array<{ path: string }>;
} {
    const absolutePath = path.resolve(repoRoot, relativePath);
    const parsed = ts.readConfigFile(absolutePath, (filePath) => readFileSync(filePath, 'utf8'));
    if (parsed.error) {
        throw new Error(`Failed to parse ${relativePath}: ${ts.flattenDiagnosticMessageText(parsed.error.messageText, '\n')}`);
    }
    return parsed.config as {
        compilerOptions?: Record<string, unknown>;
        extends?: string | string[];
        files?: string[];
        include?: string[];
        references?: Array<{ path: string }>;
    };
}

function getPlannedTs7Projects(): string[] {
    const plan = workspaceTypecheck.getWorkspacePackageTypecheckPlan({
        projectRoot: repoRoot,
        projects: workspaceTypecheck.FULL_TYPECHECK_PROJECTS,
    });
    const projects: string[] = [];
    for (let index = 0; index < plan.command.args.length; index += 1) {
        if (plan.command.args[index] === '-p') {
            const project = plan.command.args[index + 1];
            if (project !== undefined) {
                projects.push(project);
            }
        }
    }
    return projects;
}

function getStrictBooleanFlags(compilerOptions: Record<string, unknown>): Record<string, boolean | string> {
    const flags: Record<string, boolean | string> = {};
    for (const [key, value] of Object.entries(compilerOptions)) {
        if (key === 'paths') {
            continue;
        }
        if (typeof value === 'boolean' || typeof value === 'string') {
            flags[key] = value;
        }
    }
    return flags;
}

function extractLandingCompilerOptions(): Record<string, unknown> {
    const sourceText = readFileSync(path.resolve(repoRoot, 'landing/nuxt.config.ts'), 'utf8');
    const sourceFile = ts.createSourceFile('landing/nuxt.config.ts', sourceText, ts.ScriptTarget.Latest);
    let compilerOptionsObj: ts.ObjectLiteralExpression | undefined;

    function visit(node: ts.Node) {
        if (
            ts.isPropertyAssignment(node) &&
            ts.isIdentifier(node.name) &&
            node.name.text === 'compilerOptions' &&
            ts.isObjectLiteralExpression(node.initializer)
        ) {
            compilerOptionsObj = node.initializer;
            return;
        }
        ts.forEachChild(node, visit);
    }
    visit(sourceFile);

    if (!compilerOptionsObj) {
        throw new Error('Could not locate typescript.tsConfig.compilerOptions in landing/nuxt.config.ts.');
    }

    const result: Record<string, unknown> = {};
    for (const prop of compilerOptionsObj.properties) {
        if (!ts.isPropertyAssignment(prop) || !ts.isIdentifier(prop.name)) {
            continue;
        }
        const key = prop.name.text;
        if (prop.initializer.kind === ts.SyntaxKind.TrueKeyword) {
            result[key] = true;
        } else if (prop.initializer.kind === ts.SyntaxKind.FalseKeyword) {
            result[key] = false;
        } else if (ts.isStringLiteral(prop.initializer)) {
            result[key] = prop.initializer.text;
        }
    }
    return result;
}

describe('TypeScript config & typecheck coverage policy', () => {
    it('keeps every TS7 typecheck project non-empty and non-solution-style', () => {
        const projects = getPlannedTs7Projects();
        expect(projects.length).toBeGreaterThan(0);

        for (const project of projects) {
            const rawConfig = readJsonConfig(project);
            const isSolutionOnly =
                Array.isArray(rawConfig.files) &&
                rawConfig.files.length === 0 &&
                Array.isArray(rawConfig.references) &&
                rawConfig.references.length > 0;
            expect(isSolutionOnly, `${project} is a solution-style tsconfig and would be a silent 0-file no-op under tsc -p`).toBe(false);

            const absoluteProjectPath = path.resolve(repoRoot, project);
            const projectDir = path.dirname(absoluteProjectPath);
            const parsed = ts.parseJsonConfigFileContent(rawConfig, ts.sys, projectDir, undefined, absoluteProjectPath);
            const relativeRoot = path.relative(repoRoot, projectDir).split(path.sep).join('/');
            const ownFiles = parsed.fileNames.filter((fileName) => {
                const rel = path.relative(repoRoot, fileName).split(path.sep).join('/');
                if (relativeRoot === '') {
                    return true;
                }
                return rel.startsWith(`${relativeRoot}/`);
            });
            expect(ownFiles.length, `${project} resolved 0 source files under ${relativeRoot || '.'}`).toBeGreaterThan(0);
        }
    });

    it('prevents stale workspace typecheck exemptions and keeps package includes complete', () => {
        const packageTsconfigs = globSync('packages/*/tsconfig.json', { cwd: repoRoot });
        for (const relPath of packageTsconfigs) {
            const packageRoot = path.dirname(relPath).split(path.sep).join('/');
            expect(
                Object.prototype.hasOwnProperty.call(workspaceTypecheck.TYPECHECK_EXEMPT_WORKSPACE_PACKAGES, packageRoot),
                `${packageRoot} has a tsconfig.json and should not stay in TYPECHECK_EXEMPT_WORKSPACE_PACKAGES`,
            ).toBe(false);

            const config = readJsonConfig(relPath);
            expect(config.include, `${relPath} should include "./**/*.ts" so new subdirectories cannot be silently skipped`).toContain(
                './**/*.ts',
            );
        }

        for (const exemptRoot of Object.keys(workspaceTypecheck.TYPECHECK_EXEMPT_WORKSPACE_PACKAGES)) {
            expect(existsSync(path.resolve(repoRoot, exemptRoot)), `Stale exemption ${exemptRoot} does not exist`).toBe(true);
        }
    });

    it('keeps strict compiler flags aligned across tsconfig.base.json, sub-projects, and landing/nuxt.config.ts', () => {
        const baseConfig = readJsonConfig('tsconfig.base.json');
        const baseFlags = getStrictBooleanFlags(baseConfig.compilerOptions ?? {});
        const landingOptions = extractLandingCompilerOptions();

        for (const [flag, expectedValue] of Object.entries(baseFlags)) {
            if (flag === 'allowArbitraryExtensions') {
                continue;
            }
            expect(landingOptions[flag], `landing/nuxt.config.ts compilerOptions.${flag} drifted from tsconfig.base.json`).toBe(
                expectedValue,
            );
        }

        const subTsconfigs = [
            'tsconfig.json',
            'tsconfig.scripts.json',
            'tsconfig.scripts-js.json',
            'electron/tsconfig.json',
            'server/tsconfig.json',
            'tests/tsconfig.json',
            ...globSync('packages/*/tsconfig.json', { cwd: repoRoot }),
        ];

        for (const relPath of subTsconfigs) {
            const config = readJsonConfig(relPath);
            const opts = config.compilerOptions ?? {};
            for (const [flag, expectedValue] of Object.entries(baseFlags)) {
                if (Object.prototype.hasOwnProperty.call(opts, flag)) {
                    expect(opts[flag], `${relPath} weakens tsconfig.base.json compilerOptions.${flag}`).toBe(expectedValue);
                }
            }
        }

        // Prevent tsBuildInfoFile inheritance collisions with root tsconfig.json
        for (const relPath of ['server/tsconfig.json', 'tests/tsconfig.json']) {
            const config = readJsonConfig(relPath);
            expect(
                config.compilerOptions?.incremental,
                `${relPath} must set incremental: false to avoid colliding on nuxt.tsbuildinfo`,
            ).toBe(false);
        }

        // Ensure vitest.config.ts is included in tests/tsconfig.json
        const testsConfig = readJsonConfig('tests/tsconfig.json');
        expect(testsConfig.include).toContain('../vitest.config.ts');
    });

    it('forbids dead ambient module declarations under types/ and electron/types/', () => {
        const ambientFiles = [
            ...globSync('types/**/*.d.ts', { cwd: repoRoot }),
            ...globSync('electron/types/**/*.d.ts', { cwd: repoRoot }),
        ];
        const sourceFiles = globSync('{app,electron,packages,scripts,server,tests,landing}/**/*.{ts,mts,cts,tsx,vue}', {
            cwd: repoRoot,
            exclude: ['**/node_modules/**', '**/.nuxt/**', '**/dist/**'],
        });
        const allSourceText = sourceFiles.map((file) => readFileSync(path.resolve(repoRoot, file), 'utf8')).join('\n');

        for (const relPath of ambientFiles) {
            const text = readFileSync(path.resolve(repoRoot, relPath), 'utf8');
            const matches = [...text.matchAll(/declare\s+module\s+['"]([^'"]+)['"]/gu)];
            for (const match of matches) {
                const moduleName = match[1];
                if (!moduleName) {
                    continue;
                }
                const escaped = moduleName.replace(/[.*+?^${}()|[\]\\]/gu, '\\$&');
                const importPattern = new RegExp(`['"]${escaped}['"]`, 'u');
                expect(
                    importPattern.test(allSourceText),
                    `Ambient declaration for "${moduleName}" in ${relPath} has no matching import anywhere in the codebase`,
                ).toBe(true);
            }
        }
    });
});
