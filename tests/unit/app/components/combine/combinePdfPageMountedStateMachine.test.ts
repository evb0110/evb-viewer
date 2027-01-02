// @vitest-environment happy-dom

import { createApp, defineComponent, effectScope, h, nextTick, ref } from 'vue';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { TOpenFileResult } from '@contracts/electronApiDocuments';
import type { IFailureReceipt } from '@contracts/diagnostics/failureReceipt';
import type { TTranslateFn } from '@i18n-app';
import EN_MESSAGES from '@i18n-app/messages/en';
import { CombinePdfError } from '@app/modules/combine/combinePdfFiles';
import CameraCaptureDialog from '@app/modules/combine/components/CameraCaptureDialog.vue';
import CombinePdfPage from '@app/modules/combine/components/CombinePdfPage.vue';
import { provideBackStack } from '@app/composables/androidBackStack';
import { requireDocumentRef } from '@contracts/documentRef';
import { useCombinePdfOperation } from '@app/modules/combine/useCombinePdfOperation';
import { useCombinePdfQueue } from '@app/modules/combine/useCombinePdfQueue';
import { createPlatformApiFixture } from '@tests/helpers/createPlatformApiFixture';

const mocks = vi.hoisted(() => ({
    combinePdfFiles: vi.fn(),
    isCombineCancellationSupported: vi.fn(),
    savePdfAs: vi.fn(),
    getDocumentRevision: vi.fn(),
    cleanupFile: vi.fn(async () => {}),
    logError: vi.fn(),
    failure: {
        eventId: '0123456789abcdef0123456789abcdef',
        code: 'UNCLASSIFIED_RENDERER_ERROR',
        occurredAt: 1,
        severity: 'error',
    } as IFailureReceipt,
}));

vi.mock('@app/modules/combine/combinePdfFiles', () => ({
    CombinePdfError: class CombinePdfError extends Error {
        public readonly code: string;
        public readonly failure: IFailureReceipt | undefined;

        public constructor(
            code: string,
            options?: {
                failure?: IFailureReceipt;
                cause?: unknown;
            },
        ) {
            super(`PDF combine failed (${code})`, { cause: options?.cause });
            this.code = code;
            this.failure = options?.failure;
        }
    },
    combinePdfFiles: mocks.combinePdfFiles,
    isCombineCancellationSupported: mocks.isCombineCancellationSupported,
    getCombinePdfCapabilities: () => ({ supportedExtensions: ['.pdf'] }),
}));
const platformApi = createPlatformApiFixture({
    overrides: {
        documentFiles: {
            savePdfAs: mocks.savePdfAs,
            getDocumentRevision: mocks.getDocumentRevision,
        },
        documentWorkingCopy: { cleanupFile: mocks.cleanupFile },
    },
});
vi.mock('@app/utils/platform', () => ({
    getPlatformAPI: () => platformApi,
}));
vi.mock('@app/composables/useTypedI18n', () => ({
    useTypedI18n: () => ({
        t: (key: string) => key,
        locale: ref('en'),
    }),
}));
vi.mock('@app/modules/combine/components/CombinePdfFileList.vue', () => ({
    default: defineComponent({
        props: {
            files: { type: Array, default: () => [] },
            queueMutationLocked: { type: Boolean, default: false },
        },
        setup() {
            return () => h('div', { 'data-combine-file-list-stub': '' });
        },
    }),
}));
vi.stubGlobal('useToast', () => ({ add: vi.fn() }));
vi.mock('@app/utils/browserLogger', () => ({ BrowserLogger: { error: mocks.logError } }));

interface IQueueFile {
    id: string;
    file: File;
    name: string;
}

const translate: TTranslateFn = (key, ...args) => {
    if (key === 'errors.browser.documentTooLarge') {
        const params = args[0];
        if (typeof params === 'object' && params !== null && 'limitMiB' in params) {
            return EN_MESSAGES.errors.browser.documentTooLarge.replace('{limitMiB}', String(params.limitMiB));
        }
    }
    if (key === 'errors.browser.notEnoughMemory') {
        return EN_MESSAGES.errors.browser.notEnoughMemory;
    }
    return key;
};

function deferred<T>() {
    let resolve!: (value: T) => void;
    const promise = new Promise<T>((resolvePromise) => {
        resolve = resolvePromise;
    });
    return {
        promise,
        resolve,
    };
}

async function flushUpdates() {
    await Promise.resolve();
    await nextTick();
    await Promise.resolve();
    await nextTick();
}

function createQueueFile(id: string): IQueueFile {
    const file = new File([new Uint8Array([1])], `${id}.pdf`, { type: 'application/pdf' });
    return {
        id,
        file,
        name: file.name,
    };
}

async function mountCombinePageStateMachine(openResult: (result: TOpenFileResult) => Promise<boolean>) {
    const host = document.createElement('div');
    document.body.append(host);
    const Harness = defineComponent({
        setup() {
            const files = ref<IQueueFile[]>([createQueueFile('first'), createQueueFile('second')]);
            const operation = useCombinePdfOperation({
                files,
                openResult,
                emitOpenResult: () => undefined,
                translate,
            });
            const queue = useCombinePdfQueue({
                files,
                isMutationLocked: operation.queueMutationLocked,
                isSupported: () => true,
                toQueueItem: (file) => ({
                    id: file.name,
                    file,
                    name: file.name,
                }),
            });

            return () =>
                h('section', { class: 'combine-page-state-machine' }, [
                    h(
                        'ol',
                        files.value.map((item) =>
                            h(
                                'li',
                                {
                                    class: 'queue-row',
                                    key: item.id,
                                },
                                item.name,
                            ),
                        ),
                    ),
                    h(
                        'button',
                        {
                            class: 'remove',
                            disabled: operation.queueMutationLocked.value,
                            onClick: () => queue.removeFile(0),
                        },
                        'Remove',
                    ),
                    h(
                        'button',
                        {
                            class: 'clear',
                            disabled: operation.queueMutationLocked.value,
                            onClick: queue.clearFiles,
                        },
                        'Clear',
                    ),
                    operation.pendingCombinedResult.value && !operation.isCombining.value
                        ? h(
                              'button',
                              {
                                  class: 'save-as',
                                  onClick: operation.savePendingAs,
                              },
                              'Save As',
                          )
                        : null,
                    operation.pendingCombinedResult.value && !operation.isCombining.value
                        ? h(
                              'button',
                              {
                                  class: 'discard',
                                  onClick: operation.discardPendingResult,
                              },
                              'Discard',
                          )
                        : null,
                    operation.canCancel.value && operation.phase.value === 'combining'
                        ? h(
                              'button',
                              {
                                  class: 'cancel',
                                  onClick: operation.cancel,
                              },
                              'Cancel',
                          )
                        : null,
                    h(
                        'button',
                        {
                            class: 'combine',
                            onClick: operation.combine,
                        },
                        operation.pendingCombinedResult.value ? 'Retry' : 'Combine',
                    ),
                    operation.combineError.value ? h('output', { class: 'error' }, operation.combineError.value) : null,
                    h('output', { class: 'phase' }, operation.phase.value),
                ]);
        },
    });
    const app = createApp(Harness);
    app.mount(host);
    await nextTick();
    return {
        host,
        unmount() {
            app.unmount();
            host.remove();
        },
    };
}

describe('mounted Combine PDF page state machine', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        mocks.savePdfAs.mockResolvedValue('/tmp/saved.pdf');
        mocks.getDocumentRevision.mockImplementation(async (path: string) => ({ token: `current-revision-of:${path}` }));
        mocks.logError.mockReturnValue(mocks.failure);
        mocks.isCombineCancellationSupported.mockReturnValue(true);
    });

    it('unlocks queue mutations after saving a failed-open result', async () => {
        const combined = deferred<TOpenFileResult>();
        const result: TOpenFileResult = {
            kind: 'pdf',
            workingPath: requireDocumentRef('/tmp/combined-working.pdf'),
            originalPath: requireDocumentRef('/tmp/combined-working.pdf'),
            isGenerated: true,
        };
        mocks.combinePdfFiles.mockReturnValueOnce(combined.promise);
        const openResult = vi.fn().mockResolvedValueOnce(false).mockResolvedValueOnce(true);
        const page = await mountCombinePageStateMachine(openResult);

        (page.host.querySelector('.combine') as HTMLButtonElement).click();
        await nextTick();
        expect(page.host.querySelectorAll('.queue-row')).toHaveLength(2);
        expect((page.host.querySelector('.clear') as HTMLButtonElement).disabled).toBe(true);
        expect((page.host.querySelector('.remove') as HTMLButtonElement).disabled).toBe(true);

        (page.host.querySelector('.clear') as HTMLButtonElement).click();
        (page.host.querySelector('.remove') as HTMLButtonElement).click();
        expect(page.host.querySelectorAll('.queue-row')).toHaveLength(2);

        combined.resolve(result);
        await flushUpdates();
        expect(openResult).toHaveBeenCalledTimes(1);
        expect(page.host.querySelectorAll('.queue-row')).toHaveLength(2);
        expect(page.host.querySelector('.combine')?.textContent).toBe('Retry');
        expect(page.host.querySelector('.save-as')).not.toBeNull();
        expect(mocks.logError).toHaveBeenCalledOnce();
        expect((page.host.querySelector('.clear') as HTMLButtonElement).disabled).toBe(true);
        expect((page.host.querySelector('.remove') as HTMLButtonElement).disabled).toBe(true);

        (page.host.querySelector('.clear') as HTMLButtonElement).click();
        (page.host.querySelector('.remove') as HTMLButtonElement).click();
        expect(page.host.querySelectorAll('.queue-row')).toHaveLength(2);

        expect(mocks.cleanupFile).not.toHaveBeenCalled();
        (page.host.querySelector('.save-as') as HTMLButtonElement).click();
        await flushUpdates();
        // No document opened the result, so Save As names the working copy's
        // current revision; the main process refuses a save without one.
        expect(mocks.savePdfAs).toHaveBeenCalledWith('/tmp/combined-working.pdf', undefined, {
            expectedDocumentRevisionToken: 'current-revision-of:/tmp/combined-working.pdf',
        });
        // Saved elsewhere, the temporary combined file has no owner left.
        expect(mocks.cleanupFile).toHaveBeenCalledWith('/tmp/combined-working.pdf');

        expect(page.host.querySelector('.save-as')).toBeNull();
        expect(page.host.querySelector('.combine')?.textContent).not.toContain('Retry');
        expect((page.host.querySelector('.clear') as HTMLButtonElement).disabled).toBe(false);
        expect((page.host.querySelector('.remove') as HTMLButtonElement).disabled).toBe(false);
        (page.host.querySelector('.clear') as HTMLButtonElement).click();
        await nextTick();
        expect(page.host.querySelectorAll('.queue-row')).toHaveLength(0);
        expect(openResult).toHaveBeenCalledTimes(1);
        expect(mocks.combinePdfFiles).toHaveBeenCalledTimes(1);
        expect(mocks.logError).toHaveBeenCalledOnce();

        page.unmount();
    });

    it.each(['invalid-input', 'unsupported'] as const)('keeps %s refusals localized and preserves the queue', async (code) => {
        mocks.combinePdfFiles.mockRejectedValueOnce(new CombinePdfError(code));
        const page = await mountCombinePageStateMachine(vi.fn().mockResolvedValue(true));
        try {
            (page.host.querySelector('.combine') as HTMLButtonElement).click();
            await flushUpdates();
            expect(page.host.querySelector('.error')?.textContent).toBe('errors.file.invalid');
            expect(page.host.querySelectorAll('.queue-row')).toHaveLength(2);
            expect(page.host.querySelector('.combine')?.textContent).toBe('Combine');
        } finally {
            page.unmount();
        }
    });

    it('leaves a newer pending result alone when an older Save As finishes late', async () => {
        const pendingResult = (name: string): TOpenFileResult => ({
            kind: 'pdf',
            workingPath: requireDocumentRef(`/tmp/${name}.pdf`),
            originalPath: requireDocumentRef(`/tmp/${name}.pdf`),
            isGenerated: true,
        });
        mocks.combinePdfFiles.mockResolvedValueOnce(pendingResult('combined-a')).mockResolvedValueOnce(pendingResult('combined-b'));
        const saveA = deferred<string | null>();
        mocks.savePdfAs.mockReturnValueOnce(saveA.promise);
        const page = await mountCombinePageStateMachine(vi.fn().mockResolvedValue(false));

        (page.host.querySelector('.combine') as HTMLButtonElement).click();
        await flushUpdates();
        (page.host.querySelector('.save-as') as HTMLButtonElement).click();
        await flushUpdates();
        // A's Save As is still writing when A is discarded and B replaces it.
        (page.host.querySelector('.discard') as HTMLButtonElement).click();
        await nextTick();
        (page.host.querySelector('.combine') as HTMLButtonElement).click();
        await flushUpdates();
        expect(page.host.querySelector('.combine')?.textContent).toBe('Retry');
        saveA.resolve('/tmp/saved-a.pdf');
        await flushUpdates();

        expect(page.host.querySelector('.save-as')).not.toBeNull();
        expect(page.host.querySelector('.combine')?.textContent).toBe('Retry');
        expect(mocks.cleanupFile).not.toHaveBeenCalledWith('/tmp/combined-b.pdf');
        page.unmount();
    });

    it('keeps a pending result that Retry is opening when its Save As finishes', async () => {
        const path = requireDocumentRef('/tmp/combined-retry.pdf');
        mocks.combinePdfFiles.mockResolvedValueOnce({
            kind: 'pdf',
            workingPath: path,
            originalPath: path,
        });
        const saving = deferred<string | null>();
        const opening = deferred<boolean>();
        mocks.savePdfAs.mockReturnValueOnce(saving.promise);
        const page = await mountCombinePageStateMachine(vi.fn().mockResolvedValueOnce(false).mockReturnValueOnce(opening.promise));
        try {
            (page.host.querySelector('.combine') as HTMLButtonElement).click();
            await flushUpdates();
            (page.host.querySelector('.save-as') as HTMLButtonElement).click();
            await flushUpdates();
            // Retry opens the same file while its Save As is still writing.
            (page.host.querySelector('.combine') as HTMLButtonElement).click();
            await flushUpdates();
            expect(page.host.querySelector('.phase')?.textContent).toBe('opening');
            saving.resolve('/tmp/saved.pdf');
            await flushUpdates();
            expect(mocks.cleanupFile).not.toHaveBeenCalledWith(path);
            expect(page.host.querySelector('.phase')?.textContent).toBe('opening');
        } finally {
            opening.resolve(true);
            await flushUpdates();
            page.unmount();
        }
    });

    it('reports a Save As failure even while Retry is opening the same result', async () => {
        const path = requireDocumentRef('/tmp/combined-retry-failure.pdf');
        mocks.combinePdfFiles.mockResolvedValueOnce({
            kind: 'pdf',
            workingPath: path,
            originalPath: path,
        });
        const saving = Promise.withResolvers<string | null>();
        const opening = deferred<boolean>();
        mocks.savePdfAs.mockReturnValueOnce(saving.promise);
        const page = await mountCombinePageStateMachine(vi.fn().mockResolvedValueOnce(false).mockReturnValueOnce(opening.promise));
        try {
            (page.host.querySelector('.combine') as HTMLButtonElement).click();
            await flushUpdates();
            (page.host.querySelector('.save-as') as HTMLButtonElement).click();
            await flushUpdates();
            (page.host.querySelector('.combine') as HTMLButtonElement).click();
            await flushUpdates();
            saving.reject(new Error('disk full'));
            await flushUpdates();
            expect(page.host.querySelector('.error')?.textContent).toBe('errors.file.save');
        } finally {
            opening.resolve(true);
            await flushUpdates();
            page.unmount();
        }
    });

    it('discards a failed-open result without changing the queued files', async () => {
        const combined = deferred<TOpenFileResult>();
        mocks.combinePdfFiles.mockReturnValueOnce(combined.promise);
        const page = await mountCombinePageStateMachine(vi.fn().mockResolvedValue(false));

        (page.host.querySelector('.combine') as HTMLButtonElement).click();
        combined.resolve({
            kind: 'pdf',
            workingPath: requireDocumentRef('/tmp/combined-working.pdf'),
            originalPath: requireDocumentRef('/tmp/combined-working.pdf'),
            isGenerated: true,
        });
        await flushUpdates();

        expect(mocks.cleanupFile).not.toHaveBeenCalled();
        (page.host.querySelector('.discard') as HTMLButtonElement).click();
        await nextTick();

        expect(page.host.querySelector('.discard')).toBeNull();
        expect(page.host.querySelectorAll('.queue-row')).toHaveLength(2);
        expect((page.host.querySelector('.clear') as HTMLButtonElement).disabled).toBe(false);
        expect(mocks.cleanupFile).toHaveBeenCalledWith('/tmp/combined-working.pdf');
        page.unmount();
        expect(mocks.cleanupFile).toHaveBeenCalledOnce();
    });

    it('removes a pending combined file when the page goes away', async () => {
        const combined = deferred<TOpenFileResult>();
        mocks.combinePdfFiles.mockReturnValueOnce(combined.promise);
        const page = await mountCombinePageStateMachine(vi.fn().mockResolvedValue(false));

        (page.host.querySelector('.combine') as HTMLButtonElement).click();
        combined.resolve({
            kind: 'pdf',
            workingPath: requireDocumentRef('/tmp/combined-working.pdf'),
            originalPath: requireDocumentRef('/tmp/combined-working.pdf'),
            isGenerated: true,
        });
        await flushUpdates();
        expect(page.host.querySelector('.combine')?.textContent).toBe('Retry');

        page.unmount();
        expect(mocks.cleanupFile).toHaveBeenCalledWith('/tmp/combined-working.pdf');
    });

    it('removes the combined file when the page goes away while its open fails', async () => {
        const opened = deferred<boolean>();
        mocks.combinePdfFiles.mockResolvedValueOnce({
            kind: 'pdf',
            workingPath: requireDocumentRef('/tmp/combined-working.pdf'),
            originalPath: requireDocumentRef('/tmp/combined-working.pdf'),
            isGenerated: true,
        });
        const page = await mountCombinePageStateMachine(() => opened.promise);

        (page.host.querySelector('.combine') as HTMLButtonElement).click();
        await flushUpdates();
        // The user leaves while the result is still opening; then it fails.
        page.unmount();
        expect(mocks.cleanupFile).not.toHaveBeenCalled();
        opened.resolve(false);
        await flushUpdates();

        expect(mocks.cleanupFile).toHaveBeenCalledWith('/tmp/combined-working.pdf');
    });

    it('leaves the combined file to the document when the page goes away while it opens', async () => {
        const opened = deferred<boolean>();
        mocks.combinePdfFiles.mockResolvedValueOnce({
            kind: 'pdf',
            workingPath: requireDocumentRef('/tmp/combined-working.pdf'),
            originalPath: requireDocumentRef('/tmp/combined-working.pdf'),
            isGenerated: true,
        });
        const page = await mountCombinePageStateMachine(() => opened.promise);

        (page.host.querySelector('.combine') as HTMLButtonElement).click();
        await flushUpdates();
        page.unmount();
        opened.resolve(true);
        await flushUpdates();

        expect(mocks.cleanupFile).not.toHaveBeenCalled();
    });

    it('keeps the match-image-widths switch enabled while a result is pending and discards the pending result on toggle', async () => {
        const host = document.createElement('div');
        document.body.append(host);
        const firstCombine = deferred<TOpenFileResult>();
        const secondCombine = deferred<TOpenFileResult>();
        mocks.combinePdfFiles.mockReturnValueOnce(firstCombine.promise).mockReturnValueOnce(secondCombine.promise);
        const openResult = vi.fn().mockResolvedValueOnce(false).mockResolvedValueOnce(true);

        const app = createApp({
            render: () => h(CombinePdfPage, { openResult }),
        });
        app.component(
            'AppToolPageShell',
            defineComponent({
                setup(_props, { slots }) {
                    return () => h('div', slots.default?.());
                },
            }),
        );
        app.component(
            'AppProgressBar',
            defineComponent({
                props: { value: { type: Number, default: null } },
                setup() {
                    return () => h('div');
                },
            }),
        );
        app.component(
            'AppIcon',
            defineComponent({
                props: { name: { type: String, default: '' } },
                setup() {
                    return () => h('span');
                },
            }),
        );
        app.component(
            'AppButton',
            defineComponent({
                props: {
                    label: { type: String, default: '' },
                    disabled: { type: Boolean, default: false },
                    loading: { type: Boolean, default: false },
                },
                emits: ['click'],
                setup(props, { emit }) {
                    return () =>
                        h(
                            'button',
                            {
                                type: 'button',
                                disabled: props.disabled,
                                'data-label': props.label,
                                onClick: () => emit('click'),
                            },
                            props.label,
                        );
                },
            }),
        );
        app.component(
            'AppSwitch',
            defineComponent({
                props: {
                    modelValue: { type: Boolean, default: false },
                    disabled: { type: Boolean, default: false },
                    label: { type: String, default: '' },
                    description: { type: String, default: '' },
                },
                emits: ['update:modelValue'],
                setup(props, { emit }) {
                    return () =>
                        h('input', {
                            type: 'checkbox',
                            role: 'switch',
                            checked: props.modelValue,
                            disabled: props.disabled,
                            'aria-label': props.label,
                            onChange: (event: Event) => emit('update:modelValue', (event.target as HTMLInputElement).checked),
                        });
                },
            }),
        );
        app.mount(host);
        try {
            // Switch is hidden when queue is empty.
            expect(host.querySelector('input[role="switch"]')).toBeNull();

            const fileInput = host.querySelector('input[type="file"]') as HTMLInputElement;
            const file = new File([new Uint8Array([1])], 'scan.pdf', { type: 'application/pdf' });
            Object.defineProperty(fileInput, 'files', { value: [file], configurable: true });
            fileInput.dispatchEvent(new Event('change'));
            await flushUpdates();

            const toggle = host.querySelector('input[role="switch"]') as HTMLInputElement;
            expect(toggle).not.toBeNull();
            expect(toggle.checked).toBe(true);
            expect(toggle.disabled).toBe(false);

            const findCombineButton = () =>
                Array.from(host.querySelectorAll('button')).find(
                    (button) =>
                        button.dataset.label === 'combinePdf.combineCountAction' ||
                        button.dataset.label === 'common.retry' ||
                        button.dataset.label === 'combinePdf.combining',
                ) as HTMLButtonElement;

            findCombineButton().click();
            await flushUpdates();
            expect(toggle.disabled).toBe(true);
            expect(mocks.combinePdfFiles).toHaveBeenLastCalledWith(expect.objectContaining({ matchImagePageWidths: true }));

            firstCombine.resolve({
                kind: 'pdf',
                workingPath: requireDocumentRef('/tmp/first-combined.pdf'),
                originalPath: requireDocumentRef('/tmp/first-combined.pdf'),
                isGenerated: true,
            });
            await flushUpdates();

            // Open failed -> pendingCombinedResult is held, queue mutation is locked, but the switch stays enabled.
            expect(findCombineButton().dataset.label).toBe('common.retry');
            expect(toggle.disabled).toBe(false);
            expect(mocks.cleanupFile).not.toHaveBeenCalled();

            toggle.checked = false;
            toggle.dispatchEvent(new Event('change'));
            await flushUpdates();

            // Toggling while pending discards the pending result and unlocks re-combining with the new setting.
            expect(mocks.cleanupFile).toHaveBeenCalledWith('/tmp/first-combined.pdf');
            expect(findCombineButton().dataset.label).toBe('combinePdf.combineCountAction');

            findCombineButton().click();
            await flushUpdates();
            expect(mocks.combinePdfFiles).toHaveBeenCalledTimes(2);
            expect(mocks.combinePdfFiles).toHaveBeenLastCalledWith(expect.not.objectContaining({ matchImagePageWidths: true }));

            secondCombine.resolve({
                kind: 'pdf',
                workingPath: requireDocumentRef('/tmp/second-combined.pdf'),
                originalPath: requireDocumentRef('/tmp/second-combined.pdf'),
                isGenerated: true,
            });
            await flushUpdates();
        } finally {
            app.unmount();
            host.remove();
        }
    });

    it('defers cleaning up pending combined working copies per result while overlapping Save As calls are in flight', async () => {
        const saveGateA = deferred<string | null>();
        const saveGateB = deferred<string | null>();
        mocks.savePdfAs.mockImplementationOnce(() => saveGateA.promise).mockImplementationOnce(() => saveGateB.promise);
        mocks.combinePdfFiles
            .mockResolvedValueOnce({
                kind: 'pdf',
                workingPath: requireDocumentRef('/tmp/saving-combined-a.pdf'),
                originalPath: requireDocumentRef('/tmp/saving-combined-a.pdf'),
                isGenerated: true,
            })
            .mockResolvedValueOnce({
                kind: 'pdf',
                workingPath: requireDocumentRef('/tmp/saving-combined-b.pdf'),
                originalPath: requireDocumentRef('/tmp/saving-combined-b.pdf'),
                isGenerated: true,
            });

        const files = ref([{ id: '1', file: new File([new Uint8Array([1])], 'scan.pdf'), name: 'scan.pdf' }]);
        const matchImagePageWidths = ref(false);
        const scope = effectScope();
        const op = scope.run(() =>
            useCombinePdfOperation({
                files,
                matchImagePageWidths,
                openResult: async () => false,
                emitOpenResult: vi.fn(),
                translate: ((key: string) => key) as TTranslateFn,
            }),
        )!;
        try {
            await op.combine();
            expect(op.pendingCombinedResult.value?.workingPath).toBe('/tmp/saving-combined-a.pdf');

            const savePromiseA = op.savePendingAs();
            await flushUpdates();
            expect(mocks.savePdfAs).toHaveBeenCalledTimes(1);

            matchImagePageWidths.value = true;
            await flushUpdates();

            // Pending result A is invalidated immediately, but cleanup waits for its active Save As to settle.
            expect(op.pendingCombinedResult.value).toBeNull();
            expect(mocks.cleanupFile).not.toHaveBeenCalled();

            await op.combine();
            expect(op.pendingCombinedResult.value?.workingPath).toBe('/tmp/saving-combined-b.pdf');

            const savePromiseB = op.savePendingAs();
            await flushUpdates();
            expect(mocks.savePdfAs).toHaveBeenCalledTimes(2);

            matchImagePageWidths.value = false;
            await flushUpdates();
            expect(op.pendingCombinedResult.value).toBeNull();
            expect(mocks.cleanupFile).not.toHaveBeenCalled();

            saveGateB.resolve('/tmp/exported-b.pdf');
            await savePromiseB;
            await flushUpdates();
            expect(mocks.cleanupFile).toHaveBeenCalledTimes(1);
            expect(mocks.cleanupFile).toHaveBeenLastCalledWith('/tmp/saving-combined-b.pdf');

            saveGateA.resolve('/tmp/exported-a.pdf');
            await savePromiseA;
            await flushUpdates();
            expect(mocks.cleanupFile).toHaveBeenCalledTimes(2);
            expect(mocks.cleanupFile).toHaveBeenLastCalledWith('/tmp/saving-combined-a.pdf');
        } finally {
            saveGateA.resolve(null);
            saveGateB.resolve(null);
            scope.stop();
        }
    });

    it('shows progress, locks dismissal and Back, and offers Save As in CameraCaptureDialog when opening fails', async () => {
        const combineGate = deferred<TOpenFileResult>();
        mocks.combinePdfFiles.mockReturnValueOnce(combineGate.promise);
        mocks.savePdfAs.mockResolvedValueOnce('/tmp/rescued-scan.pdf');
        const closeEvents: number[] = [];
        const runningStates: boolean[] = [];
        const host = document.createElement('div');
        document.body.append(host);
        const app = createApp(
            defineComponent({
                setup: () => {
                    provideBackStack(() => true);
                    return () =>
                        h(CameraCaptureDialog, {
                            visible: true,
                            openResult: async () => false,
                            onClose: () => closeEvents.push(1),
                            onRunningChange: (running: boolean) => runningStates.push(running),
                        });
                },
            }),
        );
        app.component(
            'AppModal',
            defineComponent({
                props: { dismissible: Boolean, close: Boolean, open: Boolean },
                emits: ['update:open'],
                setup:
                    (props, { slots, emit }) =>
                    () =>
                        h('div', { 'data-dismissible': String(props.dismissible) }, [
                            slots.close?.(),
                            slots.body?.(),
                            slots.footer?.(),
                            h('button', { 'data-modal-dismiss': '', onClick: () => emit('update:open', false) }),
                        ]),
            }),
        );
        app.component(
            'AppButton',
            defineComponent({
                props: { label: { type: String, default: '' }, disabled: Boolean, loading: Boolean },
                emits: ['click'],
                setup:
                    (props, { emit }) =>
                    () =>
                        h('button', { type: 'button', disabled: props.disabled, 'data-label': props.label, onClick: () => emit('click') }),
            }),
        );
        app.mount(host);
        try {
            const fileInput = host.querySelector('[data-camera-input]') as HTMLInputElement;
            Object.defineProperty(fileInput, 'files', {
                value: [new File([new Uint8Array([1, 2, 3])], 'page.png', { type: 'image/png' })],
                configurable: true,
            });
            fileInput.dispatchEvent(new Event('change'));
            await flushUpdates();
            (host.querySelector('[data-camera-preview]') as HTMLButtonElement).click();
            await flushUpdates();
            expect(host.querySelector('[data-combine-phase="combining"]')).not.toBeNull();
            combineGate.resolve({
                kind: 'pdf',
                workingPath: requireDocumentRef('/tmp/camera-scan.pdf'),
                originalPath: requireDocumentRef('/tmp/camera-scan.pdf'),
                isGenerated: true,
            });
            await flushUpdates();
            expect(runningStates.at(-1)).toBe(true);
            expect(host.querySelector('[data-dismissible]')?.getAttribute('data-dismissible')).toBe('false');
            window.dispatchEvent(new Event('evb:back', { cancelable: true }));
            (host.querySelector('[data-modal-dismiss]') as HTMLButtonElement).click();
            await flushUpdates();
            expect(closeEvents).toHaveLength(0);
            const saveAsButton = host.querySelector('button[data-label="toolbar.saveAs"]') as HTMLButtonElement | null;
            expect(saveAsButton).not.toBeNull();
            saveAsButton!.click();
            await flushUpdates();
            expect(mocks.savePdfAs).toHaveBeenCalledWith('/tmp/camera-scan.pdf', undefined, expect.any(Object));
            expect(runningStates.at(-1)).toBe(false);
        } finally {
            app.unmount();
            host.remove();
        }
    });

    it('emits a cancel callback while combining and a discard callback when a combined result stays pending', async () => {
        const events: Array<{ running: boolean; cancel: (() => void) | undefined }> = [];
        const host = document.createElement('div');
        document.body.append(host);
        mocks.combinePdfFiles
            .mockImplementationOnce(
                ({ signal }: { signal?: AbortSignal }) =>
                    new Promise((_resolve, reject) => {
                        signal?.addEventListener('abort', () => reject(new CombinePdfError('canceled')), { once: true });
                    }),
            )
            .mockResolvedValueOnce({
                kind: 'pdf',
                workingPath: requireDocumentRef('/tmp/pending-combined.pdf'),
                originalPath: requireDocumentRef('/tmp/pending-combined.pdf'),
                isGenerated: true,
            });
        const app = createApp({
            render: () =>
                h(CombinePdfPage, {
                    openResult: async () => false,
                    onRunningChange: (running: boolean, cancel?: () => void) => {
                        events.push({ running, cancel });
                    },
                }),
        });
        app.component(
            'AppToolPageShell',
            defineComponent({
                setup:
                    (_, { slots }) =>
                    () =>
                        h('div', slots.default?.()),
            }),
        );
        app.component('AppProgressBar', defineComponent({ setup: () => () => h('div') }));
        app.component('AppIcon', defineComponent({ setup: () => () => h('span') }));
        app.component(
            'AppButton',
            defineComponent({
                props: { label: { type: String, default: '' }, disabled: Boolean, loading: Boolean },
                emits: ['click'],
                setup:
                    (props, { emit }) =>
                    () =>
                        h('button', { type: 'button', disabled: props.disabled, 'data-label': props.label, onClick: () => emit('click') }),
            }),
        );
        app.component('AppSwitch', defineComponent({ setup: () => () => h('input', { type: 'checkbox' }) }));
        app.mount(host);
        try {
            const input = host.querySelector('input[type="file"]') as HTMLInputElement;
            Object.defineProperty(input, 'files', {
                value: [new File([new Uint8Array([1, 2, 3])], 'a.pdf', { type: 'application/pdf' })],
                configurable: true,
            });
            input.dispatchEvent(new Event('change'));
            await flushUpdates();

            (host.querySelector('button[data-label="combinePdf.combineCountAction"]') as HTMLButtonElement).click();
            await flushUpdates();
            const combiningEvent = events.at(-1);
            expect(combiningEvent?.running).toBe(true);
            expect(typeof combiningEvent?.cancel).toBe('function');

            combiningEvent!.cancel!();
            await flushUpdates();
            expect(events.at(-1)).toEqual({ running: false, cancel: undefined });

            (host.querySelector('button[data-label="combinePdf.combineCountAction"]') as HTMLButtonElement).click();
            await flushUpdates();
            const pendingEvent = events.at(-1);
            expect(pendingEvent?.running).toBe(true);
            expect(typeof pendingEvent?.cancel).toBe('function');

            pendingEvent!.cancel!();
            await flushUpdates();
            expect(events.at(-1)).toEqual({ running: false, cancel: undefined });
            expect(mocks.cleanupFile).toHaveBeenCalledWith('/tmp/pending-combined.pdf');
        } finally {
            app.unmount();
            host.remove();
        }
    });
});
