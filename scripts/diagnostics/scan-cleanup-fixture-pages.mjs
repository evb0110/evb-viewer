/** @param {{id?: string, pages?: number[], pageRange?: {from: number, to: number}}} fixture */
export function resolveFixturePages(fixture) {
    if (Array.isArray(fixture.pages)) {
        if (fixture.pages.length === 0 || fixture.pages.some((page) => !Number.isSafeInteger(page) || page < 1)) {
            throw new Error(`Invalid pages for fixture "${String(fixture.id)}"`);
        }
        return [...fixture.pages];
    }
    const range = fixture.pageRange;
    if (
        range === null ||
        typeof range !== 'object' ||
        !Number.isSafeInteger(range.from) ||
        !Number.isSafeInteger(range.to) ||
        range.from < 1 ||
        range.to < range.from
    ) {
        throw new Error(`Invalid pageRange for fixture "${String(fixture.id)}"`);
    }
    return Array.from({ length: range.to - range.from + 1 }, (_, index) => range.from + index);
}
