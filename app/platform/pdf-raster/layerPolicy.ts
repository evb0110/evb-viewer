import type {TPdfRasterIntent} from '@contracts/pdfRasterJob';
import type {TPdfPageRenderOptions} from '@app/types/pdfDocument';

export class PdfRasterLayerPolicyUnavailableError extends Error {
    constructor(message: string) {
        super(message);
        this.name = 'PdfRasterLayerPolicyUnavailableError';
    }
}

interface IPdfOptionalContentGroupStateLike {
    visible: boolean;
}

interface IPdfOptionalContentConfigLike {
    serializable: {
        groupState: Iterable<[string, IPdfOptionalContentGroupStateLike]>;
    };
    setVisibility: (id: string, visible: boolean, preserveRB?: boolean) => void;
}

function isObjectRecord(value: unknown): value is Record<string, unknown> {
    return typeof value === 'object' && value !== null;
}

function assertOptionalContentConfigShape(value: unknown): asserts value is IPdfOptionalContentConfigLike {
    if (!isObjectRecord(value) || typeof value.setVisibility !== 'function') {
        throw new PdfRasterLayerPolicyUnavailableError('PDF.js OptionalContentConfig is missing setVisibility()');
    }
    const serializable = value.serializable;
    if (!isObjectRecord(serializable)) {
        throw new PdfRasterLayerPolicyUnavailableError('PDF.js OptionalContentConfig is missing serializable state');
    }
    const groupState = serializable.groupState;
    if (!isObjectRecord(groupState) || typeof (groupState as {readonly [Symbol.iterator]?: unknown})[Symbol.iterator] !== 'function') {
        throw new PdfRasterLayerPolicyUnavailableError('PDF.js OptionalContentConfig is missing iterable serializable.groupState');
    }
}

/**
 * Resolves a job-local PDF.js OptionalContentConfig pinned to every group's
 * intrinsic PDF default visibility (`/BaseState`, `/ON`, `/OFF`) while ignoring
 * `/Usage` ViewState/PrintState overrides and avoiding `/RBGroups` side effects.
 * Fails closed with `PdfRasterLayerPolicyUnavailableError` when the expected
 * PDF.js runtime shape is absent.
 */
export async function resolvePdfDefaultOptionalContentConfig(
    pdfDocument: unknown,
    intent: TPdfRasterIntent,
): Promise<Awaited<NonNullable<TPdfPageRenderOptions['optionalContentConfigPromise']>>> {
    if (!isObjectRecord(pdfDocument) || typeof pdfDocument.getOptionalContentConfig !== 'function') {
        throw new PdfRasterLayerPolicyUnavailableError('PDF.js document does not expose getOptionalContentConfig()');
    }
    const config: unknown = await (pdfDocument.getOptionalContentConfig as (params: {intent: TPdfRasterIntent}) => Promise<unknown>)({
        intent,
    });
    assertOptionalContentConfigShape(config);

    const entries: Array<[string, boolean]> = [];
    for (const entry of config.serializable.groupState) {
        if (!Array.isArray(entry) || entry.length < 2) {
            throw new PdfRasterLayerPolicyUnavailableError('PDF.js OptionalContentConfig groupState yielded a malformed entry');
        }
        const [id, state] = entry as [unknown, unknown];
        if (typeof id !== 'string' || !isObjectRecord(state) || typeof state.visible !== 'boolean') {
            throw new PdfRasterLayerPolicyUnavailableError(
                'PDF.js OptionalContentConfig groupState entry lacks string id or boolean visible',
            );
        }
        entries.push([id, state.visible]);
    }

    for (const [id, visible] of entries) {
        config.setVisibility(id, visible, false);
    }
    return config as Awaited<NonNullable<TPdfPageRenderOptions['optionalContentConfigPromise']>>;
}
