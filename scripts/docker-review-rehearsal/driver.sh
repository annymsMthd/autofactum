#!/usr/bin/env bash
set -euo pipefail
compose=(docker --host unix:///var/run/docker.sock compose --env-file /dev/null
  -f "$(dirname "$0")/compose.yaml")
mode=$1
shift
case "$mode" in
  worker)
    export REHEARSAL_DATABASE=$1
    root=$2
    shift 2
    "${compose[@]}" run --rm -T --no-deps -e "AUTOFACUM_CANDIDATE_ROOT=$root" worker "$@"
    ;;
  api)
    export REHEARSAL_DATABASE=$1
    run=$2
    artifact=$3
    digest=$4
    "${compose[@]}" up -d --no-build api >&2
    "${compose[@]}" exec -T api sh -s < "$(dirname "$0")/check-runtime.sh"
    addr=$("${compose[@]}" port api 3000)
    [[ $addr == 127.0.0.1:* ]]
    curl --noproxy '*' --fail --silent --show-error --retry 20 --retry-connrefused \
      --retry-delay 1 --max-time 5 "http://$addr/health" >/dev/null
    # Integration readiness intentionally cannot be green with simulated
    # credentials. Prove connectivity to the actual fixture Run separately.
    curl --noproxy '*' --fail --silent --show-error --max-time 5 \
      "http://$addr/v1/runs/$run" |
      python3 -c 'import json, sys; payload = json.load(sys.stdin); assert payload["id"] == sys.argv[1] and payload["status"] == "succeeded"' "$run"
    "${compose[@]}" exec -T api sh -ec '
      test ! -e /evidence/intake
      test ! -e "$3/private"
      test ! -S /var/run/docker.sock
      test "$(stat -c %a /evidence)" = 700
      for mount in /evidence /evidence/published; do
        awk -v mount="$mount" '\''$5 == mount && $6 ~ /^ro(,|$)/ { found=1 } END { exit !found }'\'' /proc/self/mountinfo
      done
      test "$(sha256sum "/evidence/published/$1/$2" | cut -d" " -f1)" = "$2"
    ' sh "$artifact" "$digest" "$REHEARSAL_ROOT"
    for route in "review-evidence" "review-evidence/review.png" "review-evidence/80/$5/review.png"; do
      headers=$(curl --noproxy '*' --silent --show-error --max-time 5 -D - -o /dev/null \
        "http://$addr/v1/runs/$run/$route")
      grep -Eq '^HTTP/[^ ]+ 404 ' <<< "$headers"
      grep -Eiq '^cache-control: private, no-store' <<< "$headers"
    done
    ;;
  *)
    echo "expected worker or api" >&2
    exit 2
    ;;
esac
