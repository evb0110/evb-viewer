import type {
    IScanCleanupCapability,
    IScanCleanupPlatformCapability,
    IScanCleanupRawPreviewEvent,
} from '@contracts/scan-cleanup/electronApiScanCleanup';
import type { IScanCleanupSupport } from '@contracts/scan-cleanup/scanCleanupPlatformFeature';
import type { IScanCleanupRendererPreviewOwner } from '@app/platform/browser-api/public';
import { getPlatformAPI } from '@app/utils/platform';

type TPreviewRawListener = (event: IScanCleanupRawPreviewEvent) => void;

interface IBufferedRawSubscription {
    readonly listener: TPreviewRawListener;
    unsubscribe: (() => void) | null;
}

const desktopCapabilityCache = new WeakMap<IScanCleanupPlatformCapability, IScanCleanupCapability>();

function canUseRendererScanCleanupPreviewSync(): boolean {
    return (
        typeof WebAssembly !== 'undefined' &&
        typeof window !== 'undefined' &&
        typeof Worker !== 'undefined' &&
        typeof OffscreenCanvas !== 'undefined' &&
        typeof createImageBitmap === 'function'
    );
}

function isComposedScanCleanupCapability(
    capability: IScanCleanupPlatformCapability | IScanCleanupCapability,
): capability is IScanCleanupCapability {
    const candidate = capability as Partial<IScanCleanupCapability>;
    return (
        typeof candidate.preview === 'function' &&
        typeof candidate.cancelPreview === 'function' &&
        typeof candidate.onPreviewRaw === 'function'
    );
}

function createDesktopComposedScanCleanupCapability(raw: IScanCleanupPlatformCapability): IScanCleanupCapability {
    let loaded: IScanCleanupRendererPreviewOwner | null = null;
    let pending: Promise<IScanCleanupRendererPreviewOwner> | null = null;
    const bufferedRawListeners = new Set<IBufferedRawSubscription>();

    function ensurePreviewOwner(): Promise<IScanCleanupRendererPreviewOwner> {
        if (loaded !== null) {
            return Promise.resolve(loaded);
        }
        pending ??= import('@app/platform/browser-api/public').then(
            ({ createDesktopScanCleanupRendererPreview }) => {
                const owner = createDesktopScanCleanupRendererPreview({ platform: raw });
                loaded = owner;
                for (const entry of bufferedRawListeners) {
                    entry.unsubscribe = owner.onPreviewRaw(entry.listener);
                }
                return owner;
            },
            (error: unknown) => {
                pending = null;
                throw error;
            },
        );
        return pending;
    }

    function getSupport(): IScanCleanupSupport {
        const base = raw.getSupport();
        const hasNativeInputs = typeof raw.getPreviewPageFacts === 'function' && typeof raw.readPreviewSourcePlane === 'function';
        return {
            ...base,
            preview: base.preview && hasNativeInputs && canUseRendererScanCleanupPreviewSync(),
        };
    }

    return {
        ...raw,
        getSupport,
        preview: (request) => ensurePreviewOwner().then((owner) => owner.preview(request)),
        cancelPreview(request) {
            if (loaded !== null) {
                return loaded.cancelPreview(request);
            }
            if (pending !== null) {
                return ensurePreviewOwner().then((owner) => owner.cancelPreview(request));
            }
            return Promise.resolve(false);
        },
        onPreviewRaw(listener) {
            if (loaded !== null) {
                return loaded.onPreviewRaw(listener);
            }
            const entry: IBufferedRawSubscription = {
                listener,
                unsubscribe: null,
            };
            bufferedRawListeners.add(entry);
            return () => {
                bufferedRawListeners.delete(entry);
                entry.unsubscribe?.();
                entry.unsubscribe = null;
            };
        },
        async start(request) {
            if (loaded !== null || pending !== null) {
                await ensurePreviewOwner()
                    .then((owner) => owner.retireByRef(request.sourcePdfPath, false))
                    .catch(() => undefined);
            }
            return raw.start(request);
        },
    };
}

export function getScanCleanupCapability(): IScanCleanupCapability | null {
    const raw = getPlatformAPI().scanCleanup;
    if (!raw) {
        return null;
    }
    if (isComposedScanCleanupCapability(raw)) {
        return raw;
    }
    let composed = desktopCapabilityCache.get(raw);
    if (!composed) {
        composed = createDesktopComposedScanCleanupCapability(raw);
        desktopCapabilityCache.set(raw, composed);
    }
    return composed;
}
