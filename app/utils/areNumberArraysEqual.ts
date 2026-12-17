/** Element-wise equality of two number arrays, for keeping an unchanged projection's identity. */
export function areNumberArraysEqual(left: readonly number[], right: readonly number[]) {
    if (left.length !== right.length) {
        return false;
    }
    for (let index = 0; index < left.length; index += 1) {
        if (left[index] !== right[index]) {
            return false;
        }
    }
    return true;
}
