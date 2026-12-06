import {describe, expect, it, vi} from 'vitest';
import {ref} from 'vue';
import {useAppShellToolPages} from '@app/modules/workspace-shell/composables/useAppShellToolPages';
import {requireDocumentRef} from '@contracts/documentRef';

describe('useAppShellToolPages', () => {
    it('keeps the combine tool open when workspace routing reports a failed open', async () => {
        const activeToolPage = ref<'combine' | null>('combine');
        const actions = useAppShellToolPages({
            activePaneId: ref(null),
            activeToolPage,
            activateTabById: vi.fn(),
            createTab: vi.fn(),
            findEmptyTab: () => null,
            openResultInAppropriateTab: vi.fn(async () => false),
            setTabStartSection: vi.fn(),
        });

        await expect(
            actions.handleCombineOpenResult({
                kind: 'pdf',
                originalPath: requireDocumentRef('/tmp/combined.pdf'),
                workingPath: requireDocumentRef('/tmp/combined-working.pdf'),
            }),
        ).resolves.toBe(false);
        expect(activeToolPage.value).toBe('combine');
    });
});
