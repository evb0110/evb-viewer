import {parentPort, workerData} from 'node:worker_threads';
import {hasNativeErrorCode} from '@contracts/nativeErrors';
import type {IWasmLinearMemorySample} from '@contracts/wasmLinearMemory';
import {assertPdfPageOpsRasterCapabilities} from '@node-runtime/pdfPageOpsRasterCapabilities';
import {createPdfPageOpsWasmRunner, executeDesktopPageOpsCommand, type IPdfPageOpsWasmRunner} from '@node-runtime/pdfPageOpsWasmRunner';
import type {TQpdfCommand} from '@pdf-core/qpdfCommands';
import {executeDesktopQpdfCommand, loadQpdfModuleFactory, type IExecuteDesktopQpdfOptions} from '@node-runtime/qpdfWasmRunner';
import {getErrorMessage} from '@electron/utils/error';

interface IPdfPageOpsWorkerData {
    kind?: 'page-ops';
    wasmModule: WebAssembly.Module;
}

interface IQpdfWorkerData {
    kind: 'qpdf';
    wasmModule: WebAssembly.Module;
    mjsPath: string;
}

interface IPageOpsRasterCapabilityWorkerData {
    kind: 'page-ops-raster-capability';
    wasmModule: WebAssembly.Module;
}

type TWorkerData = IPdfPageOpsWorkerData | IQpdfWorkerData | IPageOpsRasterCapabilityWorkerData;

interface IQpdfWorkerRequest {
    id: number;
    command: TQpdfCommand;
    options?: IExecuteDesktopQpdfOptions;
}

async function probeRasterCapabilities(wasmModule: WebAssembly.Module): Promise<boolean> {
    let runner: IPdfPageOpsWasmRunner | undefined;
    try {
        runner = createPdfPageOpsWasmRunner(wasmModule);
        await assertPdfPageOpsRasterCapabilities(runner);
        return true;
    } catch {
        return false;
    } finally {
        runner?.dispose();
    }
}

const port = parentPort;
if (!port || !workerData || typeof workerData !== 'object' || !('wasmModule' in workerData)) {
    throw new Error('Invalid PDF WASM worker startup payload');
}

const startupData = workerData as TWorkerData;

if (startupData.kind === 'page-ops-raster-capability') {
    port.postMessage({type: 'result', ok: true, data: await probeRasterCapabilities(startupData.wasmModule)});
    port.close();
} else if (startupData.kind === 'qpdf') {
    port.on('message', async ({id, command, options}: IQpdfWorkerRequest) => {
        // A factory import that fails before execution leaves no instance to sample.
        let memorySample: IWasmLinearMemorySample = {peakLinearBytes: 0, retainedLinearBytes: 0, generation: 0, scope: 'qpdf'};
        try {
            // The loader evicts a rejected import, so the next request retries it.
            const factory = await loadQpdfModuleFactory(startupData.mjsPath);
            const data = await executeDesktopQpdfCommand(startupData.wasmModule, factory, command, options, (sample) => {
                memorySample = sample;
            });
            port.postMessage({
                id,
                ok: true,
                data,
            });
        } catch (error) {
            const exitCode =
                typeof (error as {exitCode?: unknown})?.exitCode === 'number' ? (error as {exitCode: number}).exitCode : undefined;
            port.postMessage({
                id,
                ok: false,
                error: getErrorMessage(error),
                ...memorySample,
                ...(hasNativeErrorCode(error) ? {nativeErrorCode: error.code} : {}),
                ...(exitCode === undefined ? {} : {exitCode}),
            });
        }
    });
} else {
    const runner = createPdfPageOpsWasmRunner(startupData.wasmModule);

    port.on(
        'message',
        ({
            id,
            args,
            stagedOutputPath,
            stagedOutputPaths,
        }: {
            id: number;
            args: string[];
            stagedOutputPath?: string;
            stagedOutputPaths?: string[];
        }) => {
            runner.beginRequestMemorySample();
            try {
                const hostOptions =
                    stagedOutputPath === undefined && stagedOutputPaths === undefined
                        ? undefined
                        : {
                              ...(stagedOutputPath === undefined ? {} : {stagedOutputPath}),
                              ...(stagedOutputPaths === undefined ? {} : {stagedOutputPaths}),
                          };
                const data = executeDesktopPageOpsCommand(runner, args, hostOptions);
                const linearMemoryBytes = Math.max(runner.memoryBytes(), runner.peakMemoryBytes?.() ?? 0);
                port.postMessage({
                    id,
                    ok: true,
                    data,
                    linearMemoryBytes,
                    ...runner.readRequestMemorySample(),
                });
            } catch (error) {
                const linearMemoryBytes = Math.max(runner.memoryBytes(), runner.peakMemoryBytes?.() ?? 0);
                port.postMessage({
                    id,
                    ok: false,
                    error: getErrorMessage(error),
                    linearMemoryBytes,
                    ...runner.readRequestMemorySample(),
                    ...(hasNativeErrorCode(error) ? {nativeErrorCode: error.code} : {}),
                });
            }
        },
    );
}
