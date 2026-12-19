import { BrowserWorkerClientLifecycle, BrowserWorkerResetError } from '@app/platform/browser-api/browserWorkerClientLifecycle';
export { BrowserWorkerResetError } from '@app/platform/browser-api/browserWorkerClientLifecycle';
import {
    handlePrecompiledWasmModuleMessage,
    postPrecompiledWasmModules,
    WASM_MEMORY_HIGH_WATER_LOW_BYTES,
    wasmMemoryHighWaterBytes,
} from '@app/platform/browser/loadWasmWithDeadline';
import { isMobileBrowserUserAgent, readNavigatorBrowserMemoryEnvironment } from '@app/utils/browserEngine';
import { captureRendererFailure } from '@app/utils/failureReporter';
import type { IFailureReceipt } from '@contracts/diagnostics/failureReceipt';

const MAX_INTERACTIVE_WORKERS = 4;

/**
 * Bounded pool size for warm interactive WASM workers.
 * High-core devices with >4 GiB RAM (desktops and modern 8-16 GB Android phones)
 * decode multiple visible pages in parallel; constrained devices stay at 1-2.
 */
export function resolveInteractiveWorkerPoolSize(maxWorkers = MAX_INTERACTIVE_WORKERS): number {
    const cap = Math.max(1, Math.trunc(maxWorkers));
    const nav = readNavigatorBrowserMemoryEnvironment();
    const cores =
        typeof nav?.hardwareConcurrency === 'number' && Number.isFinite(nav.hardwareConcurrency) && nav.hardwareConcurrency > 0
            ? Math.trunc(nav.hardwareConcurrency)
            : 4;
    if (cores <= 2) {
        return 1;
    }
    const deviceMemory =
        typeof nav?.deviceMemory === 'number' && Number.isFinite(nav.deviceMemory) && nav.deviceMemory > 0 ? nav.deviceMemory : undefined;
    if (deviceMemory !== undefined && deviceMemory <= 2) {
        return 1;
    }
    if (deviceMemory !== undefined && deviceMemory <= 4) {
        return Math.min(cap, 2);
    }
    const mobile = nav?.mobile ?? isMobileBrowserUserAgent(nav?.userAgent, nav?.maxTouchPoints);
    if (mobile && deviceMemory === undefined && wasmMemoryHighWaterBytes() <= WASM_MEMORY_HIGH_WATER_LOW_BYTES) {
        return Math.min(cap, 2);
    }
    return Math.min(cap, Math.max(2, Math.floor(cores / 2)));
}

interface IBrowserWorkerClientOptions<TPendingRequest> {
    /** Starts the worker. */
    createWorker: () => Worker;
    /**
     * Public WASM paths whose compiled `WebAssembly.Module` instances (once
     * reported back by the first worker that compiled them) are shared with each
     * subsequently spawned worker via structured clone so clones never recompile.
     */
    preloadWasmPaths?: () => readonly string[];
    idleTtlMs: number;
    requestTimeoutMs?: number;
    handleMessage: (pendingRequests: Map<number, TPendingRequest>, response: unknown, scheduleIdleWorkerTermination: () => void) => void;
    createError: (event: ErrorEvent) => Error;
}

interface IWorkerEventListeners {
    message: (event: MessageEvent<unknown>) => void;
    error: (event: ErrorEvent) => void;
}

export function canUseBrowserWorker() {
    return typeof window !== 'undefined' && typeof Worker !== 'undefined';
}

/** Attaches a renderer failure receipt to `error` once, preserving any existing receipt. */
export function attachBrowserWorkerFailureReceipt<TError extends Error>(error: TError, code: string, source: string): TError {
    if ((error as Error & { failure?: IFailureReceipt }).failure) {
        return error;
    }
    const receipt = captureRendererFailure({
        code,
        local: {
            source,
            message: error.message,
            cause: error,
        },
    });
    Object.defineProperty(error, 'failure', {
        configurable: true,
        value: receipt,
    });
    return error;
}

export class BrowserWorkerClient<
    TPendingRequest extends {
        reject: (error: Error) => void;
        timeoutTimer?: ReturnType<typeof setTimeout> | null;
    },
> {
    public readonly pendingRequests = new Map<number, TPendingRequest>();

    private worker: Worker | null = null;
    /** Request id that currently owns this client's admission lease, or null when free. */
    public leasedBy: number | null = null;
    /** Soft affinity hint (e.g. cached document key) kept while the worker lives. */
    public affinityKey: string | null = null;
    private workerEventListeners: IWorkerEventListeners | null = null;
    private workerGeneration = 0;
    private nextRequestId = 1;
    private idleTerminateTimer: ReturnType<typeof setTimeout> | null = null;
    private readonly lifecycle = new BrowserWorkerClientLifecycle();
    private readonly options: IBrowserWorkerClientOptions<TPendingRequest>;

    public constructor(options: IBrowserWorkerClientOptions<TPendingRequest>) {
        this.options = options;
    }

    public createRequestId() {
        const requestId = this.nextRequestId;
        this.nextRequestId += 1;
        return requestId;
    }

    public clearIdleTerminateTimer() {
        if (!this.idleTerminateTimer) {
            return;
        }

        clearTimeout(this.idleTerminateTimer);
        this.idleTerminateTimer = null;
    }

    public scheduleIdleWorkerTermination = () => {
        this.clearIdleTerminateTimer();
        if (!this.worker || this.pendingRequests.size > 0) {
            return;
        }

        this.idleTerminateTimer = setTimeout(() => {
            this.idleTerminateTimer = null;
            if (!this.worker || this.pendingRequests.size > 0) {
                return;
            }

            this.resetWorker();
        }, this.options.idleTtlMs);
    };

    public resetWorker(error?: Error) {
        const pending = Array.from(this.pendingRequests.values());
        this.pendingRequests.clear();
        this.clearIdleTerminateTimer();
        pending.forEach((request) => this.clearRequestTimeout(request));

        this.workerGeneration += 1;
        const worker = this.worker;
        const workerEventListeners = this.workerEventListeners;
        this.worker = null;
        this.affinityKey = null;
        this.workerEventListeners = null;
        this.lifecycle.clear();

        if (worker) {
            if (workerEventListeners) {
                worker.removeEventListener('message', workerEventListeners.message);
                worker.removeEventListener('error', workerEventListeners.error);
            }
            worker.terminate();
        }

        if (pending.length > 0) {
            const resetError = error ?? new BrowserWorkerResetError();
            pending.forEach((request) => request.reject(resetError));
        }
    }

    public getWorker() {
        if (this.worker) {
            this.clearIdleTerminateTimer();
            return this.worker;
        }

        const worker = this.options.createWorker();
        const generation = this.workerGeneration + 1;
        const workerEventListeners: IWorkerEventListeners = {
            message: (event) => {
                if (this.worker !== worker || this.workerGeneration !== generation) {
                    return;
                }

                if (handlePrecompiledWasmModuleMessage(event.data)) {
                    return;
                }

                this.options.handleMessage(this.pendingRequests, event.data, this.scheduleIdleWorkerTermination);
            },
            error: (event) => {
                if (this.worker !== worker || this.workerGeneration !== generation) {
                    return;
                }

                this.resetWorker(this.options.createError(event));
            },
        };

        try {
            worker.addEventListener('message', workerEventListeners.message);
            worker.addEventListener('error', workerEventListeners.error);
        } catch (error) {
            worker.terminate();
            throw error;
        }
        this.worker = worker;
        this.workerGeneration = generation;
        this.workerEventListeners = workerEventListeners;
        this.lifecycle.register(() => this.resetWorker());
        const preloadPaths = this.options.preloadWasmPaths?.();
        if (preloadPaths && preloadPaths.length > 0) {
            postPrecompiledWasmModules(worker, preloadPaths);
        }
        return worker;
    }

    /** Posts a control message to the live worker, if one is running, without starting one. */
    public postControlMessage(message: unknown) {
        if (!this.worker) {
            return;
        }
        try {
            this.worker.postMessage(message);
        } catch {
            // Ignore post failures on a closing worker.
        }
    }

    public hasWorker() {
        return this.worker !== null;
    }

    /** Whether the client runs nothing and has no admitted request, so its worker may be ended. */
    public get idle() {
        return this.leasedBy === null && this.pendingRequests.size === 0;
    }

    public registerPendingRequest(
        requestId: number,
        pendingRequest: TPendingRequest,
        createTimeoutError: () => Error,
        requestTimeoutMs?: number,
    ) {
        this.clearIdleTerminateTimer();
        this.pendingRequests.set(requestId, pendingRequest);
        this.armRequestTimeout(requestId, pendingRequest, createTimeoutError, requestTimeoutMs ?? this.options.requestTimeoutMs);
    }

    /** Replaces a pending request's timeout, measured from now. */
    public restartRequestTimeout(requestId: number, createTimeoutError: () => Error, timeoutMs: number) {
        const pendingRequest = this.pendingRequests.get(requestId);
        if (!pendingRequest) {
            return;
        }

        this.clearRequestTimeout(pendingRequest);
        this.armRequestTimeout(requestId, pendingRequest, createTimeoutError, timeoutMs);
    }

    public cancelPendingRequest(
        requestId: number,
        error: Error,
        options: {
            resetWorker?: boolean;
            resetError?: Error;
        } = {},
    ) {
        const pendingRequest = this.pendingRequests.get(requestId);
        if (!pendingRequest) {
            return false;
        }

        this.pendingRequests.delete(requestId);
        this.clearRequestTimeout(pendingRequest);
        pendingRequest.reject(error);
        if (options.resetWorker) {
            this.resetWorker(options.resetError ?? error);
        } else {
            this.scheduleIdleWorkerTermination();
        }
        return true;
    }

    private armRequestTimeout(
        requestId: number,
        pendingRequest: TPendingRequest,
        createTimeoutError: () => Error,
        timeoutMs: number | undefined,
    ) {
        if (typeof timeoutMs !== 'number' || timeoutMs <= 0) {
            return;
        }

        pendingRequest.timeoutTimer = setTimeout(() => {
            if (!this.pendingRequests.delete(requestId)) {
                return;
            }

            this.clearRequestTimeout(pendingRequest);
            const timeoutError = createTimeoutError();
            pendingRequest.reject(timeoutError);
            if (this.pendingRequests.size === 0) {
                this.resetWorker();
            } else {
                this.scheduleIdleWorkerTermination();
            }
        }, timeoutMs);
    }

    private clearRequestTimeout(request: TPendingRequest) {
        if (request.timeoutTimer === undefined || request.timeoutTimer === null) {
            return;
        }

        clearTimeout(request.timeoutTimer);
        request.timeoutTimer = null;
    }
}

export interface IBrowserWorkerAdmission {
    /** Soft affinity hint (e.g. cached document key) to prefer the worker already warm for this resource. */
    affinityKey?: string;
}

interface IOwnedRequest<
    TPendingRequest extends {
        reject: (error: Error) => void;
        timeoutTimer?: ReturnType<typeof setTimeout> | null;
    },
> {
    client: BrowserWorkerClient<TPendingRequest> | null;
    admission: IBrowserWorkerAdmission;
    start: (client: BrowserWorkerClient<TPendingRequest>) => void;
    reject: (error: Error) => void;
}

/**
 * Admission and cancellation for synchronous engines, one request per worker.
 * Each slot keeps its worker until the worker's idle lifetime ends.
 */
export class BrowserWorkerRequestOwner<
    TPendingRequest extends {
        reject: (error: Error) => void;
        timeoutTimer?: ReturnType<typeof setTimeout> | null;
    },
> {
    private readonly clients: Array<BrowserWorkerClient<TPendingRequest>>;
    private readonly lifecycle = new BrowserWorkerClientLifecycle();
    private readonly requests = new Map<number, IOwnedRequest<TPendingRequest>>();
    private admitting = false;
    private readmit = false;

    public constructor(
        createClient: () => BrowserWorkerClient<TPendingRequest>,
        slots = Math.min(2, Math.max(1, Math.floor((typeof navigator === 'undefined' ? 4 : navigator.hardwareConcurrency || 4) / 2))),
    ) {
        this.clients = Array.from({ length: slots }, () => createClient());
    }

    public createRequestId() {
        return this.clients[0]!.createRequestId();
    }

    /**
     * Runs a request once a client is free, preferring a worker warm for
     * `admission.affinityKey` (or any running worker when no affinity is set).
     */
    public run<TResult>(
        requestId: number,
        run: (client: BrowserWorkerClient<TPendingRequest>, isAdmitted: () => boolean) => Promise<TResult>,
        admission: IBrowserWorkerAdmission = {},
    ): Promise<TResult> {
        const request: IOwnedRequest<TPendingRequest> = {
            client: null,
            admission,
            start: () => {},
            reject: () => {},
        };
        const promise = new Promise<TResult>((resolve, reject) => {
            request.reject = reject;
            request.start = (client) => {
                request.client = client;
                client.leasedBy = requestId;
                if (admission.affinityKey !== undefined) {
                    client.affinityKey = admission.affinityKey;
                }
                try {
                    // A reset or cancellation frees the entry; a run that resumes
                    // after one reads that before it starts more work.
                    void run(client, () => this.requests.get(requestId) === request).then(resolve, reject);
                } catch (error) {
                    reject(error);
                }
            };
            this.requests.set(requestId, request);
            this.lifecycle.register(() => this.reset());
            this.admitWaitingRequests();
        });
        return promise.finally(() => {
            this.releaseClient(request, requestId);
            if (this.requests.get(requestId) === request) {
                this.requests.delete(requestId);
            }
            if (this.requests.size === 0) {
                this.lifecycle.clear();
            }
            this.admitWaitingRequests();
        });
    }

    public cancel(requestId: number, error: Error) {
        const request = this.requests.get(requestId);
        if (!request) {
            return;
        }
        const client = request.client;
        this.requests.delete(requestId);
        let canceledPending = false;
        if (client) {
            try {
                canceledPending = client.cancelPendingRequest(requestId, error, { resetWorker: true });
            } catch {
                client.resetWorker(new BrowserWorkerResetError());
            } finally {
                this.releaseClient(request, requestId);
            }
        }
        if (!canceledPending) {
            request.reject(error);
        }
    }

    private releaseClient(request: IOwnedRequest<TPendingRequest>, requestId: number) {
        const client = request.client;
        request.client = null;
        if (!client || client.leasedBy !== requestId) {
            return;
        }
        client.leasedBy = null;
        if (!client.idle) {
            return;
        }
        client.scheduleIdleWorkerTermination();
    }

    /** Sends a control message to every currently live worker in the pool without spawning new ones. */
    public postToActiveWorkers(message: unknown, clearAffinityPrefix?: string) {
        for (const client of this.clients) {
            if (clearAffinityPrefix !== undefined && client.affinityKey?.startsWith(clearAffinityPrefix)) {
                client.affinityKey = null;
            }
            client.postControlMessage(message);
        }
    }

    /** Spawns and preloads one worker ahead of the first request if none is already live. */
    public warmWorker(affinityKey?: string) {
        if (this.clients.some((client) => client.hasWorker())) {
            return;
        }
        const idle = this.clients.find((client) => client.idle);
        if (!idle) {
            return;
        }
        try {
            idle.getWorker();
            if (affinityKey !== undefined) {
                idle.affinityKey = affinityKey;
            }
            idle.scheduleIdleWorkerTermination();
        } catch {
            // Best-effort preload; the actual request surfaces startup errors.
        }
    }

    private reset() {
        const requests = [...this.requests.values()];
        for (const request of requests) {
            if (request.client) {
                request.client.leasedBy = null;
            }
        }
        this.requests.clear();
        this.lifecycle.clear();
        const error = new BrowserWorkerResetError();
        for (const request of requests) {
            request.client?.resetWorker(error);
            request.reject(error);
        }
    }

    private admitWaitingRequests() {
        if (this.admitting) {
            this.readmit = true;
            return;
        }
        this.admitting = true;
        try {
            do {
                this.readmit = false;
                this.admitWaitingRequestsPass();
            } while (this.readmit);
        } finally {
            this.admitting = false;
        }
    }

    private admitWaitingRequestsPass() {
        for (const request of this.requests.values()) {
            if (request.client) {
                continue;
            }
            const free = this.clients.filter((candidate) => candidate.leasedBy === null);
            if (free.length === 0) {
                continue;
            }
            const client = this.chooseClient(free, request.admission.affinityKey);
            if (!client) {
                continue;
            }
            request.start(client);
        }
    }

    private chooseClient(free: Array<BrowserWorkerClient<TPendingRequest>>, affinityKey?: string) {
        if (affinityKey !== undefined) {
            return (
                free.find((candidate) => candidate.hasWorker() && candidate.affinityKey === affinityKey) ??
                free.find((candidate) => candidate.hasWorker() && candidate.affinityKey === null) ??
                free.find((candidate) => !candidate.hasWorker()) ??
                free[0]
            );
        }
        return free.find((candidate) => candidate.hasWorker()) ?? free[0];
    }
}
