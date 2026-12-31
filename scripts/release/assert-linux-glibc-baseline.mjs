/** @param {string} left @param {string} right */
export function compareNumericVersions(left, right) {
    const leftParts = left.split('.').map(Number);
    const rightParts = right.split('.').map(Number);
    for (let index = 0; index < Math.max(leftParts.length, rightParts.length); index += 1) {
        const difference = (leftParts[index] ?? 0) - (rightParts[index] ?? 0);
        if (difference !== 0) {
            return difference;
        }
    }
    return 0;
}

/** @param {string} versionInfo */
export function extractRequiredGlibcVersions(versionInfo) {
    return [
        ...new Set([...versionInfo.matchAll(/\bGLIBC_(\d+(?:\.\d+)+)\b/gu)].flatMap((match) => (match[1] === undefined ? [] : [match[1]]))),
    ].sort(compareNumericVersions);
}
