#!/usr/bin/env python3
"""Populate Yocto's GitHub sources using the host gh CLI and pinned metadata."""

import argparse
import concurrent.futures
import hashlib
import json
import logging
from pathlib import Path, PurePosixPath
import subprocess
import tempfile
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


def parse_gitmodules(text):
    modules = {}
    current = None
    for raw in text.splitlines():
        line = raw.strip()
        if line.startswith("[submodule"):
            current = line.split('"', 2)[1]
            modules[current] = {}
        elif current and "=" in line:
            key, value = (part.strip() for part in line.split("=", 1))
            if key in ("path", "url"):
                modules[current][key] = value
    return modules


def submodule_entries(local, revision, parent_repo, parent_clonedir):
    probe = subprocess.run(
        ["git", "-C", str(local), "cat-file", "-e", f"{revision}:.gitmodules"],
        capture_output=True,
    )
    if probe.returncode != 0:
        return []
    text = subprocess.check_output(
        ["git", "-C", str(local), "show", f"{revision}:.gitmodules"], text=True
    )
    dl_git2 = str(Path(parent_clonedir).parent)
    entries = []
    for item in parse_gitmodules(text).values():
        path, suburl = item.get("path"), item.get("url")
        if not path or not suburl:
            continue
        tree = subprocess.check_output(
            ["git", "-C", str(local), "ls-tree", "-z", "-d", revision, path]
        )
        if not tree:
            continue
        subrev = tree.split()[2].decode()
        if suburl.startswith(("..", "./")):
            repo_path = str(PurePosixPath(parent_repo) / suburl)
            resolved = []
            for part in PurePosixPath(repo_path).parts:
                if part == "..":
                    resolved.pop()
                elif part != ".":
                    resolved.append(part)
            suburl = f"https://github.com/{'/'.join(resolved)}"
        parsed = urlsplit(suburl)
        if not github(parsed.hostname or ""):
            raise ValueError(f"Unsupported non-GitHub gitsm submodule URL: {suburl}")
        parts = [part for part in parsed.path.split("/") if part]
        if len(parts) < 2:
            raise ValueError(f"Invalid GitHub submodule URL: {suburl}")
        clonedir = f"{dl_git2}/{parsed.hostname}.{parts[0]}.{parts[1]}"
        entries.append({
            "url": f"gitsm://{parsed.hostname}/{parts[0]}/{parts[1]}",
            "host": parsed.hostname,
            "localpath": clonedir,
            "clonedir": clonedir,
            "revision": subrev,
        })
    return entries


def container_has(entry, container):
    destination = entry.get("clonedir") or entry["localpath"]
    if "clonedir" in entry:
        if entry["url"].startswith("gitsm://"):
            return False
        probe = subprocess.run(
            ["docker", "exec", container, "git", "-C", destination, "cat-file", "-e", entry["revision"] + "^{commit}"],
            capture_output=True,
        )
        return probe.returncode == 0
    if not entry.get("sha256"):
        return False
    probe = subprocess.run(
        ["docker", "exec", container, "sha256sum", destination],
        capture_output=True,
        text=True,
    )
    return probe.returncode == 0 and probe.stdout.split()[0] == entry["sha256"]


def prefetch(entry, container):
    uri = github_source(entry)
    if uri is None:
        raise ValueError(f"Not a GitHub source: {entry['url']}")
    if container_has(entry, container):
        logging.info("Verified existing container source for %s", uri)
        return
    parsed = urlsplit(uri)
    parts = [part for part in parsed.path.split("/") if part]
    repository = "/".join(parts[:2]).removesuffix(".git")
    cache = ROOT / "build/yocto-github-downloads"
    cache.mkdir(parents=True, exist_ok=True)
    destination = entry.get("clonedir") or entry["localpath"]
    if "clonedir" in entry:
        local = cache / "git" / (Path(destination).name + "-" + entry["revision"][:12])
        if not local.exists():
            local.parent.mkdir(parents=True, exist_ok=True)
            run("gh", "repo", "clone", repository, local, "--", "--mirror")
        run("git", "-C", local, "cat-file", "-e", entry["revision"] + "^{commit}")
        run("docker", "exec", container, "mkdir", "-p", destination)
        run("docker", "cp", str(local) + "/.", container + ":" + destination)
        run("docker", "exec", "--user", "0", container, "chown", "-R", "1000:1000", destination)
        if entry["url"].startswith("gitsm://"):
            for subentry in submodule_entries(local, entry["revision"], repository, destination):
                prefetch(subentry, container)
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
    # Never mix the new recipe plan with earlier machine or layer revisions.
    with tempfile.TemporaryDirectory(dir=manifests) as directory:
        current = Path(directory)
        run("docker", "cp", args.container + ":/yocto/source-manifests/.", current)
        sources = {}
        hosts = {"downloads.yoctoproject.org", "sources.openembedded.org", "ftpmirror.gnu.org",
                 "sstate.yoctoproject.org", "hashserv.yoctoproject.org"}
        for path in sorted(current.glob("*.json")):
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
