import {globSync, readFileSync} from 'node:fs';
import {fileURLToPath} from 'node:url';
import ts from 'typescript';
import {describe, expect, it} from 'vitest';

const repoRoot = fileURLToPath(new URL('../../../', import.meta.url));
const SCANNED_SOURCE_GLOBS = [
    'electron/**/*.{ts,mts,cts,js,mjs,cjs}',
    'packages/node-runtime/**/*.{ts,mts,cts,js,mjs,cjs}',
    'packages/wasm-runtime/**/*.{ts,mts,cts,js,mjs,cjs}',
    'packages/{djvu-core,ocr-core}/**/*.{ts,mts,cts,js,mjs,cjs}',
];
const SYNC_WASM_CONSTRUCTORS = new Set(['Module', 'Instance']);
const WASM_BYTE_COMPILERS = new Set(['compile', 'compileStreaming', 'instantiate', 'instantiateStreaming']);
const VERIFIED_LOADER = 'packages/node-runtime/verifiedWasmLoader.ts';
const SCAN_CLEANUP_VERIFIERS = [
    'electron/features/scan-cleanup/engine/scanCleanupEngineWorker.ts',
    'electron/features/scan-cleanup/engine/scanCleanupEngineThreadsController.ts',
];
const MODULE_ONLY_INSTANTIATIONS = new Map([
    ['packages/node-runtime/qpdfWasmRunner.ts', 'wasmModule'],
    ['packages/djvu-core/djvuLibreEngine.ts', 'engine.module'],
    ['packages/ocr-core/tesseractEngine.ts', 'engine.module'],
]);
const HOST_COMBINE_RUNNER = 'packages/node-runtime/pdfImageCombineHostWasmRunner.ts';

// Dedicated worker threads may compile and instantiate synchronously: they
// never block the Electron main thread.
const WORKER_ENTRY_FILES = new Set([
    'packages/node-runtime/pdfImageCombineStagedHostWorker.ts',
    'packages/node-runtime/pdfImageCombinePrepareWorker.ts',
    'electron/features/scan-cleanup/engine/scanCleanupEngineWorker.ts',
    'electron/features/scan-cleanup/engine/scanCleanupEngineThreadsController.ts',
    'electron/features/scan-cleanup/engine/scanCleanupEngineThreadWorker.ts',
]);

// Shared runners that still construct synchronously on a caller's thread.
// Each entry must still contain a violation, so a migrated file fails here
// until its exemption is removed.
const PENDING_MIGRATION_FILES = new Set([
    // TODO(PW-00 D1): async PageOps runner `getTool` instantiation.
    'packages/node-runtime/pdfPageOpsWasmRunner.ts',
    // TODO(PW-00 D3): serialized async Desktop Search runner instantiation.
    'packages/wasm-runtime/nativeWasmTool.ts',
]);

interface IWasmConstructorViolation {
    path: string;
    line: number;
    finding: string;
    workerSource?: string;
}

interface IWasmConstructorAnalysis {
    violations: IWasmConstructorViolation[];
    workerSources: string[];
    byteCompilers: IWasmConstructorViolation[];
}

function scriptKindFor(path: string): ts.ScriptKind {
    return /\.[cm]?js$/u.test(path) ? ts.ScriptKind.JS : ts.ScriptKind.TS;
}

function unwrapParentheses(node: ts.Expression): ts.Expression {
    let current = node;
    while (ts.isParenthesizedExpression(current)) {
        current = current.expression;
    }
    return current;
}

function readWasmMethodName(node: ts.CallExpression | ts.NewExpression): string | null {
    const callee = unwrapParentheses(node.expression);
    let owner: ts.Expression;
    let member: string;
    if (ts.isPropertyAccessExpression(callee)) {
        owner = callee.expression;
        member = callee.name.text;
    } else if (ts.isElementAccessExpression(callee) && ts.isStringLiteralLike(callee.argumentExpression)) {
        owner = callee.expression;
        member = callee.argumentExpression.text;
    } else {
        return null;
    }
    const ownerExpression = unwrapParentheses(owner);
    if (!ts.isIdentifier(ownerExpression) || ownerExpression.text !== 'WebAssembly') {
        return null;
    }
    return member;
}

function hasEvalWorkerOptions(node: ts.CallExpression | ts.NewExpression): boolean {
    const options = node.arguments?.[1];
    if (options === undefined || !ts.isObjectLiteralExpression(options)) {
        return false;
    }
    return options.properties.some(
        (property) =>
            ts.isPropertyAssignment(property) &&
            ts.isIdentifier(property.name) &&
            property.name.text === 'eval' &&
            property.initializer.kind === ts.SyntaxKind.TrueKeyword,
    );
}

// Worker source text as it runs: cooked template parts with each
// substitution replaced by an identifier, so the text still parses as JS.
function readWorkerSourceText(literal: ts.Expression): string | null {
    const expression = unwrapParentheses(literal);
    if (ts.isStringLiteral(expression) || ts.isNoSubstitutionTemplateLiteral(expression)) {
        return expression.text;
    }
    if (ts.isTemplateExpression(expression)) {
        return expression.head.text + expression.templateSpans.map((span) => `__evbSubstitution__${span.literal.text}`).join('');
    }
    return null;
}

function analyzeSource(path: string, text: string, lineOffset = 0, workerSource?: string): IWasmConstructorAnalysis {
    const sourceFile = ts.createSourceFile(path, text, ts.ScriptTarget.Latest, true, scriptKindFor(path));
    const violations: IWasmConstructorViolation[] = [];
    const workerSources: string[] = [];
    const byteCompilers: IWasmConstructorViolation[] = [];
    const constInitializers = new Map<string, ts.Expression>();
    const evalWorkerSources: ts.Expression[] = [];

    const lineOf = (node: ts.Node) => sourceFile.getLineAndCharacterOfPosition(node.getStart(sourceFile)).line + 1 + lineOffset;
    const visit = (node: ts.Node) => {
        if (ts.isVariableDeclaration(node) && ts.isIdentifier(node.name) && node.initializer !== undefined) {
            constInitializers.set(node.name.text, node.initializer);
        }
        if (ts.isNewExpression(node) || ts.isCallExpression(node)) {
            const method = readWasmMethodName(node);
            if (method !== null) {
                const finding = method === 'Module' || method === 'Instance' ? `new WebAssembly.${method}` : `WebAssembly.${method}`;
                const findingAtNode = {path, line: lineOf(node), finding, ...(workerSource === undefined ? {} : {workerSource})};
                if (ts.isNewExpression(node) && SYNC_WASM_CONSTRUCTORS.has(method)) {
                    violations.push(findingAtNode);
                }
                const moduleOnly =
                    method === 'instantiate' &&
                    node.arguments?.[0]?.getText(sourceFile) === MODULE_ONLY_INSTANTIATIONS.get(path) &&
                    MODULE_ONLY_INSTANTIATIONS.has(path);
                if (method === 'Module' || (WASM_BYTE_COMPILERS.has(method) && !moduleOnly)) {
                    byteCompilers.push(findingAtNode);
                }
            }
        }
        if ((ts.isNewExpression(node) || ts.isCallExpression(node)) && hasEvalWorkerOptions(node) && node.arguments?.[0] !== undefined) {
            evalWorkerSources.push(node.arguments[0]);
        }
        ts.forEachChild(node, visit);
    };
    visit(sourceFile);

    for (const sourceArgument of evalWorkerSources) {
        const argument = unwrapParentheses(sourceArgument);
        const name = ts.isIdentifier(argument) ? argument.text : `<inline:${String(lineOf(argument))}>`;
        const literal = ts.isIdentifier(argument) ? constInitializers.get(argument.text) : argument;
        const sourceText = literal === undefined ? null : readWorkerSourceText(literal);
        if (literal === undefined || sourceText === null) {
            violations.push({path, line: lineOf(argument), finding: 'unanalyzable eval Worker source', workerSource: name});
            continue;
        }
        workerSources.push(name);
        const embedded = analyzeSource(`${path}#${name}.js`, sourceText, lineOf(literal) - 1, name);
        violations.push(...embedded.violations.map((violation) => ({...violation, path})));
        byteCompilers.push(...embedded.byteCompilers.map((violation) => ({...violation, path})));
    }
    return {violations, workerSources, byteCompilers};
}

function formatViolation({path, line, finding, workerSource}: IWasmConstructorViolation) {
    return `${path}:${String(line)} ${finding}${workerSource === undefined ? '' : ` (in Worker source ${workerSource})`}`;
}

function listScannedSourcePaths(): string[] {
    return globSync(SCANNED_SOURCE_GLOBS, {cwd: repoRoot, exclude: (path) => path.includes('node_modules') || path.endsWith('.d.ts')})
        .map((path) => path.replaceAll('\\', '/'))
        .sort();
}

function analyzeRepository() {
    const reported: IWasmConstructorViolation[] = [];
    const compileSites: IWasmConstructorViolation[] = [];
    const pendingWithViolations = new Set<string>();
    const pendingHostInstances: IWasmConstructorViolation[] = [];
    for (const path of listScannedSourcePaths()) {
        const {violations, byteCompilers} = analyzeSource(path, readFileSync(`${repoRoot}${path}`, 'utf8'));
        compileSites.push(...byteCompilers);

        if (violations.length === 0 || WORKER_ENTRY_FILES.has(path)) {
            continue;
        }
        if (PENDING_MIGRATION_FILES.has(path)) {
            pendingWithViolations.add(path);
            continue;
        }
        for (const violation of violations) {
            // PW-00b migrated compilation. Track the existing instantiations separately.
            if (path === VERIFIED_LOADER && violation.finding === 'new WebAssembly.Module') {
                continue;
            }
            if (path === HOST_COMBINE_RUNNER && violation.finding === 'new WebAssembly.Instance') {
                pendingHostInstances.push(violation);
            } else {
                reported.push(violation);
            }
        }
    }
    return {reported, pendingWithViolations, pendingHostInstances, compileSites};
}

describe('Wasm constructor policy', () => {
    it('reports both synchronous constructor forms with whitespace, comments, parentheses and element access', () => {
        const source = [
            'const a = new WebAssembly.Module(bytes);',
            'const b = new WebAssembly.Instance(a, imports);',
            'const c = new /* inline */ WebAssembly',
            '    // line comment',
            '    . Module (bytes);',
            "const d = new (WebAssembly['Instance'])(a);",
            'const e = await WebAssembly.compile(bytes);',
            'const f = await WebAssembly.instantiate(e, imports);',
            '// new WebAssembly.Module(bytes) in a comment is not code',
            "const g = 'new WebAssembly.Instance(a)';",
        ].join('\n');

        expect(analyzeSource('seed.ts', source).violations.map(formatViolation)).toEqual([
            'seed.ts:1 new WebAssembly.Module',
            'seed.ts:2 new WebAssembly.Instance',
            'seed.ts:3 new WebAssembly.Module',
            'seed.ts:6 new WebAssembly.Instance',
        ]);
    });

    it('parses eval Worker source text as JavaScript', () => {
        const source = [
            'const WORKER_SCRIPT = `',
            'const {workerData} = require("node:worker_threads");',
            'const instance = new WebAssembly.Instance(workerData.wasmModule, {evb_host: ${hostName}});',
            '`;',
            'const SAFE_SCRIPT = `await WebAssembly.instantiate(workerData.wasmModule);`;',
            'new Worker(WORKER_SCRIPT, {eval: true, workerData: {}});',
            'spawnWorker(SAFE_SCRIPT, {eval: true});',
            "new Worker('new WebAssembly.Module(bytes)', {eval: true});",
            'new Worker(buildScript(), {eval: true});',
        ].join('\n');

        const analysis = analyzeSource('seed.mjs', source);

        expect(analysis.byteCompilers.map(formatViolation)).toEqual([
            'seed.mjs:5 WebAssembly.instantiate (in Worker source SAFE_SCRIPT)',
            'seed.mjs:8 new WebAssembly.Module (in Worker source <inline:8>)',
        ]);
        expect(analysis.workerSources).toEqual(['WORKER_SCRIPT', 'SAFE_SCRIPT', '<inline:8>']);
        expect(analysis.violations.map(formatViolation)).toEqual([
            'seed.mjs:3 new WebAssembly.Instance (in Worker source WORKER_SCRIPT)',
            'seed.mjs:8 new WebAssembly.Module (in Worker source <inline:8>)',
            'seed.mjs:9 unanalyzable eval Worker source (in Worker source <inline:9>)',
        ]);
    });

    it('rejects eval launches in the host-combine runner, including the injected constructor', () => {
        const path = HOST_COMBINE_RUNNER;
        const source = readFileSync(`${repoRoot}${path}`, 'utf8');
        const {workerSources, violations} = analyzeSource(path, source);

        expect(workerSources).toEqual([]);
        expect(violations.filter(({workerSource}) => workerSource !== undefined)).toEqual([]);
        expect(source).not.toMatch(/\beval\s*:\s*true\b/u);
    });

    it('reports synchronous constructors outside dedicated workers and known pending migrations', () => {
        for (const path of WORKER_ENTRY_FILES) {
            expect(analyzeSource(path, readFileSync(`${repoRoot}${path}`, 'utf8')).violations).not.toHaveLength(0);
        }

        const {reported, pendingWithViolations, pendingHostInstances} = analyzeRepository();

        expect(reported.map(formatViolation)).toEqual([]);
        expect([...pendingWithViolations].sort()).toEqual([...PENDING_MIGRATION_FILES].sort());
        expect(pendingHostInstances.map(({workerSource}) => workerSource ?? HOST_COMBINE_RUNNER)).toEqual([
            HOST_COMBINE_RUNNER,
            HOST_COMBINE_RUNNER,
        ]);
    });
    it('allows byte compilation only in the verified loader and the two existing Scan Cleanup verifiers', () => {
        const {compileSites} = analyzeRepository();
        expect(compileSites.map(({path, finding, workerSource}) => [path, finding, workerSource])).toEqual([
            ...SCAN_CLEANUP_VERIFIERS.toSorted().map((path) => [path, 'new WebAssembly.Module', undefined]),
            [VERIFIED_LOADER, 'new WebAssembly.Module', undefined],
            [VERIFIED_LOADER, 'WebAssembly.compile', undefined],
        ]);
        for (const path of SCAN_CLEANUP_VERIFIERS) {
            const source = readFileSync(`${repoRoot}${path}`, 'utf8');
            expect(source).toMatch(
                /createHash\('sha256'\)\.update\(wasmBytes\)\.digest\('hex'\);\s*if \(compiledSha256 !== workerData\.expectedSha256\) \{[^]*?return;\s*\}\s*const compiledModule = new WebAssembly\.Module\(wasmBytes\);/u,
            );
        }
    });
});
