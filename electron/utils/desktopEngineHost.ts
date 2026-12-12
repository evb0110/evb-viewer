import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { Worker } from 'node:worker_threads';
import { assertNever } from '@contracts/assertNever';
import { WORKER_BUNDLES_BY_ID, type TWorkerBundleId } from '@electron-worker-bundles/electronWorkerBundles.js';
import { loadVerifiedWasmModule, type TDesktopWasmRole } from '@node-runtime/verifiedWasmLoader';
import { scanCleanupEngineHostAdapter } from '@electron/features/scan-cleanup/engine/scanCleanupEngineHostAdapter';
import { pdfImageCombineHostAdapter } from '@electron/native-tools/pdfImageCombineHostAdapter';
import {
    DesktopEngineHostProtocolError,
    decodeDesktopEngineHostRequest,
    isDesktopEngineFamily,
    isDesktopEngineLaneKindForFamily,
    isValidDesktopEngineSafeId,
    readAttributableDesktopEngineFrameIds,
    serializeDesktopEngineError,
    type IDesktopEngineGroupLaneInstance,
    type TDesktopEngineFamily,
    type TDesktopEngineGroupAdapterMap,
    type TDesktopEngineGroupLaneKind,
    type TDesktopEngineHostEvent,
    type TDesktopEngineHostRequest,
    type TDesktopEngineSingleWorkerLaneKind,
} from '@electron/utils/desktopEngineHostProtocol';

/**
 * Sole utility-process entrypoint shared by the generic desktop WASM engine
 * families (Scan Cleanup, DjVu, Search, PageOps, QPDF, PDF Combine, and Image
 * Encode). Each forked utility process receives one fixed family argument,
 * isolates that family's worker threads and compiled WASM module cache outside
 * Electron main, and exits cleanly once main requests shutdown and every thread
 * has stopped.
 */
interface IUtilityParentPort {
    on(eventName: 'message', listener: (event: { data: unknown }) => void): unknown;
    postMessage(value: unknown): void;
}

function isUtilityParentPort(value: unknown): value is IUtilityParentPort {
    return (
        typeof value === 'object' &&
        value !== null &&
        'on' in value &&
        typeof value.on === 'function' &&
        'postMessage' in value &&
        typeof value.postMessage === 'function'
    );
}

interface ISingleWorkerLaneSpec {
    readonly bundleId: TWorkerBundleId;
    readonly wasmRole?: TDesktopWasmRole;
}

const SINGLE_WORKER_LANE_SPECS: Readonly<Record<TDesktopEngineSingleWorkerLaneKind, ISingleWorkerLaneSpec>> = {
    djvu: { bundleId: 'djvu-engine', wasmRole: 'djvu' },
    'pdf-search': { bundleId: 'pdf-search', wasmRole: 'search' },
    'pdf-text': { bundleId: 'pdf-text' },
    'pdf-page-ops': { bundleId: 'pdf-page-ops', wasmRole: 'page-ops' },
    'pdf-qpdf': { bundleId: 'pdf-page-ops', wasmRole: 'qpdf' },
};

const GROUP_ADAPTERS: TDesktopEngineGroupAdapterMap = {
    'scan-cleanup-serial': scanCleanupEngineHostAdapter,
    'scan-cleanup-threaded': scanCleanupEngineHostAdapter,
    'pdf-combine': pdfImageCombineHostAdapter,
    'image-encode': pdfImageCombineHostAdapter,
};

function isSingleWorkerLaneKind(kind: string): kind is TDesktopEngineSingleWorkerLaneKind {
    return Object.hasOwn(SINGLE_WORKER_LANE_SPECS, kind);
}

function resolveAdjacentWorkerPath(hostDir: string, bundleId: TWorkerBundleId) {
    return join(hostDir, WORKER_BUNDLES_BY_ID[bundleId].fileName);
}

function readMessageRequestId(payload: unknown): number | undefined {
    if (typeof payload !== 'object' || payload === null || !('id' in payload)) {
        return undefined;
    }
    const candidate = (payload as { id?: unknown }).id;
    return isValidDesktopEngineSafeId(candidate) ? candidate : undefined;
}

const rawParentPort: unknown = process.parentPort;
if (!isUtilityParentPort(rawParentPort)) {
    throw new Error('Desktop engine host started without a parent port');
}
const rawFamily: unknown = process.argv[2];
if (!isDesktopEngineFamily(rawFamily)) {
    throw new Error(`Desktop engine host started with an invalid family argument: ${String(rawFamily)}`);
}

const parentPort: IUtilityParentPort = rawParentPort;
const family: TDesktopEngineFamily = rawFamily;
const hostDir = dirname(fileURLToPath(import.meta.url));

type TQueuedLaneAction =
    | { type: 'run'; requestId?: number | undefined; message: unknown }
    | { type: 'cancel'; requestId?: number | undefined; reason?: string | undefined; message?: unknown };

interface IHostedLaneState {
    readonly id: number;
    ended: boolean;
    exited: boolean;
    controller: IDesktopEngineGroupLaneInstance | null;
    readonly pendingActions: TQueuedLaneAction[];
    readonly exitedDeferred: PromiseWithResolvers<void>;
}

const lanes = new Map<number, IHostedLaneState>();
let shuttingDown = false;
let transportBroken = false;

function shutdownAndExit(exitCode: number) {
    shuttingDown = true;
    const terminations: Promise<unknown>[] = [];
    for (const state of Array.from(lanes.values())) {
        state.ended = true;
        state.pendingActions.length = 0;
        if (state.controller !== null) {
            terminations.push(Promise.resolve().then(() => state.controller?.terminate()));
            terminations.push(state.exitedDeferred.promise);
        } else {
            state.exited = true;
            lanes.delete(state.id);
            state.exitedDeferred.resolve();
        }
    }
    void Promise.allSettled(terminations).finally(() => {
        process.exit(exitCode);
    });
}

function send(event: TDesktopEngineHostEvent): boolean {
    if (transportBroken) {
        return false;
    }
    try {
        parentPort.postMessage(event);
        return true;
    } catch {
        // Treat a broken IPC transport as a family failure and tear down all threads.
        transportBroken = true;
        shutdownAndExit(1);
        return false;
    }
}

function sendLaneError(lane: number, error: unknown, requestId?: number) {
    send({
        type: 'error',
        lane,
        ...(requestId !== undefined ? { requestId } : {}),
        error: serializeDesktopEngineError(error),
    });
}

function finalizeLaneExit(state: IHostedLaneState, code: number) {
    if (state.exited) {
        return;
    }
    state.ended = true;
    state.exited = true;
    state.pendingActions.length = 0;
    lanes.delete(state.id);
    state.exitedDeferred.resolve();
    if (!shuttingDown) {
        send({
            type: 'exited',
            lane: state.id,
            code,
        });
    }
}

function failLaneBeforeStart(state: IHostedLaneState, error: unknown) {
    if (state.exited) {
        return;
    }
    sendLaneError(state.id, error);
    finalizeLaneExit(state, 1);
}

function dispatchActionToController(state: IHostedLaneState, controller: IDesktopEngineGroupLaneInstance, action: TQueuedLaneAction) {
    try {
        if (action.type === 'run') {
            controller.run(action.message, action.requestId !== undefined ? { requestId: action.requestId } : undefined);
            return;
        }
        if (controller.cancel) {
            controller.cancel({
                ...(action.requestId !== undefined ? { requestId: action.requestId } : {}),
                ...(action.reason !== undefined ? { reason: action.reason } : {}),
                ...(action.message !== undefined ? { message: action.message } : {}),
            });
        }
    } catch (error) {
        sendLaneError(state.id, error, action.requestId);
    }
}

function attachController(state: IHostedLaneState, controller: IDesktopEngineGroupLaneInstance) {
    if (state.ended || state.exited || shuttingDown) {
        void Promise.resolve()
            .then(() => controller.terminate())
            .finally(() => finalizeLaneExit(state, 1));
        return;
    }
    state.controller = controller;
    for (const action of state.pendingActions.splice(0)) {
        if (state.ended || state.exited || shuttingDown) {
            break;
        }
        dispatchActionToController(state, controller, action);
    }
}

async function startSingleWorkerLane(
    state: IHostedLaneState,
    start: Extract<TDesktopEngineHostRequest, { type: 'start' }>['start'],
    spec: ISingleWorkerLaneSpec,
) {
    let compiled: { module: WebAssembly.Module; sha256: string } | undefined;
    if (start.wasm !== undefined) {
        if (spec.wasmRole === undefined || start.wasm.role !== spec.wasmRole) {
            failLaneBeforeStart(
                state,
                new DesktopEngineHostProtocolError(
                    family,
                    `WASM role "${start.wasm.role}" is not permitted for lane kind "${start.kind}"`,
                    { lane: state.id },
                ),
            );
            return;
        }
        try {
            compiled = await loadVerifiedWasmModule({
                role: start.wasm.role,
                filePath: start.wasm.filePath,
                expectedSha256: start.wasm.expectedSha256,
                expectedFileIdentity: start.wasm.expectedFileIdentity,
                cache: start.wasm.cache ?? true,
            });
        } catch (error) {
            failLaneBeforeStart(state, error);
            return;
        }
    }

    if (state.ended || state.exited || shuttingDown) {
        finalizeLaneExit(state, 1);
        return;
    }

    const workerPath = resolveAdjacentWorkerPath(hostDir, spec.bundleId);
    const workerData = compiled ? { ...(start.workerData ?? {}), wasmModule: compiled.module } : (start.workerData ?? {});
    let worker: Worker;
    try {
        worker = new Worker(workerPath, {
            workerData,
            ...(start.resourceLimits !== undefined ? { resourceLimits: start.resourceLimits } : {}),
        });
    } catch (error) {
        failLaneBeforeStart(state, error);
        return;
    }

    worker.on('message', (payload: unknown) => {
        if (state.exited) {
            return;
        }
        const requestId = readMessageRequestId(payload);
        send({
            type: 'reply',
            lane: state.id,
            ...(requestId !== undefined ? { requestId } : {}),
            message: payload,
        });
    });

    worker.on('error', (error: unknown) => {
        if (!state.exited) {
            sendLaneError(state.id, error);
        }
    });

    worker.on('exit', (code: number) => {
        finalizeLaneExit(state, code);
    });

    const controller: IDesktopEngineGroupLaneInstance = {
        run(message) {
            worker.postMessage(message);
        },
        cancel(options) {
            if (options?.message !== undefined) {
                worker.postMessage(options.message);
                return;
            }
            worker.postMessage({
                type: 'cancel',
                ...(options?.requestId !== undefined ? { requestId: options.requestId } : {}),
                ...(options?.reason !== undefined ? { reason: options.reason } : {}),
            });
        },
        async terminate() {
            try {
                await worker.terminate();
            } catch {
                // Worker exit event settles the lane lifecycle.
            }
        },
    };

    send({
        type: 'ready',
        lane: state.id,
        ...(compiled !== undefined ? { details: { sha256: compiled.sha256 } } : {}),
    });
    attachController(state, controller);
}

async function startGroupLane(
    state: IHostedLaneState,
    start: Extract<TDesktopEngineHostRequest, { type: 'start' }>['start'],
    kind: TDesktopEngineGroupLaneKind,
) {
    const adapter = GROUP_ADAPTERS[kind];
    if (!adapter) {
        failLaneBeforeStart(
            state,
            new DesktopEngineHostProtocolError(family, `No group adapter registered for lane kind "${kind}"`, { lane: state.id }),
        );
        return;
    }
    try {
        const controller = await adapter.startLane({
            family,
            lane: state.id,
            start,
            hostDir,
            resolveWorkerPath: (bundleId) => resolveAdjacentWorkerPath(hostDir, bundleId),
            callbacks: {
                emitReady(details) {
                    if (!state.exited) {
                        send({
                            type: 'ready',
                            lane: state.id,
                            ...(details !== undefined ? { details } : {}),
                        });
                    }
                },
                emitReply(message, options) {
                    if (!state.exited) {
                        send({
                            type: 'reply',
                            lane: state.id,
                            ...(options?.requestId !== undefined ? { requestId: options.requestId } : {}),
                            ...(options?.progress !== undefined ? { progress: options.progress } : {}),
                            message,
                        });
                    }
                },
                emitError(error, options) {
                    if (!state.exited) {
                        sendLaneError(state.id, error, options?.requestId);
                    }
                },
                emitExited(code) {
                    finalizeLaneExit(state, code);
                },
            },
        });
        attachController(state, controller);
    } catch (error) {
        failLaneBeforeStart(state, error);
    }
}

function rejectMalformedRequest(data: unknown) {
    const { lane, requestId } = readAttributableDesktopEngineFrameIds(data);
    if (lane === undefined) {
        return;
    }
    sendLaneError(lane, new DesktopEngineHostProtocolError(family, 'Rejected a malformed host request', { lane }), requestId);
}

parentPort.on('message', ({ data }) => {
    if (shuttingDown) {
        return;
    }
    const request = decodeDesktopEngineHostRequest(data);
    if (!request) {
        rejectMalformedRequest(data);
        return;
    }

    switch (request.type) {
        case 'start': {
            const { lane, start } = request;
            if (lanes.has(lane)) {
                return;
            }
            const state: IHostedLaneState = {
                id: lane,
                ended: false,
                exited: false,
                controller: null,
                pendingActions: [],
                exitedDeferred: Promise.withResolvers<void>(),
            };
            lanes.set(lane, state);
            if (!isDesktopEngineLaneKindForFamily(family, start.kind)) {
                failLaneBeforeStart(
                    state,
                    new DesktopEngineHostProtocolError(family, `Lane kind "${start.kind}" is not registered for family "${family}"`, {
                        lane,
                    }),
                );
                return;
            }
            if (isSingleWorkerLaneKind(start.kind)) {
                void startSingleWorkerLane(state, start, SINGLE_WORKER_LANE_SPECS[start.kind]);
                return;
            }
            void startGroupLane(state, start, start.kind);
            return;
        }
        case 'run': {
            const state = lanes.get(request.lane);
            if (!state || state.ended || state.exited) {
                return;
            }
            const action: TQueuedLaneAction = {
                type: 'run',
                requestId: request.requestId,
                message: request.message,
            };
            if (state.controller === null) {
                state.pendingActions.push(action);
                return;
            }
            dispatchActionToController(state, state.controller, action);
            return;
        }
        case 'cancel': {
            const state = lanes.get(request.lane);
            if (!state || state.ended || state.exited) {
                return;
            }
            const action: TQueuedLaneAction = {
                type: 'cancel',
                requestId: request.requestId,
                reason: request.reason,
                message: request.message,
            };
            if (state.controller === null) {
                state.pendingActions.push(action);
                return;
            }
            dispatchActionToController(state, state.controller, action);
            return;
        }
        case 'end': {
            const state = lanes.get(request.lane);
            if (!state) {
                send({
                    type: 'exited',
                    lane: request.lane,
                    code: 1,
                });
                return;
            }
            state.ended = true;
            state.pendingActions.length = 0;
            if (state.controller !== null) {
                void state.controller.terminate();
            } else {
                finalizeLaneExit(state, 1);
            }
            return;
        }
        case 'shutdown':
            shutdownAndExit(0);
            return;
        default:
            assertNever(request, 'Unexpected desktop engine host request');
    }
});
