import { execFile, spawnSync } from 'node:child_process';
import { promisify } from 'node:util';
import { runDesktopEngine } from '@electron/engine';

const execFileAsync = promisify(execFile);
const DEFAULT_ORACLE_TIMEOUT_MS = 30_000;
const DEFAULT_ORACLE_MAX_BUFFER_BYTES = 16 * 1024 * 1024;

let externalQpdfAvailable: boolean | null = null;

function hasExternalQpdf() {
    if (externalQpdfAvailable === null) {
        const probe = spawnSync('qpdf', ['--version'], { stdio: 'ignore' });
        externalQpdfAvailable = probe.error === undefined && probe.status === 0;
    }
    return externalQpdfAvailable;
}

function assertPositiveSafeInteger(value: number, label: string) {
    if (!Number.isSafeInteger(value) || value < 0) {
        throw new RangeError(`Invalid ${label}: ${String(value)}`);
    }
}

export interface IExternalQpdfOptions {
    timeoutMs?: number;
    maxBuffer?: number;
}

/**
 * Validates PDF structure through the desktop `evb-engine` and, when OS `qpdf`
 * is installed on the host (as in CI), independently cross-checks with
 * `qpdf --check`. Both checks require zero warnings and zero errors.
 */
export async function checkPdfWithEngineAndExternalQpdf(filePath: string, options: IExternalQpdfOptions = {}) {
    const timeoutMs = options.timeoutMs ?? DEFAULT_ORACLE_TIMEOUT_MS;
    const { report } = await runDesktopEngine({ kind: 'pdf-structure', options: { kind: 'check' } }, [filePath], {
        signal: AbortSignal.timeout(timeoutMs),
    });
    if (report.warnings.length > 0) {
        throw new Error(`evb-engine pdf-structure check reported warnings for ${filePath}: ${report.warnings.join('; ')}`);
    }
    if (hasExternalQpdf()) {
        await execFileAsync('qpdf', ['--check', filePath], {
            maxBuffer: options.maxBuffer ?? DEFAULT_ORACLE_MAX_BUFFER_BYTES,
            timeout: timeoutMs,
        });
    }
    return report.pageCount;
}

export async function getPdfPageCountWithEngine(filePath: string, options: Pick<IExternalQpdfOptions, 'timeoutMs'> = {}) {
    const timeoutMs = options.timeoutMs ?? DEFAULT_ORACLE_TIMEOUT_MS;
    const { report } = await runDesktopEngine({ kind: 'pdf-structure', options: { kind: 'page-count' } }, [filePath], {
        signal: AbortSignal.timeout(timeoutMs),
    });
    return report.pageCount;
}

export async function runExternalQpdfJson<T = unknown>(
    filePath: string,
    options: IExternalQpdfOptions & { key?: string } = {},
): Promise<T> {
    const args = ['--json', ...(options.key === undefined ? [] : [`--json-key=${options.key}`]), filePath];
    const { stdout } = await execFileAsync('qpdf', args, {
        maxBuffer: options.maxBuffer ?? DEFAULT_ORACLE_MAX_BUFFER_BYTES,
        timeout: options.timeoutMs ?? DEFAULT_ORACLE_TIMEOUT_MS,
    });
    return JSON.parse(stdout) as T;
}

export async function readExternalQpdfObject(
    filePath: string,
    objectRef: {
        objectNumber: number;
        generationNumber: number;
    },
    streamData: 'filtered' | 'none' | 'raw' = 'raw',
    options: IExternalQpdfOptions = {},
): Promise<string> {
    assertPositiveSafeInteger(objectRef.objectNumber, 'PDF object number');
    assertPositiveSafeInteger(objectRef.generationNumber, 'PDF generation number');
    const args = [
        `--show-object=${objectRef.objectNumber},${objectRef.generationNumber}`,
        ...(streamData === 'none' ? [] : [`--${streamData}-stream-data`]),
        filePath,
    ];
    const { stdout } = await execFileAsync('qpdf', args, {
        maxBuffer: options.maxBuffer ?? DEFAULT_ORACLE_MAX_BUFFER_BYTES,
        timeout: options.timeoutMs ?? DEFAULT_ORACLE_TIMEOUT_MS,
    });
    return stdout;
}

export async function showExternalQpdfPages(filePath: string, options: IExternalQpdfOptions = {}): Promise<string> {
    const { stdout } = await execFileAsync('qpdf', ['--show-pages', filePath], {
        maxBuffer: options.maxBuffer ?? DEFAULT_ORACLE_MAX_BUFFER_BYTES,
        timeout: options.timeoutMs ?? DEFAULT_ORACLE_TIMEOUT_MS,
    });
    return stdout;
}

export async function encryptFixturePdfWithExternalQpdf(
    inputPath: string,
    outputPath: string,
    userPassword: string,
    ownerPassword: string,
    options: Pick<IExternalQpdfOptions, 'timeoutMs'> = {},
) {
    await execFileAsync('qpdf', ['--encrypt', userPassword, ownerPassword, '256', '--', inputPath, outputPath], {
        maxBuffer: DEFAULT_ORACLE_MAX_BUFFER_BYTES,
        timeout: options.timeoutMs ?? DEFAULT_ORACLE_TIMEOUT_MS,
    });
}
