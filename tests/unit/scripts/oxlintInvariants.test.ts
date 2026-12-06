import {describe, it} from 'vitest';
import {RuleTester} from 'oxlint/plugins-dev';

const plugin = (await import(new URL('../../../oxlint-plugin-invariants.mjs', import.meta.url).href)).default;
const rules: Record<string, Parameters<RuleTester['run']>[1]> = plugin.rules;
RuleTester.describe = describe;
RuleTester.it = it;
const tester = new RuleTester({cwd: process.cwd()});

tester.run('no-interpolated-log-message', rules['no-interpolated-log-message']!, {
    valid: [
        {code: 'logger.info(`Saved revision`, {id});', filename: 'electron/fixture.ts'},
        {code: 'BrowserLogger.warn(`section-${id}`, "Save failed", {id});', filename: 'app/fixture.vue'},
        {code: 'logger.error("Save failed", failure, {text: JSON.stringify(data)});', filename: 'packages/fixture.ts'},
        {code: 'logger.log(`Save ${id}`); console.warn(`Save ${id}`);', filename: 'server/fixture.ts'},
        {code: 'logger.warn(`Save ${id}`);', filename: 'tests/fixture.ts'},
        {code: 'logger.warn(`Save ${id}`);', filename: 'app/fixture.test.ts'},
    ],
    invalid: [
        {code: 'logger.debug(`Saved ${id}`);', filename: 'electron/fixture.ts'},
        {code: 'context.log.info("Saved " + id);', filename: 'packages/fixture.ts'},
        {code: 'saveLogger["warn"](JSON.stringify(data));', filename: 'server/fixture.ts'},
        {code: 'createLogger("landing").error(`Save ${id} failed`);', filename: 'landing/fixture.ts'},
        {code: 'browserLogger.info("section", "Saved " + id);', filename: 'app/fixture.ts'},
        {code: 'BrowserLogger.warn("section", `Save ${id} failed`);', filename: 'app/fixture.vue'},
    ].map((fixture) => ({
        ...fixture,
        errors: [{message: 'Use a stable log message and pass variable details as structured data.'}],
    })),
});

tester.run('pdfjs-read-only-surface', rules['pdfjs-read-only-surface']!, {
    valid: [
        {code: 'saveDocument(doc, {expected: 2});', filename: 'packages/document-store/fixture.ts'},
        {code: 'pdfDocument.getData(); proxy.getPage(1);', filename: 'app/fixture.ts'},
        {code: 'document.saveDocument();', filename: 'scripts/generate-interop-corpus.mjs'},
        {code: 'document.saveDocument();', filename: 'tests/fixture.ts'},
        {code: 'document.saveDocument();', filename: 'app/__tests__/fixture.ts'},
    ],
    invalid: [
        {code: 'pdfDocument.saveDocument();', filename: 'app/fixture.ts'},
        {code: 'state.pdfDoc.value?.saveDocument();', filename: 'electron/fixture.ts'},
        {code: 'documentProxy["saveDocument"]();', filename: 'packages/fixture.ts'},
        {code: 'doc.saveDocument();', filename: 'server/fixture.ts'},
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
        {
            code: 'capability.commitStagedPdfNativeMutations(path, stagedOutput);',
            filename: 'app/platform/browser-api/createBrowserDocumentsCapability.ts',
        },
        {
            code: 'import {saveWorkingBytesToSource} from "./browserSaveTargets"; saveWorkingBytesToSource(path);',
            filename: 'app/platform/browser-api/createBrowserDocumentsFileCapability.ts',
        },
        ...[
            'files.savePdfAs(path); files.applyPdfNativeMutationsToWorkingCopy(path, mutations);',
            'typeof files.repairPdf === "function";',
            'files.savePdfData(path, data, {...options, workingCopyOnly: true});',
        ].map((code) => ({code, filename: 'app/fixture.ts'})),
        {code: 'files.saveFileStructured(path);', filename: 'app/fixture.spec.ts'},
        {code: 'files.saveFileStructured(path);', filename: 'electron/fixture.ts'},
    ],
    invalid: [
        'getDocumentFilesCapability().saveFileStructured(path);',
        'files["commitStagedPdfNativeMutations"](path, stagedOutput);',
        'files.repairPdf?.(path);',
        'const optimize = files.optimizePdfForInteraction; optimize(path);',
        'const {saveFileStructured: publish} = files; publish(path);',
        'import {saveWorkingBytesToSource as publish} from "@app/platform/browser-api/browserSaveTargets";',
        'files.savePdfData(path, data);',
        'files.savePdfData(path, data, {workingCopyOnly: true, ...options});',
    ].map((code) => ({
        code,
        filename: 'app/fixture.ts',
        errors: [{message: 'Publish to the original through saveToOriginalFile in createDocumentPersistence.'}],
    })),
});

tester.run('annotation-storage-public-access', rules['annotation-storage-public-access']!, {
    valid: [{code: 'annotationDiagnostics.snapshot();', filename: 'app/fixture.ts'}],
    invalid: [
        'const storage = document.annotationStorage; storage.resetModified();',
        'const storage =\n    document\n        .annotationStorage;\nstorage.resetModified();',
    ].map((code) => ({
        code,
        filename: 'app/fixture.ts',
        errors: [{message: 'PDF.js annotationStorage internals must be accessed through the public annotation diagnostics accessor.'}],
    })),
});

tester.run('platform-api-narrow-getter', rules['platform-api-narrow-getter']!, {
    valid: [
        {code: 'import {getShellCapability} from "@app/utils/getShellCapability"; getShellCapability();', filename: 'app/fixture.ts'},
        {code: 'import {getPlatformAPI} from "@app/utils/platform"; getPlatformAPI();', filename: 'app/utils/getShellCapability.ts'},
    ],
    invalid: [
        {
            code: 'import {getPlatformAPI as api} from "@app/utils/platform"; api();',
            filename: 'app/fixture.ts',
            errors: [{message: 'App code must use a narrow platform capability getter instead of calling getPlatformAPI() directly.'}],
        },
    ],
});

tester.run('workspace-format-comparison', rules['workspace-format-comparison']!, {
    valid: [{code: 'if (document.capabilities.print) print();', filename: 'app/modules/workspace-shell/fixture.ts'}],
    invalid: [
        {
            code: 'if (document.format === "pdf") print();',
            filename: 'app/modules/workspace-shell/fixture.ts',
            errors: [{message: 'Format comparison on document.format uses "pdf".'}],
        },
    ],
});

tester.run('component-directory-source', rules['component-directory-source']!, {
    valid: [{code: 'export const helper = 1;', filename: 'app/utils/fixture.ts'}],
    invalid: [
        {
            code: 'export const helper = 1;',
            filename: 'app/components/fixture.ts',
            errors: [
                {message: 'Component directories must contain Vue SFCs only; move helpers, state, and schedulers into feature modules.'},
            ],
        },
    ],
});

tester.run('top-level-pdf-composable', rules['top-level-pdf-composable']!, {
    valid: [{code: 'export const usePdfFixture = () => 1;', filename: 'app/modules/pdf-viewer/usePdfFixture.ts'}],
    invalid: [
        {
            code: 'export const usePdfFixture = () => 1;',
            filename: 'app/composables/usePdfFixture.ts',
            errors: [{message: 'Top-level app/composables/usePdf*.ts files are blocked; keep PDF composables in feature modules.'}],
        },
    ],
});

tester.run('no-core-correctness-timers', rules['no-core-correctness-timers']!, {
    valid: [
        {
            code: 'setTimeout(run, 10);',
            filename: 'app/modules/pdf-viewer/runtime/rendering/retry.ts',
        },
        {
            code: 'await abortableWait(signal);',
            filename: 'app/modules/pdf-viewer/runtime/viewport/wait.ts',
        },
        {
            code: 'scheduler.setTimeout(run, 10);',
            filename: 'app/modules/pdf-viewer/runtime/viewport/wait.ts',
        },
    ],
    invalid: [
        {
            code: 'setTimeout(run, 10);',
            filename: 'app/modules/pdf-viewer/runtime/viewport/wait.ts',
            errors: 1,
        },
        {
            code: 'setInterval(poll, 10);',
            filename: 'app/modules/document-viewer/viewport/wait.ts',
            errors: 1,
        },
        {
            code: 'window.setTimeout(run, 10);',
            filename: 'app/modules/document-viewer/viewport/wait.ts',
            errors: 1,
        },
        {
            code: 'globalThis.setInterval(poll, 10);',
            filename: 'app/modules/pdf-viewer/runtime/viewport/wait.ts',
            errors: 1,
        },
    ],
});

tester.run('no-raw-red-presentation', rules['no-raw-red-presentation']!, {
    valid: [{code: 'toast.add({color: "error", failure});', filename: 'app/composables/useFailureToast.ts'}],
    invalid: [
        {
            code: 'useToast().add({color: "error"});',
            filename: 'app/fixture.ts',
            errors: [{message: 'Route red failure presentation through the shared receipt-aware presenter.'}],
        },
    ],
});

const USELESS_TAIL_AWAIT_NON_PROMISE_MESSAGE =
    'Useless tail await on a non-promise value: remove await (keep async if a Promise is required).';
const USELESS_TAIL_AWAIT_PRESERVE_BOUNDARY_MESSAGE =
    'Useless tail await: remove await, and drop async only when parameter evaluation and the expression cannot throw synchronously and always return a Promise (otherwise keep async to preserve the rejection boundary).';

tester.run('no-useless-async', rules['no-useless-async']!, {
    valid: [
        'async function handled() { try { return await fetchItem(); } catch (error) { return fallback(error); } }',
        'async function finalized() { try { return await fetchItem(); } finally { cleanup(); } }',
        'async function multiStatement() { const id = getId(); return await fetchItem(id); }',
        'const nestedAwaitArrow = async () => await fetchItem(await getId());',
        'async function nestedAwaitBlock() { return await fetchItem(await getId()); }',
        'const voidWrapper = async () => { await fetchItem(); };',
        'const syncValueAsync = async () => 42;',
        'const syncThrowPreserved = async () => { return mayThrowSync(); };',
        'async function* asyncGen() { yield await fetchItem(); }',
        'const castAwaitedValue = async () => (await fetchItem()) as string;',
        'const plainPromiseReturn = () => fetchItem();',
    ].map((code) => ({
        code,
        filename: 'app/fixture.ts',
    })),
    invalid: [
        ...['const primitiveValue = async () => await 42;', 'async function objectValue() { return await {ok: true}; }'].map((code) => ({
            code,
            filename: 'app/fixture.ts',
            errors: [{message: USELESS_TAIL_AWAIT_NON_PROMISE_MESSAGE}],
        })),
        ...[
            'const directPromise = async () => await new Promise((resolve) => resolve(1));',
            'async function directPromiseBlock() { return await new Promise(function (resolve) { resolve(1); }); }',
            'const shadowedPromise = async (Promise: PromiseConstructor) => await new Promise((resolve) => resolve(1));',
            'const concise = async () => await fetchItem();',
            'const parenthesized = async () => (await fetchItem());',
            'const blockArrow = async () => { return await fetchItem(); };',
            'async function decl() { return await fetchItem(); }',
            'const fnExpr = async function() { return await fetchItem(); };',
            'const obj = { async method() { return await fetchItem(); } };',
            'class Service { async method() { return await fetchItem(); } }',
            'const syncThrowingCall = async () => await (() => { throw new Error("boom"); })();',
            'const dynamicPromiseExecutor = async () => await new Promise(getExecutor());',
            'const throwingDefaultParam = async (value = readValue()) => await new Promise((resolve) => resolve(value));',
            'const destructuredParam = async ({value}: {value: number}) => await new Promise((resolve) => resolve(value));',
            'const outerUselessDespiteInnerAwait = async () => await run(async () => { const id = await getId(); return id; });',
        ].map((code) => ({
            code,
            filename: 'app/fixture.ts',
            errors: [{message: USELESS_TAIL_AWAIT_PRESERVE_BOUNDARY_MESSAGE}],
        })),
    ],
});

tester.run('e2e-click-as-user', rules['e2e-click-as-user']!, {
    valid: [
        'await clickAsUser(page, handle);',
        'await page.mouse.click(10, 20);',
        'await page.evaluate(() => document.querySelector(".tab")?.click());',
    ].map((code) => ({code, filename: 'tests/e2e/electron/fixture.test.ts'})),
    invalid: ['await handle.click();', 'await page.click(".tab");', 'const probe = (index: number) => { tabs[index]?.click(); };'].map(
        (code) => ({
            code,
            filename: 'tests/e2e/electron/fixture.test.ts',
            errors: [
                {
                    message:
                        'Click through clickAsUser from tests/e2e/electron/helpers/userInput.ts; ElementHandle.click and page.click do not check what covers the target.',
                },
            ],
        }),
    ),
});
