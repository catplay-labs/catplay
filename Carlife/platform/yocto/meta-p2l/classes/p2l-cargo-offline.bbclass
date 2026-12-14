# Keep upstream-generated target/linker config; copy only prepared public dependency caches.
P2L_CARGO_CACHE_DIR ?= "${DL_DIR}/../cargo-cache"
export CARGO_NET_OFFLINE = "true"
CARGO_BUILD_FLAGS:append = " --offline --locked"
do_compile[network] = "0"

python p2l_seed_public_cargo_cache() {
    from pathlib import Path
    import subprocess
    source = Path(d.getVar('P2L_CARGO_CACHE_DIR'))
    target = Path(d.getVar('CARGO_HOME'))
    target.mkdir(parents=True, exist_ok=True)
    for name in ('registry', 'git'):
        directory = source / name
        if not directory.is_dir():
            bb.fatal('Prepare the public Cargo cache directory before building %s: %s' % (d.getVar('PN'), directory))
        # Recipe-local copies can take Cargo locks without changing the shared input cache.
        # Credentials/config at the cache root are deliberately not copied.
        destination = target / name
        destination.mkdir(parents=True, exist_ok=True)
        # Retries must replace existing symlinks and read-only Git pack files.
        subprocess.run(['cp', '-a', '--remove-destination', str(directory) + '/.', str(destination)], check=True)
}
do_compile[prefuncs] += "p2l_seed_public_cargo_cache"
