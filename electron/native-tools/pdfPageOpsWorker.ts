import {parentPort, workerData, type Transferable} from 'node:worker_threads';
import {hasNativeErrorCode} from '@contracts/nativeErrors';
import type {IWasmLinearMemorySample} from '@contracts/wasmLinearMemory';
import {assertPdfPageOpsRasterCapabilities} from '@node-runtime/pdfPageOpsRasterCapabilities';
import type {TDesktopPageOpsRequest} from '@contracts/desktopPdfPageOps';
import {AppendExtentUnsupportedError} from '@node-runtime/pdfAppendExtents';
import {
    createPdfPageOpsWasmRunner,
    executeDesktopPageOpsRequest,
    type IDesktopPageOpsAppendOutcome,
    type IDesktopPageOpsHostOptions,
    type IPdfPageOpsWasmRunner,
} from '@node-runtime/pdfPageOpsWasmRunner';
import type {TQpdfCommand} from '@pdf-core/qpdfCommands';
import {executeDesktopQpdfCommand, loadQpdfModuleFactory, type IExecuteDesktopQpdfOptions} from '@node-runtime/qpdfWasmRunner';
import {getErrorMessage} from '@electron/utils/error';
import {WasmJobCollector} from '@wasm-runtime/wasmJobTelemetry';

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
        const telemetry = new WasmJobCollector();
        telemetry.begin('executeMs');
        try {
            // The loader evicts a rejected import, so the next request retries it.
            const factory = await loadQpdfModuleFactory(startupData.mjsPath);
            const data = await executeDesktopQpdfCommand(
                startupData.wasmModule,
                factory,
                command,
                options,
                (sample) => {
                    memorySample = sample;
                },
                telemetry,
            );
            telemetry.end('executeMs');
            port.postMessage({
                id,
                ok: true,
                data,
                ...memorySample,
                telemetry: telemetry.summary(),
            });
        } catch (error) {
            telemetry.end('executeMs');
            const exitCode =
                typeof (error as {exitCode?: unknown})?.exitCode === 'number' ? (error as {exitCode: number}).exitCode : undefined;
            port.postMessage({
                id,
                ok: false,
                error: getErrorMessage(error),
                ...memorySample,
                telemetry: telemetry.summary(),
                ...(hasNativeErrorCode(error) ? {nativeErrorCode: error.code} : {}),
                ...(exitCode === undefined ? {} : {exitCode}),
            });
        }
    });
} else {
    const runner = createPdfPageOpsWasmRunner(startupData.wasmModule, {workerOwnsRetirement: true});

    port.on('message', ({id, request, host}: {id: number; request: TDesktopPageOpsRequest; host: IDesktopPageOpsHostOptions}) => {
        runner.beginRequestMemorySample();
        const telemetry = new WasmJobCollector();
        runner.attachRequestTelemetry?.(telemetry);
        telemetry.begin('executeMs');
        const passwordBytes = request.kind === 'decrypt' ? request.passwordBytes : undefined;
        const readMemory = () => {
            telemetry.end('executeMs');
            return {
                ...runner.readWorkerMemoryDisposition(),
                telemetry: telemetry.summary(),
            };
        };
        try {
            const appendOutcome: IDesktopPageOpsAppendOutcome = {sealed: null};
            const data = executeDesktopPageOpsRequest(runner, request, {...host, deferAppendReplay: true}, appendOutcome);
            // The appearance PDF is its own buffer; move it instead of cloning it.
            const transfer: Transferable[] =
                request.kind === 'textBoxAppearance' ? [(data as {pdfBytes: Uint8Array<ArrayBuffer>}).pdfBytes.buffer] : [];
            // The sealed tail is posted only after the request settled and closed every handle it opened.
            const appendExtent = appendOutcome.sealed === null ? {} : {appendExtent: appendOutcome.sealed};
            port.postMessage({id, kind: request.kind, ok: true, data, ...appendExtent, ...readMemory()}, transfer);
        } catch (error) {
            const memory = readMemory();
            port.postMessage({
                id,
                kind: request.kind,
                ok: false,
                error: getErrorMessage(error),
                ...memory,
                ...(error instanceof AppendExtentUnsupportedError ? {appendReplayReady: true} : {}),
                ...(hasNativeErrorCode(error) ? {nativeErrorCode: error.code} : {}),
                // A trap discards the instance that held the password without wiping it; retire the worker too.
                ...(passwordBytes !== undefined && memory.retainedLinearBytes === 0 ? {retireWorker: true} : {}),
            });
        } finally {
            passwordBytes?.fill(0);
            runner.attachRequestTelemetry?.(null);
        }
    });
}
