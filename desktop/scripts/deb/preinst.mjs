// The Electron app starts its engine by path for every Save, and this package
// removes that file. It would leave an open Electron app unable to save, with
// Discard as the only way to close it, so its user closes it first. The native
// app keeps working over its own update and is never asked. An assistant can keep
// the Electron app's MCP proxy running without a window. That is the same
// program, and it loses its files too.

/** @param {{ productName: string, executable: string, installRoot?: string }} plan */
export function preinst({ productName, executable, installRoot = '/opt' }) {
    const folder = `${installRoot}/${productName}`;
    return `#!/bin/sh
set -eu

# Any other copy of the app has another file behind /proc/PID/exe.
if [ "$1" = upgrade ] && [ -f '${folder}/resources/app.asar' ]; then
    for process in /proc/[0-9]*; do
        if [ "$process/exe" -ef '${folder}/${executable}' ]; then
            echo '${productName} is open. Save your work, close ${productName}, then install this package again. If no window is open, an AI assistant such as Claude or Codex still uses ${productName}: close the assistant first. ${productName} was not changed.' >&2
            exit 1
        fi
    done
fi
`;
}
