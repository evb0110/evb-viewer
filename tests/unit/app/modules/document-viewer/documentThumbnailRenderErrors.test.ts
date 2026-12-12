// @vitest-environment happy-dom

import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import englishMessages from '@i18n-app/messages/en';
import {
    countDocumentThumbnailCalls,
    createDocumentThumbnailSourceHarness,
    documentThumbnailRow,
    installDocumentThumbnailListEnvironment,
    mountDocumentThumbnailList,
    restoreDocumentThumbnailListEnvironment,
    settleDocumentThumbnailList,
} from '@tests/helpers/document-viewer/documentThumbnailListHarness';

function resolveMessage(messages: unknown, key: string): string {
    const value = key
        .split('.')
        .reduce<unknown>(
            (node, segment) => (node && typeof node === 'object' ? (node as Record<string, unknown>)[segment] : undefined),
            messages,
        );
    return typeof value === 'string' ? value : key;
}

function translate(key: string, parameters?: Record<string, string | number>) {
    return Object.entries(parameters ?? {}).reduce(
        (value, [parameter, replacement]) => value.replace(`{${parameter}}`, String(replacement)),
        resolveMessage(englishMessages, key),
    );
}

vi.mock('@app/composables/useTypedI18n', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    useTypedI18n: () => ({ t: translate }),
}));

beforeEach(installDocumentThumbnailListEnvironment);
afterEach(restoreDocumentThumbnailListEnvironment);

describe('DocumentThumbnailList render errors', () => {
    it('surfaces a localized error once retries are exhausted and stops retrying', async () => {
        const harness = createDocumentThumbnailSourceHarness();
        harness.behaviors.set(3, 'fail');
        const { host } = mountDocumentThumbnailList(harness.source);
        await settleDocumentThumbnailList();

        const failedRow = documentThumbnailRow(host, 3);
        expect(failedRow?.hasAttribute('data-thumbnail-render-error')).toBe(true);
        expect(failedRow?.getAttribute('aria-label')).toBe('Go to page 3. Page preview unavailable.');
        expect(failedRow?.querySelector('.document-thumbnail-list__error-text')?.textContent).toBe(englishMessages.common.pageRenderFailed);
        expect(failedRow?.querySelector('.document-thumbnail-list__placeholder')).not.toBeNull();

        const attempts = countDocumentThumbnailCalls(harness.renderCalls, 3);
        expect(attempts).toBe(3);

        await settleDocumentThumbnailList();
        expect(countDocumentThumbnailCalls(harness.renderCalls, 3)).toBe(attempts);
    });

    it('keeps one failed page from poisoning its neighbours', async () => {
        const harness = createDocumentThumbnailSourceHarness();
        harness.behaviors.set(3, 'fail');
        const { host } = mountDocumentThumbnailList(harness.source);
        await settleDocumentThumbnailList();

        expect(host.querySelectorAll('[data-thumbnail-render-error]')).toHaveLength(1);
        for (const pageNumber of [1, 2]) {
            const neighbour = documentThumbnailRow(host, pageNumber);
            expect(neighbour?.hasAttribute('data-thumbnail-render-error'), String(pageNumber)).toBe(false);
            expect(neighbour?.getAttribute('aria-label')).toBe(`Go to page ${String(pageNumber)}`);
            expect(countDocumentThumbnailCalls(harness.renderCalls, pageNumber)).toBe(1);
        }
    });

    it('retries and clears the error when the failed row is activated', async () => {
        const harness = createDocumentThumbnailSourceHarness();
        harness.behaviors.set(3, 'fail');
        const { host, navigations } = mountDocumentThumbnailList(harness.source);
        await settleDocumentThumbnailList();
        expect(documentThumbnailRow(host, 3)?.hasAttribute('data-thumbnail-render-error')).toBe(true);
        const attemptsBeforeRetry = countDocumentThumbnailCalls(harness.renderCalls, 3);

        harness.behaviors.set(3, 'succeed');
        documentThumbnailRow(host, 3)?.dispatchEvent(new MouseEvent('click', { bubbles: true }));
        await settleDocumentThumbnailList();

        expect(navigations).toEqual([3]);
        expect(countDocumentThumbnailCalls(harness.renderCalls, 3)).toBe(attemptsBeforeRetry + 1);
        expect(documentThumbnailRow(host, 3)?.hasAttribute('data-thumbnail-render-error')).toBe(false);
        expect(documentThumbnailRow(host, 3)?.getAttribute('aria-label')).toBe('Go to page 3');
        expect(host.querySelectorAll('[data-thumbnail-render-error]')).toHaveLength(0);
    });
});
