#!/bin/sh
printf '%s\n' "$@" >> "$0.args"
printf '%s\n' '{"ok":true,"state":"stopped","pid":0,"last_exit":-1,"generation":0,"desired_running":false}'
