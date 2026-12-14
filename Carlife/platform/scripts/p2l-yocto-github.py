#!/usr/bin/env python3
"""Populate Yocto's GitHub sources using the host gh CLI and pinned metadata."""

import argparse
import concurrent.futures
import hashlib
import json
import logging
from pathlib import Path
import subprocess
from urllib.parse import urlsplit

ROOT = Path(__file__).resolve().parents[1]
# This pinned upstream URL redirects to GitHub. Download it through gh too,
# retaining the recipe's local filename and checksum for BitBake verification.
GITHUB_REDIRECTS = {
    "http://www.openssl.org/source/openssl-3.5.7.tar.gz":
        "https://github.com/openssl/openssl/releases/download/openssl-3.5.7/openssl-3.5.7.tar.gz",
}


def run(*args):
    logging.info("Running %s", " ".join(map(str, args)))
    subprocess.run(list(map(str, args)), check=True)


def github(host):
    return host == "github.com" or host.endswith(".github.com") or host.endswith(".githubusercontent.com")


def github_source(entry):
    uri = entry["url"].split(";", 1)[0]
    return GITHUB_REDIRECTS.get(uri, uri if github(entry["host"]) else None)


def prefetch(entry, container):
    uri = github_source(entry)
    if uri is None:
        raise ValueError(f"Not a GitHub source: {entry['url']}")
    parsed = urlsplit(uri)
    parts = [part for part in parsed.path.split("/") if part]
    repository = "/".join(parts[:2]).removesuffix(".git")
    cache = ROOT / "build/yocto-github-downloads"
    cache.mkdir(parents=True, exist_ok=True)
    destination = entry["localpath"]
    if "clonedir" in entry:
        local = cache / "git" / (Path(destination).name + "-" + entry["revision"][:12])
        if not local.exists():
            local.parent.mkdir(parents=True, exist_ok=True)
            run("gh", "repo", "clone", repository, local, "--", "--mirror")
        run("git", "-C", local, "cat-file", "-e", entry["revision"] + "^{commit}")
        run("docker", "exec", container, "mkdir", "-p", destination)
        run("docker", "cp", str(local) + "/.", container + ":" + destination)
        run("docker", "exec", "--user", "0", container, "chown", "-R", "1000:1000", destination)
    else:
        if len(parts) != 6 or parts[2:4] != ["releases", "download"]:
            raise ValueError(f"Unsupported GitHub source URL in selected recipes: {uri}")
        tag, asset = parts[4:]
        local = cache / asset
        if not local.exists():
            run("gh", "release", "download", tag, "--repo", repository, "--pattern", asset, "--dir", cache)
        digest = hashlib.sha256(local.read_bytes()).hexdigest()
        if digest != entry["sha256"]:
            raise ValueError(f"{local}: SHA256 {digest}, expected {entry['sha256']}")
        run("docker", "cp", local, container + ":" + destination)
    logging.info("Prepared %s", uri)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--container", default="p2l-platform-builder")
    args = parser.parse_args()
    manifests = ROOT / "build/yocto-source-manifests"
    manifests.mkdir(parents=True, exist_ok=True)
    run("docker", "cp", args.container + ":/yocto/source-manifests/.", manifests)
    sources = {}
    hosts = {"downloads.yoctoproject.org", "sources.openembedded.org", "ftpmirror.gnu.org",
             "sstate.yoctoproject.org", "hashserv.yoctoproject.org"}
    for path in sorted(manifests.glob("*.json")):
        for entry in json.loads(path.read_text()):
            if github_source(entry):
                old = sources.setdefault(entry["localpath"], entry)
                if old != entry:
                    raise ValueError(f"Conflicting recipe source entries for {entry['localpath']}")
            elif entry["host"]:
                hosts.add(entry["host"])
    if not sources:
        raise ValueError("No GitHub sources exported; run p2l-yocto-build.sh source-plan first")
    network = manifests / "network-hosts.conf"
    network.write_text('BB_ALLOWED_NETWORKS = "' + " ".join(sorted(hosts)) + '"\n')
    run("docker", "cp", network, args.container + ":/yocto/network-hosts.conf")
    (manifests / "github-sources.json").write_text(json.dumps(list(sources.values()), indent=2) + "\n")
    with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
        list(pool.map(lambda entry: prefetch(entry, args.container), sources.values()))


if __name__ == "__main__":
    logging.basicConfig(level=logging.INFO, format="%(levelname)s: %(message)s")
    try:
        main()
    except (OSError, ValueError, subprocess.CalledProcessError):
        logging.exception("Host gh source preparation failed")
        raise
