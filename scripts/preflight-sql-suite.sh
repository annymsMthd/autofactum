#!/bin/bash
set -euo pipefail
umask 077
mkdir -p /work/source /work/cargo /work/home
cp -a /trusted/. /work/source/
chmod -R u+w /work/source
# Only verified candidate SQL is admitted to the trusted build.
rm -rf /work/source/crates/storage/migrations
mkdir /work/source/crates/storage/migrations
cp -- /migrations/*.sql /work/source/crates/storage/migrations/
/usr/bin/git -C /work/source init --quiet --initial-branch=validation
/usr/bin/git -C /work/source fetch --quiet /trusted-history.bundle HEAD
/usr/bin/git -C /work/source reset --quiet --mixed FETCH_HEAD
ln -s /registry /work/cargo/registry
export HOME=/work/home CARGO_HOME=/work/cargo CARGO_NET_OFFLINE=true CARGO_TERM_COLOR=never CARGO_BUILD_JOBS=1
export CARGO_TARGET_DIR=/work/target RUSTC=/toolchain/bin/rustc RUSTDOC=/toolchain/bin/rustdoc
export RUSTFMT=/toolchain/bin/rustfmt RUSTC_WRAPPER= CC=/usr/bin/gcc AR=/usr/bin/ar
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=/usr/bin/gcc
export PATH=/toolchain/bin:/usr/bin:/bin
export DATABASE_URL='postgresql://sql_validator:sql_validator@localhost/autofactum_test?host=/postgres'
report_metrics() {
  printf 'AUTOFACUM_METRIC memory_peak_bytes=%s\n' "$(cat /sys/fs/cgroup/memory.peak)"
  printf 'AUTOFACUM_METRIC pids_peak=%s\n' "$(cat /sys/fs/cgroup/pids.peak)"
  awk '/^nr_throttled / {printf "AUTOFACUM_METRIC cpu_throttled=%s\n", $2}' /sys/fs/cgroup/cpu.stat
  awk '/^oom_kill / {printf "AUTOFACUM_METRIC oom_kill=%s\n", $2}' /sys/fs/cgroup/memory.events
}
trap report_metrics EXIT
cd /work/source
/toolchain/bin/cargo test --offline --locked -p autofactum-storage --test default_factory_ownership -- --test-threads=1
/toolchain/bin/cargo test --offline --locked -p autofactum-storage --test ownership_migration_failures -- --test-threads=1
