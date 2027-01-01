#!/bin/sh
set -eu

case "$1" in
    remove|disappear)
        # Left behind only by an update that was interrupted.
        rm -rf '/var/cache/${executable}-updater'
        ;;
esac
