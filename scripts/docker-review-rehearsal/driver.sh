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
  service)
    export REHEARSAL_DATABASE=$1 REHEARSAL_CANDIDATE_ROOT=$2 REHEARSAL_A2A_PORT=$3
    case "$4" in
      start)
        "${compose[@]}" up -d --no-deps --force-recreate --pull never --no-build worker >&2
        "${compose[@]}" exec -T worker sh -s < "$(dirname "$0")/check-runtime.sh"
        "${compose[@]}" exec -T worker sh -ec '
          test ! -S /var/run/docker.sock
          test ! -e /evidence
          test -z "$(awk '\''$2 == "00000000" { print $2 }'\'' /proc/net/route)"
        '
        ;;
      stop) "${compose[@]}" stop -t 2 worker >&2 ;;
      *) exit 2 ;;
    esac
    ;;
  ingress)
    export REHEARSAL_DATABASE=$1
    "${compose[@]}" up -d --pull never --no-build ingress >&2
    addr=$("${compose[@]}" port ingress 8443)
    [[ $addr == 127.0.0.1:* ]]
    printf '%s\n' "$addr"
    ;;
  api)
    export REHEARSAL_DATABASE=$1
    run=$2
    artifact=$3
    digest=$4
    "${compose[@]}" up -d --pull never --no-build ingress >&2
    "${compose[@]}" exec -T api sh -s < "$(dirname "$0")/check-runtime.sh"
    "${compose[@]}" exec -T ingress sh -s < "$(dirname "$0")/check-runtime.sh"
    addr=$("${compose[@]}" port ingress 8443)
    [[ $addr == 127.0.0.1:* ]]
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
    python3 "$(dirname "$0")/verify-https.py" "$addr" "$run" "$digest" "$5" "$REHEARSAL_DATABASE" "${compose[@]}"
    ;;
  *)
    echo "expected worker, service, ingress or api" >&2
    exit 2
    ;;
esac
