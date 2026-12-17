import { runDesktopEngine } from '@electron/engine';
import { getDjvuIndirectComponents } from '@electron/features/djvu/main/metadata';
import type { DjvuOptions } from '@contracts/engine.generated';

export async function convertDjvuPagesToPdf(
    djvuPath: string,
    outputPath: string,
    options: Omit<DjvuOptions, 'components'>,
    signal: AbortSignal,
    onProgress?: (percent: number) => void,
) {
    const components = await getDjvuIndirectComponents(djvuPath, { signal });
    const { output, report } = await runDesktopEngine<'djvu-to-pdf'>(
        { kind: 'djvu-to-pdf', options: { ...options, components: components.map(({ id }) => id) } },
        [djvuPath, ...components.map(({ path }) => path)],
        {
            outputPath,
            signal,
            onProgress: (done, total) => onProgress?.(Math.round((done * 97) / total)),
        },
    );
    if (!output) {
        throw new Error('DjVu conversion did not produce a PDF');
    }
    return report;
}
