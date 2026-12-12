// @vitest-environment happy-dom

import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
    createDocumentThumbnailSourceHarness,
    installDocumentThumbnailListEnvironment,
    mountDocumentThumbnailList,
    restoreDocumentThumbnailListEnvironment,
    scrollDocumentThumbnailRail,
    settleDocumentThumbnailList,
} from '@tests/helpers/document-viewer/documentThumbnailListHarness';

vi.mock('@app/composables/useTypedI18n', async (importOriginal_1) => ({
    ...(await importOriginal_1<typeof TViMockOriginalModule>()),
    useTypedI18n: () => ({ t: (key: string) => key }),
}));

beforeEach(() => {
    installDocumentThumbnailListEnvironment();
});

afterEach(restoreDocumentThumbnailListEnvironment);

describe('document thumbnail retained surfaces', () => {
    it('retains committed PDF thumbnail surfaces and stops rendering while the workspace is inactive', async () => {
        const harness = createDocumentThumbnailSourceHarness();
        const { setActive } = mountDocumentThumbnailList(harness.source);
        await settleDocumentThumbnailList();
        const callsBeforeDeactivation = harness.renderCalls.length;

        setActive(false);
        await settleDocumentThumbnailList();

        expect(harness.renderCalls.length).toBe(callsBeforeDeactivation);
        setActive(true);
        await settleDocumentThumbnailList();
        expect(harness.renderCalls.length).toBe(callsBeforeDeactivation);
    });

    it("keeps the rail where the user left it when a reload keeps the pages' shape", async () => {
        const { host, setSource } = mountDocumentThumbnailList(
            createDocumentThumbnailSourceHarness(40, '/same.pdf').source,
            true,
            () => 'revision',
        );
        await settleDocumentThumbnailList();
        await scrollDocumentThumbnailRail(host, 4_000);
        await vi.advanceTimersByTimeAsync(1_000);

        setSource(createDocumentThumbnailSourceHarness(40, '/same.pdf').source);
        await settleDocumentThumbnailList();

        expect(host.querySelector<HTMLElement>('[data-document-thumbnail-rail]')!.scrollTop).toBe(4_000);
    });
});
