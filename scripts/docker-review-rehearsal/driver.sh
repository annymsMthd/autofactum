#!/usr/bin/env bash
set -euo pipefail
compose=(docker --host unix:///var/run/docker.sock compose --env-file /dev/null
  -f "$(dirname "$0")/compose.yaml")
mode=$1
shift
case "$mode" in
  worker)
    export REHEARSAL_DATABASE=$1
    export REHEARSAL_CANDIDATE_ROOT=$2
    root=$2
    shift 2
    "${compose[@]}" run --rm -T --no-deps -e "AUTOFACUM_CANDIDATE_ROOT=$root" worker "$@"
    ;;
  service|litellm-service)
    if [[ $mode == litellm-service ]]; then
      unset REHEARSAL_LITELLM_PORT
      compose+=(-f "$(dirname "$0")/litellm-compose.yaml")
    fi
    export REHEARSAL_DATABASE=$1 REHEARSAL_CANDIDATE_ROOT=$2 REHEARSAL_A2A_PORT=$3
    case "$4" in
      start)
        "${compose[@]}" up -d --no-deps --force-recreate --pull never --no-build worker >&2
        "${compose[@]}" exec -T worker sh -s < "$(dirname "$0")/check-runtime.sh"
        "${compose[@]}" exec -T worker sh -ec '
          test ! -S /var/run/docker.sock
          test ! -e /evidence
          test ! -e /decision
          test -z "$(awk '\''$2 == "00000000" { print $2 }'\'' /proc/net/route)"
        '
        if [[ $mode == litellm-service ]]; then
          # Scope readiness to this newly recreated worker, including restart.
          worker_id=$("${compose[@]}" ps -q worker)
          [[ -n $worker_id ]]
          ready='autofactum isolated PR-only worker ready'
          for attempt in {1..20}; do
            if docker --host unix:///var/run/docker.sock logs "$worker_id" 2>/dev/null | grep -Fx "$ready" >/dev/null; then
              break
            fi
            (( attempt < 20 )) || { echo "PR-only readiness not confirmed" >&2; exit 1; }
            sleep 0.5
          done
          "${compose[@]}" exec -T worker sh -ec '
            test ! -e /rehearsal-peers/a2a.sock
            test ! -e "$AUTOFACUM_STATE_DIR/secrets/openclaw-a2a-token"
            test ! -e "$1/litellm-host"
            test "$(stat -c %a /litellm-worker/token)" = 600
            awk '\''$5 == "/litellm-worker/token" && $6 ~ /^ro(,|$)/ {ok=1} END {exit !ok}'\'' /proc/self/mountinfo
          ' sh "$REHEARSAL_ROOT"
        fi
        ;;
      stop) "${compose[@]}" stop -t 2 worker >&2 ;;
      *) exit 2 ;;
    esac
    ;;
  ingress)
    export REHEARSAL_DATABASE=$1 REHEARSAL_RUN=$2 REHEARSAL_CANDIDATE_ROOT=$3
    "${compose[@]}" up -d --pull never --no-build ingress >&2
    addr=$("${compose[@]}" port ingress 8443)
    [[ $addr == 127.0.0.1:* ]]
    decision=$("${compose[@]}" port ingress 8444)
    [[ $decision == 127.0.0.1:* ]]
    printf '%s\n' "$addr" "$decision"
    ;;
  tcp-decision)
    # Probe the actual TCP router from inside its network, not just Nginx.
    export REHEARSAL_DATABASE=$1 REHEARSAL_RUN=$2
    "${compose[@]}" exec -T api bash -ec '
      body=$1
      exec 3<>/dev/tcp/127.0.0.1/3000
      printf "POST /v1/runs/%s/approvals/pr HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nX-Canary-Principal: canary-reviewer\r\nContent-Length: %s\r\nConnection: close\r\n\r\n%s" "$REHEARSAL_RUN" "${#body}" "$body" >&3
      read -r protocol status rest <&3
      test "$status" = 404
      exec 3<>/dev/tcp/127.0.0.1/3000
      printf "GET /v1/runs/%s/approvals/pr/review/%s HTTP/1.1\r\nHost: localhost\r\nX-Canary-Principal: canary-reviewer\r\nConnection: close\r\n\r\n" "$REHEARSAL_RUN" "$2" >&3
      read -r protocol status rest <&3
      test "$status" = 404
    ' bash "$3" "$4"
    ;;
  api)
    export REHEARSAL_DATABASE=$1 REHEARSAL_RUN=$2
    run=$2
    artifact=$3
    digest=$4
    # Check the same running API and ingress that handled the decision.
    # Reapplying Compose could replace the API and its private listener.
    "${compose[@]}" exec -T api sh -s < "$(dirname "$0")/check-runtime.sh"
    "${compose[@]}" exec -T ingress sh -s < "$(dirname "$0")/check-runtime.sh"
    "${compose[@]}" exec -T ingress awk '$5 == "/decision" && $6 ~ /^ro(,|$)/ {ok=1} END {exit !ok}' /proc/self/mountinfo
    addr=$("${compose[@]}" port ingress 8443)
    [[ $addr == 127.0.0.1:* ]]
    "${compose[@]}" exec -T api sh -ec '
      test "$(stat -c %a /decision/review.sock)" = 600
      test ! -e /evidence/intake
      test ! -S /var/run/docker.sock
      test ! -e "$REHEARSAL_CANDIDATE_ROOT/secrets/openclaw-a2a-token"
      test ! -e "$REHEARSAL_CANDIDATE_ROOT/secrets/github-app.pem"
      test "$(stat -c %a /evidence)" = 700
      for mount in /evidence /evidence/published "$3/private" "$3/evidence"; do
        awk -v mount="$mount" '\''$5 == mount && $6 ~ /^ro(,|$)/ { found=1 } END { exit !found }'\'' /proc/self/mountinfo
      done
      test "$(sha256sum "/evidence/published/$1/$2" | cut -d" " -f1)" = "$2"
    ' sh "$artifact" "$digest" "$REHEARSAL_ROOT"
    python3 "$(dirname "$0")/verify-https.py" "$addr" "$run" "$digest" "$5" "$REHEARSAL_DATABASE" "${compose[@]}"
    # This is the last probe. Close the API's pool before SQLx drops the
    # fixture database; full project teardown is still owned by the launcher.
    "${compose[@]}" stop -t 2 ingress api >&2
    ;;
  *)
    echo "expected worker, service, ingress, tcp-decision or api" >&2
    exit 2
    ;;
esac
