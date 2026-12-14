# Native image tooling only; this adds no Zstd library to the target rootfs.
PACKAGECONFIG[zstd] = "--with-libzstd,--without-libzstd,zstd"
PACKAGECONFIG:append:class-native = " zstd"
