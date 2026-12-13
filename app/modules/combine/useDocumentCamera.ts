import { onScopeDispose, ref, shallowRef, watch, type Ref } from 'vue';
import { defaultDocument, defaultWindow, useEventListener } from '@vueuse/core';
import * as v from 'valibot';

// Chromium exposes the Image Capture extensions on the track; they are
// optional even when takePhoto() itself is supported.
const cameraCapabilities = v.object({
    focusMode: v.optional(v.array(v.string())),
    torch: v.optional(v.boolean()),
});

export function useDocumentCamera(visible: Readonly<Ref<boolean>>, addPage: (image: Blob) => void) {
    const camera = shallowRef<ImageCapture | null>(null);
    const canUseCamera = typeof ImageCapture === 'function' && !!navigator.mediaDevices?.getUserMedia;
    const busy = ref(false);
    const failed = ref(false);
    const hasTorch = ref(false);
    const torch = ref(false);
    const stream = shallowRef<MediaStream | null>(null);
    let session = 0;

    function stop() {
        session++;
        camera.value = null;
        stream.value?.getTracks().forEach((track) => track.stop());
        stream.value = null;
        hasTorch.value = false;
        torch.value = false;
        busy.value = false;
    }

    function unavailable() {
        stop();
        failed.value = true;
    }

    async function start() {
        if (!visible.value || busy.value || stream.value || document.hidden) {
            return;
        }
        const request = ++session;
        busy.value = true;
        failed.value = false;
        try {
            const media = await navigator.mediaDevices.getUserMedia({ audio: false, video: { facingMode: { ideal: 'environment' } } });
            // The permission prompt can outlive a dismissed dialog or tab.
            if (request !== session) {
                media.getTracks().forEach((track) => track.stop());
                return;
            }
            stream.value = media;
            const track = media.getVideoTracks()[0];
            if (!track) {
                unavailable();
                return;
            }
            track.addEventListener(
                'ended',
                () => {
                    if (request === session) {
                        unavailable();
                    }
                },
                { once: true },
            );
            camera.value = new ImageCapture(track);
            const capabilities = v.parse(cameraCapabilities, track.getCapabilities?.() ?? {});
            hasTorch.value = capabilities.torch === true;
            if (capabilities.focusMode?.includes('continuous')) {
                const focus: MediaTrackConstraintSet & { focusMode: string } = { focusMode: 'continuous' };
                await track.applyConstraints({ advanced: [focus] }).catch(() => undefined);
            }
        } catch {
            if (request === session) {
                unavailable();
            }
        } finally {
            if (request === session) {
                busy.value = false;
            }
        }
    }

    async function toggleTorch() {
        const device = camera.value;
        if (!device || busy.value) {
            return;
        }
        const next: MediaTrackConstraintSet & { torch: boolean } = { torch: !torch.value };
        try {
            await device.track.applyConstraints({ advanced: [next] });
            if (device === camera.value) {
                torch.value = next.torch;
            }
        } catch {
            if (device === camera.value) {
                hasTorch.value = false;
            }
        }
    }

    async function capture() {
        const device = camera.value;
        if (!device || busy.value) {
            return;
        }
        busy.value = true;
        try {
            const capabilities = await device.getPhotoCapabilities().catch(() => undefined);
            const width = capabilities?.imageWidth?.max;
            const height = capabilities?.imageHeight?.max;
            const photo = await device.takePhoto(width && height ? { imageWidth: width, imageHeight: height } : {});
            if (device === camera.value) {
                addPage(photo);
            }
        } catch {
            if (device === camera.value) {
                unavailable();
            }
        } finally {
            if (device === camera.value) {
                busy.value = false;
            }
        }
    }

    watch(visible, (show) => {
        if (!show) {
            stop();
        }
    });
    useEventListener(defaultDocument, 'visibilitychange', () => {
        if (document.hidden) {
            stop();
        }
    });
    useEventListener(defaultWindow, 'pagehide', stop);
    onScopeDispose(stop);
    return { canUseCamera, busy, failed, hasTorch, torch, stream, start, capture, stop, toggleTorch };
}
