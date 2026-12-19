# Keep the kernel class flags and board files local to this machine.
require ${@'ly2872.inc' if d.getVar('MACHINE') == 'ly2872' else ''}
