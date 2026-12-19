# RTL8733BS v5.15.17-113 offline candidate

> Historical Linux 7.2 driver comparison. The commands and patch paths below refer to the old build. For the current upstream Yocto recipes see the [LY2872 build instructions](../README.md).

This candidate is isolated from the installed box and the delivered Yocto/NOR artifacts. No device access, driver load, service restart, kernel rebuild, commit, push or PR was performed. Hardware acceptance remains with the parent session. The worktree baseline is `4061aef83222ecd1d71427f6e85d8eca43ec0686`.

This baseline excludes the parent's later `MD_INFO sdk_int=0` application identity fix and its regression test. The parent will integrate that application change separately; this candidate does not change `Carlife/app/src/carlife.rs` or its tests.

## Fixed inputs

- Firmware recipe: `catplay-labs/catplay-firmware`, `bd33f3286a7bac6b2569d331441332ccf3201f54`, `meta-carplay/recipes-radio/drivers/rtl8733bs_git.bb`.
- Driver: `smp79/rtl8733BS_WiFi_linux_v5.15.17-113`, branch `ce`, revision `6b522b308fb7482cb43be290d639cfdf2bfd1838`.
- Driver archive SHA256: `af2d4a5d349b3890cdcad259bde6c791841c33708b4391ff19be7483454ff655`. The existing host `gh` download was copied into this worktree's ignored `build/src/` directory. The recipe and its compatibility patch were independently read with host `gh api` at the firmware revision above; copies are in `build/rtl8733bs-recipe.bb` and `build/rtl8733bs-official-compat.patch`.
- Driver version: `v5.15.17-113-g1924716b3.20250521_COEX20241204-390f`.
- Kernel remains `7.2.7-v851s-p5`; its archive, config and patches are unchanged. The original prepared tree is mounted read-only.
- Container image: `p2l-yocto:bookworm`, image ID `sha256:5e3daf5f6ed25c09ddcd1002de5a1fdc3bc33176b725eee6dace278b2bc94888`.
- Compiler: existing Yocto `arm-oe-linux-musleabi-gcc` 15.3.0. The kernel was built with Debian GCC 12.2.0, so Kbuild reports that compiler difference. External-module MODPOST succeeds against the prepared kernel's `Module.symvers`; load/runtime behavior is pending hardware acceptance.
- ARM mode is unchanged. No `-mthumb`, kernel configuration migration, UPX, file cleanup or feature removal was introduced to gain capacity.

`../build/rtl8733bs-build-input-hashes.txt` records hashes of the prepared kernel config, symbol table, release file, compiler, assembler, mkfs and LZ4 library. `p2l-sources.lock.json` pins the new driver while preserving every other source input.

## Patch mapping

The replacement patch is `patches-rtl8733bs/0001-rtl8733bs-adapt-v5.15.17-113-to-linux-7.2.patch`. It applies to the fixed new archive with `patch --batch --fuzz=0 -p1`. Sources remain external; their existing license notices are preserved.

| Area | Decision and reason |
| --- | --- |
| Kbuild | Retain the external-module source fallback and `ccflags-y`; remove the legacy include-path rewrite that interferes with Linux 7.x. |
| Crypto | Rename the vendor `hmac_sha256` declaration/definition to avoid the kernel crypto helper name collision. |
| Removed `strncpy` | Use `strscpy` for bounded strings in cfg80211, WEXT and interface names. Use `_rtw_memcpy` for fixed-width RF parser fields, qualified substrings and firmware trace bytes. No global `strncpy` macro changes raw-byte semantics. |
| MLD layout | Enable the existing vendor MLD field adaptations for the fixed mainline kernel. |
| Timers | Map the removed timer names to `timer_container_of`, `timer_delete_sync` and `timer_delete`. |
| cfg80211 ops | Adapt radio/link parameters, monitor-channel callback, wireless-device key/station callbacks and remain-on-channel receive address. Keep the vendor implementations behind ABI shims. No incompatible-pointer warning suppression is added. |
| Station notifications | Pass `wireless_dev` to association/disassociation notifications. |
| ECSA/DFS | Remove obsolete puncturing arguments, pass link 0 to CAC events, and read the actual `links[0].cac_started` field. This is a non-MLO driver. |
| Namespace import | Quote the namespace string for the current `MODULE_IMPORT_NS` API. |
| WPA2 profile | Retain the existing P2L policy of not advertising SAE; no new WPA3 acceptance claim. |
| 5 GHz TIM | Omit the old beacon hunk. New upstream already finds the optional DS Parameter Set and advances only when present, preserving following RSN data on 5 GHz. |
| NAPI/proc/strlcpy/random/thread exit | Omit the corresponding old hunks: the new source already handles the current APIs. |
| Regulatory flag | Omit the old stale-kickoff hunk: new upstream already excludes the removed flag on current kernels. Preserve its newer regulatory tables and country handling. |
| Country ioctl | Retain explicit `-DCONFIG_RTW_IOCTL_SET_COUNTRY` in the build command. Actual object flags and defined `rtw_set_country`/`rtw_set_country_cmd` symbols were checked. |
| SDIO | Retain vendor device IDs `024c:b733` and `024c:b73a`, native MMC/SDIO path and platform behavior. No Tina attach, private reset or controller takeover code. |
| BT coexistence / firmware | Retain new vendor coexistence code and embedded NIC firmware. Both are present in the linked KO. H5 serdev and system-service ownership remain unchanged. |
| Concurrent mode | Do not add the official recipe's `CONFIG_CONCURRENT_MODE`: P2L uses a single AP. The actual object flags confirm it is absent. AP, P2P, MP and proc diagnostics remain enabled. |
| New default settings | Preserve upstream `CONFIG_RTW_DEBUG=n` and `CONFIG_POWER_SAVING=n`; do not attribute all size change to either setting. |
| V821 bring-up additions | Do not copy speculative zero-band guards or extra bring-up logs from the official compatibility patch. P2L's default `WIRELESS_MODE_MAX=0x3f` retains both supported bands. |

## Reproduction

All commands run from this worktree. The parent repository is only read through the baseline bind mount. The named Yocto volume is mounted at its original absolute path with `readonly`; the existing builder container is not used or changed.

```sh
docker run -d --name p2l-rtl8733bs-candidate \
  --mount type=volume,src=p2l-yocto-output,dst=/yocto,readonly \
  --mount type=bind,src="$PWD",dst=/candidate \
  --mount "type=bind,src=$PWD/Carlife/platform/out/yocto-carlife-ly2872,dst=/baseline,readonly" \
  p2l-yocto:bookworm sleep infinity
```

The Yocto GCC component's assembler link expects a merged sysroot. Create two links only inside the candidate build directory so GCC does not accidentally select the container's AArch64 assembler:

```sh
docker exec p2l-rtl8733bs-candidate sh -c '
set -eu
mkdir -p /candidate/Carlife/platform/build/toolchain-bin
ln -s /yocto/ly2872/tmp/sysroots-components/aarch64/binutils-cross-arm/usr/bin/arm-oe-linux-musleabi/arm-oe-linux-musleabi-as /candidate/Carlife/platform/build/toolchain-bin/as
ln -s /yocto/ly2872/tmp/sysroots-components/aarch64/binutils-cross-arm/usr/bin/arm-oe-linux-musleabi/arm-oe-linux-musleabi-ld /candidate/Carlife/platform/build/toolchain-bin/ld
'
```

Clean build (use a fresh output directory; the source marker rejects changed input hashes):

```sh
docker exec p2l-rtl8733bs-candidate sh -c '
set -eu
export SOURCE_DATE_EPOCH=1302044400
export PATH=/yocto/ly2872/tmp/sysroots-components/aarch64/gcc-cross-arm/usr/bin/arm-oe-linux-musleabi:/yocto/ly2872/tmp/sysroots-components/aarch64/binutils-cross-arm/usr/bin/arm-oe-linux-musleabi:/yocto/ly2872/tmp/sysroots-components/aarch64/kmod-native/sbin:$PATH
export COMPILER_PATH=/candidate/Carlife/platform/build/toolchain-bin
export LD_LIBRARY_PATH=/yocto/ly2872/tmp/sysroots-components/aarch64/kmod-native/usr/lib
python3 /candidate/Carlife/platform/scripts/p2l-yocto-kernel.py \
  --prepared-kernel /yocto/kernel-ly2872/linux \
  --output /candidate/Carlife/platform/build/rtl8733bs-fixed \
  --cross-compile arm-oe-linux-musleabi- --jobs 2
'
```

The script runs `make ARCH=arm CROSS_COMPILE=arm-oe-linux-musleabi- KSRC=/yocto/kernel-ly2872/linux KVER=7.2.7-v851s-p5 CONFIG_PLATFORM_I386_PC=n CONFIG_RTL8733BS=m CONFIG_BR_EXT=n USER_EXTRA_CFLAGS='-DCONFIG_LITTLE_ENDIAN -DCONFIG_IOCTL_CFG80211 -DRTW_USE_CFG80211_STA_EVENT -DCONFIG_RTW_IOCTL_SET_COUNTRY' -j2 modules`, then strips debug sections and stages only this KO under the selected output. It never invokes a kernel build, kernel `modules_install`, or shared-stage replacement in prepared-kernel mode. Dependency indexes are regenerated only against the cloned complete root below.

`SOURCE_DATE_EPOCH` is necessary because the retained vendor proc diagnostics embed `__DATE__`/`__TIME__`. Two earlier builds without it had equal sizes but different hashes. Those exploratory artifacts are not the frozen candidate.

Offline full-root measurement:

```sh
docker exec -u 0 p2l-rtl8733bs-candidate sh -c '
set -eu
export PATH=/yocto/ly2872/tmp/sysroots-components/aarch64/kmod-native/sbin:$PATH
export LD_LIBRARY_PATH=/yocto/ly2872/tmp/sysroots-components/aarch64/kmod-native/usr/lib:/yocto/ly2872/tmp/sysroots-components/aarch64/lz4-native/usr/lib
python3 /candidate/Carlife/platform/scripts/p2l-rtl8733bs-repack.py \
  --base-rootfs /baseline/rootfs.erofs \
  --base-sha256 1fba55e91de3eed9fe0e8fb1126503a728efc460ef021f8bb3337068e7d22f1e \
  --module /candidate/Carlife/platform/build/rtl8733bs-fixed/stage/modules/7.2.7-v851s-p5/updates/8733bs.ko \
  --erofs-tools /yocto/ly2872/tmp/sysroots-components/aarch64/erofs-utils-native/usr/bin \
  --output /candidate/Carlife/platform/out/rtl8733bs-fixed
'
```

The script uses container-local Linux temporary storage for preserved extraction, then writes artifacts to the independent bind mount. A host bind-mount extraction produced 4 KiB extra inode metadata; it was rejected before attributing a driver delta. Compression is erofs-utils 1.8.10, LZ4HC12, 128 KiB pcluster, hints `131072 0 .*`, `dedupe,fragments,force-inode-compact`, and `-T 1302044400`. UUIDs are generated per image, so image hashes identify the reported artifacts; repeated image hashes are not promised. File times use that fixed mkfs timestamp. Content, link targets, permissions, ownership and xattrs are checked before/after replacement and after full EROFS decode.

The embedded application/source manifests remain historical baseline records, as required by the RTL-only replacement. The external measurement report identifies the candidate. This rootfs is an offline repack, not a new Yocto product export or a ready-to-flash NOR package. Before hardware use, the parent must assemble a matching candidate boot package and validate its initrd size/DTB/partition bounds.

## Verification and hardware handoff

- `python3 -m unittest discover -s Carlife/platform/tests -p 'test_p2l_yocto*.py' -v`: 16 tests run, 2 skipped (unstaged pinned OE/AOSP source check and the separate full-image suite requiring CLI artifact/tool arguments).
- Actual clean external-module compile and MODPOST pass on the read-only prepared p5 kernel. Existing vendor prototype/style warnings remain; no incompatible-pointer or implicit-function error suppression was added.
- Compiled flags include country ioctl, AP, P2P, MP, proc diagnostics, SDIO and BT coexistence. Concurrent mode, power saving and driver debug are absent. Embedded firmware and coexistence symbols are linked.
- Full-root preserved extraction, controlled KO/index replacement and full decode/round-trip verification pass. No application, service, configuration or library removal is included.

Parent-coordinated next hardware checks: confirm the frozen hashes and matching p5 boot artifacts; physical cold boot and native SDIO/H5 binding; country setting and 5 GHz channel-36 WPA2 beacon/RSN; first phone pairing plus saved pairing reconnect; AP/DHCP; sustained CarLife video/audio and microphone; simultaneous Bluetooth/Wi-Fi coexistence; at least two physical cold boots retaining BlueZ/HAP pairing; inspect kernel/driver logs for SDIO, cfg80211 and firmware failures. Original CarPlay output, warm-reset Bluetooth behavior and factory Thumb-mode capacity differences are outside this candidate's acceptance claim.

## Frozen measurements

The fixed-time module was built twice from clean source directories (`build/rtl8733bs-fixed` and `build/rtl8733bs-fixed-check`). Both raw KOs and both stripped KOs are byte-identical. Detailed output is in `out/rtl8733bs-fixed/reproducibility.json`.

| Artifact | Bytes | SHA256 |
| --- | ---: | --- |
| Original delivered full EROFS | 10,932,224 | `1fba55e91de3eed9fe0e8fb1126503a728efc460ef021f8bb3337068e7d22f1e` |
| Same-parameter preserved baseline repack | 10,932,224 | `dc50a674f5d5e2aaa4c08f4b267651bdcb0594661260e7d76081dae78d37bfa5` |
| New raw KO | 2,629,408 | `efeba7c81a53ba211609ceea1b94fc0fca6b11ae89a5912d044237d0dd646041` |
| New stripped KO | 2,623,168 | `9b293cbba77a1052e5eb089aacdcbfa73bee6c9ba23895168d125629e83a6153` |
| Candidate complete EROFS | 10,653,696 | `9392050cb077954f9ccb02128d1ecb6cc44ba69e40370e5474b1f55bd582745a` |

The stripped old module was 3,329,100 B (SHA256 `17fb65c76183f8b7ba09cfc06dad842a8456a6fa79bb6bdf238922b1c79ecb04`). The KO file reduction is 705,932 B; the measured full-root reduction is 278,528 B. These are different quantities. The full-root limit remains 11,010,048 B, leaving 356,352 B.

All frozen artifacts, `measurement.json`, source-input hashes and tool/input hashes are under the ignored independent `out/rtl8733bs-fixed/`. The only changed filesystem paths are the KO plus six dependency index files (`modules.alias.bin`, `modules.builtin.alias.bin`, `modules.builtin.bin`, `modules.dep.bin`, `modules.symbols.bin`, `modules.weakdep`). All other file contents, link targets, permissions, ownership and xattrs match the baseline. Full candidate decode and round trip pass.

## Independent review

The single authorized independent review ran as GPT-6.1 Sol with max reasoning effort. It reported no confirmed P1/P2/P3 defects and made no changes to the reviewed implementation.

The reviewer checked the fixed p5 cfg80211 callback/notification ABI, country-to-channel-plan path, existing 5 GHz TIM fix, retained SDIO IDs, coexistence and embedded firmware. All 208 undefined module symbols are present in the prepared kernel's `Module.symvers`. The reviewer independently decoded the frozen full image and confirmed its KO hash, verified both clean module builds were identical, and ran the 16-test suite (2 skips) plus `git diff --check`.

No runtime acceptance is implied. The compiler-version difference, physical cold boot, 5 GHz WPA2, phone reconnect, CarLife audio/video and Bluetooth/Wi-Fi coexistence still require parent-coordinated hardware checks. Original CarPlay output remains untested.


System identity integration additionally exposes the validated EEPROM MAC as
`net_device.perm_addr` (patch 0004). Linux `ETHTOOL_GPERMADDR` can therefore read
factory identity without mistaking a user override or invalid-efuse random address
for the factory MAC. Invalid EEPROM data leaves the permanent address unset.
The platform enables the read-only Sunxi SID NVMEM provider for fixed system IDs;
only its public first 16 bytes are used. Neither change modifies CatPlay protocol
identity or the kernel GZIP/rootfs Zstd compression choices.
