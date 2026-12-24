#!/bin/sh
# Run inside the actual disposable service envelope, via stdin (no extra bind).
set -eu
test "$(id -u)" != 0
test ! -e /var/run/docker.sock
grep -Eq '^NoNewPrivs:[[:space:]]+1$' /proc/self/status
grep -Eq '^CapEff:[[:space:]]+0+$' /proc/self/status
grep -Eq '^Seccomp:[[:space:]]+2$' /proc/self/status
cd /sys/fs/cgroup
read -r quota period < cpu.max
test "$quota" -gt 0
test "$quota" = "$period"
test "$(cat memory.max)" = 536870912
test "$(cat memory.swap.max)" = 0
test "$(cat pids.max)" = 128
awk '$5 == "/" && $6 ~ /^ro(,|$)/ {found=1} END {exit !found}' /proc/self/mountinfo
awk '$5 == "/tmp" && $6 ~ /(^|,)noexec(,|$)/ && $6 ~ /(^|,)nosuid(,|$)/ && $6 ~ /(^|,)nodev(,|$)/ {found=1} END {exit !found}' /proc/self/mountinfo
test "$(df -Pk /tmp | awk 'NR==2 {print $2}')" = 65536
