# LY2872 固件

[English](README.md) · [CarLife 应用](../README.zh-CN.md) · [源码版本](yocto/p2l-sources.lock.json)

该 Yocto 外置层面向 **LY2872**，硬件为全志 V851S、64 MiB 内存、16 MiB SPI NOR 和 RTL8733BS。V851S3 的 NAND 方案使用不同的内存布局。[LY8952](kernel/LY8952-OFFLINE.md) 目前仅提供离线工具，需要单独准备无线固件并验证硬件。

`p2l-carlife-image` 包含自动启动的投屏应用，`p2l-base-image` 用于恢复，不含投屏应用。两者都使用本分支的系统 Web 服务。系统管理蓝牙、无线网络、DHCP 和 USB 模式，应用读取系统生成的网络快照。MFi 使用总线 3、地址 0x10，配对和设置保存在 `/persist/p2l`。SPL 沿用 CatPlay 的 DDR 初始化与 FEL 恢复流程从 NOR `0x80000` 加载 FIT，Linux 探测亮绿灯，系统就绪亮蓝灯，投屏时熄灯。

LY2872 沿用 CatPlay 的 RTL8733BS 启动顺序。系统先加载 Wi-Fi 驱动，等到 `wlan0/address` 出现再异步加载 H5，不等待热点客户端。若 10 秒内未发现网卡，仍单独启动蓝牙并报告 Wi-Fi 故障。本版只记录首次探测结果，不自动解绑串口。

## 准备构建

使用 Linux 主机或 Linux 容器，准备 Python 3.11 以上、Docker、GitHub CLI、Node.js、esbuild 0.28.1、OpenSSL。在完整 Git 克隆的 `Carlife/platform` 目录执行下列命令。[源码打包脚本](scripts/p2l-source-bundle.py) 会纳入工作区修改，正式构建请使用干净的工作区。

自行准备已校验的本机 LY2872 整片 NOR 备份和离线 Cargo 缓存。将 `PUBLIC_CARGO_CACHE` 指向缓存绝对路径，其中 `registry/` 与 `git/` 需包含锁定的依赖和 OpenLife，不要放入认证凭据。无线固件、备份、构建缓存与镜像仅保存在本地。镜像包含生成的热点口令，请保护构建目录，每台设备单独生成。

```sh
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
  -e P2L_IMAGE=p2l-carlife-image p2l-platform:bookworm sleep infinity
docker exec p2l-platform-builder git config --global --add safe.directory /catplay
docker exec p2l-platform-builder bash scripts/p2l-yocto-build.sh source-plan
python3 scripts/p2l-yocto-github.py
docker exec p2l-platform-builder bash scripts/p2l-yocto-build.sh build
```

容器以 UID 1000 运行，需能写入 Git 忽略的 build/ 和 out/。构建脚本按锁定版本选择 build/src/catplay-firmware-<sha>。Yocto 统一构建 linux-sunxi、设备树与 rtl8733bs，并通过 firmware-rtl8733bs 安装蓝牙固件。主机用 gh 预取 GitHub 来源。镜像检查核对固件与配置的 SHA-256。自定义挂载时让 P2L_CATPLAY_SOURCE 指向包含 Carlife/system-web 的 Git 根目录。

## 上机前校验

在 `/yocto/ly2872-spl/tmp/deploy/images/ly2872/` 找到构建结果。用同次 Yocto 的 `fsck.erofs` 完整解包，将实际镜像内的 `/usr/share/p2l/application-source.json` 通过 `--application-manifest` 传给[导出脚本](scripts/p2l-yocto-export.py)，并提供配套的根文件系统、包清单以及同目录的 `--recovery p2l-recovery-image-ly2872.rootfs.erofs-lz4hc`（完整路径）。保留同目录的 `p2l-kernel/`，导出脚本会按根文件系统实际大小更新内核编译出的设备树。给[离线检查](tests/test_p2l_yocto_image.py)传入 `--artifacts`、`--erofs-tool` 和 `--dtc`。整个 `fitImage` 共享 NOR `0x80000..0xf00000` 的 `14.5 MiB`（`0xe80000` 字节）统一容量配额（其中 EROFS 在 DRAM 窗口 `0x43400000..0x43f80000` 内上限 `0xb80000` 字节），`0xf00000` 起为持久化区。

`python3 scripts/p2l-recover.py out/yocto-ly2872-spl` 只读取可信的本地导出并显示计划。已进入 FEL 的单台设备需显式传入 `--execute --expected-sid <32位十六进制SID>`，主机需 Python 3.12、pyusb、pylibfdt 和 xfel。上游 recov.py 将救援系统送入 RAM，使用 USB NCM 0525:a4a1、192.168.51.2，仅连接可信电脑。救援 DT 禁用 SPI0，不提供 NOR 刷写。安装前先在本机保留整片备份并确认独立硬件救援入口，再用 `python3 scripts/p2l-spl-install.py install --help` 查看刷写计划。请勿运行上游 NAND 写入工具。
