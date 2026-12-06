import {basename} from 'node:path';
import {fileURLToPath} from 'node:url';
import {chunk} from 'es-toolkit';
import {QPDF_PAGE_RANGE_PATTERN, type IQpdfRotation, type TQpdfCommand, type TQpdfPageSelection} from '@pdf-core/qpdfCommands';
import {isPdfPageOpsWasmPath, PdfPageOpsNativeError} from '@node-runtime/pdfPageOpsWasmRunner';
import {isQpdfWasmPath} from '@node-runtime/qpdfWasmRunner';
import {runDesktopPageOpsWasm} from '@electron/native-tools/pdfPageOpsWorkerClient';
import {runDesktopQpdfWasm} from '@electron/native-tools/qpdfWasmWorkerClient';
import {runNativeCommand} from '@electron/native-tools/runNativeCommand';
import {withDefinedCommandOptions} from '@electron/native-tools/withDefinedCommandOptions';
import type {IProcessResult} from '@electron/native-tools/processResult';
import type {IJobBrokerRunContext, TTerminationProofSink} from '@electron/resources/jobBroker';
import {getUnprovenNativeTerminationDetail} from '@electron/utils/nativeTerminationProof';

/**
 * Build IDs of the native tools, keyed by binary name, embedded by
 * `scripts/build-electron.mjs` from the same source hash `scripts/native-build-id.mjs`
 * compiles into each binary. Undefined when the code runs from source (tests, tsx).
 */
declare const __EVB_NATIVE_BUILD_IDS__: Readonly<Record<string, string>> | undefined;

/** The same build identity the command owner validates before native execution. */
export function getNativeToolBuildIdentity(binaryName: string) {
    return typeof __EVB_NATIVE_BUILD_IDS__ === 'undefined' ? null : (__EVB_NATIVE_BUILD_IDS__[binaryName] ?? null);
}

export interface IRunNativeToolCommandOptions {
    cwd?: string;
    env?: NodeJS.ProcessEnv;
    timeoutMs?: number;
    timeoutResetsOnStdout?: boolean;
    longLived?: boolean;
    maxStdoutBytes?: number;
    maxStderrBytes?: number;
    rejectOnStdoutTruncation?: boolean;
    allowedExitCodes?: readonly number[];
    signal?: AbortSignal;
    cancelGroup?: string;
    commandLabel?: string;
    onStdout?: (chunk: string) => void;
    onStderr?: (chunk: string) => void;
    onSpawn?: (pid: number) => void;
    onClose?: () => void;
    brokerRun?: IJobBrokerRunContext;
    onTerminationProof?: TTerminationProofSink;
    terminationGraceMs?: number;
    stdin?: AsyncIterable<string>;
    log?: (level: 'debug' | 'warn' | 'error', message: string) => void;
}

// A packaged app ships the binaries built with it, so only a development
// checkout can pair the app with a binary built from other sources.
const expectedBuildIds =
    typeof __EVB_NATIVE_BUILD_IDS__ === 'undefined' || fileURLToPath(import.meta.url).includes('app.asar')
        ? null
        : __EVB_NATIVE_BUILD_IDS__;
const verifiedBuilds = new Map<string, Promise<void>>();

/**
 * An EVB native binary built from other native sources than this development
 * app. It is never a reason to fall back to another engine: the fix is to
 * rebuild the binary, and a fallback would hide that.
 */
export class NativeToolBuildMismatchError extends Error {
    override name = 'NativeToolBuildMismatchError';
}

const LEGACY_QPDF_SHOW_OBJECT_PATTERN = /^--show-object=(\d+),(\d+)$/u;
const LEGACY_QPDF_ROTATE_PATTERN = /^--rotate=(0|90|180|270):(.+)$/u;
const LEGACY_QPDF_ROTATION_DEGREES: Readonly<Record<string, IQpdfRotation['degrees']>> = {'0': 0, '90': 90, '180': 180, '270': 270};

/**
 * Decodes the finite qpdf argv families the generic native-tool port still
 * carries (document-save checks and Scan Cleanup assembly) into named
 * commands; any other argv is refused, never passed to qpdf. PW-09 removes
 * this once those ports carry named commands.
 */
function decodeLegacyQpdfCommand(args: readonly string[]): TQpdfCommand {
    const refuse = (): never => {
        throw new PdfPageOpsNativeError('invalid-request', `Unsupported qpdf argument pattern: ${JSON.stringify(args)}`);
    };
    const isPageRange = (token: string | undefined): token is string => token !== undefined && QPDF_PAGE_RANGE_PATTERN.test(token);
    const [first, second] = args;
    if (args.length === 2 && first !== undefined && second !== undefined) {
        if (first === '--check') {
            return {command: 'check', inputPath: second};
        }
        const object = LEGACY_QPDF_SHOW_OBJECT_PATTERN.exec(first);
        if (object !== null) {
            return {command: 'inspect', inspect: {kind: 'object', inputPath: second, objectNumber: object[1]!, generation: object[2]!}};
        }
        return refuse();
    }

    const outputPath = args.at(-1);
    const pagesIndex = args.indexOf('--pages');
    if (pagesIndex >= 0) {
        const head = args.slice(0, pagesIndex);
        const body = args.slice(pagesIndex + 1, -2);
        if (args.at(-2) !== '--' || outputPath === undefined || body.length === 0) {
            return refuse();
        }
        if (head.length === 1 && head[0] === '--empty') {
            const [annotationSource, annotationRange] = body;
            const pages: TQpdfPageSelection[] =
                body.length === 2 && annotationSource !== undefined && isPageRange(annotationRange)
                    ? [{source: 'file', inputPath: annotationSource, range: annotationRange}]
                    : body.map((inputPath) => ({source: 'file', inputPath}));
            return {command: 'assemble-pages', pages, outputPath};
        }
        const [primaryInputPath, coalesce] = head;
        if (head.length === 2 && primaryInputPath !== undefined && coalesce === '--coalesce-contents' && body.length % 2 === 0) {
            const pages = chunk(body, 2).map(([source, range]): TQpdfPageSelection => {
                if (source === undefined || !isPageRange(range)) {
                    return refuse();
                }
                return source === '.' ? {source: 'primary', range} : {source: 'file', inputPath: source, range};
            });
            return {command: 'assemble-pages', primaryInputPath, coalesceContents: true, pages, outputPath};
        }
        return refuse();
    }

    if (args.length < 3 || first === undefined || outputPath === undefined) {
        return refuse();
    }
    const rotations = args.slice(1, -1).map((token): IQpdfRotation => {
        const match = LEGACY_QPDF_ROTATE_PATTERN.exec(token);
        const degrees = match === null ? undefined : LEGACY_QPDF_ROTATION_DEGREES[match[1]!];
        const range = match?.[2];
        if (degrees === undefined || !isPageRange(range)) {
            return refuse();
        }
        return {degrees, range};
    });
    return {command: 'rotate', inputPath: first, outputPath, rotations};
}

export async function runNativeToolCommand(
    command: string,
    args: string[],
    options: IRunNativeToolCommandOptions = {},
): Promise<IProcessResult> {
    // PW-09b deletes this branch: only Scan Cleanup and diagnostics still send PageOps argv here.
    // Desktop callers pass typed requests to `runDesktopPageOpsWasm`.
    if (isPdfPageOpsWasmPath(command)) {
        try {
            return await runDesktopPageOpsWasm(command, args, {
                ...(options.signal === undefined ? {} : {signal: options.signal}),
                ...(options.timeoutMs === undefined ? {} : {timeoutMs: options.timeoutMs}),
                ...(options.cancelGroup === undefined ? {} : {cancelGroup: options.cancelGroup}),
                ...(options.commandLabel === undefined ? {} : {commandLabel: options.commandLabel}),
                ...(options.maxStdoutBytes === undefined ? {} : {maxStdoutBytes: options.maxStdoutBytes}),
                ...(options.rejectOnStdoutTruncation === undefined ? {} : {rejectOnStdoutTruncation: options.rejectOnStdoutTruncation}),
                ...(options.brokerRun === undefined ? {} : {brokerRun: options.brokerRun}),
                ...(options.onTerminationProof === undefined ? {} : {onTerminationProof: options.onTerminationProof}),
            });
        } finally {
            options.onClose?.();
        }
    }
    if (isQpdfWasmPath(command)) {
        try {
            return await runDesktopQpdfWasm(decodeLegacyQpdfCommand(args), {
                wasmPath: command,
                ...(options.allowedExitCodes === undefined ? {} : {allowedExitCodes: options.allowedExitCodes}),
                ...(options.cwd === undefined ? {} : {cwd: options.cwd}),
                ...(options.signal === undefined ? {} : {signal: options.signal}),
                ...(options.timeoutMs === undefined ? {} : {timeoutMs: options.timeoutMs}),
                ...(options.cancelGroup === undefined ? {} : {cancelGroup: options.cancelGroup}),
                ...(options.commandLabel === undefined ? {} : {commandLabel: options.commandLabel}),
                ...(options.maxStdoutBytes === undefined ? {} : {maxStdoutBytes: options.maxStdoutBytes}),
                ...(options.maxStderrBytes === undefined ? {} : {maxStderrBytes: options.maxStderrBytes}),
                ...(options.rejectOnStdoutTruncation === undefined ? {} : {rejectOnStdoutTruncation: options.rejectOnStdoutTruncation}),
                ...(options.brokerRun === undefined ? {} : {brokerRun: options.brokerRun}),
                ...(options.onTerminationProof === undefined ? {} : {onTerminationProof: options.onTerminationProof}),
            });
        } finally {
            options.onClose?.();
        }
    }
    await assertNativeToolBuild(command, options.brokerRun);
    return runNativeCommand(command, args, createRunCommandOptions(options));
}

/**
 * Fails when an EVB native binary was built from other native sources than this
 * app, checked once per binary path.
 */
export function assertNativeToolBuild(command: string, brokerRun?: IJobBrokerRunContext) {
    const baseName = basename(command)
        .toLowerCase()
        .replace(/\.exe$/u, '');
    const expectedBuildId = expectedBuildIds?.[baseName];
    if (expectedBuildId === undefined) {
        return Promise.resolve();
    }
    let verified = verifiedBuilds.get(command);
    if (verified === undefined) {
        const probeBrokerRun: IJobBrokerRunContext | undefined =
            brokerRun === undefined
                ? undefined
                : {
                      broker: brokerRun.broker,
                      lease: brokerRun.lease,
                      onTerminationProof: brokerRun.leaseTerminationProof ?? brokerRun.onTerminationProof,
                      ...(brokerRun.leaseTerminationProof === undefined ? {} : {leaseTerminationProof: brokerRun.leaseTerminationProof}),
                  };
        verified = runNativeCommand(
            command,
            ['--build-id'],
            createRunCommandOptions({
                maxStdoutBytes: 256,
                commandLabel: `${baseName}(build-id)`,
                ...(probeBrokerRun === undefined ? {} : {brokerRun: probeBrokerRun}),
            }),
        ).then(
            (result) => {
                const actualBuildId = result.stdout.trim();
                if (actualBuildId !== expectedBuildId) {
                    throw new NativeToolBuildMismatchError(
                        `${baseName} at ${command} was built from other native sources ` +
                            `(binary build ${actualBuildId || '<empty>'}, app build ${expectedBuildId}). ` +
                            `Rebuild it with pnpm run build:${baseName.slice('evb-'.length)}.`,
                    );
                }
            },
            (error: unknown) => {
                // The check's child opens none of the caller's files, so one that
                // outlived its kill must not keep the caller from reclaiming them.
                throw getUnprovenNativeTerminationDetail(error) === undefined || !(error instanceof Error)
                    ? error
                    : new Error(error.message, {cause: error});
            },
        );
        verified.catch(() => verifiedBuilds.delete(command));
        verifiedBuilds.set(command, verified);
    }
    return verified;
}

function createRunCommandOptions(options: IRunNativeToolCommandOptions) {
    return withDefinedCommandOptions(
        {
            defaultCwdToCommandDir: true,
            prependCommandDirToPath: true,
            includeProcessEnv: true,
            windowsHide: true,
        },
        options,
    );
}
