# V851S NOR 固件（LY2872 / LY8952）

[English](README.md) · [CarLife 应用](../README.zh-CN.md) · [源码版本](yocto/p2l-sources.lock.json) · [SPL NOR 启动](boot/spl-nor/README.md) · [p2l-device](tools/p2l-device/README.md)

该 Yocto 外置层（`meta-p2l`）面向两款全志 V851S、64 MiB DDR2 内存、16 MiB SPI NOR 开发板，通过 `P2L_MACHINE` 选择目标板（默认 `ly2872`，可选 `ly8952`）。上游 V851S3 的 128 MiB NAND 方案使用不同的内存布局，不会被继承。

* **LY2872**（`P2L_MACHINE=ly2872`）：RTL8733BS 二合一无线模组（SDIO1 `8733bs`，UART2 原生 H5 serdev，PE7 高电平使能），MFi v2 位于 I2C 总线 3、地址 `0x10`。
* **LY8952**（`P2L_MACHINE=ly8952`）：AIC8800D80 二合一无线模组（SDIO1 `aic8800_bsp`/`aic8800_fdrv`，UART2 原生 AIC H4 serdev、500000 波特率与 RTS/CTS，PE6 低电平电源使能、PE7 低电平复位），MFi v3 位于 I2C 总线 3、地址 `0x10`。（[kernel/LY8952-OFFLINE.md](kernel/LY8952-OFFLINE.md) 保留了早期独立的 Linux 7.2.7 离线内核验证记录与出厂固件证据。）

`p2l-carlife-image`（EROFS Zstd）包含自动启动的 CarLife 投屏应用，`p2l-base-image`（EROFS LZ4HC）是基础系统，不含投屏应用，也不挂载 `/persist`。两者都使用本分支的 `p2l-system-web` 系统 Web 控制台。系统统一管理 D-Bus、BlueZ、`hostapd`、`udhcpd`、Dropbear SSH（每台设备单独生成 Ed25519 主机密钥）、USB 模式切换（`adbd`/ACM/AOA），并由 [p2l-device](tools/p2l-device/README.md) 提供基于 SID 的设备标识、下次启动生效的设备名与 Wi-Fi 密码修改以及范围受限的重置功能。在 LY8952 上，当 AIC 驱动上报随机回退前缀 `88:00:33:77:xx:xx` 时，`p2l-device` 会保留该值到 `factory_mac` 供诊断，同时基于公开 SID 派生固定的本地单播 MAC（`02:<SID 末 5 字节>`）和默认名称 `LynxAir-<SID 末 4 位大写十六进制>`。`p2l-carlife-image` 中 BlueZ 配置了 `AutoEnable = false`，由投屏应用先注册 iAP2 并设置蓝牙别名再开启适配器；应用读取系统生成的 `/etc/catplay/catplay.conf` 快照，通过 I2C 总线 3、地址 `0x10` 访问 MFi，并将状态保存在 `/persist/p2l`。

[SPL](boot/spl-nor/README.md) 沿用 CatPlay 的 V851S DDR2 初始化、ARMv7 SPL D-cache、60 MHz SPI0 NOR 突发读取（Flash 置位 QE 时使用 `0x6B` 四线输出读，否则回退 `0x0B` 快速读）与 FEL 恢复流程，从 NOR `0x80000` 加载带 CRC32 校验的外置数据 FIT。16 秒启动看门狗会在 USB 调试设备绑定后由 `p2l-boot-ready` 关闭，`p2l-reboot-fel` 通过 `RESTART2 "usb"` 请求进入 FEL。两款板子共用内建的 SPI3 状态灯驱动（`/dev/p2l-led`，已启用 sun6i SPI DMA 以减少启动时的传输间断）：内核探测及基础系统就绪（等待车机）时淡入常亮紫色，车机连接就绪（等待手机）时冰蓝色呼吸（3 秒一轮），进入投屏时淡出熄灭，正常重启时显示暗黄色。

两款板子均通过 `/usr/libexec/p2l/radio-start` 按“先 Wi-Fi 后蓝牙”的顺序启动无线，等待 `/sys/class/net/wlan0/address` 出现（最多 10 秒，不等待热点客户端）后再以 `hci_uart async_probe=1` 异步探测蓝牙，且失败时不自动解绑串口。若 Wi-Fi 加载失败或超时，脚本返回非零状态但仍会继续启动蓝牙。其中 LY2872 先加载 `8733bs`，再加载 `crc-ccitt`、`btrtl` 与 `hci_uart`（H5）；LY8952 先加载 `aic8800_fdrv`（由 `aic8800_bsp` 通过 SDIO1 下载蓝牙补丁），再加载 `hci_uart`（AIC H4）。

## 准备构建

使用 Linux 主机或 Linux 容器，准备 Python 3.11 以上、Docker、GitHub CLI（`gh`）、Node.js、esbuild 0.28.1 和 OpenSSL。在完整 Git 克隆的 `Carlife/platform` 目录执行下列命令。[源码打包脚本](scripts/p2l-source-bundle.py)会纳入工作区修改，正式构建请使用干净的工作区。

自行准备已校验的目标板 16 MiB 整片 NOR 备份和离线 Cargo 缓存。将 `PUBLIC_CARGO_CACHE` 指向缓存绝对路径，其中 `registry/` 与 `git/` 需包含 `Cargo.lock` 锁定的全部依赖（包括 `openlife-rs` 与纯 Rust `catplay_opus` 所需 crate；`catplay-p2l` 配方仍保留上游原生库依赖），不要放入认证凭据。备份、构建缓存与镜像仅保存在本地。镜像会嵌入 `build/wifi.inc` 中生成的热点口令，请保护 `build/` 目录并为每台设备单独生成（也可在系统 Web 控制台修改）。

```sh
export P2L_MACHINE=ly2872  # LY8952 请改为 ly8952
python3 scripts/p2l-yocto-fetch.py
mkdir -p build
(umask 077; test -e build/wifi.inc || printf 'P2L_WIFI_PASSPHRASE = "%s"\n' "$(openssl rand -hex 16)" > build/wifi.inc)
npm install --prefix build/frontend esbuild@0.28.1
node ../system-web/tests/frontend/pack-assets.cjs "$PWD/build/frontend/node_modules/esbuild" \
  "$PWD/../system-web/assets" "$PWD/build/web-assets"

docker build -t p2l-platform:bookworm tools/p2l-yocto-container
docker volume create p2l-platform-output
docker run --rm --user 0 -v p2l-platform-output:/yocto p2l-platform:bookworm chown 1000:1000 /yocto
docker run -d --name p2l-platform-builder --security-opt seccomp=unconfined \
  -v "$(cd ../.. && pwd):/catplay:ro" -v "$PWD:/catplay/Carlife/platform" \
  -v p2l-platform-output:/yocto -v "${PUBLIC_CARGO_CACHE:?}:/cache:ro" \
  -w /catplay/Carlife/platform -e P2L_CARGO_CACHE_DIR=/cache \
  -e P2L_MACHINE="$P2L_MACHINE" \
  -e P2L_IMAGE="${P2L_IMAGE:-p2l-carlife-image}" p2l-platform:bookworm sleep infinity
docker exec p2l-platform-builder git config --global --add safe.directory /catplay
docker exec p2l-platform-builder bash scripts/p2l-yocto-build.sh source-plan
python3 scripts/p2l-yocto-github.py
docker exec p2l-platform-builder bash scripts/p2l-yocto-build.sh build
```

容器以 UID 1000 运行，需能写入 `build/` 和 `out/`。构建脚本按锁定版本选择 `build/src/catplay-firmware-<sha>`，并会在构建 `P2L_IMAGE` 的同时构建 `p2l-recovery-image`。Yocto 统一构建 `linux-sunxi`（Linux 7.3.6）、U-Boot SPL/proper、目标板设备树与对应无线驱动固件（`ly2872` 为 `rtl8733bs` 与 `firmware-rtl8733bs`；`ly8952` 为 `aic8800`、`aic8800-fw-aic8800d80` 与 `aic8800-nvram`）。主机使用 `gh` 预取 GitHub 来源，离线镜像检查会核对无线固件文件及其 SHA-256。自定义挂载时将 `P2L_CATPLAY_SOURCE` 指向包含 `Carlife/system-web` 的 Git 根目录。

## 上机前校验

在 `/yocto/ly2872-spl/tmp/deploy/images/ly2872/`（`ly2872`）或 `/yocto/ly8952/tmp/deploy/images/ly8952/`（`ly8952`）找到构建结果。用同次 Yocto 的 `fsck.erofs` 完整解包。构建 `p2l-carlife-image` 时，将镜像内解出的 `/usr/share/p2l/application-source.json` 通过 `--application-manifest` 传给[导出脚本](scripts/p2l-yocto-export.py)（`p2l-base-image` 不传此参数），同时指定 `--machine <ly2872|ly8952>`、`--rootfs`、`--package-manifest` 以及同目录的 `--recovery <deploy>/p2l-recovery-image-<machine>.rootfs.erofs-lz4hc` 完整路径。保留同目录的 `p2l-kernel/`，导出脚本会按根文件系统实际大小更新内核编译出的设备树中的 `linux,initrd-end`，默认输出到 `out/yocto-<machine>-spl`。向[离线检查](tests/test_p2l_yocto_image.py)传入 `--artifacts`、`--erofs-tool`、`--dtc` 和 `--report`。整个 `fitImage` 共享 NOR `0x80000..0xf00000` 的 `14.5 MiB`（`0xe80000` 字节）统一容量配额（其中 EROFS 在 DRAM 窗口 `0x43400000..0x43f80000` 内上限 `0xb80000` 字节，位于 `0x43f80000` 的 `ramoops` 之前），`0xf00000` 起为 JFFS2 持久化区。

## RAM 救援与刷写

以下命令在 `Carlife/platform` 下执行，只检查本地导出并显示计划，无需连接设备。请让 `P2L_MACHINE` 与目标板一致。

```sh
python3 scripts/p2l-recover.py "out/yocto-$P2L_MACHINE-spl"
python3 scripts/p2l-spl-install.py install "out/yocto-$P2L_MACHINE-spl"
python3 scripts/p2l-spl-install.py rollback --help
```

- **RAM 救援**。仅连接一台处于 FEL 的目标板。在第一条命令后加 `--execute --expected-sid <32位十六进制SID>`。主机需 Python 3.12+、`pyusb`、`pylibfdt` 和 `xfel`。上游 `recov.py` 将救援系统送入 RAM，使用 USB NCM `0525:a4a1` 和地址 `192.168.51.2`。仅连接可信电脑。救援设备树禁用 SPI0，无法从该系统写入 NOR。
- **安装与回滚**。先确认有独立的硬件 FEL 入口，并保留本机校验过的 16 MiB NOR 备份。安装和回滚都需要 `--execute`、`--confirm-hardware-fel`、`--expected-sid` 和 `--backup-directory` 才能执行写入。脚本先写入并回读系统区，仅在启动代码不同时更新前 512 KiB。最后校验整片 NOR，确认 `0xf00000` 起的持久化区未变。回滚也保留当前用户数据。请勿使用上游 NAND 写入工具。
