import { BrowserWindow } from 'electron';
import type { IDocumentRevisionChangedEvent } from '@contracts/documentRevision';
import type { DOCUMENT_FILES_PLATFORM_FEATURE } from '@contracts/documentsPlatformFeature';
import type { TFeatureEventMap } from '@contracts/platformFeature';
import { DOCUMENTS_EVENT_CHANNELS } from '@electron/features/documents/contract';
import { onDocumentRevisionChanged } from '@electron/file-access/documentStore';
import { createLogger } from '@electron/utils/createLogger';
import { getErrorMessage } from '@electron/utils/error';

const logger = createLogger('document-revision-events');
let unsubscribeRevisionBridge: (() => void) | null = null;

type TDocumentRevisionChangedPayload = TFeatureEventMap<
    typeof DOCUMENT_FILES_PLATFORM_FEATURE
>[typeof DOCUMENTS_EVENT_CHANNELS.documentRevisionChanged];

/** Sends a document revision change to every live window. */
export function broadcastDocumentRevisionChanged(event: IDocumentRevisionChangedEvent): void {
    for (const window of BrowserWindow.getAllWindows?.() ?? []) {
        if (window.isDestroyed() || window.webContents.isDestroyed()) {
            continue;
        }
        try {
            window.webContents.send(DOCUMENTS_EVENT_CHANNELS.documentRevisionChanged, event satisfies TDocumentRevisionChangedPayload);
        } catch (error) {
            logger.debug('Failed to send document revision event', { error: getErrorMessage(error) });
        }
    }
}

export function registerDocumentRevisionEventBridge(): void {
    if (unsubscribeRevisionBridge) {
        return;
    }

    unsubscribeRevisionBridge = onDocumentRevisionChanged(broadcastDocumentRevisionChanged);
}
