export interface IWasmLinearMemorySample {
    /** Highest linear-memory capacity observed during this request, in bytes. */
    peakLinearBytes: number;
    /** Linear-memory capacity still held by this execution lane after the request, in bytes. */
    retainedLinearBytes: number;
    /** Instance counter local to the owning worker or runner. Zero means no instance has been created. */
    generation: number;
    scope: 'page-ops' | 'qpdf';
}
