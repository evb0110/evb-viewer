import { runDesktopEngine } from '@electron/engine';
import { getDjvuIndirectComponents } from '@electron/features/djvu/main/metadata';
import { withResumableEngineScratch } from '@electron/utils/engineCheckpoints';
import type { DjvuOptions } from '@contracts/engine.generated';

export async function convertDjvuPagesToPdf(
    djvuPath: string,
    outputPath: string,
    options: Omit<DjvuOptions, 'components'>,
    signal: AbortSignal,
    onProgress?: (percent: number) => void,
) {
    const components = await getDjvuIndirectComponents(djvuPath, { signal });
    const job = { kind: 'djvu-to-pdf' as const, options: { ...options, components: components.map(({ id }) => id) } };
    const inputs = [djvuPath, ...components.map(({ path }) => path)];
    const { output, report } = await withResumableEngineScratch(
        job,
        inputs,
        (scratch) =>
            runDesktopEngine<'djvu-to-pdf'>(job, inputs, {
                outputPath,
                scratch,
                signal,
                onProgress: (done, total) => onProgress?.(Math.round((done * 97) / total)),
            }),
        { signal },
    );
    if (!output) {
        throw new Error('DjVu conversion did not produce a PDF');
    }
    return report;
}
