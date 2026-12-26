# Sourced by /init. Keep the same PID when handing control to the disk init.
. /etc/init.d/mount.sh
mount_virtual_filesystems || return 1
mount_root || return 1

if [ "$WATEROS_ROOT" = disk ] && [ "$WATEROS_MODE" = auto ]; then
    echo "[init] switching root to $WATEROS_DEVICE"
    exec /sbin/switch_root /newroot /sbin/init
fi

# BusyBox init reaps adopted children while the operator or test script runs.
export WATEROS_ROOT WATEROS_DEVICE
exec /sbin/init
