import {describe, it} from 'vitest';
import {RuleTester} from 'oxlint/plugins-dev';

const plugin = (await import(new URL('../../../oxlint-plugin-invariants.mjs', import.meta.url).href)).default;
const rules: Record<string, Parameters<RuleTester['run']>[1]> = plugin.rules;
RuleTester.describe = describe;
RuleTester.it = it;
const tester = new RuleTester({cwd: process.cwd()});

tester.run('pdfjs-read-only-surface', rules['pdfjs-read-only-surface']!, {
    valid: [
        {code: 'saveDocument(doc, {expected: 2});', filename: 'packages/document-store/fixture.ts'},
        {code: 'document.saveDocument();', filename: 'scripts/generate-interop-corpus.mjs'},
    ],
    invalid: [
        {code: 'pdfDocument.saveDocument();', filename: 'app/fixture.ts'},
        {code: 'state.pdfDoc.value?.saveDocument();', filename: 'electron/fixture.ts'},
        {code: '(await getDocument({data}).promise).saveDocument();', filename: 'landing/fixture.ts'},
    ].map((fixture) => ({
        ...fixture,
        errors: [{message: 'PDF.js is read-only. Write PDFs through pdf-page-ops and the document store.'}],
    })),
});

const RAW_WASM_MESSAGE = 'Compile and instantiate WASM through an approved gateway.';
const WASM_DEADLINE_LOADER_MESSAGE = 'Use createNativeWasmToolLoader instead of calling a generic WASM deadline loader.';

tester.run('no-raw-wasm-instantiation', rules['no-raw-wasm-instantiation']!, {
    valid: [
        {
            code: `const memory = new WebAssembly.Memory({initial: 1});
                x instanceof WebAssembly.Module;
                x instanceof WebAssembly.Memory;
                x instanceof WebAssembly.RuntimeError;
                WebAssembly.validate(bytes);
                function inspect(exports: WebAssembly.Exports, imports: WebAssembly.Imports): WebAssembly.Module { return x; }`,
            filename: 'app/platform/browser-api/fixture.ts',
        },
        {
            code: 'const W = WebAssembly; function unrelated(W: OtherCompiler) { W.compile(bytes); }',
            filename: 'app/fixture.ts',
        },
        {
            code: 'const loader = useA ? loadA : loadB; loader(bytes);',
            filename: 'app/fixture.ts',
        },
        {
            code: 'new WebAssembly.Instance(module);',
            filename: 'packages/node-runtime/pdfPageOpsWasmRunner.ts',
        },
        {
            code: 'new WebAssembly.Module(bytes);',
            filename: 'scripts/lib/wasm-binary-abi.mjs',
        },
        {
            code: 'import {compileWasmWithDeadline} from "../browser/loadWasmWithDeadline"; compileWasmWithDeadline(url);',
            filename: 'app/platform/browser-api/browserDjvuEngine.worker.ts',
        },
        {
            code: 'import {resolveWasmUrl} from "../browser/loadWasmWithDeadline"; resolveWasmUrl(path);',
            filename: 'app/platform/browser-api/fixture.ts',
        },
        ...['tests/fixture.ts', 'packages/fixture.test.ts', 'scripts/fixture.spec.mjs', 'app/fixture.test.vue'].map((filename) => ({
            code: 'new WebAssembly.Module(bytes); loadWasmWithDeadline(url);',
            filename,
        })),
    ],
    invalid: [
        ...[
            {code: 'WebAssembly.instantiate(bytes);', filename: 'app/fixture.ts'},
            {code: 'WebAssembly.instantiateStreaming(fetch(url));', filename: 'electron/fixture.ts'},
            {code: 'WebAssembly.compile(bytes);', filename: 'packages/fixture.ts'},
            {code: 'WebAssembly.compileStreaming(fetch(url));', filename: 'server/fixture.ts'},
            {code: 'new WebAssembly.Instance(module);', filename: 'landing/fixture.ts'},
            {code: 'new WebAssembly.Module(bytes);', filename: 'scripts/fixture.mjs'},
            {code: 'new WebAssembly.Module(bytes);', filename: 'app/platform/browser-api/browserDjvuEngine.worker.ts'},
            ...[
                'const W = WebAssembly; W.instantiate(bytes);',
                'const {instantiate} = WebAssembly; instantiate(bytes);',
                'const {compile: build} = window.WebAssembly; build(bytes);',
                'globalThis.WebAssembly.instantiate(bytes);',
                'window.WebAssembly.compile(bytes);',
                'new self.WebAssembly.Module(bytes);',
                'const compile = WebAssembly["compile"]; compile(bytes);',
                'let W; W = WebAssembly; const Alias = W; new Alias.Instance(module);',
                'let instantiate; ({instantiate} = WebAssembly); instantiate(bytes);',
                'function load() { W.instantiate(bytes); } const W = WebAssembly;',
                'const instantiate = useStream ? WebAssembly.instantiateStreaming : WebAssembly.instantiate; instantiate(source);',
                'const {WebAssembly: {compile}} = globalThis; compile(bytes);',
            ].map((code) => ({code, filename: 'app/fixture.ts'})),
        ].map((fixture) => ({...fixture, errors: [{message: RAW_WASM_MESSAGE}]})),
        ...[
            'import {loadWasmWithDeadline as load} from "../browser/loadWasmWithDeadline";',
            'import {compileWasmWithDeadline} from "@app/platform/browser/loadWasmWithDeadline";',
            'loadWasmWithDeadline(arbitraryUrl);',
            'compileWasmWithDeadline(arbitraryUrl);',
            'import * as loaders from "../browser/loadWasmWithDeadline"; loaders["compileWasmWithDeadline"](arbitraryUrl);',
            'import * as loaders from "../browser/loadWasmWithDeadline"; const compile = loaders.compileWasmWithDeadline; compile(arbitraryUrl);',
            'import * as loaders from "@app/platform/browser/loadWasmWithDeadline"; const {loadWasmWithDeadline: load} = loaders; load(arbitraryUrl);',
        ].map((code) => ({
            code,
            filename: 'app/platform/browser-api/fixture.ts',
            errors: [{message: WASM_DEADLINE_LOADER_MESSAGE}],
        })),
    ],
});

tester.run('save-to-original-boundary', rules['save-to-original-boundary']!, {
    valid: [
        {
            code: 'getDocumentFilesCapability().saveFileStructured(path);',
            filename: 'app/modules/workspace-shell/composables/document-session/createDocumentPersistence.ts',
        },
        ...[
            'files.savePdfAs(path); files.applyPdfNativeMutationsToWorkingCopy(path, mutations);',
            'typeof files.repairPdf === "function";',
            'files.savePdfData(path, data, {...options, workingCopyOnly: true});',
        ].map((code) => ({code, filename: 'app/fixture.ts'})),
        {code: 'files.saveFileStructured(path);', filename: 'electron/fixture.ts'},
    ],
    invalid: [
        'getDocumentFilesCapability().saveFileStructured(path);',
        'const {saveFileStructured: publish} = files; publish(path);',
        'files.savePdfData(path, data);',
    ].map((code) => ({
        code,
        filename: 'app/fixture.ts',
        errors: [
            {
                message:
                    'Publish to the original through useWorkspaceSaveService; only createDocumentPersistence calls the original-write ports.',
            },
        ],
    })),
});

tester.run('no-core-correctness-timers', rules['no-core-correctness-timers']!, {
    valid: [
        {
            code: 'setTimeout(run, 10);',
            filename: 'app/modules/pdf-viewer/runtime/rendering/retry.ts',
        },
    ],
    invalid: [
        {
            code: 'setTimeout(run, 10);',
            filename: 'app/modules/pdf-viewer/runtime/viewport/wait.ts',
            errors: 1,
        },
    ],
});
