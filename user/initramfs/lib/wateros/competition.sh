# The disk can provide its own queue. Fallbacks preserve the two image layouts.
run_queue() {
    if [ -f /newroot/etc/wateros/competition.sh ]; then
        /bin/sh /newroot/etc/wateros/competition.sh
        return $?
    fi
    # Do not infer the preliminary queue after a failed directory read.
    for dir in /glibc /musl; do
        [ ! -d "$dir" ] || /bin/ls -1 "$dir" >/dev/null || return 1
    done
    if [ -f /glibc/cagent_testcode.sh ]; then
        echo "[init] final workload"
        set -- /glibc/cagent_testcode.sh /glibc/buildstorm_testcode.sh
    else
        echo "[init] preliminary workload"
        set -- /glibc/*_testcode.sh /musl/*_testcode.sh
    fi
    count=0
    for program do
        case "$program" in *'/*_testcode.sh') continue ;; esac
        run_program "$program" || return $?
        count=$((count + 1))
    done
    [ "$count" -gt 0 ] || { echo "[init] no test scripts found" >&2; return 1; }
}
