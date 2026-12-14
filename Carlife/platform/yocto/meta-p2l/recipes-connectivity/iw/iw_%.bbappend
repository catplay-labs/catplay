# iw discovers commands through __start___cmd / __stop___cmd. Keep that
# linker-collected section when upstream Clang enables LTO and --gc-sections.
LDFLAGS:append:toolchain-clang = " -Wl,-z,nostart-stop-gc"
