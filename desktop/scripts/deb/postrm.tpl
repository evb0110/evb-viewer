#!/bin/sh
set -eu

# During an upgrade the successor owns the same alternative.
case "$1" in
    remove|disappear)
        update-alternatives --remove '${executable}' '/opt/${sanitizedProductName}/${executable}'
        # Left behind only by an update that was interrupted.
        rm -rf '/var/cache/${executable}-updater'
        ;;
esac
