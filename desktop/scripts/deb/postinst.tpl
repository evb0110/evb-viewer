#!/bin/sh
set -eu

# The Debian package manager triggers the desktop and MIME cache updates.
update-alternatives --install '/usr/bin/${executable}' '${executable}' '/opt/${sanitizedProductName}/${executable}' 100
