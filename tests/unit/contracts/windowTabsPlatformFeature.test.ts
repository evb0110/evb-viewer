import { describe, expect, it } from 'vitest';
import { requireDocumentRef } from '@contracts/documentRef';
import { decodeRendererStartupPhase, WINDOW_TABS_PLATFORM_FEATURE } from '@contracts/windowTabsPlatformFeature';
import type { IWindowTabTransferRequest } from '@contracts/windowTabs';
import { decodeWindowTabIncomingTransfer, decodeWindowTabPaneDirection } from '@contracts/windowTabsValidation';

const transferRequest: IWindowTabTransferRequest = {
    target: {
        kind: 'window',
        windowId: 2,
    },
    tab: {
        fileName: 'sample.pdf',
        originalPath: requireDocumentRef('/tmp/sample.pdf'),
        isDirty: false,
        isDjvu: false,
    },
    payload: {
        kind: 'pdfSnapshot',
        fileName: 'sample.pdf',
        originalPath: requireDocumentRef('/tmp/sample.pdf'),
        snapshotPath: requireDocumentRef('/tmp/snapshot.pdf'),
        isDirty: false,
        viewState: {
            zoom: 1,
            zoomMode: 'fit-width',
            viewMode: 'single',
            viewRotation: 0,
            showSidebar: false,
            continuousScroll: true,
        },
    },
};

describe('window tabs platform feature schemas', () => {
    const channels = WINDOW_TABS_PLATFORM_FEATURE.invokeChannels;
    const codecs = WINDOW_TABS_PLATFORM_FEATURE.ipcCodecs;

    it('decodes only the startup phases a renderer can report', () => {
        const interactive = { phase: 'shell-interactive' };
        const failed = { phase: 'failed', reason: 'renderer-error' };
        expect(decodeRendererStartupPhase(interactive)).toEqual(interactive);
        expect(decodeRendererStartupPhase(failed)).toEqual(failed);
        expect(decodeRendererStartupPhase(undefined)).toBeNull();
        expect(decodeRendererStartupPhase({ phase: 'shell-interactive', reason: 'renderer-error' })).toBeNull();
        expect(decodeRendererStartupPhase({ phase: 'failed' })).toBeNull();
        expect(decodeRendererStartupPhase({ phase: 'failed', reason: 'timed-out' })).toBeNull();
    });

    it('preserves generated and ordinary dirty PDF payloads through transfer decoding', () => {
        const generatedPayload = {
            kind: 'pdfSnapshot' as const,
            fileName: 'generated.pdf',
            originalPath: requireDocumentRef('/tmp/source.pdf'),
            snapshotPath: requireDocumentRef('/tmp/generated-working.pdf'),
            isDirty: true,
            isGenerated: true,
        };
        const ordinaryDirtyPayload = {
            kind: 'pdfSnapshot' as const,
            fileName: 'ordinary.pdf',
            originalPath: requireDocumentRef('/tmp/source-ordinary.pdf'),
            snapshotPath: requireDocumentRef('/tmp/ordinary-working.pdf'),
            isDirty: true,
        };
        const generatedRequest = {
            ...transferRequest,
            payload: generatedPayload,
        };
        const ordinaryRequest = {
            ...transferRequest,
            payload: ordinaryDirtyPayload,
        };

        expect(codecs[channels.transfer]!.decodeArgs([generatedRequest])).toEqual([generatedRequest]);
        expect(codecs[channels.transfer]!.decodeArgs([ordinaryRequest])).toEqual([ordinaryRequest]);

        const generatedIncoming = {
            transferId: 'transfer-generated',
            sourceWindowId: 1,
            targetWindowId: 2,
            tab: transferRequest.tab,
            payload: generatedPayload,
        };
        const ordinaryIncoming = {
            ...generatedIncoming,
            transferId: 'transfer-ordinary',
            payload: ordinaryDirtyPayload,
        };
        expect(decodeWindowTabIncomingTransfer(generatedIncoming)?.payload).toEqual(generatedPayload);
        expect(decodeWindowTabIncomingTransfer(ordinaryIncoming)?.payload).toEqual(ordinaryDirtyPayload);
    });

    it('decodes event payloads and rejects malformed boundary values', () => {
        expect(decodeWindowTabPaneDirection('right')).toBe('right');
        expect(() =>
            codecs[channels.transferAck]!.decodeArgs([
                {
                    transferId: '',
                    success: true,
                },
            ]),
        ).toThrow('invalid window tab transfer acknowledgement');
        expect(() =>
            codecs[channels.listTargetWindows]!.decodeResult([
                {
                    windowId: 0,
                    label: 'Invalid',
                },
            ]),
        ).toThrow('invalid window tab target windows');
        expect(() => codecs[channels.saveWorkspaceCheckpoint]!.decodeArgs([null])).toThrow('invalid workspace checkpoint');
        expect(decodeWindowTabPaneDirection('diagonal')).toBeNull();
    });
});
