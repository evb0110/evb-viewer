import { open, realpath } from 'node:fs/promises';
import { basename, dirname, resolve } from 'node:path';
import type {
    DjvuDocInfoReport,
    DjvuOutlineReport,
    DjvuPageInfoReport,
    DjvuPageSizeReport,
    DjvuPageTextReport,
    DjvuReadReport,
    DjvuReadTask,
    DjvuRenderFormat,
    DjvuRenderMode,
    DjvuRenderPageReport,
} from '@contracts/engine.generated';
import { isIndirectDjvuHeader } from '@djvu-core/djvuSourceLayout';
import { runDesktopEngine } from '@electron/engine';
import { abortErrorFromSignal, createAbortError } from '@electron/utils/abort';

export interface IDjvuIndirectComponent {
    id: string;
    path: string;
}

export interface IRunDjvuReadOptions {
    signal?: AbortSignal;
    timeoutMs?: number;
    outputPath?: string;
    resolveIndirectComponents?: boolean;
}

function createDeadlineSignal(signal: AbortSignal | undefined, timeoutMs: number | undefined, label: string) {
    if (timeoutMs === undefined || !Number.isFinite(timeoutMs) || timeoutMs <= 0) {
        return {
            signal,
            cleanup: () => undefined,
        };
    }
    const controller = new AbortController();
    const onExternalAbort = () => {
        controller.abort(signal ? abortErrorFromSignal(signal) : createAbortError(`${label} canceled`));
    };
    if (signal?.aborted) {
        onExternalAbort();
        return {
            signal: controller.signal,
            cleanup: () => undefined,
        };
    }
    signal?.addEventListener('abort', onExternalAbort, { once: true });
    const timer = setTimeout(() => {
        controller.abort(new Error(`${label} timed out after ${timeoutMs}ms`));
    }, timeoutMs);
    timer.unref?.();
    return {
        signal: controller.signal,
        cleanup() {
            clearTimeout(timer);
            signal?.removeEventListener('abort', onExternalAbort);
        },
    };
}

async function hasIndirectDjvuHeader(filePath: string): Promise<boolean> {
    const header = Buffer.alloc(25);
    const file = await open(filePath, 'r');
    try {
        const { bytesRead } = await file.read(header, 0, header.length, 0);
        return isIndirectDjvuHeader(header.subarray(0, bytesRead));
    } finally {
        await file.close();
    }
}

async function tryHasIndirectDjvuHeader(filePath: string): Promise<boolean> {
    try {
        return await hasIndirectDjvuHeader(filePath);
    } catch {
        return false;
    }
}

async function executeDjvuRead(
    djvuPath: string,
    task: DjvuReadTask,
    options: IRunDjvuReadOptions = {},
): Promise<{ output: string | null; report: DjvuReadReport }> {
    const { signal, cleanup } = createDeadlineSignal(options.signal, options.timeoutMs, `DjVu ${task.op}`);
    try {
        if (signal?.aborted) {
            throw abortErrorFromSignal(signal);
        }
        const shouldResolveIndirect =
            options.resolveIndirectComponents !== false && task.op !== 'outline' && (await tryHasIndirectDjvuHeader(djvuPath));
        const components = shouldResolveIndirect
            ? await resolveDjvuIndirectComponents(djvuPath, {
                  ...(signal ? { signal } : {}),
              })
            : [];
        if (signal?.aborted) {
            throw abortErrorFromSignal(signal);
        }
        return await runDesktopEngine<'djvu-read'>(
            {
                kind: 'djvu-read',
                options: {
                    task,
                    ...(components.length > 0 ? { components: components.map(({ id }) => id) } : {}),
                },
            },
            [djvuPath, ...components.map(({ path }) => path)],
            {
                ...(signal ? { signal } : {}),
                ...(options.outputPath ? { outputPath: options.outputPath } : {}),
            },
        );
    } finally {
        cleanup();
    }
}

export async function resolveDjvuIndirectComponents(
    filePath: string,
    options: { signal?: AbortSignal; timeoutMs?: number } = {},
): Promise<IDjvuIndirectComponent[]> {
    if (!(await hasIndirectDjvuHeader(filePath))) {
        return [];
    }
    const info = await readDjvuDocInfo(filePath, {
        ...options,
        resolveIndirectComponents: false,
    });
    const ids = new Set(info.files.map((entry) => entry.id || entry.name).filter(Boolean));
    const parent = await realpath(dirname(filePath));
    const components: IDjvuIndirectComponent[] = [];
    for (const id of ids) {
        options.signal?.throwIfAborted();
        if (id !== basename(id) || id === '.' || id === '..' || id.includes('/') || id.includes('\\')) {
            throw new Error('Indirect DjVu names a component outside its folder');
        }
        const path = await realpath(resolve(parent, id));
        if (dirname(path) !== parent) {
            throw new Error('Indirect DjVu component resolves outside its folder');
        }
        components.push({ id, path });
    }
    return components;
}

export async function readDjvuDocInfo(djvuPath: string, options: IRunDjvuReadOptions = {}): Promise<DjvuDocInfoReport> {
    const { report } = await executeDjvuRead(djvuPath, { op: 'doc-info' }, options);
    if (report.op !== 'doc-info') {
        throw new Error(`Unexpected DjVu read report: expected doc-info, got ${report.op}`);
    }
    return report.value;
}

export async function readDjvuPageInfo(
    djvuPath: string,
    pageNumber: number,
    options: IRunDjvuReadOptions = {},
): Promise<DjvuPageInfoReport> {
    const { report } = await executeDjvuRead(djvuPath, { op: 'page-info', pageNumber }, options);
    if (report.op !== 'page-info') {
        throw new Error(`Unexpected DjVu read report: expected page-info, got ${report.op}`);
    }
    return report.value;
}

export async function readDjvuPageSizes(
    djvuPath: string,
    pageNumbers?: readonly number[],
    options: IRunDjvuReadOptions = {},
): Promise<DjvuPageSizeReport[]> {
    const { report } = await executeDjvuRead(
        djvuPath,
        {
            op: 'page-sizes',
            ...(pageNumbers === undefined ? {} : { pageNumbers: [...pageNumbers] }),
        },
        options,
    );
    if (report.op !== 'page-sizes') {
        throw new Error(`Unexpected DjVu read report: expected page-sizes, got ${report.op}`);
    }
    return report.value;
}

export async function readDjvuOutline(djvuPath: string, options: IRunDjvuReadOptions = {}): Promise<DjvuOutlineReport> {
    const { report } = await executeDjvuRead(djvuPath, { op: 'outline' }, options);
    if (report.op !== 'outline') {
        throw new Error(`Unexpected DjVu read report: expected outline, got ${report.op}`);
    }
    return report.value;
}

export async function readDjvuMetadata(djvuPath: string, options: IRunDjvuReadOptions = {}): Promise<Record<string, string>> {
    const { report } = await executeDjvuRead(djvuPath, { op: 'metadata' }, options);
    if (report.op !== 'metadata') {
        throw new Error(`Unexpected DjVu read report: expected metadata, got ${report.op}`);
    }
    return report.value;
}

export async function readDjvuHasText(djvuPath: string, options: IRunDjvuReadOptions = {}): Promise<boolean> {
    const { report } = await executeDjvuRead(djvuPath, { op: 'has-text' }, options);
    if (report.op !== 'has-text') {
        throw new Error(`Unexpected DjVu read report: expected has-text, got ${report.op}`);
    }
    return report.value;
}

export async function readDjvuPageTextRaw(
    djvuPath: string,
    pageNumber: number,
    includeZones: boolean,
    options: IRunDjvuReadOptions = {},
): Promise<DjvuPageTextReport> {
    const { report } = await executeDjvuRead(djvuPath, { op: 'page-text', pageNumber, includeZones }, options);
    if (report.op !== 'page-text') {
        throw new Error(`Unexpected DjVu read report: expected page-text, got ${report.op}`);
    }
    return report.value;
}

export interface IRenderDjvuPageStagedParams {
    pageNumber: number;
    format: DjvuRenderFormat;
    mode?: DjvuRenderMode;
    subsample?: number;
    targetWidthPx?: number;
    targetHeightPx?: number;
}

export async function renderDjvuPageStaged(
    djvuPath: string,
    params: IRenderDjvuPageStagedParams,
    options: IRunDjvuReadOptions = {},
): Promise<DjvuRenderPageReport & { output: string }> {
    const { output, report } = await executeDjvuRead(
        djvuPath,
        {
            op: 'render-page',
            pageNumber: params.pageNumber,
            format: params.format,
            ...(params.mode === undefined ? {} : { mode: params.mode }),
            ...(params.subsample !== undefined && params.subsample > 1 ? { subsample: params.subsample } : {}),
            ...(params.targetWidthPx !== undefined && params.targetHeightPx !== undefined
                ? {
                      targetWidthPx: params.targetWidthPx,
                      targetHeightPx: params.targetHeightPx,
                  }
                : {}),
        },
        options,
    );
    if (report.op !== 'render-page') {
        throw new Error(`Unexpected DjVu read report: expected render-page, got ${report.op}`);
    }
    if (!output) {
        throw new Error('DjVu page render did not produce an output file');
    }
    return {
        ...report.value,
        output,
    };
}
