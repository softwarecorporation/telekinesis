#!/bin/bash
# Run: bash independent/check-opa.sh path/to/model.patch
# 0 pass, 10 changed-only assertion failed, 11 patch rejected, 12 build/test
# incomplete (inspect log), 20 infrastructure/setup failure.
set -u
test $# = 1 && test -f "$1" || exit 20
here=$(dirname "$(realpath "$0")")
image=public.ecr.aws/d3j8x8q7/swe-bench-202605@sha256:997efc73fe63e1d5e9ba2124b56c7320d30124eb7b4fe5eb2b8995825823457f
sha256sum "$1" "$here/changed_only_test.go" || exit 20
docker run --pull=never --platform linux/amd64 --rm --network none --cpus=2 --memory=8192m --memory-swap=8192m --pids-limit=512 --security-opt=no-new-privileges \
  --env={HTTP,HTTPS,FTP,ALL,NO}_PROXY= --env={http,https,ftp,all,no}_proxy= \
  --mount "type=bind,src=$(realpath "$1"),dst=/tmp/input.patch,readonly" \
  --mount "type=bind,src=$here/changed_only_test.go,dst=/tmp/changed_only_test.go,readonly" \
  -w /app --entrypoint /bin/bash "$image" -ec '
    test "$(git rev-parse HEAD)" = 1ac64ef1a57a531c2723c59848890b88e816d777
    command -v go
    git reset --hard HEAD
    if test -s /tmp/input.patch; then git apply --index /tmp/input.patch || exit 11; fi
    test ! -e v1/rego/changed_only_test.go
    cp /tmp/changed_only_test.go v1/rego/
    rc=0
    timeout 600 go test -count=1 -tags profile -run "^TestChangedOnly$" -v ./v1/rego >/tmp/check.log 2>&1 || rc=$?
    cat /tmp/check.log
    if test "$rc" = 0 && grep -q "^--- PASS: TestChangedOnly " /tmp/check.log; then exit 0; fi
    if test "$rc" = 1 && grep -q "^--- FAIL: TestChangedOnly " /tmp/check.log && grep -Fq "HasChanges returned false with Changed populated" /tmp/check.log; then exit 10; fi
    case $rc in 1|124) exit 12;; esac
    exit 20
  '
case $? in
  0) echo PASS;;
  10) echo CHANGED_ONLY_FAILED; exit 10;;
  11) echo PATCH_REJECTED; exit 11;;
  12) echo INCOMPLETE_BUILD_OR_TEST; exit 12;;
  *) echo INFRASTRUCTURE_ERROR; exit 20;;
esac
