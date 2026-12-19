#!/bin/sh
printf '%s\n' "$@" >> "$0.args"
case "$1" in
status) printf '%s\n' '{"device_id":"fixed-test-id","current_name":"LynxAir-1234","pending_name":null,"name_requires_reboot":false}' ;;
set-wifi-password)
    [ "$#" -eq 1 ] || exit 2
    cat > "$0.stdin" || exit 1
    if [ -f "$0.reject" ]; then printf '%s\n' 'test password storage failure' >&2; exit 1; fi
    printf '%s\n' '{"ok":true}' ;;
set-name) if [ "$2" = "Reject" ]; then printf '%s\n' 'test name storage failure' >&2; exit 1; fi
printf '%s\n' '{"device_id":"fixed-test-id","current_name":"LynxAir-1234","pending_name":"New Name","name_requires_reboot":true}' ;;
reset-app|request-factory-reset) printf '%s\n' '{"ok":true,"accepted":true}' ;;
*) exit 2 ;;
esac
