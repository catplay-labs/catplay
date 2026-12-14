# Export source locations without fetching or compiling. GitHub sources are
# prepared on the host with gh; the normal Yocto fetcher verifies checksums.
python do_p2l_source_manifest() {
    import json
    import os
    urls = (d.getVar('SRC_URI') or '').split()
    remote = [url for url in urls if not url.startswith('file:')]
    fetch = bb.fetch2.Fetch(remote, d)
    entries = []
    for url in remote:
        data = fetch.ud[url]
        entry = {'url': url, 'host': data.host, 'localpath': data.localpath}
        if data.type == 'git':
            entry.update({'clonedir': data.clonedir, 'revision': data.revision})
        else:
            entry['sha256'] = getattr(data, 'sha256_expected', None)
        entries.append(entry)
    out = d.getVar('P2L_SOURCE_MANIFEST_DIR')
    os.makedirs(out, exist_ok=True)
    with open(os.path.join(out, d.getVar('PN') + '.json'), 'w') as stream:
        json.dump(entries, stream, indent=2)
}
do_p2l_source_manifest[nostamp] = "1"
addtask p2l_source_manifest

# Host gh supplies full bare Git mirrors. Register them with BitBake's own
# fetcher, including its configured shallow archives, before do_fetch checks
# BB_ALLOWED_NETWORKS. This step performs local I/O only.
python p2l_prepare_github_cache() {
    import os
    local = bb.data.createCopy(d)
    local.setVar('BB_NO_NETWORK', '1')
    urls = [url for url in (d.getVar('SRC_URI') or '').split() if not url.startswith('file:')]
    if not urls:
        return
    fetch = bb.fetch2.Fetch(urls, local)
    for url in urls:
        data = fetch.ud[url]
        if data.type != 'git' or data.host != 'github.com':
            continue
        data.setup_localpath(local)
        lock = bb.utils.lockfile(data.lockfile)
        try:
            if not os.path.isdir(data.clonedir) or data.method.clonedir_need_update(data, local):
                bb.fatal('Missing pinned GitHub cache for %s; run the host p2l-yocto-github.py prefetch' % url)
            data.method.build_mirror_data(data, local)
            data.method.update_donestamp(data, local)
            bb.note('Registered host gh Git cache: %s' % url)
        finally:
            bb.utils.unlockfile(lock)
}
do_fetch[prefuncs] += "p2l_prepare_github_cache"
