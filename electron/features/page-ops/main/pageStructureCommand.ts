import { runDesktopEngine } from '@electron/engine';

export interface IPageStructureOptions {
    signal?: AbortSignal;
    cancelGroup?: string;
}

/** A page-structure edit; selections are 1-based page numbers in output order. */
export type TPageStructureRequest =
    | { kind: 'deletePages' | 'extractPages' | 'reorderPages'; inputPath: string; outputPath: string; pages: readonly number[] }
    | { kind: 'insertPages'; inputPath: string; outputPath: string; sourcePaths: readonly [string]; afterPage: number }
    | { kind: 'mergePages'; inputPath: string; outputPath: string; sourcePaths: readonly string[] };

/**
 * Runs one page-structure edit in the native engine. It writes a fresh PDF
 * and publishes it at `outputPath` atomically, so `outputPath` may be the
 * input: a failure leaves it untouched.
 */
export async function runPageStructureCommand(request: TPageStructureRequest, options: IPageStructureOptions = {}) {
    const inputs =
        request.kind === 'insertPages' || request.kind === 'mergePages' ? [request.inputPath, ...request.sourcePaths] : [request.inputPath];
    await runDesktopEngine(
        {
            kind: 'pdf-operation',
            options: {
                operation: request.kind,
                ...(request.kind === 'deletePages' || request.kind === 'extractPages' || request.kind === 'reorderPages'
                    ? { pages: [...request.pages] }
                    : {}),
                ...(request.kind === 'insertPages' ? { afterPage: request.afterPage } : {}),
            },
        },
        inputs,
        { outputPath: request.outputPath, signal: options.signal },
    );
}
