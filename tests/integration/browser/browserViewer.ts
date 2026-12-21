import { BROWSER_INSTALL_HINT_STORAGE_KEY, BROWSER_SETTINGS_STORAGE_KEY } from '@app/utils/browserRuntimePersistence';
import { DEFAULT_SETTINGS } from '@contracts/settings';
import type { ISettingsData } from '@contracts/shared';
import type { FileChooser, Page, Response } from 'playwright';

// Only the browser automation surface crosses the Playwright boundary.
interface IOpenApi {
    isStartupOpenClaimPending?: () => boolean;
    getActiveWorkspaceHandle?: () => unknown;
    waitForActiveDocumentOpenSettled?: () => Promise<boolean>;
}

interface IViewerMonitor {
    waitForSettled: () => Promise<{ settled: boolean; reason: string | null }>;
    checkNow: (options: { retain: false }) => { violations: { id: string; message: string }[] };
}

// Shared by browser tests and the standalone visual reviewer. No Vitest lifecycle hooks here.
export async function waitForOpenFileReady(page: Page) {
    await page.waitForFunction(
        () => {
            const api: IOpenApi | undefined = Reflect.get(window, '__evbTestApi');
            return Boolean(api) && !api?.isStartupOpenClaimPending?.();
        },
        undefined,
        { timeout: 30_000 },
    );
}

export async function settleActiveOpen(page: Page) {
    // File chooser delivery can finish before the lazy active workspace mounts.
    await page.waitForFunction(
        () => {
            const api: IOpenApi | undefined = Reflect.get(window, '__evbTestApi');
            return Boolean(api?.getActiveWorkspaceHandle?.());
        },
        undefined,
        { timeout: 30_000 },
    );
    await page.evaluate(async () => {
        const api: IOpenApi | undefined = Reflect.get(window, '__evbTestApi');
        if (!(await api?.waitForActiveDocumentOpenSettled?.())) {
            throw new Error('PDF viewer open did not settle');
        }
    });
}

// One-shot waitForEvent listeners otherwise toggle Playwright's chooser
// interception off and on between opens, and a quick second open can race it.
export function keepFileChooserInterceptionEnabled(page: Page) {
    page.on('filechooser', () => {});
}

export async function openBrowserViewer(page: Page, origin: string) {
    await page.addInitScript(() => {
        // Only the viewer needs the picker fixture; sandboxed support frames cannot read sessionStorage.
        if (window !== window.top) {
            return;
        }
        Reflect.set(window, '__allowRendererFileOpenForAutomation', () => true);
        Reflect.set(window, 'showSaveFilePicker', undefined);
        window.sessionStorage.setItem('evb-viewer:browser:open-picker-mode', 'input');
    });
    await page.goto(origin, { waitUntil: 'domcontentloaded' });
    await waitForOpenFileReady(page);
    await page.waitForFunction(() => Reflect.get(window, '__appReady') === true);
    keepFileChooserInterceptionEnabled(page);
}

export async function chooseViewerFile(page: Page, fixture: Parameters<FileChooser['setFiles']>[0], openLabel: string) {
    const [chooser] = await Promise.all([
        page.waitForEvent('filechooser'),
        page.getByRole('button', { name: openLabel, exact: true }).first().click(),
    ]);
    await chooser.setFiles(fixture);
}

// Behavior contract C2: ordinary use of a well-formed document logs no console
// error or warning and throws no page error. Only these named dev-build
// messages are expected; every other problem fails the test.
const EXPECTED_DEV_CONSOLE_PROBLEMS = [
    {
        pattern: /^warning: \[[^\]]+\] \[perf\] [\w:-]+ was slow \{/u,
        reason: 'app/modules/pdf-viewer/engine/devPerf.ts frame-budget timing: dev builds only, fires when the host is busy',
    },
];

const JS_CONTENT_TYPE_RE = /^(?:text|application)\/(?:javascript|ecmascript)\b/u;

function isSameOriginUrl(candidateUrl: string, pageUrl: string) {
    try {
        const candidate = new URL(candidateUrl);
        const current = new URL(pageUrl);
        return candidate.origin !== 'null' && candidate.origin === current.origin;
    } catch {
        return false;
    }
}

function isVerifiedCoepSameOriginScriptResponse(response: Response, pageUrl: string) {
    if (response.request().resourceType() !== 'script') {
        return false;
    }
    const status = response.status();
    if (status !== 200 && status !== 304) {
        return false;
    }
    if (!isSameOriginUrl(response.url(), pageUrl)) {
        return false;
    }
    const headers = response.headers();
    if (headers['cross-origin-embedder-policy']?.trim().toLowerCase() !== 'require-corp') {
        return false;
    }
    const corp = headers['cross-origin-resource-policy']?.trim().toLowerCase();
    if (corp !== 'same-origin' && corp !== 'cross-origin') {
        return false;
    }
    const contentType = headers['content-type']?.trim().toLowerCase() ?? '';
    return status === 304 ? contentType === '' || JS_CONTENT_TYPE_RE.test(contentType) : JS_CONTENT_TYPE_RE.test(contentType);
}

export function collectConsoleProblems(page: Page) {
    const problems: string[] = [];
    const verifiedCoepSameOriginScripts = new Set<string>();
    page.on('response', (response) => {
        if (isVerifiedCoepSameOriginScriptResponse(response, page.url())) {
            verifiedCoepSameOriginScripts.add(response.url());
        }
    });
    page.on('console', (message) => {
        const problem = `${message.type()}: ${message.text()}`;
        if (
            (message.type() === 'error' || message.type() === 'warning') &&
            !EXPECTED_DEV_CONSOLE_PROBLEMS.some((expected) => expected.pattern.test(problem))
        ) {
            problems.push(problem);
        }
    });
    page.on('pageerror', (error) => problems.push(`pageerror: ${error.message}`));
    // Chromium's "Failed to load resource" console error omits the URL, so
    // record the failed request itself. A cancelled load (an image removed
    // before it finished, a superseded navigation) is not a resource fault.
    //
    // Chromium 153.0.8010.12 (DedicatedWorkerHost) mislabels an aborted nested
    // module worker fetch as `net::ERR_BLOCKED_BY_RESPONSE` (CDP blockedReason
    // `coep-frame-resource-needs-coep-header`) with zero console errors when
    // the parent worker calls `terminate()` ~9-10 ms after spawning nested
    // workers (reproduced against a server returning 200 OK with full
    // COOP/COEP/CORP headers). Only treat it as the same cancelled-load noise
    // when that exact same-origin script URL has already served 200 or 304 with
    // valid COEP require-corp, CORP, and JS content type on this page; any real
    // missing-COEP/CORP/MIME regression still fails immediately.
    // TODO: Remove this Chromium 153.0.8010.12 allowance once Playwright ships
    // a Chromium version that reports `net::ERR_ABORTED` on cancelled nested
    // worker script loads.
    page.on('requestfailed', (request) => {
        const failureText = request.failure()?.errorText ?? 'unknown';
        if (failureText === 'net::ERR_ABORTED') {
            return;
        }
        if (
            failureText === 'net::ERR_BLOCKED_BY_RESPONSE' &&
            request.resourceType() === 'script' &&
            isSameOriginUrl(request.url(), page.url()) &&
            verifiedCoepSameOriginScripts.has(request.url())
        ) {
            return;
        }
        problems.push(`requestfailed: ${failureText} ${request.resourceType()} ${request.url()}`);
    });
    return problems;
}

export async function waitForViewer(page: Page) {
    const { outcome, violations } = await page.evaluate(async () => {
        const monitor: IViewerMonitor = Reflect.get(window, '__evbViewerInvariants');
        const outcome = await monitor.waitForSettled();
        const violations = outcome.settled ? monitor.checkNow({ retain: false }).violations : [];
        return { outcome, violations };
    });
    if (!outcome.settled) {
        throw new Error(`Viewer did not settle: ${outcome.reason}`);
    }
    return violations.map((v) => `${v.id}: ${v.message}`);
}

/** Seed client settings in localStorage before the first navigation. */
export async function seedBrowserViewer(page: Page, origin: string, preferences: Pick<ISettingsData, 'theme' | 'locale' | 'uiScale'>) {
    await page.addInitScript(
        ({ settingsKey, hintKey, settings, site }) => {
            if (window === window.top && location.origin === site) {
                localStorage.setItem(settingsKey, JSON.stringify(settings));
                localStorage.setItem(hintKey, 'true');
            }
        },
        {
            settingsKey: BROWSER_SETTINGS_STORAGE_KEY,
            hintKey: BROWSER_INSTALL_HINT_STORAGE_KEY,
            site: origin,
            settings: { ...DEFAULT_SETTINGS, ...preferences, clientDiagnosticsPreference: 'denied', usageCountEnabled: false },
        },
    );
}
