# LY2872 固件

[English](README.md) · [CarLife 应用](../README.zh-CN.md) · [源码版本](yocto/p2l-sources.lock.json)

该 Yocto 外置层面向 **LY2872**，硬件为全志 V851S、64 MiB 内存、16 MiB SPI NOR 和 RTL8733BS。V851S3 的 NAND 方案使用不同的内存布局。[LY8952](kernel/LY8952-OFFLINE.md) 目前仅提供离线工具，需要单独准备无线固件并验证硬件。

`p2l-carlife-image` 包含自动启动的投屏应用，`p2l-base-image` 用于恢复，不含投屏应用。两者都使用本分支的系统 Web 服务。系统管理蓝牙、无线网络、DHCP 和 USB 模式，应用读取系统生成的网络快照。MFi 使用总线 3、地址 0x10，配对和设置保存在 `/persist/p2l`。引导程序亮红灯，Linux 启动亮绿灯，系统就绪亮蓝灯，投屏时熄灯。

## 准备构建

使用 Linux 主机或 Linux 容器，准备 Python 3.11 以上、Docker、GitHub CLI、Node.js、esbuild 0.28.1、OpenSSL 和 unsquashfs。在完整 Git 克隆的 `Carlife/platform` 目录执行下列命令。[源码打包脚本](scripts/p2l-source-bundle.py) 会纳入工作区修改，正式构建请使用干净的工作区。

自行准备已校验的本机 LY2872 customer 分区、整片 NOR 备份和离线 Cargo 缓存。将 `PUBLIC_CARGO_CACHE` 指向缓存绝对路径，其中 `registry/` 与 `git/` 需包含锁定的依赖和 OpenLife，不要放入认证凭据。无线固件、备份、构建缓存与镜像仅保存在本地。镜像包含生成的热点口令，请保护构建目录，每台设备单独生成。

```sh
python3 scripts/p2l-yocto-fetch.py
python3 scripts/p2l-yocto-firmware.py --factory-customer "$CUSTOMER_BIN" --sha256 "$CUSTOMER_SHA256"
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
docker exec p2l-platform-builder python3 scripts/p2l-yocto-kernel.py
docker exec p2l-platform-builder bash scripts/p2l-yocto-build.sh source-plan
python3 scripts/p2l-yocto-github.py
docker exec p2l-platform-builder bash scripts/p2l-yocto-build.sh build
```

容器以 UID 1000 运行，需能写入 Git 忽略的 `build/` 和 `out/`。提取无线固件前，设置 `CUSTOMER_BIN` 和 `CUSTOMER_SHA256`。若改变挂载布局，请让 `P2L_CATPLAY_SOURCE` 指向包含 `Carlife/system-web` 的 Git 根目录。保留固件层锁定的版本，初始化时下载的旧 CatPlay 源码包不含系统 Web 服务。

## 上机前校验

在 `/yocto/ly2872/tmp/deploy/images/ly2872/` 找到构建结果。用同次 Yocto 的 `fsck.erofs` 完整解包，将实际镜像内的 `/usr/share/p2l/application-source.json` 通过 `--application-manifest` 传给[导出脚本](scripts/p2l-yocto-export.py)，并提供配套的根文件系统和包清单。导出脚本依据实际大小生成设备树。给[离线检查](tests/test_p2l_yocto_image.py)传入 `--artifacts`、`--erofs-tool` 和 `--dtc`。根文件系统分区容量为 0xa80000 字节。

使用 ARM 裸机工具链和本机已验证的备份生成引导程序。NOR 工具会校验备份哈希和分区边界。请检查操作计划，保护 Boot0 和当前 JFFS2 持久分区，切勿写入其他设备的整片备份。下面的命令不写硬件。

```sh
make -C loader FACTORY="${NOR_BACKUP:?}" u5a-loader-boot.img
python3 scripts/p2l-nor-image.py build --base-backup "$NOR_BACKUP" --base-sha256 "${NOR_SHA256:?}" \
  --loader loader/u5a-loader-boot.img --artifacts out/yocto-ly2872 --output out/nor-ly2872
python3 loader/emu_boot.py out/nor-ly2872/u5a-nor.bin out/yocto-ly2872
python3 scripts/p2l-nor-image.py install --help
```
