#!/usr/bin/env bash
# Exercise the actual archives in the glibc 2.28 userspace for each native architecture.
set -euo pipefail
case "$(uname -m)" in
  x86_64) image='quay.io/pypa/manylinux_2_28_x86_64@sha256:a68affc83eb85ea2d53c3ae9a72166148da53633b0a0e78b09b4ada08d958f5e' ;;
  aarch64) image='quay.io/pypa/manylinux_2_28_aarch64@sha256:daedec8eee37001857cff8e048a301ccb6b70ac8e3c7200b6c431a8748028e96' ;;
  *) exit 2 ;;
esac
docker run --rm --network none --user 65534:65534 --entrypoint /bin/bash \
  -v "$PWD/dist:/out:ro" "$image" -euc '
    test "$(getconf GNU_LIBC_VERSION)" = "glibc 2.28"
    cd "$(mktemp -d)"
    tar -xzf /out/runanvil-[0-9]*.tar.gz
    cd runanvil-[0-9]*/
    ./runanvil capabilities --compact
    ./runanvil exec -- ripgrep -q RunAnvil README.md
    ./runanvil exec -- fd -g README.md
    ./runanvil exec -- jq -e .platform sources.json
    ./runanvil run --dialect posix -- "jq -r .version sources.json | rg -q ."
    tar -xzf /out/runanvil-extras-*.tar.gz
    ./runanvil exec -- goawk "BEGIN {print 42}"
    ./runanvil exec -- astgrep --version
    echo "Passed on $(getconf GNU_LIBC_VERSION) $(uname -m)"
  '
