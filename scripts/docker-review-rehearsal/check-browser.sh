#!/bin/sh
set -eu
test "$(id -u)" != 0
test ! -S /var/run/docker.sock
test ! -e /evidence
test "$(ls /sys/class/net | sort | tr '\n' ' ')" = 'eth0 lo '
# Only the dedicated internal edge is routable, never a default gateway.
awk 'NR>1 && $2=="00000000" { exit 1 }' /proc/net/route
awk '$1 ~ /^0+$/ && $2=="00" && $10=="eth0" { exit 1 }' /proc/net/ipv6_route
awk '
    /^Cap(Inh|Prm|Eff|Bnd|Amb):/ { caps++; if ($2 !~ /^0+$/) exit 1 }
    /^NoNewPrivs:/ { n++; if ($2 != 1) exit 1 }
    /^Seccomp:/ { s++; if ($2 != 2) exit 1 }
    END { if (caps!=5 || n!=1 || s!=1) exit 1 }
' /proc/self/status
test "$(cat /sys/fs/cgroup/cpu.max)" = '200000 100000'
test "$(cat /sys/fs/cgroup/memory.max)" = 1073741824
test "$(cat /sys/fs/cgroup/memory.swap.max)" = 0
test "$(cat /sys/fs/cgroup/pids.max)" = 192
awk '
    $5 == "/" && $6 ~ /^ro(,|$)/ { root=1 }
    $5 == "/fixture" && $6 ~ /^ro(,|$)/ { fixture=1 }
    $5 == "/work" && $6 ~ /nosuid/ && $6 ~ /nodev/ { work=1 }
    END { exit !(root && fixture && work) }
' /proc/self/mountinfo
umask 077
ulimit -c 0
ulimit -n 1024
exec env -i PATH=/usr/bin:/bin TMPDIR=/work timeout --kill-after=5s 100s node /fixture/verify-browser.mjs
