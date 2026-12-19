import { afterEach, describe, expect, it, vi } from 'vitest';
import type { IZoomStateAccess, TPdfZoomState } from '@contracts/shared';
import { ZOOM } from '@app/constants/pdfLayout';
import {
    consumeDocumentWheelZoomInteraction,
    DOCUMENT_COMMAND_WHEEL_ZOOM_GAIN,
    createDocumentWheelZoomHandler,
    isDocumentWheelZoomSessionBoundaryKey,
    resolveDocumentWheelInteraction,
    resolveDocumentWheelIntent,
    resolveDocumentWheelZoomTarget,
    shouldResetDocumentWheelZoomSession,
} from '@app/modules/document-viewer/input/documentWheelInteraction';

function createWheelEvent(overrides: Partial<WheelEvent> = {}) {
    const preventDefault = vi.fn();
    return {
        ctrlKey: false,
        deltaMode: 0,
        deltaY: 120,
        deltaZ: 0,
        metaKey: false,
        preventDefault,
        ...overrides,
    } as WheelEvent;
}

function readScale(state: TPdfZoomState | undefined) {
    return state?.kind === 'custom' ? state.scale : NaN;
}

function createZoomOwner(scale = 1) {
    const requested = { value: { kind: 'custom', scale } as TPdfZoomState };
    const set = vi.fn((state: TPdfZoomState) => {
        requested.value = state;
    });
    const access: IZoomStateAccess = {
        get state() {
            return requested.value;
        },
        get manualScale() {
            return requested.value.kind === 'custom' ? requested.value.scale : scale;
        },
        set,
    };
    return { access, requested, set };
}

const viewport = { clientHeight: 800 } as HTMLElement;

describe('document wheel interaction policy', () => {
    afterEach(() => {
        vi.restoreAllMocks();
    });

    it.each([
        {
            expected: false,
            key: 'Shift',
            repeat: false,
        },
        {
            expected: false,
            key: 'ArrowDown',
            repeat: true,
        },
        {
            expected: true,
            key: 'ArrowDown',
            repeat: false,
        },
        {
            expected: true,
            key: 'Escape',
            repeat: false,
        },
    ])('classifies $key repeat=$repeat as a wheel-session boundary: $expected', ({ expected, key, repeat }) => {
        expect(
            isDocumentWheelZoomSessionBoundaryKey({
                key,
                repeat,
            }),
        ).toBe(expected);
    });

    it('allows only the interaction-active viewer to reset a wheel session', () => {
        const pointerdown = { type: 'pointerdown' };
        const modifierKeydown = {
            key: 'Meta',
            repeat: false,
            type: 'keydown',
        };
        const navigationKeydown = {
            key: 'PageDown',
            repeat: false,
            type: 'keydown',
        };

        expect(shouldResetDocumentWheelZoomSession(false, pointerdown)).toBe(false);
        expect(shouldResetDocumentWheelZoomSession(true, modifierKeydown)).toBe(false);
        expect(shouldResetDocumentWheelZoomSession(true, navigationKeydown)).toBe(true);
        expect(shouldResetDocumentWheelZoomSession(true, pointerdown)).toBe(true);
    });

    it.each([
        {
            expected: 'scroll',
            event: createWheelEvent(),
            isMac: true,
            label: 'plain macOS wheel',
        },
        {
            expected: 'platform-scroll',
            event: createWheelEvent({ ctrlKey: true }),
            isMac: true,
            label: 'macOS Control-wheel',
        },
        {
            expected: 'zoom',
            event: createWheelEvent({ metaKey: true }),
            isMac: true,
            label: 'macOS Command-wheel',
        },
    ])('resolves $label as $expected', ({ event, expected, isMac }) => {
        expect(resolveDocumentWheelIntent(event, isMac)).toBe(expected);
    });

    it('zooms faster with Command-wheel than with Control-wheel, which carries touchpad pinches', () => {
        const command = resolveDocumentWheelInteraction(createWheelEvent({ metaKey: true, deltaY: -40 }), viewport, true);
        const control = resolveDocumentWheelInteraction(createWheelEvent({ ctrlKey: true, deltaY: -40 }), viewport, false);
        const scroll = resolveDocumentWheelInteraction(createWheelEvent({ deltaY: -40 }), viewport, true);

        expect(DOCUMENT_COMMAND_WHEEL_ZOOM_GAIN).toBeGreaterThan(1);
        expect(command).toMatchObject({ intent: 'zoom', deltaPx: -40 * DOCUMENT_COMMAND_WHEEL_ZOOM_GAIN });
        expect(control).toMatchObject({ intent: 'zoom', deltaPx: -40 });
        expect(scroll).toMatchObject({ intent: 'scroll', deltaPx: -40 });

        const commandTarget = resolveDocumentWheelZoomTarget(1, 0, command.deltaPx);
        const controlTarget = resolveDocumentWheelZoomTarget(1, 0, control.deltaPx);
        expect(commandTarget.valid && controlTarget.valid && commandTarget.nextZoom > controlTarget.nextZoom).toBe(true);
    });

    it('normalizes line, page, and depth-axis deltas at the shared viewport boundary', () => {
        expect(
            resolveDocumentWheelInteraction(
                createWheelEvent({
                    deltaMode: 1,
                    deltaY: 3,
                }),
                viewport,
                false,
            ).deltaPx,
        ).toBe(48);
        expect(
            resolveDocumentWheelInteraction(
                createWheelEvent({
                    deltaMode: 2,
                    deltaY: 2,
                }),
                viewport,
                false,
            ).deltaPx,
        ).toBe(1_600);
        expect(
            resolveDocumentWheelInteraction(
                createWheelEvent({
                    deltaY: 0,
                    deltaZ: -4,
                }),
                viewport,
                false,
            ).deltaPx,
        ).toBe(-4);
    });

    it('uses one cumulative scaling and clamping policy for every renderer', () => {
        const first = resolveDocumentWheelZoomTarget(1, 0, -120);
        expect(first.valid).toBe(true);
        if (!first.valid) {
            return;
        }
        const second = resolveDocumentWheelZoomTarget(1, first.cumulativeDelta, -120);
        expect(second.valid).toBe(true);
        if (!second.valid) {
            return;
        }
        expect(second.nextZoom).toBeGreaterThan(first.nextZoom);

        const maximum = resolveDocumentWheelZoomTarget(1, 0, -10_000);
        expect(maximum.valid && maximum.nextZoom).toBe(ZOOM.MAX);

        const belowMinimum = resolveDocumentWheelZoomTarget(ZOOM.MIN / 2, 0, 120);
        expect(belowMinimum).toMatchObject({
            cumulativeDelta: 0,
            reason: 'below-manual-min-zoom-out',
            valid: false,
        });
    });

    it('consumes only zoom interactions and emits a shared custom-zoom transition', () => {
        const emitZoom = vi.fn();
        const zoomEvent = createWheelEvent({
            metaKey: true,
            deltaY: -120,
        });
        const zoomInteraction = resolveDocumentWheelInteraction(zoomEvent, viewport, true);

        expect(
            consumeDocumentWheelZoomInteraction(zoomInteraction, {
                effectiveZoom: 1,
                emitZoom,
            }),
        ).toBe(true);
        expect(zoomEvent.preventDefault).toHaveBeenCalledOnce();
        expect(emitZoom).toHaveBeenCalledWith(expect.any(Number));

        const scrollEvent = createWheelEvent({ ctrlKey: true });
        const scrollInteraction = resolveDocumentWheelInteraction(scrollEvent, viewport, true);
        expect(
            consumeDocumentWheelZoomInteraction(scrollInteraction, {
                effectiveZoom: 1,
                emitZoom,
            }),
        ).toBe(false);
        expect(scrollEvent.preventDefault).not.toHaveBeenCalled();
    });

    it('captures the pointer anchor before publishing a zoom mutation', () => {
        const calls: string[] = [];
        const zoomEvent = createWheelEvent({
            metaKey: true,
            deltaY: -120,
        });
        const zoomInteraction = resolveDocumentWheelInteraction(zoomEvent, viewport, true);

        expect(
            consumeDocumentWheelZoomInteraction(
                zoomInteraction,
                {
                    effectiveZoom: 1,
                    emitZoom: () => calls.push('zoom'),
                },
                { beforeZoom: () => calls.push('anchor') },
            ),
        ).toBe(true);
        expect(calls).toEqual(['anchor', 'zoom']);
    });

    it('continues after the renderer shows a delayed intermediate wheel scale', () => {
        vi.spyOn(performance, 'now').mockReturnValueOnce(100).mockReturnValueOnce(120).mockReturnValueOnce(140);
        const effectiveZoom = { value: 1 };
        const { access, set: emit } = createZoomOwner();
        const beforeZoom = vi.fn();
        const handler = createDocumentWheelZoomHandler(effectiveZoom, () => access, { beforeZoom });
        const interaction = () =>
            resolveDocumentWheelInteraction(
                createWheelEvent({
                    deltaY: -120,
                    metaKey: true,
                }),
                viewport,
                true,
            );

        handler(interaction());
        handler(interaction());
        effectiveZoom.value = readScale(emit.mock.calls[0]?.[0]);
        handler(interaction());

        const { deltaPx } = interaction();
        const expected = resolveDocumentWheelZoomTarget(1, deltaPx * 2, deltaPx);
        expect(expected.valid).toBe(true);
        expect(readScale(emit.mock.calls[2]?.[0])).toBe(expected.valid ? expected.nextZoom : null);
        expect(beforeZoom.mock.calls.map((call) => call[2])).toEqual([true, false, false]);
    });

    it('resets its session and notifies the lifecycle on non-zoom input', () => {
        vi.spyOn(performance, 'now').mockReturnValueOnce(100).mockReturnValueOnce(150);
        const { access, requested, set: emit } = createZoomOwner();
        const onNonZoom = vi.fn();
        const effectiveZoom = { value: 1 };
        const handler = createDocumentWheelZoomHandler(effectiveZoom, () => access, { onNonZoom });
        handler(
            resolveDocumentWheelInteraction(
                createWheelEvent({
                    deltaY: -120,
                    metaKey: true,
                }),
                viewport,
                true,
            ),
        );
        expect(handler(resolveDocumentWheelInteraction(createWheelEvent(), viewport, true))).toBe(false);
        requested.value = { kind: 'custom', scale: 2 };
        handler(
            resolveDocumentWheelInteraction(
                createWheelEvent({
                    deltaY: -120,
                    metaKey: true,
                }),
                viewport,
                true,
            ),
        );

        const expected = resolveDocumentWheelZoomTarget(2, 0, -120 * DOCUMENT_COMMAND_WHEEL_ZOOM_GAIN);
        expect(onNonZoom).toHaveBeenCalledOnce();
        expect(readScale(emit.mock.calls[1]?.[0])).toBe(expected.valid ? expected.nextZoom : null);
    });

    it('does not replace the active anchor for a clamped no-op packet', () => {
        const beforeZoom = vi.fn();
        const emitZoom = vi.fn();
        const zoomEvent = createWheelEvent({
            metaKey: true,
            deltaY: -120,
        });

        expect(
            consumeDocumentWheelZoomInteraction(
                resolveDocumentWheelInteraction(zoomEvent, viewport, true),
                {
                    effectiveZoom: ZOOM.MAX,
                    emitZoom,
                },
                { beforeZoom },
            ),
        ).toBe(true);
        expect(beforeZoom).not.toHaveBeenCalled();
        expect(emitZoom).not.toHaveBeenCalled();
    });
});
