#!/bin/sh
echo "[init] dispatch mode=$WATEROS_MODE root=$WATEROS_ROOT"
. /lib/wateros/shell.sh
. /lib/wateros/competition.sh
if [ "$WATEROS_ROOT" = system ]; then
    # Operator sessions bypass login. Load the same package environment as getty.
    . /etc/profile
    export PATH="/root/.cargo/bin:/usr/local/sbin:/usr/local/bin:$PATH"
else
    export HOME=/root USER=root LOGNAME=root TERM=vt100
    export PATH=/root/.cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
fi
cd /root || exit 1

run_program() {
    echo "[init] program=$1 start"
    (
        case "$WATEROS_ROOT:$1" in
            workload:/glibc/*|workload:/musl/*)
                prefix=${1#/}
                prefix=/${prefix%%/*}
                export LD_LIBRARY_PATH="$prefix/lib"
                export PATH="$prefix/ltp/testcases/bin:$prefix/ltp/testcases/lib:$prefix:$PATH"
                cd "${1%/*}" || exit 1
                if [ "${1##*/}" = unixbench_testcode.sh ] && [ ! -r sort.src ]; then
                    echo "[init] missing input $PWD/sort.src" >&2
                fi
                ;;
        esac
        run_shell "$1"
    )
    result=$?
    echo "[init] program=$1 exit_code=$result"
    return "$result"
}

case "$WATEROS_MODE:$WATEROS_ROOT" in
    run:*) run_program "$WATEROS_SCRIPT" ;;
    auto:workload) run_queue </dev/null ;;
    *)
        run_shell -i
        exec /bin/sh /lib/wateros/rescue.sh
        ;;
esac
result=$?
echo "[init] workload exit_code=$result"
sync
poweroff -f
exec /bin/sh /lib/wateros/rescue.sh
