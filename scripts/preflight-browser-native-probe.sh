# Runs after Bubblewrap; Chromium attests its own nested PID and seccomp sandbox.
awk() { /usr/bin/mawk "$@"; }
native_controls() {
    check "$(id -u):$(id -g)" "$RUN_AS"
    awk '
        /^Cap(Inh|Prm|Eff|Amb):/ { caps++; if ($2 !~ /^0+$/) exit 1 }
        /^NoNewPrivs:/ { n++; if ($2 != 1) exit 1 }
        END { if (caps!=4 || n!=1) exit 1 }
    ' /proc/self/status
    check "$(tail -n +3 /proc/net/dev | cut -d: -f1 | tr -d ' ')" lo
    check "$(wc -l < /proc/net/route)" 1
    mount_check / ro "" ""
    mount_check /work rw tmpfs "nosuid,nodev,noexec,size=${WORK_KIB}k"
    mount_check /dev/shm rw tmpfs "nosuid,nodev,noexec,size=${SHM_KIB}k"
    check "$(stat -f -c '%b %S' /work)" "$((WORK_KIB / 4)) 4096"
    check "$(stat -f -c '%b %S' /dev/shm)" "$((SHM_KIB / 4)) 4096"
    for path in /usr /dist /ms-playwright/chromium-1248 /node /manifest.json /probe.sh /driver.mjs; do
        mount_check "$path" ro "" ""
    done
    mount_check /sys/fs/cgroup ro cgroup2 ""
    # Reject extra mounts (including recursive binds) before candidate code runs.
    awk '
        $5 !~ /^(\/|\/usr|\/usr\/local|\/etc\/fonts|\/etc\/ld.so.cache|\/proc|\/proc\/(sys|sysrq-trigger|irq|bus)|\/dev|\/dev\/(null|zero|full|random|urandom|tty|pts|shm)|\/work|\/sys\/fs\/cgroup|\/node|\/dist|\/ms-playwright\/chromium-1248|\/manifest.json|\/probe.sh|\/driver.mjs)$/ { exit 1 }
    ' /proc/self/mountinfo
    for path in /home /root /run /var /etc/autofactum; do
        test ! -e "$path" && test ! -L "$path" || return 1
    done
    check "$(cat /sys/fs/cgroup/cpu.max)" "$CPU_MAX"
    check "$(cat /sys/fs/cgroup/memory.max)" "$MEMORY"
    check "$(cat /sys/fs/cgroup/memory.swap.max)" "$SWAP"
    check "$(cat /sys/fs/cgroup/pids.max)" "$PIDS"
    check "$(ulimit -Sv):$(ulimit -Hv)" "$AS_KIB:$AS_KIB"
    check "$(ulimit -Sf):$(ulimit -Hf)" "$FSIZE_KIB:$FSIZE_KIB"
    check "$(ulimit -Sn):$(ulimit -Hn)" "$NOFILE:$NOFILE"
    check "$(ulimit -Sc):$(ulimit -Hc)" '0:0'
}

ulimit -Sv "$AS_KIB"
ulimit -Hv "$AS_KIB"
native_controls
mkdir -m 700 /work/home
export HOME=/work/home TMPDIR=/work
BUILD_MANIFEST=$(cat /manifest.json; printf .)
export BUILD_MANIFEST="${BUILD_MANIFEST%.}"
export BUILD_MANIFEST_SHA256
/node /driver.mjs > /work/driver.log 2>&1
native_controls
awk '
    /^oom / { n++; if ($2 != 0) exit 1 }
    /^oom_kill / { n++; if ($2 != 0) exit 1 }
    END { if (n != 2) exit 1 }
' /sys/fs/cgroup/memory.events
printf 'memory_peak=%s pids_peak=%s\n' "$(cat /sys/fs/cgroup/memory.peak)" "$(cat /sys/fs/cgroup/pids.peak)"
version=$(cat /work/driver.log)
[[ "$version" =~ ^(Headless)?Chrome/[0-9]+([.][0-9]+){3}$ ]]
printf '%s\nbrowser-rendered-v1\n' "$version"
