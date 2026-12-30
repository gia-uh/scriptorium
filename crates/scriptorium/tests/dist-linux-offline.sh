#!/usr/bin/env bash
# Exercise the Jammy archive with the compatibility runtime and networking disabled.
set -euo pipefail

archive=$(realpath "$1")
version=$2
workspace=$(mktemp -d)
trap 'rm -rf "$workspace"' EXIT
tar -xzf "$archive" -C "$workspace"
binary=$(find "$workspace" -type f -name scriptorium -print -quit)
test -n "$binary"
printf '%s\n' 'Archive ELF dependencies and version requirements'
readelf -l -d --version-info "$binary"
python3 "$(dirname "$0")/dist_profile.py" "$binary" > "$workspace/profile"
chmod 0755 "$workspace"
cp "$binary" "$workspace/scriptorium"
cat > "$workspace/equation.md" <<'DOCUMENT'
# Offline Scriptorium

An equation $x^2 + y^2 = z^2$ and some text with ligatures.
DOCUMENT
cat > "$workspace/Dockerfile" <<'DOCKER'
ARG UBUNTU_VERSION
FROM ubuntu:${UBUNTU_VERSION}
RUN apt-get update \
    && apt-get install -y --no-install-recommends libgcc-s1 libfontconfig1 \
    && rm -rf /var/lib/apt/lists/*
DOCKER
image="scriptorium-runtime:$version"
docker build --build-arg "UBUNTU_VERSION=$version" -t "$image" "$workspace"
docker run --rm --network none --read-only --tmpfs /tmp:rw,exec,mode=1777 \
    -v "$workspace:/fixture:ro" "$image" /bin/sh -eu -c '
uname -r
getconf GNU_LIBC_VERSION
dpkg-query -W libc6 libgcc-s1 libfontconfig1
for tool in python python3 node chromium weasyprint cargo rustc pkg-config; do
    if command -v "$tool"; then exit 1; fi
done
read expected profile < /fixture/profile
test "$(/fixture/scriptorium --version)" = "scriptorium $expected"
mkdir -m 700 /tmp/install
cp /fixture/scriptorium /tmp/install/
cd /tmp/install
status=0
./scriptorium self update >/tmp/update.log 2>&1 || status=$?
test "$status" -eq 2
case "$profile" in
    candidate) grep "no release public key" /tmp/update.log ;;
    stable)
        grep "Unknown or invalid installation" /tmp/update.log
        ./scriptorium --internal-install-receipt shell > scriptorium.install.json
        sha256sum scriptorium scriptorium.install.json > before
        status=0
        ./scriptorium self update >/tmp/update.log 2>&1 || status=$?
        test "$status" -eq 1
        grep "Self-update failed" /tmp/update.log
        sha256sum -c before
        ;;
    *) exit 1 ;;
esac
LD_DEBUG=libs /fixture/scriptorium render /fixture/equation.md --no-execute -o /tmp/equation.pdf
test "$(head -c 5 /tmp/equation.pdf)" = "%PDF-"
sha256sum /fixture/scriptorium /tmp/equation.pdf
'
