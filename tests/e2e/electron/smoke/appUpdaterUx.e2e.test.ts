import { readFileSync } from 'node:fs';
import { createServer, type IncomingMessage, type Server, type ServerResponse } from 'node:http';
import type { AddressInfo } from 'node:net';
import { afterEach, describe, expect, it } from 'vitest';
import type { Page } from 'puppeteer-core';
import { startElectronE2ESession, type IElectronE2ESession } from '@tests/e2e/electron/helpers/startElectronE2ESession';
import { clickAsUser, clickFoundAsUser } from '@tests/e2e/electron/helpers/userInput';
import { evaluateInPage } from '@tests/e2e/electron/helpers/pageRuntime';

interface IFakeUpdateServerOptions {
    version?: string;
    stableVersion?: string | null;
    nightlyVersion?: string | null;
    artifactSizeBytes?: number;
    failDownloadStatus?: number;
    holdMetadataCheck?: boolean;
    holdDownloadAtHalf?: boolean;
}

interface IFakeUpdateServerHandle {
    baseUrl: string;
    requests: string[];
    setVersions: (versions: { stableVersion?: string | null; nightlyVersion?: string | null }) => void;
    waitForMetadataRequest: () => Promise<void>;
    releaseMetadataCheck: () => void;
    waitForHalfDownloadSent: () => Promise<void>;
    releaseRemainingDownload: () => void;
    close: () => Promise<void>;
}

async function startFakeUpdateServer(options: IFakeUpdateServerOptions): Promise<IFakeUpdateServerHandle> {
    const requests: string[] = [];
    const totalBytes = options.artifactSizeBytes ?? 65_536;
    const halfBytes = Math.floor(totalBytes / 2);
    const defaultIsNightly = options.version?.includes('-nightly.') ?? false;
    let stableVersion: string | null =
        options.stableVersion !== undefined ? options.stableVersion : defaultIsNightly ? null : (options.version ?? null);
    let nightlyVersion: string | null =
        options.nightlyVersion !== undefined ? options.nightlyVersion : defaultIsNightly ? (options.version ?? null) : null;

    const metadataArrived = Promise.withResolvers<void>();
    const metadataRelease = Promise.withResolvers<void>();
    if (!options.holdMetadataCheck) {
        metadataRelease.resolve();
    }

    const halfDownloadSent = Promise.withResolvers<void>();
    const remainingDownloadRelease = Promise.withResolvers<void>();
    if (!options.holdDownloadAtHalf) {
        remainingDownloadRelease.resolve();
    }

    const activeVersions = () => [stableVersion, nightlyVersion].filter((value): value is string => Boolean(value));

    const server: Server = createServer((req: IncomingMessage, res: ServerResponse) => {
        const method = req.method ?? 'GET';
        const parsedUrl = new URL(req.url ?? '/', 'http://127.0.0.1');
        const url = parsedUrl.pathname;
        requests.push(`${method} ${req.url}`);

        if (method === 'GET' && url === '/latest') {
            const requestedChannel = parsedUrl.searchParams.get('channel') === 'nightly' ? 'nightly' : 'stable';
            const versionForChannel = requestedChannel === 'nightly' ? nightlyVersion : stableVersion;
            metadataArrived.resolve();
            void metadataRelease.promise.then(() => {
                if (res.writableEnded) {
                    return;
                }
                if (!versionForChannel) {
                    res.writeHead(503, { 'content-type': 'application/json' });
                    res.end(JSON.stringify({ statusCode: 503 }));
                    return;
                }
                const payload = Buffer.from(JSON.stringify({ release: { tag: `v${versionForChannel}` } }), 'utf8');
                res.writeHead(200, {
                    'content-type': 'application/json',
                    'content-length': String(payload.byteLength),
                });
                res.end(payload);
            });
            return;
        }

        const matchedVersion = activeVersions().find((candidate) => url.startsWith(`/v${candidate}/`));
        if (matchedVersion) {
            const tag = `v${matchedVersion}`;
            const artifactName = `update-${matchedVersion}.zip`;
            if (url.startsWith(`/${tag}/latest-`) && url.endsWith('.yml')) {
                const yaml = Buffer.from(
                    [`version: ${matchedVersion}`, `path: ${artifactName}`, `size: ${totalBytes}`, ''].join('\n'),
                    'utf8',
                );
                res.writeHead(200, {
                    'content-type': 'text/yaml; charset=utf-8',
                    'content-length': String(yaml.byteLength),
                });
                if (method === 'HEAD') {
                    res.end();
                } else {
                    res.end(yaml);
                }
                return;
            }

            if (method === 'GET' && url === `/${tag}/${artifactName}`) {
                if (options.failDownloadStatus) {
                    const body = Buffer.from('Simulated updater artifact failure', 'utf8');
                    res.writeHead(options.failDownloadStatus, {
                        'content-type': 'text/plain; charset=utf-8',
                        'content-length': String(body.byteLength),
                    });
                    res.end(body);
                    return;
                }

                res.writeHead(200, {
                    'content-type': 'application/octet-stream',
                    'content-length': String(totalBytes),
                });
                res.write(Buffer.alloc(halfBytes, 0x55), () => {
                    halfDownloadSent.resolve();
                    void remainingDownloadRelease.promise.then(() => {
                        if (res.writableEnded || res.destroyed) {
                            return;
                        }
                        res.end(Buffer.alloc(totalBytes - halfBytes, 0xaa));
                    });
                });
                return;
            }
        }

        res.writeHead(404);
        res.end();
    });

    await new Promise<void>((resolve, reject) => {
        server.once('error', reject);
        server.listen(0, '127.0.0.1', () => resolve());
    });
    const address = server.address() as AddressInfo;

    return {
        baseUrl: `http://127.0.0.1:${address.port}`,
        requests,
        setVersions: (versions) => {
            if (versions.stableVersion !== undefined) {
                stableVersion = versions.stableVersion;
            }
            if (versions.nightlyVersion !== undefined) {
                nightlyVersion = versions.nightlyVersion;
            }
        },
        waitForMetadataRequest: () => metadataArrived.promise,
        releaseMetadataCheck: () => metadataRelease.resolve(),
        waitForHalfDownloadSent: () => halfDownloadSent.promise,
        releaseRemainingDownload: () => remainingDownloadRelease.resolve(),
        close: () =>
            new Promise<void>((resolve) => {
                metadataRelease.resolve();
                remainingDownloadRelease.resolve();
                server.close(() => resolve());
            }),
    };
}

function resolveExpectedAppVersion() {
    const envVersion = process.env.EVB_APP_VERSION?.trim();
    if (envVersion) {
        return envVersion;
    }
    const pkg = JSON.parse(readFileSync('package.json', 'utf8')) as { version: string };
    return pkg.version.trim();
}

async function openSettingsAndClickCheckForUpdates(page: Page) {
    await page.waitForFunction(() => document.querySelector('#evb-startup-overlay') === null, { timeout: 30_000 });
    await clickAsUser(page, 'button[aria-label="Settings"]');
    await clickFoundAsUser(
        page,
        () =>
            Array.from(document.querySelectorAll<HTMLButtonElement>('.settings-updates-actions button')).find(
                (button) => button.checkVisibility() && button.textContent?.trim() === 'Check for Updates',
            ),
        undefined,
        { description: 'Settings Check for Updates button' },
    );
}

describe('Electron E2E - App updater UX (AP-17b)', () => {
    let session: IElectronE2ESession | null = null;
    let fakeServer: IFakeUpdateServerHandle | null = null;

    afterEach(async (context) => {
        if (context.task.result?.state === 'fail') {
            await session?.captureFailureArtifacts('app-updater-ux');
        }
        await session?.stop();
        session = null;
        await fakeServer?.close();
        fakeServer = null;
    });

    it('selects Nightly through Settings and keeps it across a settings save and renderer restart', async () => {
        const targetVersion = '99.0.1-nightly.20261215.1';
        fakeServer = await startFakeUpdateServer({ version: targetVersion, holdMetadataCheck: true });
        session = await startElectronE2ESession(`e2e-updater-channel-${Date.now()}`, {
            clean: true,
            extraEnv: { EVB_E2E_UPDATE_FEED_URL: fakeServer.baseUrl },
        });
        const { page } = session;
        const stable = '[role="radiogroup"][aria-label="Update channel"] [aria-label="Stable"]';
        const nightly = '[role="radiogroup"][aria-label="Update channel"] [aria-label="Nightly"]';
        const openSettings = async () => {
            await page.waitForFunction(() => document.querySelector('#evb-startup-overlay') === null, { timeout: 30_000 });
            await clickAsUser(page, 'button[aria-label="Settings"]');
        };
        await openSettings();
        await page.waitForSelector(`${stable}[aria-checked="true"]`);
        await clickAsUser(page, nightly);
        await fakeServer.waitForMetadataRequest();
        expect(fakeServer.requests).toContain('GET /latest?channel=nightly');
        await page.waitForSelector(`${stable}[aria-checked="true"]:disabled`);
        fakeServer.releaseMetadataCheck();
        await expect
            .poll(
                () =>
                    evaluateInPage(page, () =>
                        Array.from(document.querySelectorAll('[role="dialog"]'))
                            .map((dialog) => dialog.textContent)
                            .join(' '),
                    ),
                { timeout: 15_000 },
            )
            .toContain(targetVersion);
        await clickFoundAsUser(
            page,
            () =>
                Array.from(document.querySelectorAll<HTMLButtonElement>('[role="dialog"] button')).find(
                    (button) => button.checkVisibility() && button.textContent?.trim() === 'Later',
                ),
            undefined,
            { description: 'Defer Nightly offer' },
        );
        await session.resetForE2E();
        await openSettings();
        await page.waitForSelector(`${nightly}[aria-checked="true"]:enabled`);

        // When a newer Stable release overtakes Nightly, Nightly subscribers receive it too.
        const newerStableVersion = '99.0.1';
        fakeServer.setVersions({ stableVersion: newerStableVersion, nightlyVersion: targetVersion });
        await clickFoundAsUser(
            page,
            () =>
                Array.from(document.querySelectorAll<HTMLButtonElement>('.settings-updates-actions button')).find(
                    (button) => button.checkVisibility() && button.textContent?.trim() === 'Check for Updates',
                ),
            undefined,
            { description: 'Check for Updates on Nightly after newer Stable release' },
        );
        await expect
            .poll(
                () =>
                    evaluateInPage(page, () =>
                        Array.from(document.querySelectorAll('[role="dialog"]'))
                            .map((dialog) => dialog.textContent)
                            .join(' '),
                    ),
                { timeout: 15_000 },
            )
            .toContain(newerStableVersion);
        expect(fakeServer.requests).toEqual(expect.arrayContaining(['GET /latest?channel=nightly', 'GET /latest']));
    });

    it('shows check loader, live download progress, and restart prompt against a local update feed', async () => {
        const targetVersion = '99.0.0';
        fakeServer = await startFakeUpdateServer({
            version: targetVersion,
            holdMetadataCheck: true,
            holdDownloadAtHalf: true,
        });
        session = await startElectronE2ESession(`e2e-updater-ux-success-${Date.now()}`, {
            clean: true,
            extraEnv: { EVB_E2E_UPDATE_FEED_URL: fakeServer.baseUrl },
        });
        const { page } = session;
        const expectedVersionLabel = `v${resolveExpectedAppVersion()}`;

        // 0. Idle status slot displays the running app version before any check begins.
        await page.waitForFunction(() => document.querySelector('#evb-startup-overlay') === null, { timeout: 30_000 });
        const idleSnapshot = await evaluateInPage(page, () => {
            const status = document.querySelector<HTMLElement>('.update-status');
            const version = status?.querySelector<HTMLElement>('.update-status-version') ?? null;
            return {
                versionVisible: Boolean(version?.checkVisibility()),
                versionText: version?.textContent?.trim() ?? null,
                slotWidth: status?.getBoundingClientRect().width ?? 0,
            };
        });
        expect(idleSnapshot.versionVisible).toBe(true);
        expect(idleSnapshot.versionText).toBe(expectedVersionLabel);
        expect(idleSnapshot.slotWidth).toBeGreaterThan(0);

        await openSettingsAndClickCheckForUpdates(page);
        await fakeServer.waitForMetadataRequest();

        // 1. Visible checking loader in the status bar while metadata check is in flight.
        await expect
            .poll(
                () =>
                    evaluateInPage(page, () => {
                        const status = document.querySelector<HTMLElement>('.update-status.is-visible.update-status--checking');
                        const spinner = status?.querySelector<HTMLElement>('.update-status-spinner') ?? null;
                        return {
                            checkingVisible: Boolean(status?.checkVisibility() && spinner?.checkVisibility()),
                            label: status?.querySelector('.update-status-label')?.textContent?.trim() ?? null,
                            hasVersionElement: Boolean(status?.querySelector('.update-status-version')),
                            slotWidth: status?.getBoundingClientRect().width ?? 0,
                        };
                    }),
                { timeout: 15_000 },
            )
            .toEqual({
                checkingVisible: true,
                label: 'Checking for updates...',
                hasVersionElement: false,
                slotWidth: idleSnapshot.slotWidth,
            });

        // Release metadata so the available update dialog and status bar action appear.
        fakeServer.releaseMetadataCheck();
        await expect
            .poll(
                () =>
                    evaluateInPage(page, () => {
                        const dialog = document.querySelector<HTMLElement>('[role="dialog"]');
                        const availableStatus = document.querySelector<HTMLElement>(
                            '.update-status.is-visible.update-status--available button.update-status-control.is-actionable',
                        );
                        return {
                            dialogVisible: Boolean(dialog?.checkVisibility()),
                            dialogText: dialog?.textContent?.replace(/\s+/gu, ' ').trim() ?? '',
                            statusAvailable: Boolean(availableStatus?.checkVisibility()),
                        };
                    }),
                { timeout: 15_000 },
            )
            .toMatchObject({
                dialogVisible: true,
                dialogText: expect.stringContaining(targetVersion),
                statusAvailable: true,
            });

        // 2. Approve download and verify visible download progress/loader in status bar and settings.
        await clickFoundAsUser(
            page,
            () =>
                Array.from(document.querySelectorAll<HTMLButtonElement>('[role="dialog"] button')).find(
                    (button) => button.checkVisibility() && button.textContent?.trim() === 'Download',
                ),
            undefined,
            { description: 'Update available dialog Download button' },
        );
        await fakeServer.waitForHalfDownloadSent();

        await expect
            .poll(
                () =>
                    evaluateInPage(page, () => {
                        const status = document.querySelector<HTMLElement>('.update-status.is-visible.update-status--downloading');
                        const spinner = status?.querySelector<HTMLElement>('.update-status-spinner') ?? null;
                        const percentText = status?.querySelector('.update-status-percent')?.textContent?.trim() ?? null;
                        const settingsProgress = document.querySelector<HTMLElement>('.settings-updates-progress [role="progressbar"]');
                        return {
                            statusVisible: Boolean(status?.checkVisibility() && spinner?.checkVisibility()),
                            percentText,
                            settingsProgressVisible: Boolean(settingsProgress?.checkVisibility()),
                        };
                    }),
                { timeout: 15_000 },
            )
            .toEqual({
                statusVisible: true,
                percentText: '50%',
                settingsProgressVisible: true,
            });

        // 3. Complete download and assert restart/install prompt surfaces cleanly.
        fakeServer.releaseRemainingDownload();
        await expect
            .poll(
                () =>
                    evaluateInPage(page, () => {
                        const readyStatus = document.querySelector<HTMLElement>('.update-status.is-visible.update-status--ready');
                        const readyButton = readyStatus?.querySelector<HTMLButtonElement>('button.update-status-control.is-actionable');
                        const readyToast = Array.from(document.querySelectorAll<HTMLElement>('[data-slot="title"]')).some(
                            (node) => node.checkVisibility() && node.textContent?.trim() === 'Update ready to install',
                        );
                        return {
                            readyStatusVisible: Boolean(readyStatus?.checkVisibility() && readyButton?.checkVisibility()),
                            readyStatusLabel: readyStatus?.querySelector('.update-status-label')?.textContent?.trim() ?? null,
                            readyToast,
                        };
                    }),
                { timeout: 15_000 },
            )
            .toEqual({
                readyStatusVisible: true,
                readyStatusLabel: 'Restart to update',
                readyToast: true,
            });

        // Clicking the status bar Restart control opens the restart/install prompt dialog.
        await clickAsUser(page, '.update-status--ready button.update-status-control');
        await expect
            .poll(
                () =>
                    evaluateInPage(page, () => {
                        const dialog = document.querySelector<HTMLElement>('[role="dialog"]');
                        const installButton = Array.from(dialog?.querySelectorAll<HTMLButtonElement>('button') ?? []).find(
                            (button) => button.checkVisibility() && button.textContent?.trim() === 'Install and Restart',
                        );
                        return {
                            dialogVisible: Boolean(dialog?.checkVisibility()),
                            dialogText: dialog?.textContent?.replace(/\s+/gu, ' ').trim() ?? '',
                            hasInstallAction: Boolean(installButton),
                        };
                    }),
                { timeout: 15_000 },
            )
            .toMatchObject({
                dialogVisible: true,
                dialogText: expect.stringContaining(targetVersion),
                hasInstallAction: true,
            });

        expect(fakeServer.requests).toEqual(expect.arrayContaining(['GET /latest', `GET /v${targetVersion}/update-${targetVersion}.zip`]));
    });

    it('triggers a manual check from the status bar button, shows an up-to-date toast without a modal, and restores the idle version without shifting the slot', async () => {
        const expectedVersion = resolveExpectedAppVersion();
        const expectedVersionLabel = `v${expectedVersion}`;
        fakeServer = await startFakeUpdateServer({
            version: '0.0.1',
            holdMetadataCheck: true,
        });
        session = await startElectronE2ESession(`e2e-updater-ux-no-update-${Date.now()}`, {
            clean: true,
            extraEnv: { EVB_E2E_UPDATE_FEED_URL: fakeServer.baseUrl },
        });
        const { page } = session;

        await page.waitForFunction(() => document.querySelector('#evb-startup-overlay') === null, { timeout: 30_000 });
        const initialSnapshot = await evaluateInPage(page, () => {
            const status = document.querySelector<HTMLElement>('.update-status');
            const version = status?.querySelector<HTMLElement>('.update-status-version') ?? null;
            const checkButton = status?.querySelector<HTMLButtonElement>('button.update-status-check-button') ?? null;
            return {
                versionVisible: Boolean(version?.checkVisibility()),
                versionText: version?.textContent?.trim() ?? null,
                checkButtonVisible: Boolean(checkButton?.checkVisibility()),
                checkButtonLabel: checkButton?.getAttribute('aria-label') ?? null,
                checkButtonInset: window.innerWidth - (checkButton?.getBoundingClientRect().right ?? 0),
                versionIsClickable: version?.closest('button') === checkButton,
                slotWidth: status?.getBoundingClientRect().width ?? 0,
            };
        });
        expect(initialSnapshot.versionVisible).toBe(true);
        expect(initialSnapshot.versionText).toBe(expectedVersionLabel);
        expect(initialSnapshot.checkButtonVisible).toBe(true);
        expect(initialSnapshot.checkButtonLabel).toBe('Check for Updates');
        expect(initialSnapshot.versionIsClickable).toBe(true);
        expect(initialSnapshot.checkButtonInset).toBeGreaterThan(0);
        expect(initialSnapshot.checkButtonInset).toBeLessThanOrEqual(16);
        expect(initialSnapshot.slotWidth).toBeGreaterThan(0);

        await page.hover('.update-status-check-button');
        await expect
            .poll(
                () =>
                    evaluateInPage(page, () =>
                        Array.from(document.querySelectorAll<HTMLElement>('[role="tooltip"], .app-tooltip-content'))
                            .filter((node) => node.checkVisibility())
                            .map((node) => node.textContent?.trim() ?? ''),
                    ),
                { timeout: 5_000 },
            )
            .toContain('Check for Updates');

        await clickAsUser(page, '.update-status-check-button');
        await fakeServer.waitForMetadataRequest();

        await expect
            .poll(
                () =>
                    evaluateInPage(page, () => {
                        const status = document.querySelector<HTMLElement>('.update-status.is-visible.update-status--checking');
                        return {
                            checkingVisible: Boolean(status?.checkVisibility()),
                            hasVersionElement: Boolean(status?.querySelector('.update-status-version')),
                            hasCheckButton: Boolean(status?.querySelector('.update-status-check-button')),
                            slotWidth: status?.getBoundingClientRect().width ?? 0,
                        };
                    }),
                { timeout: 15_000 },
            )
            .toEqual({
                checkingVisible: true,
                hasVersionElement: false,
                hasCheckButton: false,
                slotWidth: initialSnapshot.slotWidth,
            });

        fakeServer.releaseMetadataCheck();

        await expect
            .poll(
                () =>
                    evaluateInPage(
                        page,
                        (versionTextToExpect: string) => {
                            const status = document.querySelector<HTMLElement>('.update-status');
                            const version = status?.querySelector<HTMLElement>('.update-status-version') ?? null;
                            const checkButton = status?.querySelector<HTMLButtonElement>('button.update-status-check-button') ?? null;
                            const dialog = document.querySelector<HTMLElement>('[role="dialog"]');
                            const toastTitles = Array.from(document.querySelectorAll<HTMLElement>('[data-slot="title"]'))
                                .filter((node) => node.checkVisibility())
                                .map((node) => node.textContent?.trim() ?? '');
                            const toastDescriptions = Array.from(document.querySelectorAll<HTMLElement>('[data-slot="description"]'))
                                .filter((node) => node.checkVisibility())
                                .map((node) => node.textContent?.trim() ?? '');
                            return {
                                isVisible: Boolean(status?.classList.contains('is-visible')),
                                versionVisible: Boolean(version?.checkVisibility()),
                                versionText: version?.textContent?.trim() ?? null,
                                checkButtonVisible: Boolean(checkButton?.checkVisibility()),
                                slotWidth: status?.getBoundingClientRect().width ?? 0,
                                dialogVisible: Boolean(dialog?.checkVisibility()),
                                hasUpToDateToastTitle: toastTitles.includes('You are up to date'),
                                hasUpToDateToastDescription: toastDescriptions.some((text) =>
                                    text.includes(`You already have the latest version (${versionTextToExpect}).`),
                                ),
                            };
                        },
                        expectedVersion,
                    ),
                { timeout: 15_000 },
            )
            .toEqual({
                isVisible: false,
                versionVisible: true,
                versionText: expectedVersionLabel,
                checkButtonVisible: true,
                slotWidth: initialSnapshot.slotWidth,
                dialogVisible: false,
                hasUpToDateToastTitle: true,
                hasUpToDateToastDescription: true,
            });
    });

    it('surfaces a visible error toast and retry control when update download fails', async () => {
        const targetVersion = '99.1.0';
        fakeServer = await startFakeUpdateServer({
            version: targetVersion,
            failDownloadStatus: 503,
        });
        session = await startElectronE2ESession(`e2e-updater-ux-error-${Date.now()}`, {
            clean: true,
            extraEnv: { EVB_E2E_UPDATE_FEED_URL: fakeServer.baseUrl },
        });
        const { page } = session;

        await openSettingsAndClickCheckForUpdates(page);
        await clickFoundAsUser(
            page,
            () =>
                Array.from(document.querySelectorAll<HTMLButtonElement>('[role="dialog"] button')).find(
                    (button) => button.checkVisibility() && button.textContent?.trim() === 'Download',
                ),
            undefined,
            { description: 'Update available dialog Download button' },
        );

        await expect
            .poll(
                () =>
                    evaluateInPage(page, () => {
                        const failedStatus = document.querySelector<HTMLElement>('.update-status.is-visible.update-status--failed');
                        const toastTitles = Array.from(document.querySelectorAll<HTMLElement>('[data-slot="title"]'))
                            .filter((node) => node.checkVisibility())
                            .map((node) => node.textContent?.trim() ?? '');
                        const toastDescriptions = Array.from(document.querySelectorAll<HTMLElement>('[data-slot="description"]'))
                            .filter((node) => node.checkVisibility())
                            .map((node) => node.textContent?.trim() ?? '');
                        return {
                            failedStatusVisible: Boolean(failedStatus?.checkVisibility()),
                            failedStatusLabel: failedStatus?.querySelector('.update-status-label')?.textContent?.trim() ?? null,
                            hasErrorToastTitle: toastTitles.includes('Update failed'),
                            hasDownloadFailedDescription: toastDescriptions.some((text) =>
                                text.includes('The update could not be downloaded'),
                            ),
                        };
                    }),
                { timeout: 15_000 },
            )
            .toEqual({
                failedStatusVisible: true,
                failedStatusLabel: 'Retry update',
                hasErrorToastTitle: true,
                hasDownloadFailedDescription: true,
            });
    });
});
