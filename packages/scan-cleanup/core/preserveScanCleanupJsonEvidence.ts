import { copyFile, mkdir, readdir, readFile, writeFile } from 'node:fs/promises';
import { basename, isAbsolute, join } from 'node:path';
import { isRecord } from '@contracts/runtimeGuards';
import type { TScanCleanupLog } from '@evb/scan-cleanup/core/types';

export interface IScanCleanupEvidenceFileSystem {
    copyFile: (source: string, destination: string) => Promise<void>;
    mkdir: (path: string, options: { recursive: boolean }) => Promise<string | undefined>;
    readdir: (
        path: string,
        options: { withFileTypes: true },
    ) => Promise<
        ReadonlyArray<{
            isFile: () => boolean;
            name: string;
        }>
    >;
    readFile: (path: string, encoding: 'utf8') => Promise<string>;
    writeFile: (path: string, data: string) => Promise<void>;
}

const SCAN_CLEANUP_RUN_REPORT_FILES = new Set([
    'scan-cleanup-representation-report.json',
    'scan-cleanup-output-mappings.jsonl',
    'scan-cleanup-output-pages.jsonl',
    'scan-cleanup-batch-summaries.jsonl',
]);

/**
 * The compact account of a run: what each output page became and why, without
 * the per-page native diagnostics, which can carry pixel masks of the page.
 */
export function isScanCleanupRunReportFile(fileName: string) {
    return SCAN_CLEANUP_RUN_REPORT_FILES.has(fileName);
}

export async function preserveScanCleanupJsonEvidence(
    scratch: string,
    log: TScanCleanupLog,
    evidenceDir: string | undefined,
    injectedFileSystem?: IScanCleanupEvidenceFileSystem,
    keepFile: (fileName: string) => boolean = () => true,
) {
    if (!evidenceDir) {
        return;
    }
    if (!isAbsolute(evidenceDir)) {
        log('warn', 'Ignoring scan cleanup evidence directory because it is not absolute');
        return;
    }

    const fileSystem = injectedFileSystem ?? {
        copyFile,
        mkdir,
        readdir,
        readFile,
        writeFile,
    };

    const entries = await fileSystem.readdir(scratch, { withFileTypes: true });
    const jsonFiles = entries
        .filter((entry) => entry.isFile() && (entry.name.endsWith('.json') || entry.name.endsWith('.jsonl')) && keepFile(entry.name))
        .map((entry) => entry.name);
    await fileSystem.mkdir(evidenceDir, { recursive: true });
    await Promise.all(jsonFiles.map((fileName) => fileSystem.copyFile(join(scratch, fileName), join(evidenceDir, fileName))));
    const reportFileName = 'scan-cleanup-representation-report.json';
    if (jsonFiles.includes(reportFileName)) {
        const reportPath = join(evidenceDir, reportFileName);
        const parsedReport: unknown = JSON.parse(await fileSystem.readFile(reportPath, 'utf8'));
        if (!isRecord(parsedReport)) {
            throw new Error(`Invalid scan cleanup representation report JSON at ${reportPath}`);
        }
        const report = parsedReport;
        for (const field of ['outputMappingsSidecarPath', 'pagesSidecarPath']) {
            const value = report[field];
            if (typeof value !== 'string') {
                continue;
            }
            const fileName = basename(value);
            if (jsonFiles.includes(fileName)) {
                report[field] = join(evidenceDir, fileName);
            }
        }
        await fileSystem.writeFile(reportPath, `${JSON.stringify(report, null, 2)}\n`);
    }
    await fileSystem.writeFile(
        join(evidenceDir, 'scan-cleanup-evidence-manifest.json'),
        `${JSON.stringify(
            {
                schemaVersion: 1,
                files: jsonFiles,
            },
            null,
            2,
        )}\n`,
    );
    log('debug', `Preserved ${String(jsonFiles.length)} scan cleanup JSON evidence files`);
}
