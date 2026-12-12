import { describe, expect, it } from 'vitest';
import { createElectronE2ESessionFixture } from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import { clickAsUser } from '@tests/e2e/electron/helpers/userInput';
import { createDenseTextFixturePdf } from '@tests/e2e/electron/helpers/fixtures';
import { waitForFunctionInPage } from '@tests/e2e/electron/helpers/pageRuntime';
import { ensureSidebarOpen, openDocumentSidebarTab, openPdfInApp } from '@tests/e2e/electron/helpers/viewerCore';

const SIDEBAR = '.workspace-host[data-workspace-active="true"] [data-testid="document-sidebar"]';

const sessionFixture = createElectronE2ESessionFixture({
    sessionName: () => `e2e-search-concurrency-${Date.now()}`,
    restartBeforeEach: false,
});

/** The sidebar lists a match for `query`, and is or is no longer searching. */
function showsSearchMatch(root: string, query: string, searching: boolean) {
    return (
        Array.from(document.querySelectorAll<HTMLElement>(`${root} .document-search-result`)).some((result) =>
            result.textContent?.includes(query),
        ) && (document.querySelector(`${root} .document-search-results-spinner`) !== null) === searching
    );
}

describe('Electron E2E - concurrent search indexes', () => {
    it('shows an early page match while a long document is still being indexed', async () => {
        const session = await sessionFixture.restart({
            hard: true,
            clean: true,
        });
        const { page } = session;
        // Three extraction windows: the match on page 2 is written with the
        // first, while the other two still read.
        await openPdfInApp(
            page,
            createDenseTextFixturePdf('search-streaming.pdf', 768, (pageNumber, line, word) => `s${pageNumber}l${line}w${word}`),
        );
        const word = 's2l0w0';
        await ensureSidebarOpen(page);
        await openDocumentSidebarTab(page, 'Search');
        const input = await page.waitForSelector(`${SIDEBAR} .document-search-bar input`, { visible: true });
        await clickAsUser(page, input!);
        await page.keyboard.type(word);
        await page.keyboard.press('Enter');
        await waitForFunctionInPage(page, showsSearchMatch, { timeout: 30_000 }, SIDEBAR, word, true);
        // The indexed answer then replaces it with the same match.
        await waitForFunctionInPage(page, showsSearchMatch, { timeout: 30_000 }, SIDEBAR, word, false);
        expect(await page.$$eval(`${SIDEBAR} .document-search-result`, (results) => results.length)).toBe(1);
    });
});
