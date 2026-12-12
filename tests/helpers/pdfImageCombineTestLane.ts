import { EventEmitter } from 'node:events';
import { dirname } from 'node:path';
import { WORKER_BUNDLES_BY_ID, type TWorkerBundleId } from '@electron-worker-bundles/electronWorkerBundles.js';
import { pdfImageCombineHostAdapter } from '@electron/native-tools/pdfImageCombineHostAdapter';
import {
    setPdfImageCombineOpenLaneForTests,
    type TPdfImageCombineEngineFamily,
    type TPdfImageCombineOpenLane,
} from '@electron/native-tools/pdfImageCombineHostClient';
import type { IDesktopEngineLane, IDesktopEngineLaneReadyInfo } from '@electron/utils/desktopEngineHostClient';
import {
    normalizeDesktopEngineLaneStartDescriptor,
    type IDesktopEngineGroupLaneInstance,
    type IDesktopEngineLaneStartDescriptor,
} from '@electron/utils/desktopEngineHostProtocol';
import { resolveImageCombineWorkerPath } from '@node-runtime/resolveImageCombineWorkerPath';

type TQueuedLaneAction =
    | { type: 'run'; message: unknown; requestId?: number | undefined }
    | { type: 'cancel'; options?: { requestId?: number | undefined; reason?: string | undefined; message?: unknown } | undefined };

let nextTestLaneId = 1;

function createPdfImageCombineTestLane(): TPdfImageCombineOpenLane {
    return (family: TPdfImageCombineEngineFamily, start: IDesktopEngineLaneStartDescriptor): IDesktopEngineLane => {
        const laneId = nextTestLaneId++;
        const emitter = new EventEmitter();
        const readyDeferred = Promise.withResolvers<IDesktopEngineLaneReadyInfo>();
        const exitDeferred = Promise.withResolvers<number>();
        let readySettled = false;
        let readyDetails: Record<string, unknown> | undefined;
        let failure: Error | undefined;
        let exited = false;
        let terminated = false;
        let controller: IDesktopEngineGroupLaneInstance | null = null;
        const pendingActions: TQueuedLaneAction[] = [];

        const finishExit = (code: number) => {
            if (exited) {
                return;
            }
            exited = true;
            pendingActions.length = 0;
            if (!readySettled) {
                readySettled = true;
                readyDeferred.reject(failure ?? new Error(`PDF image combine test lane exited before ready (code ${code})`));
            }
            exitDeferred.resolve(code);
            emitter.emit('exit', code);
        };

        const recordFailure = (error: unknown) => {
            const normalized = error instanceof Error ? error : new Error(String(error));
            failure ??= normalized;
            if (!readySettled) {
                readySettled = true;
                readyDeferred.reject(normalized);
            }
            if (!exited && emitter.listenerCount('error') > 0) {
                emitter.emit('error', normalized);
            }
        };

        const dispatchAction = (active: IDesktopEngineGroupLaneInstance, action: TQueuedLaneAction) => {
            try {
                if (action.type === 'run') {
                    active.run(action.message, action.requestId !== undefined ? { requestId: action.requestId } : undefined);
                    return;
                }
                active.cancel?.(action.options);
            } catch (error) {
                recordFailure(error);
            }
        };

        const resolveWorkerPath = (bundleId: TWorkerBundleId) => resolveImageCombineWorkerPath(WORKER_BUNDLES_BY_ID[bundleId].fileName);
        const hostDir = dirname(resolveWorkerPath('pdf-image-combine-staged-host'));

        void Promise.resolve()
            .then(() =>
                pdfImageCombineHostAdapter.startLane({
                    family,
                    lane: laneId,
                    start: normalizeDesktopEngineLaneStartDescriptor(start),
                    hostDir,
                    resolveWorkerPath,
                    callbacks: {
                        emitReady(details) {
                            readyDetails = details;
                        },
                        emitReply(message, meta) {
                            if (!exited) {
                                emitter.emit('message', message, meta ?? {});
                            }
                        },
                        emitError(error) {
                            recordFailure(error);
                        },
                        emitExited(code) {
                            finishExit(code);
                        },
                    },
                }),
            )
            .then(
                (instance) => {
                    if (terminated || exited) {
                        void Promise.resolve()
                            .then(() => instance.terminate())
                            .finally(() => finishExit(1));
                        return;
                    }
                    controller = instance;
                    if (!readySettled) {
                        readySettled = true;
                        readyDeferred.resolve(readyDetails === undefined ? {} : { details: readyDetails });
                    }
                    for (const action of pendingActions.splice(0)) {
                        if (terminated || exited) {
                            break;
                        }
                        dispatchAction(instance, action);
                    }
                },
                (error) => {
                    recordFailure(error);
                    finishExit(1);
                },
            );

        // Prevent unhandled rejection if caller terminates or fails before awaiting ready.
        void readyDeferred.promise.catch(() => {});

        const lane: IDesktopEngineLane = {
            id: laneId,
            family,
            kind: start.kind,
            ready: readyDeferred.promise,
            get failure() {
                return failure;
            },
            get exited() {
                return exited;
            },
            exitProof: exitDeferred.promise,
            postMessage(message, options) {
                if (terminated || exited) {
                    return;
                }
                const action: TQueuedLaneAction = {
                    type: 'run',
                    message,
                    ...(options?.requestId !== undefined ? { requestId: options.requestId } : {}),
                };
                if (controller !== null) {
                    dispatchAction(controller, action);
                    return;
                }
                pendingActions.push(action);
            },
            cancel(options) {
                if (terminated || exited) {
                    return;
                }
                const action: TQueuedLaneAction = { type: 'cancel', ...(options === undefined ? {} : { options }) };
                if (controller !== null) {
                    dispatchAction(controller, action);
                    return;
                }
                pendingActions.push(action);
            },
            async terminate() {
                terminated = true;
                pendingActions.length = 0;
                if (exited) {
                    return exitDeferred.promise;
                }
                if (controller !== null) {
                    await controller.terminate();
                    return exitDeferred.promise;
                }
                return exitDeferred.promise;
            },
            on(event, listener) {
                emitter.on(event, listener);
                return lane;
            },
            once(event, listener) {
                emitter.once(event, listener);
                return lane;
            },
            off(event, listener) {
                emitter.off(event, listener);
                return lane;
            },
            removeAllListeners(event) {
                emitter.removeAllListeners(event);
                return lane;
            },
        };

        return lane;
    };
}

/**
 * Installs a Node-only in-process test lane wrapping `pdfImageCombineHostAdapter`
 * for `pdf-combine` and `image-encode` calls when `electron.utilityProcess` is absent.
 */
export function installPdfImageCombineTestLane(): () => void {
    setPdfImageCombineOpenLaneForTests(createPdfImageCombineTestLane());
    return () => {
        setPdfImageCombineOpenLaneForTests(null);
    };
}
