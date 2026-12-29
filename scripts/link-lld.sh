#!/bin/sh
# The linker for aarch64 Linux builds, named by .cargo/config.toml: cc, linking with lld instead
# of GNU ld. Not run by hand.
#
# A wrapper rather than a bare `-C link-arg=-fuse-ld=lld`, for the machine with no lld: gcc then
# says only `collect2: fatal error: cannot find 'ld'`, inside a several-kilobyte linker command,
# which names neither lld nor the config that asked for it. This says both.
if ! command -v ld.lld >/dev/null 2>&1; then
    echo "error: ld.lld not found on PATH. This repository links aarch64 Linux builds with lld" \
        "(.cargo/config.toml, scripts/link-lld.sh); install it, e.g. 'apt-get install lld'." >&2
    exit 1
fi
exec cc -fuse-ld=lld "$@"
