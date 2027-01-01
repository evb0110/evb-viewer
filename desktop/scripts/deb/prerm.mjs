// Remove the Debian alternative before dpkg deletes the binary under /opt,
// so removing the package prints no missing-target warning.

/** @param {{ productName: string, executable: string, installRoot?: string }} plan */
export function prerm({ productName, executable, installRoot = '/opt' }) {
    return `#!/bin/sh
set -eu

# During an upgrade the successor owns the same alternative.
case "$1" in
    remove|deconfigure)
        update-alternatives --remove '${executable}' '${installRoot}/${productName}/${executable}'
        ;;
esac
`;
}
