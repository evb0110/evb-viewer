export function groupContiguousPages(pages: readonly number[]) {
    const ranges: Array<{
        firstPage: number;
        lastPage: number;
    }> = [];
    for (const page of pages) {
        const lastRange = ranges.at(-1);
        if (lastRange && page === lastRange.lastPage + 1) {
            lastRange.lastPage = page;
            continue;
        }

        ranges.push({
            firstPage: page,
            lastPage: page,
        });
    }
    return ranges;
}
