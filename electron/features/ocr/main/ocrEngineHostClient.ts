import { EventEmitter } from 'node:events';
import * as electron from 'electron';
import { assertNever } from '@contracts/assertNever';
import { isConstrainedHostMemory } from '@contracts/hostResourceProfile';
import type { IOcrEngineWorkerData } from '@electron/features/ocr/main/ocrEngineWorker';
import {
    decodeOcrEngineHostEvent,
    type IOcrEngineLaneReply,
    type IOcrEngineLaneRequest,
    type TOcrEngineHostRequest,
} from '@electron/features/ocr/main/ocrEngineHostProtocol';
import { getHostResourceProfileSnapshot } from '@electron/resources/hostResourceProfile';
import { createLogger } from '@electron/utils/createLogger';
import { OCR_ENGINE_SERVICE_NAME } from '@electron/processDeathRecovery';

const log = createLogger('ocr-engine-host');

// A host asked to exit, or a lane asked to end, that has not after this long
// is killed: a lane wedged inside Tesseract cannot read its end request, and
// only the process exit proves its thread no longer reads its page.
const HOST_EXIT_GRACE_MS = 5_000;

/**
 * One engine lane: a warm Tesseract engine on its own thread. It behaves like
 * a Node worker thread, so the pool cannot tell where it runs.
 */
export interface IOcrEngineLane {
    on(event: 'message', listener: (reply: IOcrEngineLaneReply) => void): unknown;
    on(event: 'error', listener: (error: Error) => void): unknown;
    on(event: 'exit', listener: (code: number) => void): unknown;
    off(event: 'message', listener: (reply: IOcrEngineLaneReply) => void): unknown;
    off(event: 'error', listener: (error: Error) => void): unknown;
    off(event: 'exit', listener: (code: number) => void): unknown;
    /** Dropped once the lane has exited, as for a worker thread. */
    postMessage(message: IOcrEngineLaneRequest, transfer: ArrayBuffer[]): void;
    /** Ends the lane, busy or not; settles once it has exited. */
    terminate(): Promise<unknown>;
    /**
     * The first error the lane failed with, kept for a failure that came
     * before anything listened, such as a process refusing the lane's start.
     */
    readonly failure?: Error | undefined;
}

/** The OCR utility process ended while main had not asked it to. */
export class OcrEngineHostExitError extends Error {
    readonly code = 'OCR_ENGINE_HOST_EXITED';
    readonly exitCode: number;
    readonly pid: number | undefined;
    readonly lanes: number;
    /** The fatal error Electron reported before the exit, such as `FatalError`. */
    readonly failure: string | undefined;

    constructor(
        exitCode: number,
        pid: number | undefined,
        lanes: number,
        /** The fatal error Electron reported before the exit, such as `FatalError`. */
        failure?: string,
    ) {
        super(
            `The OCR engine process exited unexpectedly (exit code ${exitCode}, pid ${pid ?? 'unknown'}, ${lanes} running engine${lanes === 1 ? '' : 's'}${failure ? `, ${failure}` : ''})`,
        );
        this.name = 'OcrEngineHostExitError';
        this.exitCode = exitCode;
        this.pid = pid;
        this.lanes = lanes;
        this.failure = failure;
    }
}

/**
 * Main ended the OCR utility process because another lane on it did not end
 * or the process stopped taking requests. The page on this lane did nothing
 * wrong: its pass may run again on a fresh process.
 */
export class OcrEngineHostDisplacedError extends Error {
    readonly code = 'OCR_ENGINE_HOST_DISPLACED';
    constructor(reason: string) {
        super(`The OCR engine process was restarted: ${reason}`);
        this.name = 'OcrEngineHostDisplacedError';
    }
}

type TUtilityProcess = ReturnType<typeof electron.utilityProcess.fork>;

interface IHostProcess {
    child: TUtilityProcess;
    lanes: Map<number, HostLane>;
    /** Asked to exit: it takes no more lanes or requests, and its exit is not a failure. */
    closing: boolean;
    exited: boolean;
    spawned: boolean;
    /** Requests sent before the process started. */
    outbox: TOcrEngineHostRequest[];
    killTimer?: NodeJS.Timeout;
    /** Its grace time ran out before it started; it gets another once it has. */
    killPending: boolean;
    /** The fatal error Electron reported, if any, before its exit. */
    failure?: string;
}

class HostLane extends EventEmitter implements IOcrEngineLane {
    private exitCode: number | null = null;
    private readonly exitedPromise: Promise<number>;
    private resolveExited!: (code: number) => void;
    private endTimer: NodeJS.Timeout | undefined;
    private host: IHostProcess | null = null;
    private readonly pendingRequests: IOcrEngineLaneRequest[] = [];
    private terminating = false;
    failure: Error | undefined;

    private readonly dispatchToHost: (host: IHostProcess, request: TOcrEngineHostRequest) => void;
    readonly id: number;
    readonly maxThreads: number | undefined;
    /** Called when the lane has not confirmed its end within its grace time. */
    private readonly onEndUnconfirmed: (host: IHostProcess, lane: HostLane) => void;
    private readonly onCancelPendingLaunch: (lane: HostLane) => void;

    constructor(
        dispatchToHost: (host: IHostProcess, request: TOcrEngineHostRequest) => void,
        id: number,
        maxThreads: number | undefined,
        /** Called when the lane has not confirmed its end within its grace time. */
        onEndUnconfirmed: (host: IHostProcess, lane: HostLane) => void,
        onCancelPendingLaunch: (lane: HostLane) => void,
    ) {
        super();
        this.dispatchToHost = dispatchToHost;
        this.id = id;
        this.maxThreads = maxThreads;
        this.onEndUnconfirmed = onEndUnconfirmed;
        this.onCancelPendingLaunch = onCancelPendingLaunch;
        this.exitedPromise = new Promise((resolve) => {
            this.resolveExited = resolve;
        });
    }

    get exited() {
        return this.exitCode !== null;
    }

    attachToHost(host: IHostProcess, startRequest: Extract<TOcrEngineHostRequest, { type: 'start' }>) {
        if (this.exited || this.host !== null) {
            return;
        }
        this.host = host;
        host.lanes.set(this.id, this);
        this.dispatchToHost(host, startRequest);
        for (const message of this.pendingRequests.splice(0)) {
            this.dispatchToHost(host, {
                type: 'run',
                lane: this.id,
                message,
            });
        }
        if (this.terminating && !this.exited && this.endTimer === undefined) {
            this.armEndGraceAndSend(host);
        }
    }

    postMessage(message: IOcrEngineLaneRequest) {
        if (this.exited || this.terminating) {
            return;
        }
        if (this.host === null) {
            this.pendingRequests.push(message);
            return;
        }
        this.dispatchToHost(this.host, {
            type: 'run',
            lane: this.id,
            message,
        });
    }

    private armEndGraceAndSend(host: IHostProcess) {
        this.endTimer = setTimeout(() => this.onEndUnconfirmed(host, this), HOST_EXIT_GRACE_MS);
        this.endTimer.unref();
        this.dispatchToHost(host, {
            type: 'end',
            lane: this.id,
        });
    }

    terminate() {
        if (this.exited) {
            return this.exitedPromise;
        }
        if (this.host === null) {
            this.terminating = true;
            this.pendingRequests.length = 0;
            this.onCancelPendingLaunch(this);
            this.markExited(0);
            return this.exitedPromise;
        }
        if (!this.terminating && this.endTimer === undefined) {
            this.terminating = true;
            this.armEndGraceAndSend(this.host);
        }
        return this.exitedPromise;
    }

    fail(error: Error) {
        if (this.exited) {
            return;
        }
        this.failure ??= error;
        // As for a worker thread, an error with no listener must not throw into main.
        if (this.listenerCount('error') > 0) {
            this.emit('error', error);
        }
    }

    markExited(code: number) {
        if (this.exited) {
            return;
        }
        clearTimeout(this.endTimer);
        this.pendingRequests.length = 0;
        this.exitCode = code;
        this.resolveExited(code);
        this.emit('exit', code);
    }
}

export interface IOcrEngineHostOptions {
    /** The utility process entry. */
    hostPath: string;
    /** The engine worker thread each lane runs inside the utility process. */
    workerPath: string;
    workerData: IOcrEngineWorkerData;
    /**
     * When true, waits for any retiring predecessor OCR host to exit before
     * launching a successor host so two OCR utility processes never overlap in
     * RAM. Defaults to true on constrained (`<= 4 GiB`) hosts.
     */
    waitForPredecessorExit?: boolean;
}

/**
 * Desktop's OCR engines live in one Electron utility process, each lane a
 * worker thread in it, so Tesseract's WebAssembly heaps and any crash stay
 * out of main. The process starts with the first lane and exits when its
 * last lane has ended, idle or not, giving all its memory back; the next
 * lane starts a fresh one. If it dies on its own, every lane on it fails
 * with an `OcrEngineHostExitError` and exits. A lane that has not ended
 * within its grace time of being asked to, or a process that refuses a
 * request, gets the process killed; its other lanes fail first with an
 * `OcrEngineHostDisplacedError` so their pages run again on a fresh process.
 */
export function createOcrEngineHost(options: IOcrEngineHostOptions) {
    const processes = new Set<IHostProcess>();
    const pendingSuccessorLanes: HostLane[] = [];
    let current: IHostProcess | null = null;
    let nextLane = 0;

    const shouldWaitForPredecessorExit = () => {
        if (options.waitForPredecessorExit !== undefined) {
            return options.waitForPredecessorExit;
        }
        try {
            return isConstrainedHostMemory(getHostResourceProfileSnapshot().totalRamBytes ?? 0);
        } catch {
            return false;
        }
    };

    const removePendingSuccessor = (lane: HostLane) => {
        const index = pendingSuccessorLanes.indexOf(lane);
        if (index !== -1) {
            pendingSuccessorLanes.splice(index, 1);
        }
    };

    const buildStartRequest = (lane: HostLane): Extract<TOcrEngineHostRequest, { type: 'start' }> => ({
        type: 'start',
        lane: lane.id,
        workerPath: options.workerPath,
        workerData:
            lane.maxThreads === undefined
                ? options.workerData
                : {
                      ...options.workerData,
                      maxThreads: lane.maxThreads,
                  },
    });

    const send = (host: IHostProcess, request: TOcrEngineHostRequest) => {
        if (host.exited) {
            return;
        }
        // A closing process only needs to hear that it should exit.
        if (host.closing && request.type !== 'shutdown') {
            return;
        }
        if (!host.spawned) {
            host.outbox.push(request);
            return;
        }
        try {
            host.child.postMessage(request);
        } catch (error) {
            // A process that cannot take a request can neither run nor end
            // its lanes. The lane whose request it refused fails; every other
            // page on it was displaced and may run again on a fresh process.
            const failed = request.type === 'shutdown' ? undefined : host.lanes.get(request.lane);
            const refusal = `could not take a request (${error instanceof Error ? error.message : String(error)})`;
            failed?.fail(new Error(`The OCR engine process ${refusal}`));
            displace(host, failed, `it ${refusal}`);
        }
    };

    // Ends a process now. Before it has started there is no process to kill,
    // so it gets its grace time again once it has.
    const kill = (host: IHostProcess, reason: string) => {
        if (host.exited) {
            return;
        }
        if (!host.spawned) {
            host.killPending = true;
            return;
        }
        log.warn('Killing the OCR engine process', {
            code: 'OCR_ENGINE_HOST_KILLED',
            reason,
            pid: host.child.pid,
            lanes: host.lanes.size,
        });
        host.child.kill();
    };

    const armKill = (host: IHostProcess) => {
        clearTimeout(host.killTimer);
        host.killTimer = setTimeout(() => kill(host, 'did not exit within its grace time'), HOST_EXIT_GRACE_MS);
        host.killTimer.unref();
    };

    const retire = (host: IHostProcess) => {
        host.closing = true;
        host.outbox.length = 0;
        if (current === host) {
            current = null;
        }
    };

    const close = (host: IHostProcess) => {
        if (host.closing) {
            return;
        }
        retire(host);
        send(host, { type: 'shutdown' });
        armKill(host);
    };

    // A process that sent what main cannot read is not trusted with more
    // pages: every page on it fails now rather than at its time limit, and it
    // is killed. Its lanes exit with it.
    const abandon = (host: IHostProcess, message: string) => {
        if (host.exited) {
            return;
        }
        log.warn('OCR engine process sent an invalid message', {
            code: 'OCR_ENGINE_HOST_INVALID_MESSAGE',
            pid: host.child.pid,
            lanes: host.lanes.size,
        });
        retire(host);
        const error = new Error(message);
        for (const lane of host.lanes.values()) {
            lane.fail(error);
        }
        kill(host, 'sent an invalid message');
    };

    // Ends a process one of whose lanes cannot be trusted to end: it takes no
    // more lanes now, its other lanes fail as displaced so their pages run
    // again elsewhere, and it is killed. Every lane on it exits with it, which
    // is the only proof that their threads stopped reading their pages.
    const displace = (host: IHostProcess, cause: HostLane | undefined, reason: string) => {
        if (host.exited) {
            return;
        }
        retire(host);
        const error = new OcrEngineHostDisplacedError(reason);
        for (const lane of host.lanes.values()) {
            if (lane !== cause) {
                lane.fail(error);
            }
        }
        kill(host, reason);
    };

    const laneEndUnconfirmed = (host: IHostProcess, lane: HostLane) => {
        if (lane.exited || host.exited) {
            return;
        }
        displace(host, lane, `engine lane ${lane.id} did not end within its grace time`);
    };

    const laneExited = (host: IHostProcess, lane: HostLane, code: number) => {
        host.lanes.delete(lane.id);
        lane.markExited(code);
        if (host.lanes.size === 0) {
            close(host);
        }
    };

    const launchPendingSuccessors = () => {
        if (processes.size > 0 || pendingSuccessorLanes.length === 0) {
            return;
        }
        const waiting = pendingSuccessorLanes.splice(0).filter((lane) => !lane.exited);
        if (waiting.length === 0) {
            return;
        }
        let host: IHostProcess;
        try {
            host = current ?? spawn();
            current = host;
        } catch (error) {
            const forkError = error instanceof Error ? error : new Error(String(error));
            for (const lane of waiting) {
                lane.fail(forkError);
                lane.markExited(1);
            }
            return;
        }
        for (const lane of waiting) {
            lane.attachToHost(host, buildStartRequest(lane));
        }
    };

    const hostExited = (host: IHostProcess, code: number) => {
        if (host.exited) {
            return;
        }
        host.exited = true;
        host.outbox.length = 0;
        clearTimeout(host.killTimer);
        processes.delete(host);
        if (current === host) {
            current = null;
        }
        const lanes = Array.from(host.lanes.values());
        host.lanes.clear();
        if (!host.closing) {
            const error = new OcrEngineHostExitError(code, host.child.pid, lanes.length, host.failure);
            log.warn('OCR engine process exited unexpectedly', {
                code: error.code,
                exitCode: code,
                pid: host.child.pid,
                lanes: lanes.length,
                ...(host.failure ? { failure: host.failure } : {}),
            });
            for (const lane of lanes) {
                lane.fail(error);
            }
        }
        for (const lane of lanes) {
            lane.markExited(code);
        }
        launchPendingSuccessors();
    };

    const spawn = (): IHostProcess => {
        const child = electron.utilityProcess.fork(options.hostPath, [], {
            serviceName: OCR_ENGINE_SERVICE_NAME,
            stdio: 'ignore',
        });
        const host: IHostProcess = {
            child,
            lanes: new Map(),
            closing: false,
            exited: false,
            spawned: false,
            outbox: [],
            killPending: false,
        };
        processes.add(host);
        child.once('spawn', () => {
            host.spawned = true;
            for (const request of host.outbox.splice(0)) {
                send(host, request);
            }
            if (host.killPending) {
                host.killPending = false;
                armKill(host);
            }
        });
        // A V8 fatal error or running out of memory; the exit that follows
        // fails the lanes. Without a listener the event would throw into main.
        child.on('error', (type: string, location: string) => {
            host.failure = `${type} at ${location}`;
            log.warn('OCR engine process failed', {
                code: 'OCR_ENGINE_HOST_FATAL',
                type,
                location,
                pid: child.pid,
            });
        });
        child.on('message', (value: unknown) => {
            if (host.exited) {
                return;
            }
            const event = decodeOcrEngineHostEvent(value);
            if (!event) {
                const laneId = (value as { lane?: unknown } | null)?.lane;
                const target = typeof laneId === 'number' ? host.lanes.get(laneId) : undefined;
                if (!target) {
                    abandon(host, 'The OCR engine process sent a message main cannot read');
                    return;
                }
                log.warn('OCR engine process sent an invalid message', {
                    code: 'OCR_ENGINE_HOST_INVALID_MESSAGE',
                    pid: child.pid,
                    lane: target.id,
                });
                // A page whose answer cannot be read would wait for its time
                // limit; fail it now and end its lane.
                target.fail(new Error('The OCR engine returned an invalid result'));
                void target.terminate();
                return;
            }
            const lane = host.lanes.get(event.lane);
            // A lane that has exited may still have a message in flight.
            if (!lane) {
                return;
            }
            switch (event.type) {
                case 'reply':
                    lane.emit('message', event.reply);
                    return;
                case 'error':
                    lane.fail(new Error(event.message));
                    return;
                case 'exit':
                    laneExited(host, lane, event.code);
                    return;
                default:
                    assertNever(event, 'Unexpected OCR engine host event');
            }
        });
        child.once('exit', (code) => hostExited(host, code));
        return host;
    };

    return {
        /** Starts an engine lane in the OCR utility process, starting the process if none runs. */
        startLane(laneOptions?: { maxThreads?: number | undefined }): IOcrEngineLane {
            const lane = new HostLane(send, nextLane++, laneOptions?.maxThreads, laneEndUnconfirmed, removePendingSuccessor);
            if (current !== null && !current.closing && !current.exited) {
                lane.attachToHost(current, buildStartRequest(lane));
                return lane;
            }
            if (shouldWaitForPredecessorExit() && processes.size > 0) {
                pendingSuccessorLanes.push(lane);
                return lane;
            }
            // A fork that throws leaves no process behind; the next lane tries again.
            const host = spawn();
            current = host;
            lane.attachToHost(host, buildStartRequest(lane));
            return lane;
        },
        /** Asks every OCR utility process to end its lanes and exit. */
        shutdown() {
            if (pendingSuccessorLanes.length > 0) {
                const error = new OcrEngineHostDisplacedError('shutting down before predecessor exited');
                for (const lane of pendingSuccessorLanes.splice(0)) {
                    lane.fail(error);
                    lane.markExited(1);
                }
            }
            for (const host of processes) {
                close(host);
            }
        },
    };
}
