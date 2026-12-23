# p2l-device

Small Linux C helper for system identity, next-boot names and Wi-Fi passwords, and two scoped
reset operations. It does not modify CatPlay, iAP2 or mDNS identity, create SSH
keys, format flash, or reboot the board.

Build with the target C compiler:

```sh
cc -std=c11 -Wall -Wextra -Werror -Os p2l_device.c -o p2l-device
```

Install as `/usr/sbin/p2l-device`; the app owner must be `/usr/sbin/p2l-app`.
There are no runtime dependencies beyond libc and Linux interfaces. `P2L_ROOT`
is a compile-time literal prefix for fixture builds. Production builds leave it
unset. `P2L_TEST_FACTORY_MAC` replaces the ioctl with a fixture-only
`P2L_ROOT/factory-mac` file; never define it in the image build.

## Boot integration

1. Create `/run/p2l` and mount persistent storage. Mark a successful mount with
   `/run/p2l/persist-ready` before starting services that use business state.
2. Run `p2l-device early-init` before Bluetooth, app or diagnostic writers start.
   It also works before persist is available; run it again after mounting persist
   to establish durable identity and consume any queued reset. Persistent storage
   failure must not prevent ADB identity recovery.
3. Use `p2l-device serial` for ADB serial and `p2l-device hostname` for the Linux
   hostname. These commands only read SID; they need neither `/run` nor persist
   nor Wi-Fi. `early-init` also writes `/run/p2l/serial` and `/run/p2l/hostname`
   without trailing newlines. The parent boot scripts apply the Linux hostname.
4. After bringing up the factory Wi-Fi device, run `p2l-device network-init`.
   `/etc/p2l/board.conf` must contain exactly one unquoted `P2L_WIFI_IFACE`
   assignment, for example `P2L_WIFI_IFACE=wlan0`. Allowed interface characters
   are ASCII letters, digits, `_`, `-`, and `.`, with length 1 through
   `IFNAMSIZ - 1`.
5. Start AP/application services only after `network-init` succeeds and
   `/run/p2l/network-ready` exists. Install `/etc/p2l/hostapd.conf` and
   `/etc/catplay/catplay.conf` as symlinks to the matching `/run/p2l` files.

The kernel must expose exactly one
`/sys/bus/nvmem/devices/sunxi-sid*/nvmem`. The helper reads only its first 16 bytes,
rejects zero/ff SID, and formats four little-endian 32-bit words in offset order.
`device_id` is the resulting 32 lowercase hex characters. The serial is
`LynxAir-<32 uppercase SID characters>`; hostname is
`lynxair-<32 lowercase SID characters>`. There is no generic fallback.

When persist is ready, `/persist/system` has mode 0700. Its `device-id` and
`machine-id` files contain the exact 32 lowercase SID characters without a
newline, mode 0600. Existing values must agree with hardware; a mismatch is fatal.
The parent owns D-Bus machine-id links and SSH host key generation/storage.

The Wi-Fi driver must implement `ETHTOOL_GPERMADDR`. The helper reads the
permanent address rather than deriving identity from the current interface
address. Zero, ff, multicast and locally administered permanent MACs fail
network initialization; SID-based identity remains available. Normally, the
default name is `LynxAir-` followed by the last four permanent MAC hex digits
in uppercase.

AIC8800D80's SDIO driver reports `88:00:33:77:xx:xx` as `ETHTOOL_GPERMADDR`
even when it generates the last two bytes randomly. When that prefix is
reported, `p2l-device` retains the reported address in `factory_mac`
(`/run/p2l/factory-mac`) for diagnostics, derives a deterministic locally
administered unicast address `02:<last 5 bytes of public SID>` and default name
`LynxAir-<last 4 uppercase SID hex digits>`, and during `network-init` checks
and sets the Wi-Fi interface address via `SIOCGIFHWADDR`/`SIOCSIFHWADDR` (or
writes `/run/p2l/test-wlan-address` in `P2L_TEST_FACTORY_MAC` fixture builds).

## Config and name semantics

Parent-installed immutable templates are:

* `/usr/share/p2l/hostapd.conf.in`: exactly one `__P2L_SSID_HEX__`, placed after
  `ssid2=`. Its replacement is the full ASCII name encoded as uppercase hex.
* `/usr/share/p2l/catplay.conf.in`: exactly two
  `__P2L_DEVICE_NAME_JSON__` tokens, for `bluetooth.name` and `wifi_network.ssid`.
  Their replacement is a JSON string including quotes, also valid TOML for the
  accepted printable ASCII names.

`set-wifi-password` reads 8–63 printable ASCII bytes from stdin without a newline.
At least one byte must be a non-space. The helper requires persist-ready, saves
the exact bytes in `/persist/system/wifi-password` (mode 0600) and returns
`{"ok":true}`. The password is never included in status. At boot, `early-init`
snapshots the saved value in `/run/p2l/boot-wifi-password`. Only this snapshot
overrides `wpa_passphrase` and `wifi_network.password` during `network-init`.
Without it both templates keep their original passwords.

All other template content is copied unchanged. Both templates are loaded and
their counts checked before either live config is replaced. Each output is a
separate atomic fsync/rename operation, mode 0600. Readiness is removed before
network input validation and written last, after both configs, factory MAC,
current name and JSON status. A failure between output renames can leave a mix of
old/new files, with no readiness marker; services must respect the startup gate.
`network-init` is a boot operation, not a runtime rename operation.

`set-name NAME` accepts exactly 1..32 printable ASCII bytes with at least one
non-space byte. Leading/trailing spaces, quotes, backslashes, `$` and `#` are
preserved. It requires persist-ready and atomically saves only
`/persist/system/device-name`, then returns status. It does not regenerate
configs or replace `/run/p2l/current-name`.

`status`, `early-init` and `set-name` output one JSON object and atomically update
`/run/p2l/device.json`. Fields are `device_id`, `serial`, `hostname`, `factory_mac`,
`default_name`, `current_name`, `pending_name`, and `name_requires_reboot`.
Unavailable MAC/default/current names are JSON null. Pending is the saved name
(or hardware default when no saved name exists) when it differs from the current
name or current is unavailable. Otherwise pending is null and reboot is false.
Early status can report a saved pending name even while radio data is unavailable.
Factory MAC/current name come from this boot's `/run/p2l` records, so saving a new
name cannot change the reported applied value.

All state-changing commands and status share `/run/p2l/device.lock`; serial and
hostname are independent read-only SID operations. Persistent writes and live
output files use mode 0600, fsync, rename and directory fsync. External I/O,
validation and command failures produce contextual stderr and a nonzero exit.

## Reset operations

`request-factory-reset` requires persist-ready, durably creates
`/persist/system/factory-reset`, and returns
`{"ok":true,"factory_reset_pending":true}`. The caller acknowledges its request
before requesting reboot itself. On the next `early-init`, before services start,
the helper removes only:

* contents of `/persist/p2l`, `/persist/bluetooth`, `/persist/diagnostics`;
* `/persist/system/device-name`, `/persist/system/wifi-password` and temporary
  password files left by interrupted writes.

Directory traversal uses no-follow directory descriptors. Symlinks, including a
symlink at an allowlisted root, are unlinked without visiting their targets.
Other `/persist/system` entries, SSH keys, identity, machine-id, factory/auth/
calibration/firmware materials outside those three data directories remain.
The marker is removed and synced only after every deletion succeeds. A failed
reset keeps the marker and exits nonzero so the parent can block business startup.

`reset-app` requires persist-ready, directly executes `p2l-app stop`, then polls
`p2l-app status` every 100 ms until its JSON pid is zero, with a ten-second stop
deadline. It unlinks only `/persist/p2l/carlife.toml`, syncs its directory, then
directly executes `p2l-app start`. Missing config/directory is accepted. A symlink
in place of the app directory is rejected. It preserves names, pairing and logs;
there is no shell and no second app start from the caller. Each owner reply must
contain `"ok":true`; rejected or failed commands stop the operation. Stop timeout
preserves the config and leaves the app stopped/stopping. A later start failure
reports failure after the config was removed. Success returns
`{"ok":true,"app_reset":true}`. The app owner itself bounds each control response.

## Host tests

Run on Linux with GCC and Python 3.11+ (test tools only):

```sh
python3 tests/test_device.py
```

The suite compiles production and fixture variants with
`-std=c11 -Wall -Wextra -Werror -O2`, and creates a unique temporary fixture root.
It does not access real SID, Wi-Fi, ADB, USB or flash. Its separate mock app is
compiled into that root. It covers endian/invalid/ambiguous SID, immutable identity,
name and Wi-Fi password validation and reboot lifecycle, AIC `88:00:33:77:`
SID-derived AP identity fallback, JSON/TOML/SSID escaping, template failures,
factory reset preservation and symlink boundaries, reset-app ordering/failure/
timeout, and concurrent CLI status publication. Hardware validation belongs to
the parent session.

A Wi-Fi service restart regenerates the same boot's applied name. Pending user
changes apply only after reboot. Base recovery images without the business marker
can generate the hardware default in RAM without persist; saving a custom name
still requires persistent state. Business images require persist before networking.

Early init snapshots the desired name before system services start. Saving through
USB Web while radio startup is delayed also waits until the next boot; first radio
initialization never consumes a name saved later in the same boot.
