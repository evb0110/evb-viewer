import type { IPdfRenderTraceEntry } from '@contracts/pdfDiagnostics';

export const PDF_OPEN_TRACE_SUMMARY_VERSION = 2 as const;
const DEFAULT_TRACE_BUFFER_LIMIT = 20_000;

export type TTraceMetricUnits = 'ms' | 'bytes' | 'count' | 'pages';
export type TTraceMetricInterval = 'point' | 'span' | 'cumulative';
export type TTraceMetricAvailability = 'observed' | 'unavailable' | 'misordered' | 'skipped';

export interface ITraceMetric<TValue extends number = number> {
    value: TValue | null;
    units: TTraceMetricUnits;
    interval: TTraceMetricInterval;
    boundary: string;
    availability: TTraceMetricAvailability;
    reason?: string;
}

export type TTraceAttemptOutcome = 'accepted' | 'failed' | 'stale' | 'aborted' | 'incomplete';
export type TValidationCommitOrder = 'commit-before-validate-end' | 'validate-end-before-commit' | 'unavailable';
export type TSourceBoundaryStatus = 'verified' | 'mismatch' | 'insufficient-boundaries';

export interface ITraceAnomaly {
    code: 'misordered-timestamp' | 'misordered-span' | 'superseded-render-committed' | 'source-boundary-mismatch';
    event: string;
    index: number;
    detail: string;
}

export interface IIndexedTraceEntry {
    index: number;
    event: string;
    payload: Record<string, unknown>;
    traceAtMs: number | null;
    traceVersion: number | null;
}

export interface IOpenAttemptRecord {
    attemptId: string;
    openRequestId: string | null;
    loadToken: number | null;
    version: number | null;
    revision: string | null;
    sourceKind: 'path' | 'blob' | 'data' | null;
    requestSourceId: string | null;
    workingSourceId: string | null;
    claimEvent: string | null;
    claimAtMs: number | null;
    settledAtMs: number | null;
    outcome: TTraceAttemptOutcome;
    validationCacheResult: string | null;
    validationCommitOrder: TValidationCommitOrder;
    numPages: number | null;
    geometrySource: 'native-exact' | 'page-metrics' | 'preserved' | null;
    startIndex: number;
    endIndex: number;
}

export interface ISourceBoundaryVerification {
    status: TSourceBoundaryStatus;
    matched: boolean;
    boundariesObserved: string[];
    boundarySourceIds: Record<string, string>;
}

export interface ISupersededRenderJobRef {
    loadToken: number | null;
    version: number | null;
    pageNumber: number | null;
    renderKey: string | null;
    sequence: number | null;
    stage: string | null;
    reason: string | null;
}

export interface ISupersededRenderVerification {
    supersededCount: ITraceMetric<number>;
    committedCount: ITraceMetric<number>;
    supersededThatWonCount: number;
    winningSupersededJobs: ISupersededRenderJobRef[];
    recoveredPages: number[];
    unrecoveredPages: number[];
}

export interface ISummarizePdfOpenTraceOptions {
    openRequestId?: string;
    loadToken?: number;
    revision?: string;
    sampledMeaningfulPixelsMs?: number | null;
    ownedPageShellMs?: number | null;
    bufferLimit?: number;
}

export interface IPdfOpenTraceSummary {
    summaryVersion: typeof PDF_OPEN_TRACE_SUMMARY_VERSION;
    traceVersionsObserved: number[];
    attempt: IOpenAttemptRecord | null;
    attempts: IOpenAttemptRecord[];
    milestones: {
        openClaim: ITraceMetric<number>;
        sourceReady: ITraceMetric<number>;
        validationStart: ITraceMetric<number>;
        validationEnd: ITraceMetric<number>;
        validationDuration: ITraceMetric<number>;
        stateCommitStart: ITraceMetric<number>;
        stateCommitEnd: ITraceMetric<number>;
        stateCommitDuration: ITraceMetric<number>;
        engineSubmit: ITraceMetric<number>;
        engineOpen: ITraceMetric<number>;
        engineOpenDuration: ITraceMetric<number>;
        geometryReady: ITraceMetric<number>;
        documentLoadSettled: ITraceMetric<number>;
        ownedPageShell: ITraceMetric<number>;
        firstCommittedRaster: ITraceMetric<number>;
        firstSampledMeaningfulPixels: ITraceMetric<number>;
        firstOwnedTextReady: ITraceMetric<number>;
        annotationProjectionReady: ITraceMetric<number>;
    };
    bytes: {
        declaredFileSize: ITraceMetric<number>;
        eagerJsRead: ITraceMetric<number>;
        vfsRequestedRange: ITraceMetric<number>;
        physicalDiskIo: ITraceMetric<number>;
        liveRetainedRasterMemory: ITraceMetric<number>;
    };
    sourceBoundaryVerification: ISourceBoundaryVerification;
    supersededRenderVerification: ISupersededRenderVerification;
    traceIntegrity: {
        entryCount: number;
        empty: boolean;
        truncated: boolean;
        outOfOrderCount: number;
        overlappingOpenCount: number;
        retryCount: number;
        anomalies: ITraceAnomaly[];
    };
}

function readFiniteNumber(value: unknown): number | null {
    return typeof value === 'number' && Number.isFinite(value) ? value : null;
}

function readNonNegativeInteger(value: unknown): number | null {
    return typeof value === 'number' && Number.isSafeInteger(value) && value >= 0 ? value : null;
}

function readNonEmptyString(value: unknown): string | null {
    return typeof value === 'string' && value.length > 0 ? value : null;
}

function readSourceKind(value: unknown): 'path' | 'blob' | 'data' | null {
    return value === 'path' || value === 'blob' || value === 'data' ? value : null;
}

function readGeometrySource(value: unknown): 'native-exact' | 'page-metrics' | 'preserved' | null {
    return value === 'native-exact' || value === 'page-metrics' || value === 'preserved' ? value : null;
}

function makeMetric(
    value: number | null,
    units: TTraceMetricUnits,
    interval: TTraceMetricInterval,
    boundary: string,
    availability: TTraceMetricAvailability,
    reason?: string,
): ITraceMetric<number> {
    return {
        value,
        units,
        interval,
        boundary,
        availability,
        ...(reason !== undefined ? { reason } : {}),
    };
}

function unavailableMetric(
    units: TTraceMetricUnits,
    interval: TTraceMetricInterval,
    boundary: string,
    reason: string,
): ITraceMetric<number> {
    return makeMetric(null, units, interval, boundary, 'unavailable', reason);
}

function computeOffsetMetric(
    claimAtMs: number | null,
    eventEntry: IIndexedTraceEntry | undefined,
    boundary: string,
    anomalies: ITraceAnomaly[],
): ITraceMetric<number> {
    if (!eventEntry) {
        return unavailableMetric('ms', 'point', boundary, 'missing-event');
    }
    if (claimAtMs === null) {
        return unavailableMetric('ms', 'point', boundary, 'missing-anchor');
    }
    if (eventEntry.traceAtMs === null) {
        return unavailableMetric('ms', 'point', boundary, 'missing-timestamp');
    }
    const delta = eventEntry.traceAtMs - claimAtMs;
    if (delta < 0) {
        anomalies.push({
            code: 'misordered-span',
            event: eventEntry.event,
            index: eventEntry.index,
            detail: `${eventEntry.event} timestamp (${eventEntry.traceAtMs}) precedes open claim (${claimAtMs}) by ${delta}ms`,
        });
        return makeMetric(delta, 'ms', 'point', boundary, 'misordered', 'event-precedes-claim');
    }
    return makeMetric(delta, 'ms', 'point', boundary, 'observed');
}

function computeSpanMetric(
    startEntry: IIndexedTraceEntry | undefined,
    endEntry: IIndexedTraceEntry | undefined,
    boundary: string,
    anomalies: ITraceAnomaly[],
): ITraceMetric<number> {
    if (!endEntry) {
        return unavailableMetric('ms', 'span', boundary, startEntry ? 'missing-end-event' : 'missing-events');
    }
    const reportedElapsed = readFiniteNumber(endEntry.payload.elapsedMs);
    if (startEntry?.traceAtMs !== null && startEntry?.traceAtMs !== undefined && endEntry.traceAtMs !== null) {
        const delta = endEntry.traceAtMs - startEntry.traceAtMs;
        if (delta < 0) {
            anomalies.push({
                code: 'misordered-span',
                event: endEntry.event,
                index: endEntry.index,
                detail: `${endEntry.event} (${endEntry.traceAtMs}) precedes ${startEntry.event} (${startEntry.traceAtMs}) by ${delta}ms`,
            });
            return makeMetric(delta, 'ms', 'span', boundary, 'misordered', 'end-precedes-start');
        }
        return makeMetric(delta, 'ms', 'span', boundary, 'observed');
    }
    if (reportedElapsed !== null) {
        if (reportedElapsed < 0) {
            anomalies.push({
                code: 'misordered-span',
                event: endEntry.event,
                index: endEntry.index,
                detail: `${endEntry.event} reported negative elapsedMs (${reportedElapsed})`,
            });
            return makeMetric(reportedElapsed, 'ms', 'span', boundary, 'misordered', 'negative-reported-elapsed');
        }
        return makeMetric(reportedElapsed, 'ms', 'span', boundary, 'observed');
    }
    return unavailableMetric('ms', 'span', boundary, startEntry ? 'missing-timestamp' : 'missing-start-event');
}

function readAttemptSourceId(entry: IIndexedTraceEntry): string | null {
    return (
        readNonEmptyString(entry.payload.blobSourceId) ??
        readNonEmptyString(entry.payload.workingSourceId) ??
        readNonEmptyString(entry.payload.sourceId)
    );
}

interface IMutableAttempt {
    attemptId: string;
    openRequestId: string | null;
    loadToken: number | null;
    version: number | null;
    revision: string | null;
    sourceKind: 'path' | 'blob' | 'data' | null;
    requestSourceId: string | null;
    workingSourceId: string | null;
    claimEvent: string | null;
    claimAtMs: number | null;
    settledAtMs: number | null;
    outcome: TTraceAttemptOutcome;
    validationCacheResult: string | null;
    numPages: number | null;
    geometrySource: 'native-exact' | 'page-metrics' | 'preserved' | null;
    startIndex: number;
    endIndex: number;
    entries: IIndexedTraceEntry[];
    openFlowSettled: boolean;
    documentSettled: boolean;
}

function isAttemptSettled(attempt: IMutableAttempt) {
    if (attempt.outcome === 'failed' || attempt.outcome === 'stale' || attempt.outcome === 'aborted') {
        return true;
    }
    return attempt.documentSettled;
}

function createMutableAttempt(attemptId: string, entry: IIndexedTraceEntry): IMutableAttempt {
    return {
        attemptId,
        openRequestId: readNonEmptyString(entry.payload.openRequestId),
        loadToken: readNonNegativeInteger(entry.payload.loadToken),
        version: readNonNegativeInteger(entry.payload.version),
        revision: readNonEmptyString(entry.payload.revision),
        sourceKind: readSourceKind(entry.payload.sourceKind),
        requestSourceId: readNonEmptyString(entry.payload.sourceId),
        workingSourceId: readNonEmptyString(entry.payload.workingSourceId) ?? readNonEmptyString(entry.payload.blobSourceId),
        claimEvent: entry.event,
        claimAtMs: entry.traceAtMs,
        settledAtMs: null,
        outcome: 'incomplete',
        validationCacheResult: null,
        numPages: readNonNegativeInteger(entry.payload.numPages),
        geometrySource: readGeometrySource(entry.payload.geometrySource),
        startIndex: entry.index,
        endIndex: entry.index,
        entries: [entry],
        openFlowSettled: false,
        documentSettled: false,
    };
}

function absorbEntryIntoAttempt(attempt: IMutableAttempt, entry: IIndexedTraceEntry) {
    attempt.entries.push(entry);
    attempt.endIndex = entry.index;

    const openRequestId = readNonEmptyString(entry.payload.openRequestId);
    if (openRequestId && attempt.openRequestId === null) {
        attempt.openRequestId = openRequestId;
    }
    const loadToken = readNonNegativeInteger(entry.payload.loadToken);
    if (loadToken !== null && attempt.loadToken === null) {
        attempt.loadToken = loadToken;
    }
    const version = readNonNegativeInteger(entry.payload.version);
    if (version !== null && attempt.version === null) {
        attempt.version = version;
    }
    const revision = readNonEmptyString(entry.payload.revision);
    if (revision && attempt.revision === null) {
        attempt.revision = revision;
    }
    const sourceKind = readSourceKind(entry.payload.sourceKind);
    if (sourceKind) {
        attempt.sourceKind = sourceKind;
    }
    const workingSourceId = readNonEmptyString(entry.payload.workingSourceId) ?? readNonEmptyString(entry.payload.blobSourceId);
    if (workingSourceId) {
        attempt.workingSourceId = workingSourceId;
    } else if (
        (entry.event === 'pdf-open-source-ready' ||
            entry.event === 'pdf-open-state-commit-start' ||
            entry.event === 'pdf-document-load-start' ||
            entry.event === 'pdf-document-engine-submit' ||
            entry.event === 'pdf-document-engine-open') &&
        readNonEmptyString(entry.payload.sourceId)
    ) {
        attempt.workingSourceId ??= readNonEmptyString(entry.payload.sourceId);
    }

    if (entry.event === 'pdf-open-validate-end') {
        const cacheResult = readNonEmptyString(entry.payload.cacheResult);
        if (cacheResult) {
            attempt.validationCacheResult = cacheResult;
        }
        if (entry.payload.isValid === false && attempt.outcome === 'incomplete') {
            attempt.outcome = 'failed';
            attempt.settledAtMs = entry.traceAtMs;
        }
    }

    if (entry.event === 'pdf-open-direct-end') {
        attempt.openFlowSettled = true;
        const status = readNonEmptyString(entry.payload.status);
        if (status === 'failed' || status === 'stale' || status === 'aborted') {
            attempt.outcome = status;
            attempt.settledAtMs = entry.traceAtMs;
        }
    }

    if (entry.event === 'pdf-document-engine-open') {
        const numPages = readNonNegativeInteger(entry.payload.numPages);
        if (numPages !== null) {
            attempt.numPages = numPages;
        }
        if (attempt.outcome === 'incomplete') {
            attempt.outcome = 'accepted';
        }
    }

    if (entry.event === 'pdf-document-engine-open-aborted') {
        const reason = readNonEmptyString(entry.payload.reason);
        attempt.outcome = reason === 'superseded' ? 'stale' : 'aborted';
        attempt.documentSettled = true;
        attempt.settledAtMs = entry.traceAtMs;
    }

    if (entry.event === 'pdf-document-engine-open-failed') {
        attempt.outcome = entry.payload.stale === true ? 'stale' : entry.payload.aborted === true ? 'aborted' : 'failed';
        attempt.documentSettled = true;
        attempt.settledAtMs = entry.traceAtMs;
    }

    if (entry.event === 'pdf-document-geometry-ready') {
        const numPages = readNonNegativeInteger(entry.payload.numPages);
        if (numPages !== null) {
            attempt.numPages = numPages;
        }
        const geometrySource = readGeometrySource(entry.payload.geometrySource);
        if (geometrySource) {
            attempt.geometrySource = geometrySource;
        }
    }

    if (entry.event === 'pdf-document-load-settled') {
        attempt.documentSettled = true;
        attempt.settledAtMs = entry.traceAtMs;
        const status = readNonEmptyString(entry.payload.status);
        const numPages = readNonNegativeInteger(entry.payload.numPages);
        if (numPages !== null) {
            attempt.numPages = numPages;
        }
        if (status === 'ready') {
            attempt.outcome = 'accepted';
        } else if (status === 'failed' || status === 'stale' || status === 'aborted') {
            attempt.outcome = status;
        }
    }
}

const OPEN_FLOW_EVENTS = new Set([
    'pdf-open-direct-start',
    'pdf-open-direct-end',
    'pdf-open-capability-start',
    'pdf-open-capability-end',
    'pdf-open-visual-yield-start',
    'pdf-open-visual-yield-end',
    'pdf-open-source-stat-start',
    'pdf-open-source-stat-end',
    'pdf-open-source-ready',
    'pdf-open-source-read-start',
    'pdf-open-source-read-end',
    'pdf-open-validate-start',
    'pdf-open-validate-end',
    'pdf-open-state-commit-start',
    'pdf-open-state-commit-end',
]);

const DOCUMENT_SESSION_EVENTS = new Set(['pdf-document-load-start', 'pdf-document-geometry-ready', 'pdf-document-load-settled']);

const DOCUMENT_SOURCE_EVENTS = new Set([
    'pdf-document-engine-submit',
    'pdf-document-engine-open',
    'pdf-document-engine-open-aborted',
    'pdf-document-engine-open-failed',
]);

function findMatchingAttemptForDocumentStart(attempts: IMutableAttempt[], entry: IIndexedTraceEntry): IMutableAttempt | undefined {
    const sourceId = readNonEmptyString(entry.payload.sourceId);
    const revision = readNonEmptyString(entry.payload.revision);
    // Pass 1: exact correlation by revision or opaque source identity.
    for (let index = attempts.length - 1; index >= 0; index -= 1) {
        const candidate = attempts[index];
        if (
            !candidate ||
            candidate.loadToken !== null ||
            candidate.outcome === 'failed' ||
            candidate.outcome === 'stale' ||
            candidate.outcome === 'aborted'
        ) {
            continue;
        }
        const revisionMatches = revision !== null && candidate.revision !== null && candidate.revision === revision;
        const sourceMatches = sourceId !== null && (candidate.workingSourceId === sourceId || candidate.requestSourceId === sourceId);
        if (revisionMatches || sourceMatches) {
            return candidate;
        }
    }
    // Pass 2: fallback only for an open-flow attempt that has not yet logged its source or revision.
    for (let index = attempts.length - 1; index >= 0; index -= 1) {
        const candidate = attempts[index];
        if (
            !candidate ||
            candidate.loadToken !== null ||
            candidate.outcome === 'failed' ||
            candidate.outcome === 'stale' ||
            candidate.outcome === 'aborted'
        ) {
            continue;
        }
        if (candidate.openRequestId !== null && candidate.workingSourceId === null && candidate.revision === null) {
            return candidate;
        }
    }
    return undefined;
}

function findMatchingAttemptForSourceEvent(attempts: IMutableAttempt[], entry: IIndexedTraceEntry): IMutableAttempt | undefined {
    const version = readNonNegativeInteger(entry.payload.version);
    const sourceId = readNonEmptyString(entry.payload.sourceId);
    const revision = readNonEmptyString(entry.payload.revision);
    for (let index = attempts.length - 1; index >= 0; index -= 1) {
        const candidate = attempts[index];
        if (!candidate) {
            continue;
        }
        if (version !== null && candidate.version !== null) {
            if (candidate.version === version) {
                const revisionCompatible = revision === null || candidate.revision === null || candidate.revision === revision;
                if (revisionCompatible) {
                    return candidate;
                }
            }
            continue;
        }
        if (revision !== null && candidate.revision === revision) {
            return candidate;
        }
        if (sourceId !== null && (candidate.workingSourceId === sourceId || candidate.requestSourceId === sourceId)) {
            return candidate;
        }
    }
    return undefined;
}

function findMatchingAttemptByFence(attempts: IMutableAttempt[], entry: IIndexedTraceEntry): IMutableAttempt | undefined {
    const loadToken = readNonNegativeInteger(entry.payload.loadToken);
    const version = readNonNegativeInteger(entry.payload.version);
    const revision = readNonEmptyString(entry.payload.revision);
    for (let index = attempts.length - 1; index >= 0; index -= 1) {
        const candidate = attempts[index];
        if (!candidate) {
            continue;
        }
        if (loadToken !== null && candidate.loadToken !== null) {
            if (candidate.loadToken === loadToken && (version === null || candidate.version === null || candidate.version === version)) {
                return candidate;
            }
            continue;
        }
        if (version !== null && candidate.version !== null && candidate.version === version) {
            return candidate;
        }
        if (revision !== null && candidate.revision !== null && candidate.revision === revision) {
            return candidate;
        }
    }
    return undefined;
}

function computeValidationCommitOrder(entries: readonly IIndexedTraceEntry[]): TValidationCommitOrder {
    const validateEnd = entries.find((entry) => entry.event === 'pdf-open-validate-end');
    const commitStart = entries.find((entry) => entry.event === 'pdf-open-state-commit-start');
    if (!validateEnd || !commitStart) {
        return 'unavailable';
    }
    if (validateEnd.traceAtMs !== null && commitStart.traceAtMs !== null) {
        return commitStart.traceAtMs < validateEnd.traceAtMs ? 'commit-before-validate-end' : 'validate-end-before-commit';
    }
    return commitStart.index < validateEnd.index ? 'commit-before-validate-end' : 'validate-end-before-commit';
}

function collectSourceBoundaryVerification(
    entries: readonly IIndexedTraceEntry[],
    anomalies: ITraceAnomaly[],
): ISourceBoundaryVerification {
    const boundarySourceIds: Record<string, string> = {};

    const openFlowCandidates = entries.filter(
        (entry) =>
            entry.event === 'pdf-open-state-commit-start' ||
            entry.event === 'pdf-open-source-ready' ||
            entry.event === 'pdf-open-source-read-end' ||
            entry.event === 'pdf-open-capability-end',
    );
    for (const entry of openFlowCandidates) {
        const id = readAttemptSourceId(entry);
        if (id) {
            boundarySourceIds['open-flow'] = id;
            if (entry.event === 'pdf-open-state-commit-start' || entry.event === 'pdf-open-source-ready') {
                break;
            }
        }
    }

    const documentSourceEntry =
        entries.find((entry) => entry.event === 'pdf-document-engine-open' && readNonEmptyString(entry.payload.sourceId) !== null) ??
        entries.find((entry) => entry.event === 'pdf-document-engine-submit' && readNonEmptyString(entry.payload.sourceId) !== null);
    const documentSourceId = documentSourceEntry ? readNonEmptyString(documentSourceEntry.payload.sourceId) : null;
    if (documentSourceId) {
        boundarySourceIds['document-source'] = documentSourceId;
    }

    const documentSessionEntry = entries.find(
        (entry) =>
            (entry.event === 'pdf-document-load-start' ||
                entry.event === 'pdf-document-geometry-ready' ||
                entry.event === 'pdf-document-load-settled') &&
            readNonEmptyString(entry.payload.sourceId) !== null,
    );
    const documentSessionId = documentSessionEntry ? readNonEmptyString(documentSessionEntry.payload.sourceId) : null;
    if (documentSessionId) {
        boundarySourceIds['document-session'] = documentSessionId;
    }

    const annotationEntry = entries.find(
        (entry) =>
            (entry.event === 'pdf-annotation-projection-start' || entry.event === 'pdf-annotation-projection-settled') &&
            readNonEmptyString(entry.payload.sourceId) !== null,
    );
    const annotationSourceId = annotationEntry ? readNonEmptyString(annotationEntry.payload.sourceId) : null;
    if (annotationSourceId) {
        boundarySourceIds['annotation-projection'] = annotationSourceId;
    }

    const boundariesObserved = Object.keys(boundarySourceIds);
    const uniqueIds = new Set(Object.values(boundarySourceIds));
    if (boundariesObserved.length < 2) {
        return {
            status: 'insufficient-boundaries',
            matched: false,
            boundariesObserved,
            boundarySourceIds,
        };
    }
    if (uniqueIds.size === 1) {
        return {
            status: 'verified',
            matched: true,
            boundariesObserved,
            boundarySourceIds,
        };
    }
    anomalies.push({
        code: 'source-boundary-mismatch',
        event: 'source-boundary-verification',
        index: entries.at(-1)?.index ?? -1,
        detail: `Observed mismatched opaque source IDs across boundaries: ${JSON.stringify(boundarySourceIds)}`,
    });
    return {
        status: 'mismatch',
        matched: false,
        boundariesObserved,
        boundarySourceIds,
    };
}

function makeRasterJobKey(entry: IIndexedTraceEntry): string | null {
    const loadToken = readNonNegativeInteger(entry.payload.loadToken);
    const version = readNonNegativeInteger(entry.payload.version);
    const pageNumber = readNonNegativeInteger(entry.payload.pageNumber);
    const sequence = readNonNegativeInteger(entry.payload.sequence);
    const renderKey = readNonEmptyString(entry.payload.renderKey);
    if (pageNumber === null || sequence === null) {
        return null;
    }
    return `${String(loadToken ?? 'na')}:${String(version ?? 'na')}:${String(pageNumber)}:${renderKey ?? ''}:${String(sequence)}`;
}

function collectSupersededRenderVerification(
    entries: readonly IIndexedTraceEntry[],
    anomalies: ITraceAnomaly[],
): ISupersededRenderVerification {
    const supersededEntries = entries.filter((entry) => entry.event === 'pdf-raster-job-superseded');
    const committedEntries = entries.filter((entry) => entry.event === 'pdf-raster-job-committed');
    const hasSchedulerTelemetry = supersededEntries.length > 0 || committedEntries.length > 0;

    if (!hasSchedulerTelemetry) {
        return {
            supersededCount: unavailableMetric('count', 'cumulative', 'raster-scheduler', 'no-scheduler-events'),
            committedCount: unavailableMetric('count', 'cumulative', 'raster-scheduler', 'no-scheduler-events'),
            supersededThatWonCount: 0,
            winningSupersededJobs: [],
            recoveredPages: [],
            unrecoveredPages: [],
        };
    }

    const committedByKey = new Map<string, IIndexedTraceEntry[]>();
    for (const entry of committedEntries) {
        const key = makeRasterJobKey(entry);
        if (!key) {
            continue;
        }
        const existing = committedByKey.get(key) ?? [];
        existing.push(entry);
        committedByKey.set(key, existing);
    }

    const winningSupersededJobs: ISupersededRenderJobRef[] = [];
    const recoveredPages = new Set<number>();
    const unrecoveredPages = new Set<number>();

    for (const entry of supersededEntries) {
        const key = makeRasterJobKey(entry);
        const pageNumber = readNonNegativeInteger(entry.payload.pageNumber);
        const jobRef: ISupersededRenderJobRef = {
            loadToken: readNonNegativeInteger(entry.payload.loadToken),
            version: readNonNegativeInteger(entry.payload.version),
            pageNumber,
            renderKey: readNonEmptyString(entry.payload.renderKey),
            sequence: readNonNegativeInteger(entry.payload.sequence),
            stage: readNonEmptyString(entry.payload.stage),
            reason: readNonEmptyString(entry.payload.reason),
        };
        const matchingCommits = key ? (committedByKey.get(key) ?? []) : [];
        if (matchingCommits.some((commitEntry) => commitEntry.index >= entry.index)) {
            winningSupersededJobs.push(jobRef);
            anomalies.push({
                code: 'superseded-render-committed',
                event: entry.event,
                index: entry.index,
                detail: `Superseded raster job ${key ?? 'unknown'} later emitted pdf-raster-job-committed`,
            });
        }
        if (pageNumber !== null) {
            const recoveredByLaterJob = committedEntries.some(
                (commitEntry) =>
                    commitEntry.index > entry.index &&
                    readNonNegativeInteger(commitEntry.payload.pageNumber) === pageNumber &&
                    makeRasterJobKey(commitEntry) !== key,
            );
            if (recoveredByLaterJob) {
                recoveredPages.add(pageNumber);
                unrecoveredPages.delete(pageNumber);
            } else if (!recoveredPages.has(pageNumber)) {
                unrecoveredPages.add(pageNumber);
            }
        }
    }

    return {
        supersededCount: makeMetric(supersededEntries.length, 'count', 'cumulative', 'raster-scheduler', 'observed'),
        committedCount: makeMetric(committedEntries.length, 'count', 'cumulative', 'raster-scheduler', 'observed'),
        supersededThatWonCount: winningSupersededJobs.length,
        winningSupersededJobs,
        recoveredPages: [...recoveredPages].sort((left, right) => left - right),
        unrecoveredPages: [...unrecoveredPages].sort((left, right) => left - right),
    };
}

function summarizeSelectedAttempt(
    attempt: IMutableAttempt | null,
    allIndexed: readonly IIndexedTraceEntry[],
    options: ISummarizePdfOpenTraceOptions,
    anomalies: ITraceAnomaly[],
): Pick<IPdfOpenTraceSummary, 'milestones' | 'bytes' | 'sourceBoundaryVerification' | 'supersededRenderVerification'> {
    if (!attempt) {
        return {
            milestones: {
                openClaim: unavailableMetric('ms', 'point', 'open-flow', 'no-open-attempt'),
                sourceReady: unavailableMetric('ms', 'point', 'open-flow', 'no-open-attempt'),
                validationStart: unavailableMetric('ms', 'point', 'open-flow', 'no-open-attempt'),
                validationEnd: unavailableMetric('ms', 'point', 'open-flow', 'no-open-attempt'),
                validationDuration: unavailableMetric('ms', 'span', 'open-flow', 'no-open-attempt'),
                stateCommitStart: unavailableMetric('ms', 'point', 'open-flow', 'no-open-attempt'),
                stateCommitEnd: unavailableMetric('ms', 'point', 'open-flow', 'no-open-attempt'),
                stateCommitDuration: unavailableMetric('ms', 'span', 'open-flow', 'no-open-attempt'),
                engineSubmit: unavailableMetric('ms', 'point', 'document-source', 'no-open-attempt'),
                engineOpen: unavailableMetric('ms', 'point', 'document-source', 'no-open-attempt'),
                engineOpenDuration: unavailableMetric('ms', 'span', 'document-source', 'no-open-attempt'),
                geometryReady: unavailableMetric('ms', 'point', 'document-session', 'no-open-attempt'),
                documentLoadSettled: unavailableMetric('ms', 'point', 'document-session', 'no-open-attempt'),
                ownedPageShell: unavailableMetric('ms', 'point', 'committed-surface', 'no-open-attempt'),
                firstCommittedRaster: unavailableMetric('ms', 'point', 'raster-scheduler', 'no-open-attempt'),
                firstSampledMeaningfulPixels: unavailableMetric('ms', 'point', 'visual-pixel-sampler', 'no-open-attempt'),
                firstOwnedTextReady: unavailableMetric('ms', 'point', 'page-resources', 'no-open-attempt'),
                annotationProjectionReady: unavailableMetric('ms', 'point', 'annotation-projection', 'no-open-attempt'),
            },
            bytes: {
                declaredFileSize: unavailableMetric('bytes', 'point', 'open-flow', 'no-open-attempt'),
                eagerJsRead: unavailableMetric('bytes', 'cumulative', 'open-flow', 'no-open-attempt'),
                vfsRequestedRange: unavailableMetric('bytes', 'cumulative', 'vfs-range', 'no-js-range-counter'),
                physicalDiskIo: unavailableMetric('bytes', 'cumulative', 'host-io', 'deferred-cross-platform-probe'),
                liveRetainedRasterMemory: unavailableMetric('bytes', 'point', 'raster-memory', 'deferred-cross-platform-probe'),
            },
            sourceBoundaryVerification: {
                status: 'insufficient-boundaries',
                matched: false,
                boundariesObserved: [],
                boundarySourceIds: {},
            },
            supersededRenderVerification: {
                supersededCount: unavailableMetric('count', 'cumulative', 'raster-scheduler', 'no-open-attempt'),
                committedCount: unavailableMetric('count', 'cumulative', 'raster-scheduler', 'no-open-attempt'),
                supersededThatWonCount: 0,
                winningSupersededJobs: [],
                recoveredPages: [],
                unrecoveredPages: [],
            },
        };
    }

    const entries = attempt.entries;
    const findFirst = (event: string, predicate?: (entry: IIndexedTraceEntry) => boolean) =>
        entries.find((entry) => entry.event === event && (predicate?.(entry) ?? true));

    const claimAtMs = attempt.claimAtMs;
    const sourceReadyEntry = findFirst('pdf-open-source-ready') ?? findFirst('pdf-open-source-read-end');
    const validationStartEntry = findFirst('pdf-open-validate-start');
    const validationEndEntry = findFirst('pdf-open-validate-end');
    const stateCommitStartEntry = findFirst('pdf-open-state-commit-start');
    const stateCommitEndEntry = findFirst('pdf-open-state-commit-end');
    const engineSubmitEntry = findFirst('pdf-document-engine-submit');
    const engineOpenEntry = findFirst('pdf-document-engine-open');
    const geometryReadyEntry = findFirst('pdf-document-geometry-ready');
    const documentLoadSettledEntry = findFirst('pdf-document-load-settled');

    const schedulerCommittedEntry = findFirst('pdf-raster-job-committed');
    const canvasMountedEntry =
        findFirst('renderer-canvas-mounted') ??
        allIndexed.find((entry) => entry.index >= attempt.startIndex && entry.event === 'renderer-canvas-mounted');

    const firstCommittedRaster = schedulerCommittedEntry
        ? computeOffsetMetric(claimAtMs, schedulerCommittedEntry, 'raster-scheduler', anomalies)
        : canvasMountedEntry
          ? computeOffsetMetric(claimAtMs, canvasMountedEntry, 'page-resources', anomalies)
          : unavailableMetric('ms', 'point', 'raster-scheduler', 'missing-event');

    const hydrationEntries = entries.filter((entry) => entry.event === 'renderer-layer-hydration-settled');
    const scopedHydrationEntries =
        hydrationEntries.length > 0
            ? hydrationEntries
            : allIndexed.filter((entry) => entry.index >= attempt.startIndex && entry.event === 'renderer-layer-hydration-settled');
    const readyHydrationEntry = scopedHydrationEntries.find((entry) => entry.payload.outcome === 'ready');
    const canvasOnlyHydrationEntry = scopedHydrationEntries.find((entry) => entry.payload.outcome === 'canvas-only');
    const failedHydrationEntry = scopedHydrationEntries.find((entry) => entry.payload.outcome === 'failed');

    let firstOwnedTextReady: ITraceMetric<number>;
    if (readyHydrationEntry) {
        firstOwnedTextReady = computeOffsetMetric(claimAtMs, readyHydrationEntry, 'page-resources', anomalies);
    } else if (canvasOnlyHydrationEntry) {
        firstOwnedTextReady = makeMetric(null, 'ms', 'point', 'page-resources', 'skipped', 'canvas-only-hydration');
    } else if (failedHydrationEntry) {
        firstOwnedTextReady = unavailableMetric('ms', 'point', 'page-resources', 'hydration-failed');
    } else {
        firstOwnedTextReady = unavailableMetric('ms', 'point', 'page-resources', 'missing-event');
    }

    const annotationSettledEntry = findFirst('pdf-annotation-projection-settled');
    let annotationProjectionReady: ITraceMetric<number>;
    if (!annotationSettledEntry) {
        annotationProjectionReady = unavailableMetric('ms', 'point', 'annotation-projection', 'missing-event');
    } else {
        const status = readNonEmptyString(annotationSettledEntry.payload.status);
        if (status === 'ready') {
            annotationProjectionReady = computeOffsetMetric(claimAtMs, annotationSettledEntry, 'annotation-projection', anomalies);
        } else if (status === 'skipped') {
            annotationProjectionReady = makeMetric(
                null,
                'ms',
                'point',
                'annotation-projection',
                'skipped',
                readNonEmptyString(annotationSettledEntry.payload.reason) ?? 'skipped',
            );
        } else {
            annotationProjectionReady = unavailableMetric(
                'ms',
                'point',
                'annotation-projection',
                status ? `projection-${status}` : 'unknown-status',
            );
        }
    }

    const ownedPageShell =
        typeof options.ownedPageShellMs === 'number' && Number.isFinite(options.ownedPageShellMs)
            ? options.ownedPageShellMs < 0
                ? makeMetric(options.ownedPageShellMs, 'ms', 'point', 'committed-surface', 'misordered', 'negative-shell-timing')
                : makeMetric(options.ownedPageShellMs, 'ms', 'point', 'committed-surface', 'observed')
            : unavailableMetric('ms', 'point', 'committed-surface', 'surface-sampler-not-provided');

    const firstSampledMeaningfulPixels =
        typeof options.sampledMeaningfulPixelsMs === 'number' && Number.isFinite(options.sampledMeaningfulPixelsMs)
            ? options.sampledMeaningfulPixelsMs < 0
                ? makeMetric(
                      options.sampledMeaningfulPixelsMs,
                      'ms',
                      'point',
                      'visual-pixel-sampler',
                      'misordered',
                      'negative-visual-timing',
                  )
                : makeMetric(options.sampledMeaningfulPixelsMs, 'ms', 'point', 'visual-pixel-sampler', 'observed')
            : unavailableMetric('ms', 'point', 'visual-pixel-sampler', 'visual-sampler-not-provided');

    const statEndEntry = findFirst('pdf-open-source-stat-end');
    const sourceReadEndEntry = findFirst('pdf-open-source-read-end');
    const pathSourceReadyEntry = findFirst('pdf-open-source-ready', (entry) => entry.payload.sourceKind === 'path');

    const declaredSizeValue =
        readNonNegativeInteger(pathSourceReadyEntry?.payload.declaredSize) ??
        readNonNegativeInteger(sourceReadEndEntry?.payload.declaredSize) ??
        readNonNegativeInteger(statEndEntry?.payload.size) ??
        readNonNegativeInteger(engineSubmitEntry?.payload.declaredSizeBytes) ??
        readNonNegativeInteger(engineOpenEntry?.payload.declaredSizeBytes);
    const declaredSizeBoundary = pathSourceReadyEntry || sourceReadEndEntry || statEndEntry ? 'open-flow' : 'document-source';
    const declaredFileSize =
        declaredSizeValue !== null
            ? makeMetric(declaredSizeValue, 'bytes', 'point', declaredSizeBoundary, 'observed')
            : unavailableMetric('bytes', 'point', 'open-flow', 'missing-declared-size');

    let eagerJsRead: ITraceMetric<number>;
    const bytesReadValue = readNonNegativeInteger(sourceReadEndEntry?.payload.bytesRead);
    if (bytesReadValue !== null) {
        eagerJsRead = makeMetric(bytesReadValue, 'bytes', 'cumulative', 'open-flow', 'observed');
    } else if (pathSourceReadyEntry) {
        // Explicit path-backed branch bypassed eager JS read; zero is genuinely observed.
        eagerJsRead = makeMetric(0, 'bytes', 'cumulative', 'open-flow', 'observed', 'path-backed-bypassed-eager-read');
    } else {
        eagerJsRead = unavailableMetric('bytes', 'cumulative', 'open-flow', 'missing-eager-read-counter');
    }

    return {
        milestones: {
            openClaim:
                claimAtMs !== null
                    ? makeMetric(0, 'ms', 'point', attempt.claimEvent ?? 'open-flow', 'observed')
                    : unavailableMetric('ms', 'point', 'open-flow', 'missing-anchor'),
            sourceReady: computeOffsetMetric(claimAtMs, sourceReadyEntry, 'open-flow', anomalies),
            validationStart: computeOffsetMetric(claimAtMs, validationStartEntry, 'open-flow', anomalies),
            validationEnd: computeOffsetMetric(claimAtMs, validationEndEntry, 'open-flow', anomalies),
            validationDuration: computeSpanMetric(validationStartEntry, validationEndEntry, 'open-flow', anomalies),
            stateCommitStart: computeOffsetMetric(claimAtMs, stateCommitStartEntry, 'open-flow', anomalies),
            stateCommitEnd: computeOffsetMetric(claimAtMs, stateCommitEndEntry, 'open-flow', anomalies),
            stateCommitDuration: computeSpanMetric(stateCommitStartEntry, stateCommitEndEntry, 'open-flow', anomalies),
            engineSubmit: computeOffsetMetric(claimAtMs, engineSubmitEntry, 'document-source', anomalies),
            engineOpen: computeOffsetMetric(claimAtMs, engineOpenEntry, 'document-source', anomalies),
            engineOpenDuration: computeSpanMetric(engineSubmitEntry, engineOpenEntry, 'document-source', anomalies),
            geometryReady: computeOffsetMetric(claimAtMs, geometryReadyEntry, 'document-session', anomalies),
            documentLoadSettled: computeOffsetMetric(claimAtMs, documentLoadSettledEntry, 'document-session', anomalies),
            ownedPageShell,
            firstCommittedRaster,
            firstSampledMeaningfulPixels,
            firstOwnedTextReady,
            annotationProjectionReady,
        },
        bytes: {
            declaredFileSize,
            eagerJsRead,
            vfsRequestedRange: unavailableMetric('bytes', 'cumulative', 'vfs-range', 'no-js-range-counter'),
            physicalDiskIo: unavailableMetric('bytes', 'cumulative', 'host-io', 'deferred-cross-platform-probe'),
            liveRetainedRasterMemory: unavailableMetric('bytes', 'point', 'raster-memory', 'deferred-cross-platform-probe'),
        },
        sourceBoundaryVerification: collectSourceBoundaryVerification(entries, anomalies),
        supersededRenderVerification: collectSupersededRenderVerification(entries, anomalies),
    };
}

export function summarizePdfOpenTrace(
    renderTrace: ReadonlyArray<IPdfRenderTraceEntry>,
    options: ISummarizePdfOpenTraceOptions = {},
): IPdfOpenTraceSummary {
    const bufferLimit = options.bufferLimit ?? DEFAULT_TRACE_BUFFER_LIMIT;
    const anomalies: ITraceAnomaly[] = [];
    const traceVersions = new Set<number>();
    let outOfOrderCount = 0;
    let lastTimestampMs: number | null = null;

    const indexed: IIndexedTraceEntry[] = renderTrace.map((entry, index) => {
        const traceAtMs = readFiniteNumber(entry.payload.traceAtMs);
        const traceVersion = readNonNegativeInteger(entry.payload.traceVersion);
        if (traceVersion !== null) {
            traceVersions.add(traceVersion);
        }
        if (traceAtMs !== null) {
            if (lastTimestampMs !== null && traceAtMs < lastTimestampMs) {
                outOfOrderCount += 1;
                anomalies.push({
                    code: 'misordered-timestamp',
                    event: entry.event,
                    index,
                    detail: `${entry.event} timestamp (${traceAtMs}) precedes previous timestamp (${lastTimestampMs})`,
                });
            }
            lastTimestampMs = traceAtMs;
        }
        return {
            index,
            event: entry.event,
            payload: entry.payload,
            traceAtMs,
            traceVersion,
        };
    });

    const attempts: IMutableAttempt[] = [];
    const attemptsByRequestId = new Map<string, IMutableAttempt>();
    let nextSyntheticAttempt = 0;
    let overlappingOpenCount = 0;

    const recordNewAttempt = (attempt: IMutableAttempt) => {
        if (attempts.some((existing) => !isAttemptSettled(existing))) {
            overlappingOpenCount += 1;
        }
        attempts.push(attempt);
    };

    for (const entry of indexed) {
        const openRequestId = readNonEmptyString(entry.payload.openRequestId);

        if (entry.event === 'pdf-open-direct-start') {
            const sourceId = readNonEmptyString(entry.payload.sourceId);
            const previous = attempts.at(-1);
            if (
                previous &&
                previous.claimEvent === 'viewport-session-open-requested' &&
                previous.openRequestId === null &&
                previous.loadToken === null &&
                (sourceId === null || previous.requestSourceId === null || previous.requestSourceId === sourceId)
            ) {
                if (openRequestId) {
                    previous.attemptId = openRequestId;
                    previous.openRequestId = openRequestId;
                    attemptsByRequestId.set(openRequestId, previous);
                }
                if (sourceId && previous.requestSourceId === null) {
                    previous.requestSourceId = sourceId;
                }
                absorbEntryIntoAttempt(previous, entry);
                continue;
            }
            const attemptId = openRequestId ?? `direct:${++nextSyntheticAttempt}`;
            const attempt = createMutableAttempt(attemptId, entry);
            if (openRequestId) {
                attemptsByRequestId.set(openRequestId, attempt);
            }
            recordNewAttempt(attempt);
            continue;
        }

        if (OPEN_FLOW_EVENTS.has(entry.event)) {
            let target = openRequestId ? attemptsByRequestId.get(openRequestId) : undefined;
            if (!target) {
                const attemptId = openRequestId ?? `open-flow:${++nextSyntheticAttempt}`;
                target = createMutableAttempt(attemptId, entry);
                if (openRequestId) {
                    attemptsByRequestId.set(openRequestId, target);
                }
                recordNewAttempt(target);
            } else {
                absorbEntryIntoAttempt(target, entry);
            }
            continue;
        }

        if (entry.event === 'viewport-session-open-requested') {
            const activeUnclaimed = attempts.at(-1);
            if (activeUnclaimed && !isAttemptSettled(activeUnclaimed) && activeUnclaimed.openRequestId !== null) {
                absorbEntryIntoAttempt(activeUnclaimed, entry);
            } else {
                const attempt = createMutableAttempt(`viewport:${++nextSyntheticAttempt}`, entry);
                recordNewAttempt(attempt);
            }
            continue;
        }

        if (entry.event === 'pdf-document-load-start') {
            const existing = findMatchingAttemptForDocumentStart(attempts, entry);
            if (existing) {
                absorbEntryIntoAttempt(existing, entry);
            } else {
                const loadToken = readNonNegativeInteger(entry.payload.loadToken);
                const attempt = createMutableAttempt(
                    loadToken !== null ? `load:${loadToken}` : `load-seq:${++nextSyntheticAttempt}`,
                    entry,
                );
                recordNewAttempt(attempt);
            }
            continue;
        }

        if (DOCUMENT_SESSION_EVENTS.has(entry.event)) {
            const existing = findMatchingAttemptByFence(attempts, entry) ?? attempts.at(-1);
            if (existing) {
                absorbEntryIntoAttempt(existing, entry);
            } else {
                const attempt = createMutableAttempt(`doc-session:${++nextSyntheticAttempt}`, entry);
                absorbEntryIntoAttempt(attempt, entry);
                recordNewAttempt(attempt);
            }
            continue;
        }

        if (DOCUMENT_SOURCE_EVENTS.has(entry.event)) {
            const existing = findMatchingAttemptForSourceEvent(attempts, entry);
            if (existing) {
                absorbEntryIntoAttempt(existing, entry);
            } else {
                const version = readNonNegativeInteger(entry.payload.version);
                const attempt = createMutableAttempt(
                    version !== null ? `source-v:${version}:${++nextSyntheticAttempt}` : `source:${++nextSyntheticAttempt}`,
                    entry,
                );
                absorbEntryIntoAttempt(attempt, entry);
                recordNewAttempt(attempt);
            }
            continue;
        }

        if (
            entry.event === 'pdf-raster-job-committed' ||
            entry.event === 'pdf-raster-job-superseded' ||
            entry.event === 'pdf-annotation-projection-start' ||
            entry.event === 'pdf-annotation-projection-settled'
        ) {
            const target = findMatchingAttemptByFence(attempts, entry) ?? attempts.at(-1);
            if (target) {
                absorbEntryIntoAttempt(target, entry);
            }
            continue;
        }

        if (
            entry.event === 'renderer-single-page-begin' ||
            entry.event === 'renderer-canvas-mounted' ||
            entry.event === 'renderer-layer-hydration-settled'
        ) {
            const target = [...attempts].reverse().find((candidate) => candidate.outcome === 'accepted') ?? attempts.at(-1);
            if (target) {
                absorbEntryIntoAttempt(target, entry);
            }
        }
    }

    const attemptRecords: IOpenAttemptRecord[] = attempts.map((attempt) => ({
        attemptId: attempt.attemptId,
        openRequestId: attempt.openRequestId,
        loadToken: attempt.loadToken,
        version: attempt.version,
        revision: attempt.revision,
        sourceKind: attempt.sourceKind,
        requestSourceId: attempt.requestSourceId,
        workingSourceId: attempt.workingSourceId,
        claimEvent: attempt.claimEvent,
        claimAtMs: attempt.claimAtMs,
        settledAtMs: attempt.settledAtMs,
        outcome: attempt.outcome,
        validationCacheResult: attempt.validationCacheResult,
        validationCommitOrder: computeValidationCommitOrder(attempt.entries),
        numPages: attempt.numPages,
        geometrySource: attempt.geometrySource,
        startIndex: attempt.startIndex,
        endIndex: attempt.endIndex,
    }));

    const selectAttempt = (): IMutableAttempt | null => {
        if (options.openRequestId) {
            return attempts.find((candidate) => candidate.openRequestId === options.openRequestId) ?? null;
        }
        if (options.loadToken !== undefined) {
            return attempts.find((candidate) => candidate.loadToken === options.loadToken) ?? null;
        }
        if (options.revision) {
            return [...attempts].reverse().find((candidate) => candidate.revision === options.revision) ?? null;
        }
        return [...attempts].reverse().find((candidate) => candidate.outcome === 'accepted') ?? attempts.at(-1) ?? null;
    };

    const selectedMutable = selectAttempt();
    const selectedRecord = selectedMutable
        ? (attemptRecords.find((record) => record.attemptId === selectedMutable.attemptId) ?? null)
        : null;

    const sourceAttemptCounts = new Map<string, number>();
    for (const attempt of attemptRecords) {
        const key = attempt.requestSourceId ?? attempt.workingSourceId;
        if (!key) {
            continue;
        }
        sourceAttemptCounts.set(key, (sourceAttemptCounts.get(key) ?? 0) + 1);
    }
    let retryCount = 0;
    for (const count of sourceAttemptCounts.values()) {
        if (count > 1) {
            retryCount += count - 1;
        }
    }

    const { milestones, bytes, sourceBoundaryVerification, supersededRenderVerification } = summarizeSelectedAttempt(
        selectedMutable,
        indexed,
        options,
        anomalies,
    );

    const truncated =
        indexed.length >= bufferLimit ||
        (selectedMutable !== null &&
            selectedMutable.claimEvent !== 'pdf-open-direct-start' &&
            selectedMutable.claimEvent !== 'viewport-session-open-requested' &&
            selectedMutable.claimEvent !== 'pdf-document-load-start' &&
            selectedMutable.claimEvent !== 'pdf-document-engine-submit') ||
        (selectedMutable !== null && selectedMutable.outcome === 'incomplete');

    return {
        summaryVersion: PDF_OPEN_TRACE_SUMMARY_VERSION,
        traceVersionsObserved: [...traceVersions].sort((left, right) => left - right),
        attempt: selectedRecord,
        attempts: attemptRecords,
        milestones,
        bytes,
        sourceBoundaryVerification,
        supersededRenderVerification,
        traceIntegrity: {
            entryCount: indexed.length,
            empty: indexed.length === 0,
            truncated,
            outOfOrderCount,
            overlappingOpenCount,
            retryCount,
            anomalies,
        },
    };
}
