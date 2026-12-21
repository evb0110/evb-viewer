/**
 * The error's message followed by any cause it does not already quote. Node's
 * `fetch` reports every transport failure as "fetch failed" and keeps the
 * reason, such as `ECONNRESET`, only on `cause`.
 *
 * @param {unknown} error
 */
export function getCliErrorMessage(error) {
    if (!(error instanceof Error)) {
        return String(error);
    }

    let message = error.message;
    let cause = error.cause;
    for (let depth = 0; cause instanceof Error && depth < 4; depth += 1) {
        if (!message.includes(cause.message)) {
            const code = 'code' in cause && typeof cause.code === 'string' ? `${cause.code} ` : '';
            message += ` (cause: ${code}${cause.message})`;
        }
        cause = cause.cause;
    }

    return message;
}
