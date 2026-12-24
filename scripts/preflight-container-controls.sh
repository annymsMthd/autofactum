# Trusted fixture only, passed as the script argument to Bash in the pinned image.
set -euo pipefail
check() { test "$1" = "$2"; }
mount_check() {
    awk -v path="$1" -v mode="$2" -v fs="$3" -v opts="$4" '
        $5 == path {
            n++
            if (index("," $6 ",", "," mode ",") == 0) exit 1
            for (i=7; i<=NF && $i!="-"; i++);
            if (fs != "" && $(i+1) != fs) exit 1
            len = split(opts, requested, ",")
            for (j=1; j<=len; j++)
                if (index("," $6 "," $(i+3) ",", "," requested[j] ",")==0) exit 1
        }
        END { if (n != 1) exit 1 }
    ' /proc/self/mountinfo
}
limits() {
    check "$(cat /proc/self/cgroup)" '0::/'
    check "$(stat -f -c %T /sys/fs/cgroup)" cgroup2fs
    check "$(cat /sys/fs/cgroup/cpu.max)" "$CPU_MAX"
    check "$(cat /sys/fs/cgroup/memory.max)" "$MEMORY"
    check "$(cat /sys/fs/cgroup/memory.swap.max)" "$SWAP"
    check "$(cat /sys/fs/cgroup/pids.max)" "$PIDS"
    check "$(ulimit -Sv):$(ulimit -Hv)" "$AS_KIB:$AS_KIB"
    check "$(ulimit -Sf):$(ulimit -Hf)" "$FSIZE_KIB:$FSIZE_KIB"
    check "$(ulimit -Sn):$(ulimit -Hn)" "$NOFILE:$NOFILE"
    check "$(ulimit -Sc):$(ulimit -Hc)" '0:0'
}
