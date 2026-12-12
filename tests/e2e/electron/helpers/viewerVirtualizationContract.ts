import type { Page } from 'puppeteer-core';
import { evaluateInPage, waitForFunctionInPage } from '@tests/e2e/electron/helpers/pageRuntime';

interface IPdfWheelSettlement {
    finalScrollTop: number;
    initialScrollTop: number;
    maxScrollTop: number;
    mutationCount: number;
    scrollEventCount: number;
}

const VIEWPORT_SELECTOR = '[data-document-viewer-chassis-viewport], #pdf-viewer';
const PDF_PAGE_TRACK_SELECTOR = '[data-pdf-page-track]';

interface IPdfWheelSettlementProbe {
    cleanup: () => void;
    finalScrollTop: number;
    initialScrollTop: number;
    maxScrollTop: number;
    mutationCount: number;
    quietFrames: number;
    scrollEventCount: number;
    settled: boolean;
}

interface IPdfSettlementProbeWindow extends Window {
    __pdfWheelSettlementProbe?: IPdfWheelSettlementProbe;
}

export async function waitForVisibleMountedPdfCanvases(page: Page, timeoutMs = 15_000) {
    await evaluateInPage(
        page,
        async ({ stabilityMs, timeout, viewportSelector }) => {
            const deadline = performance.now() + timeout;
            const canvasIds = new WeakMap<HTMLCanvasElement, number>();
            let nextCanvasId = 1;
            let stableSignature = '';
            let stableSince = 0;
            while (performance.now() < deadline) {
                await new Promise<void>((resolve) => window.requestAnimationFrame(() => resolve()));
                const visibleHosts = Array.from(document.querySelectorAll<HTMLElement>('.workspace-host')).filter((host) => {
                    const rect = host.getBoundingClientRect();
                    const style = window.getComputedStyle(host);
                    return (
                        rect.width > 100 &&
                        rect.height > 100 &&
                        style.display !== 'none' &&
                        style.visibility !== 'hidden' &&
                        Number(style.opacity || '1') > 0
                    );
                });
                const preferredHost =
                    document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host[data-workspace-active="true"]') ??
                    document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host');
                const activeHost =
                    preferredHost && visibleHosts.includes(preferredHost)
                        ? preferredHost
                        : visibleHosts.length === 1
                          ? (visibleHosts[0] ?? null)
                          : null;
                const viewport = activeHost?.querySelector<HTMLElement>(viewportSelector) ?? null;
                if (!activeHost || !viewport) {
                    stableSignature = '';
                    stableSince = 0;
                    continue;
                }
                const viewportRect = viewport.getBoundingClientRect();
                const visiblePages = Array.from(activeHost.querySelectorAll<HTMLElement>('.page_container[data-page]')).filter(
                    (container) => {
                        const rect = container.getBoundingClientRect();
                        return (
                            rect.bottom > viewportRect.top &&
                            rect.top < viewportRect.bottom &&
                            rect.right > viewportRect.left &&
                            rect.left < viewportRect.right
                        );
                    },
                );
                // A stretched raster from an older scale still has a canvas, so
                // the page must also report its raster as current.
                const ready =
                    visiblePages.length > 0 &&
                    visiblePages.every((container) => {
                        const canvas = container.querySelector<HTMLCanvasElement>('.page_canvas canvas');
                        const skeleton = container.querySelector<HTMLElement>('.document-page-skeleton');
                        const skeletonVisible = skeleton
                            ? window.getComputedStyle(skeleton).display !== 'none' &&
                              window.getComputedStyle(skeleton).visibility !== 'hidden'
                            : false;
                        return Boolean(
                            canvas?.isConnected &&
                            canvas.width > 0 &&
                            canvas.height > 0 &&
                            container.classList.contains('page_container--rendered') &&
                            container.dataset.pageRaster === 'current' &&
                            !skeletonVisible,
                        );
                    });
                const signature = ready
                    ? `${String(Math.round(viewport.scrollTop))}:${visiblePages
                          .map((container) => {
                              const canvas = container.querySelector<HTMLCanvasElement>('.page_canvas canvas');
                              if (!canvas) {
                                  return '';
                              }
                              let canvasId = canvasIds.get(canvas);
                              if (!canvasId) {
                                  canvasId = nextCanvasId;
                                  nextCanvasId += 1;
                                  canvasIds.set(canvas, canvasId);
                              }
                              return [container.dataset.page ?? '', canvasId, canvas.width, canvas.height].join(':');
                          })
                          .sort()
                          .join(',')}`
                    : '';
                if (signature && signature === stableSignature) {
                    if (performance.now() - stableSince >= stabilityMs) {
                        return;
                    }
                } else {
                    stableSignature = signature;
                    stableSince = signature ? performance.now() : 0;
                }
            }
            throw new Error(`Visible PDF canvases did not stabilize within ${String(timeout)}ms`);
        },
        {
            // Canvases unchanged across roughly fourteen frames.
            stabilityMs: 234,
            timeout: timeoutMs,
            viewportSelector: VIEWPORT_SELECTOR,
        },
    );
}

export async function waitForAnimationFrames(page: Page, frameCount: number) {
    await evaluateInPage(
        page,
        async (count: number) => {
            for (let frame = 0; frame < count; frame += 1) {
                await new Promise<void>((resolve) => window.requestAnimationFrame(() => resolve()));
            }
        },
        frameCount,
    );
}

export async function wheelPdfViewportAndWaitForSettlement(page: Page, deltaY: number, timeoutMs = 10_000): Promise<IPdfWheelSettlement> {
    const point = await evaluateInPage(
        page,
        ({ pageTrackSelector, viewportSelector }) => {
            const visibleHosts = Array.from(document.querySelectorAll<HTMLElement>('.workspace-host')).filter((host) => {
                const rect = host.getBoundingClientRect();
                const style = window.getComputedStyle(host);
                return (
                    rect.width > 100 &&
                    rect.height > 100 &&
                    style.display !== 'none' &&
                    style.visibility !== 'hidden' &&
                    Number(style.opacity || '1') > 0
                );
            });
            const preferredHost =
                document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host[data-workspace-active="true"]') ??
                document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host');
            const activeHost =
                preferredHost && visibleHosts.includes(preferredHost)
                    ? preferredHost
                    : visibleHosts.length === 1
                      ? (visibleHosts[0] ?? null)
                      : null;
            const viewport = activeHost?.querySelector<HTMLElement>(viewportSelector) ?? null;
            const track = activeHost?.querySelector<HTMLElement>(pageTrackSelector) ?? null;
            if (!viewport || !track) {
                return null;
            }

            const probeWindow = window as IPdfSettlementProbeWindow;
            probeWindow.__pdfWheelSettlementProbe?.cleanup();
            let animationFrame = 0;
            let lastActivityFrame = 0;
            let frame = 0;
            const probe = {
                cleanup: () => {},
                finalScrollTop: viewport.scrollTop,
                initialScrollTop: viewport.scrollTop,
                maxScrollTop: Math.max(0, viewport.scrollHeight - viewport.clientHeight),
                mutationCount: 0,
                quietFrames: 0,
                scrollEventCount: 0,
                settled: false,
            };
            const markActivity = () => {
                lastActivityFrame = frame;
                probe.quietFrames = 0;
                probe.settled = false;
                probe.finalScrollTop = viewport.scrollTop;
                probe.maxScrollTop = Math.max(0, viewport.scrollHeight - viewport.clientHeight);
            };
            const handleScroll = () => {
                probe.scrollEventCount += 1;
                markActivity();
            };
            const observer = new MutationObserver((records) => {
                const relevantRecords = records.filter(
                    (record) =>
                        (record.type === 'childList' && record.target === track) ||
                        (record.type === 'attributes' && record.target instanceof HTMLElement && record.target.parentElement === track),
                );
                if (relevantRecords.length === 0) {
                    return;
                }
                probe.mutationCount += relevantRecords.length;
                markActivity();
            });
            observer.observe(track, {
                attributeFilter: ['style'],
                attributes: true,
                childList: true,
                subtree: true,
            });
            viewport.addEventListener('scroll', handleScroll, { passive: true });
            const sampleFrame = () => {
                frame += 1;
                probe.finalScrollTop = viewport.scrollTop;
                probe.maxScrollTop = Math.max(0, viewport.scrollHeight - viewport.clientHeight);
                probe.quietFrames = frame - lastActivityFrame;
                probe.settled = probe.scrollEventCount > 0 && probe.quietFrames >= 2;
                animationFrame = window.requestAnimationFrame(sampleFrame);
            };
            probe.cleanup = () => {
                window.cancelAnimationFrame(animationFrame);
                observer.disconnect();
                viewport.removeEventListener('scroll', handleScroll);
            };
            probeWindow.__pdfWheelSettlementProbe = probe;
            animationFrame = window.requestAnimationFrame(sampleFrame);

            const rect = viewport.getBoundingClientRect();
            return {
                x: Math.round(rect.left + rect.width / 2),
                y: Math.round(rect.top + rect.height / 2),
            };
        },
        {
            pageTrackSelector: PDF_PAGE_TRACK_SELECTOR,
            viewportSelector: VIEWPORT_SELECTOR,
        },
    );
    if (!point) {
        throw new Error('Active PDF viewport was unavailable for wheel settlement');
    }

    await page.mouse.move(point.x, point.y);
    await page.mouse.wheel({ deltaY });
    try {
        await waitForFunctionInPage(page, () => (window as IPdfSettlementProbeWindow).__pdfWheelSettlementProbe?.settled === true, {
            timeout: timeoutMs,
        });
    } catch (error) {
        await evaluateInPage(page, () => {
            const probeWindow = window as IPdfSettlementProbeWindow;
            probeWindow.__pdfWheelSettlementProbe?.cleanup();
            delete probeWindow.__pdfWheelSettlementProbe;
        }).catch(() => {});
        throw error;
    }
    return evaluateInPage(page, () => {
        const probeWindow = window as IPdfSettlementProbeWindow;
        const probe = probeWindow.__pdfWheelSettlementProbe;
        if (!probe) {
            throw new Error('PDF wheel settlement probe disappeared');
        }
        probe.cleanup();
        delete probeWindow.__pdfWheelSettlementProbe;
        return {
            finalScrollTop: probe.finalScrollTop,
            initialScrollTop: probe.initialScrollTop,
            maxScrollTop: probe.maxScrollTop,
            mutationCount: probe.mutationCount,
            scrollEventCount: probe.scrollEventCount,
        };
    });
}

export function findMissingVisualFrames(
    frames: ReadonlyArray<{
        canvasAuthorityReady: boolean;
        canvasConnected?: boolean;
        canvasPixelHeight?: number | null;
        canvasPixelWidth?: number | null;
        frame: number;
        kind: string;
        pageNumber: number | null;
        shellRect?: {
            height: number;
            width: number;
        } | null;
        skeletonSharesShell: boolean;
    }>,
) {
    return frames
        .filter((frame) => {
            const hasCommittedCanvas =
                frame.kind === 'committed-canvas' &&
                frame.canvasAuthorityReady &&
                frame.canvasConnected === true &&
                (frame.canvasPixelWidth ?? 0) > 0 &&
                (frame.canvasPixelHeight ?? 0) > 0;
            const hasOwnedPageShell =
                frame.kind === 'page-shell' &&
                (frame.skeletonSharesShell || ((frame.shellRect?.width ?? 0) > 0 && (frame.shellRect?.height ?? 0) > 0));
            return !hasCommittedCanvas && !hasOwnedPageShell;
        })
        .map(
            (frame) =>
                `frame ${frame.frame} page=${frame.pageNumber ?? 'none'} kind=${frame.kind}` +
                ' had neither an owned page frame nor a committed nonzero visual',
        );
}
