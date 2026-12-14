# Shared USB lifecycle operations. Callers supply paths to FunctionFS and configfs.

usb_log() {
    printf 'p2l-adb: %s\n' "$*" >&2
    if [ -w /dev/kmsg ]; then
        printf '<6>p2l-adb: %s\n' "$*" > /dev/kmsg
    fi
}

usb_wait_for_descriptors() {
    local ffs=$1 pid=$2 timeout=$3 elapsed=0
    while [ "$elapsed" -lt "$timeout" ]; do
        if ! kill -0 "$pid" 2>/dev/null; then
            usb_log "adbd pid $pid exited before FunctionFS descriptors were ready"
            return 1
        fi
        # FunctionFS creates bulk endpoints only after descriptors AND strings.
        if [ -e "$ffs/ep1" ] && [ -e "$ffs/ep2" ]; then
            return 0
        fi
        sleep 1
        elapsed=$((elapsed + 1))
    done
    usb_log "FunctionFS descriptors not ready after ${timeout}s at $ffs (adbd pid $pid)"
    return 1
}

usb_find_udc() {
    local root=$1 timeout=$2 elapsed=0 device
    while [ "$elapsed" -lt "$timeout" ]; do
        for device in "$root"/*; do
            if [ -e "$device" ]; then
                printf '%s\n' "${device##*/}"
                return 0
            fi
        done
        sleep 1
        elapsed=$((elapsed + 1))
    done
    usb_log "no USB device controller at $root after ${timeout}s"
    return 1
}

usb_unbind() {
    local udc_file=$1
    if [ -f "$udc_file" ] && [ -n "$(cat "$udc_file")" ]; then
        if printf '\n' > "$udc_file"; then
            usb_log "gadget unbound"
        else
            usb_log "failed to unbind gadget at $udc_file"
            return 1
        fi
    fi
}

usb_acm_recovery() {
    local gadget=$1 udc=$2 config=$1/configs/c.1
    usb_unbind "$gadget/UDC"
    for function in ffs.adb accessory.gs2; do
        if [ -L "$config/$function" ]; then rm "$config/$function"; fi
    done
    if [ ! -L "$config/acm.usb0" ]; then
        ln -s "$gadget/functions/acm.usb0" "$config/acm.usb0"
    fi
    printf '0x1d6b\n' > "$gadget/idVendor"
    printf '0x0104\n' > "$gadget/idProduct"
    printf '0xef\n' > "$gadget/bDeviceClass"
    printf '0x02\n' > "$gadget/bDeviceSubClass"
    printf '0x01\n' > "$gadget/bDeviceProtocol"
    if printf '%s\n' "$udc" > "$gadget/UDC"; then
        usb_log "ACM-only USB recovery bound to $udc; shell on ttyGS0"
    else
        usb_log "failed to bind ACM-only USB recovery to $udc"
        return 1
    fi
}

usb_stop_manager() {
    local elapsed=0 status
    if [ -z "$MANAGER_PID" ]; then return 0; fi
    if kill -0 "$MANAGER_PID" 2>/dev/null; then
        if ! kill "$MANAGER_PID"; then usb_log "failed to signal USB manager $MANAGER_PID"; fi
        while kill -0 "$MANAGER_PID" 2>/dev/null && [ "$elapsed" -lt 2 ]; do
            sleep 1
            elapsed=$((elapsed + 1))
        done
        if kill -0 "$MANAGER_PID" 2>/dev/null; then
            usb_log "USB manager $MANAGER_PID did not stop in 2s; terminating it before ACM recovery"
            if ! kill -KILL "$MANAGER_PID"; then usb_log "failed to terminate USB manager $MANAGER_PID"; fi
        fi
    fi
    if wait "$MANAGER_PID"; then status=0; else status=$?; fi
    usb_log "USB manager $MANAGER_PID reaped (status $status)"
    MANAGER_PID=
}

usb_stop_adbd() {
    local status
    if [ -n "$ADBD_PID" ]; then
        if kill -0 "$ADBD_PID" 2>/dev/null; then
            if kill "$ADBD_PID"; then
                usb_log "stopping adbd pid $ADBD_PID"
            else
                usb_log "failed to send SIGTERM to adbd pid $ADBD_PID"
            fi
        fi
        if wait "$ADBD_PID"; then status=0; else status=$?; fi
        usb_log "adbd pid $ADBD_PID reaped (status $status)"
        ADBD_PID=
    fi
}

usb_adb_session() {
    local udc_file=$1 ffs=$2 udc=$3 timeout=$4 daemon=$5 manager=$6 ready=$7 status elapsed=0
    "$daemon" &
    ADBD_PID=$!
    usb_log "started adbd pid $ADBD_PID; waiting for FunctionFS descriptors"
    if ! usb_wait_for_descriptors "$ffs" "$ADBD_PID" "$timeout"; then
        usb_stop_adbd
        return 1
    fi
    # The manager opens its netlink listener before it binds the gadget.
    # A car can therefore issue AOA START immediately after enumeration.
    P2L_UDC="$udc" "$manager" --run &
    MANAGER_PID=$!
    while [ "$elapsed" -lt 5 ] && kill -0 "$MANAGER_PID" 2>/dev/null; do
        if [ "$(cat "$udc_file")" = "$udc" ]; then break; fi
        sleep 1
        elapsed=$((elapsed + 1))
    done
    if ! kill -0 "$MANAGER_PID" 2>/dev/null || [ "$(cat "$udc_file")" != "$udc" ]; then
        usb_log "USB manager failed to bind gadget to $udc at $udc_file"
        usb_stop_manager
        usb_stop_adbd
        return 1
    fi
    usb_log "FunctionFS ready; manager bound gadget to $udc"
    if ! "$ready"; then
        usb_log "boot readiness operation failed after gadget bind"
        usb_stop_manager
        usb_stop_adbd
        return 1
    fi
    while kill -0 "$ADBD_PID" 2>/dev/null && kill -0 "$MANAGER_PID" 2>/dev/null; do sleep 1; done
    if ! kill -0 "$ADBD_PID" 2>/dev/null; then
        if wait "$ADBD_PID"; then status=0; else status=$?; fi
        usb_log "adbd pid $ADBD_PID exited (status $status); disconnecting gadget"
        ADBD_PID=
    else
        usb_log "USB manager exited while adbd was running; switching to ACM recovery"
    fi
    usb_stop_manager
    usb_stop_adbd
    usb_unbind "$udc_file"
    return 1
}
