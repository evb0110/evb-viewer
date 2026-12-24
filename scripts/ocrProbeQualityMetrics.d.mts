// The TypeScript-only benchmark imports these metrics from the shared JavaScript scorer.
declare module '@scripts/ocrQualityMetrics.mjs' {
    export function editDistance(expected: readonly string[], actual: readonly string[]): number;
    export function tokenizeFaithfulOcrWords(text: string): string[];
}
