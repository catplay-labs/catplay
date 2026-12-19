#!/bin/bash
# Run inside the Linux Yocto container. Source preparation uses host gh.
set -euo pipefail
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
revision=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["firmware"]["revision"])' "$ROOT/yocto/p2l-sources.lock.json")
FIRMWARE=$ROOT/build/src/catplay-firmware-$revision
# Both images include system-web, which is part of this fork.
CATPLAY_SOURCE=${P2L_CATPLAY_SOURCE:-$(cd "$ROOT/../.." && pwd)}
if [ ! -f "$CATPLAY_SOURCE/Carlife/system-web/Cargo.toml" ]; then
    echo "Set P2L_CATPLAY_SOURCE to a CatPlay checkout containing Carlife/system-web" >&2
    exit 2
fi
BUNDLE_DIR=$ROOT/build/source-bundles
MACHINE_NAME=${P2L_MACHINE:-ly2872}
case "$MACHINE_NAME" in ly2872|ly8952) ;; *) echo "Unknown P2L_MACHINE: $MACHINE_NAME" >&2; exit 2 ;; esac
BUILD_ROOT=${P2L_YOCTO_OUTPUT:-/yocto}
case "$MACHINE_NAME" in
    ly2872) BUILD_DIR=$BUILD_ROOT/ly2872-spl ;;
    ly8952) BUILD_DIR=$BUILD_ROOT/ly8952 ;;
esac
mkdir -p "$BUILD_DIR/conf" "$BUILD_ROOT/downloads" "$BUILD_ROOT/source-manifests"
# Upstream parses all CatPlay recipes even when the application is not selected.
bundle=$BUNDLE_DIR/catplay.tar.gz
APPLICATION_BUNDLE_DIR=$BUNDLE_DIR/application
APPLICATION_SOURCE=${P2L_APPLICATION_SOURCE:-$CATPLAY_SOURCE}
IMAGE_NAME=${P2L_IMAGE:-p2l-base-image}
case "$IMAGE_NAME" in p2l-base-image|p2l-carlife-image|p2l-carlife-lzma-image|p2l-carlife-zstd-image) ;; *) echo "Unknown P2L_IMAGE: $IMAGE_NAME" >&2; exit 2 ;; esac
targets=("$IMAGE_NAME")
if [ "$MACHINE_NAME" = ly2872 ]; then
    targets+=(p2l-recovery-image)
fi
# Application images record the Git revision and a fingerprint of the working tree.
source_mode=--archive-root
if [ -e "$CATPLAY_SOURCE/.git" ]; then source_mode=--git-root; fi
python3 "$ROOT/scripts/p2l-source-bundle.py" "$source_mode" "$CATPLAY_SOURCE" \
    --output "$bundle" --manifest "$BUNDLE_DIR/base-source-manifest.json"
if [ "$IMAGE_NAME" != p2l-base-image ]; then
    python3 "$ROOT/scripts/p2l-source-bundle.py" --git-root "$APPLICATION_SOURCE" \
        --output "$APPLICATION_BUNDLE_DIR/catplay.tar.gz" \
        --manifest "$APPLICATION_BUNDLE_DIR/application-manifest.json"
fi
cat > "$BUILD_DIR/conf/bblayers.conf" <<EOF
POKY_BBLAYERS_CONF_VERSION = "2"
BBPATH = "\${TOPDIR}:$ROOT/yocto/host-classes"
BBFILES ?= ""
P2L_CATPLAY_BUNDLE_DIR = "$BUNDLE_DIR"
P2L_APPLICATION_BUNDLE_DIR = "$APPLICATION_BUNDLE_DIR"
BBLAYERS = " \\
 $FIRMWARE/openembedded-core/meta \\
 $FIRMWARE/meta-openembedded/meta-oe \\
 $FIRMWARE/meta-openembedded/meta-python \\
 $FIRMWARE/meta-openembedded/meta-networking \\
 $FIRMWARE/meta-openembedded/meta-multimedia \\
 $FIRMWARE/meta-openembedded/meta-filesystems \\
 $FIRMWARE/meta-openembedded/meta-initramfs \\
 $FIRMWARE/meta-clang \\
 $FIRMWARE/meta-carplay $FIRMWARE/meta-catplay \\
 $FIRMWARE/meta-sunxi \\
 $ROOT/yocto/meta-p2l "
EOF
cat > "$BUILD_DIR/conf/local.conf" <<EOF
require conf/local/include/c2a/common.conf
require conf/local/include/c2a/git-config.conf
require conf/local/include/c2a/reproducible-build.conf
require conf/fragments/yocto/sstate-mirror-cdn.conf
MACHINE = "$MACHINE_NAME"
P2L_CATPLAY_BUNDLE_DIR = "$BUNDLE_DIR"
P2L_APPLICATION_BUNDLE_DIR = "$APPLICATION_BUNDLE_DIR"
DISTRO = "c2a-musl"
P2L_STAGE_DIR = "$ROOT/build/yocto-stage/$MACHINE_NAME"
DL_DIR = "$BUILD_ROOT/downloads"
P2L_CARGO_CACHE_DIR = "${P2L_CARGO_CACHE_DIR:-$BUILD_ROOT/cargo-cache}"
SSTATE_DIR = "$BUILD_ROOT/sstate-cache"
BB_HASHSERVE_DB_DIR = "$BUILD_ROOT/sstate-cache"
BB_NUMBER_THREADS = "2"
PARALLEL_MAKE = "-j 2"
PARALLEL_MAKE:pn-llvm-native = "-j 1"
PARALLEL_MAKE:pn-clang-native = "-j 1"
# Keep Cargo dependency artifacts for subsequent application-only rebuilds.
RM_WORK_EXCLUDE += "catplay-p2l p2l-system-web"
LLVM_TARGETS_TO_BUILD:append:pn-llvm-native = ";AArch64"
P2L_SOURCE_MANIFEST_DIR = "$BUILD_ROOT/source-manifests"
INHERIT += "p2l-source-manifest"
# Host gh prefetch populates DL_DIR. Never contact GitHub from BitBake.
BB_ALLOWED_NETWORKS = "downloads.yoctoproject.org sources.openembedded.org sstate.yoctoproject.org hashserv.yoctoproject.org"
EOF
if [ -f "$BUILD_ROOT/network-hosts.conf" ]; then
    printf '\nrequire %s/network-hosts.conf\n' "$BUILD_ROOT" >> "$BUILD_DIR/conf/local.conf"
fi
export BB_ENV_PASSTHROUGH_ADDITIONS="${BB_ENV_PASSTHROUGH_ADDITIONS:-}"
set +u
. "$FIRMWARE/openembedded-core/oe-init-build-env" "$BUILD_DIR" >/dev/null
set -u
case "${1:-build}" in
    configure) printf 'Yocto configuration written to %s\n' "$BUILD_DIR" ;;
    parse)
        # Metadata parsing neither downloads nor restores sstate objects.
        printf '\nBB_NO_NETWORK = "1"\nBB_HASHSERVE_UPSTREAM = ""\n' >> "$BUILD_DIR/conf/local.conf"
        echo "Parsing metadata offline; upstream hash-equivalence lookup is disabled"
        exec bitbake -p ;;

    source-plan)
        rm -f "$BUILD_ROOT/source-manifests/"*.json
        exec bitbake --runall=p2l_source_manifest "${targets[@]}"
        ;;
    fetch) exec bitbake --runall=fetch "${targets[@]}" ;;
    build) exec bitbake "${targets[@]}" ;;
    env) shift; exec bitbake -e "$@" ;;
    *) echo "usage: $0 configure|parse|source-plan|fetch|build|env [recipe]" >&2; exit 2 ;;
esac
