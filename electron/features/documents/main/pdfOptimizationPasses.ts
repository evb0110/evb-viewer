import * as v from 'valibot';
import { INSPECT_PDF_OPTIMIZE_REPORT_SCHEMA, type IInspectPdfOptimizeReport } from '@contracts/browserPageOpsWriters';
import { runDesktopEngine } from '@electron/engine';

export async function inspectPdfOptimize(inputPath: string): Promise<IInspectPdfOptimizeReport> {
    const { report } = await runDesktopEngine({ kind: 'pdf-operation', options: { operation: 'inspectPdfOptimize' } }, [inputPath]);
    return v.parse(INSPECT_PDF_OPTIMIZE_REPORT_SCHEMA, report.data);
}
