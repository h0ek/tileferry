#!/usr/bin/env python3
import argparse
import contextlib
import fcntl
import hashlib
import hmac
import http.client
import io
import json
import os
import platform
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import tomllib
import urllib.error
import urllib.parse
import urllib.request
import zipfile
from pathlib import Path

REPO = "https://github.com/h0ek/tileferry"
API = "https://api.github.com/repos/h0ek/tileferry/releases"
DOWNLOAD_HOSTS = {"github.com", "release-assets.githubusercontent.com", "objects.githubusercontent.com"}

APP_ID = "io.github.h0ek.TileFerry"
BINARIES = ("tileferry", "tileferry-run")
DESKTOP = APP_ID + ".desktop"
ICON = APP_ID + ".png"
INSTALLER = "tileferry-install.py"
MANIFEST = "tileferry-release.json"
FILES = (*BINARIES, DESKTOP, ICON, INSTALLER, MANIFEST, "LICENSE")
MAX_SIZE = 96 * 1024 * 1024
ELF_MACHINES = {"x86_64": 62, "aarch64": 183}
RELEASE_VERSION = re.compile(r"(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(?:-(alpha|beta|rc)\.(0|[1-9][0-9]*))?")
PASSTHROUGH = b'#!/bin/sh\nif [ "${1-}" = "--" ]; then shift; fi\nif [ "$#" -eq 0 ]; then exit 2; fi\nexec "$@"\n'


def architecture():
    arch = platform.machine()
    if sys.platform != "linux" or arch not in ELF_MACHINES:
        raise ValueError(f"Unsupported platform: {sys.platform} {arch}")
    return arch


def version_key(version):
    if not isinstance(version, str) or not (match := RELEASE_VERSION.fullmatch(version)):
        raise ValueError("Invalid TileFerry version")
    major, minor, patch, channel, sequence = match.groups()
    rank = {"alpha": 0, "beta": 1, "rc": 2, None: 3}
    return int(major), int(minor), int(patch), rank[channel], int(sequence or 0)


def read_limited(path, limit=MAX_SIZE):
    with path.open("rb") as stream:
        data = stream.read(limit + 1)
    if len(data) > limit:
        raise ValueError(f"{path.name} exceeds its size limit")
    return data


def write_file(path, data, mode=0o644):
    with path.open("xb") as stream:
        os.fchmod(stream.fileno(), mode)
        stream.write(data)
        stream.flush()
        os.fsync(stream.fileno())


def sync_directory(path):
    descriptor = os.open(path, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(descriptor)
    finally:
        os.close(descriptor)


def atomic_entry(path, prepare):
    path.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=".tileferry-", dir=path.parent) as temp:
        entry = Path(temp) / "entry"
        prepare(entry)
        os.replace(entry, path)
        sync_directory(path.parent)


def link(path, target):
    if path.is_symlink() and path.readlink() == target:
        return
    atomic_entry(path, lambda entry: entry.symlink_to(target))


def source_files(repo, binaries):
    version = tomllib.loads((repo / "Cargo.toml").read_text())["package"]["version"]
    version_key(version)
    return {
        **{name: read_limited(binaries / name) for name in BINARIES},
        DESKTOP: read_limited(repo / "data" / DESKTOP),
        ICON: read_limited(repo / "data" / ICON),
        INSTALLER: read_limited(Path(__file__)),
        MANIFEST: json.dumps({"format": 1, "version": version, "arch": architecture()}).encode(),
        "LICENSE": read_limited(repo / "LICENSE"),
    }


def package_files(path):
    if isinstance(path, Path) and path.is_dir():
        return {name: read_limited(path / name) for name in FILES}
    with zipfile.ZipFile(path) as archive:
        infos = archive.infolist()
        if len(infos) != len(FILES) or {item.filename for item in infos} != set(FILES):
            raise ValueError("Unexpected files in the release archive")
        if sum(item.file_size for item in infos) > MAX_SIZE:
            raise ValueError("Release archive exceeds the expanded size limit")
        for item in infos:
            mode = stat.S_IFMT(item.external_attr >> 16)
            if (item.is_dir() or mode not in (0, stat.S_IFREG) or item.flag_bits & 1
                    or item.compress_type not in (zipfile.ZIP_STORED, zipfile.ZIP_DEFLATED)):
                raise ValueError("Release archive must contain unencrypted regular files")
        return {name: archive.read(name) for name in FILES}


def asset_name():
    return f"tileferry-linux-{architecture()}.zip"


def make_archive(files, destination):
    version = validate(files)
    destination.mkdir(parents=True, exist_ok=True)
    path = destination / asset_name()

    def prepare(entry):
        with zipfile.ZipFile(entry, "x", compression=zipfile.ZIP_DEFLATED) as archive:
            for name in FILES:
                archive.writestr(name, files[name])

    atomic_entry(path, prepare)
    print(f"TileFerry {version}: {path}")


class SafeRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        url = urllib.parse.urlsplit(newurl)
        if url.scheme != "https" or url.netloc not in DOWNLOAD_HOSTS:
            raise ValueError("Unexpected GitHub download redirect")
        return super().redirect_request(req, fp, code, msg, headers, newurl)


def fetch(url, limit, download=False):
    request = urllib.request.Request(url, headers={"User-Agent": "TileFerry"})
    if not download:
        request.add_header("Accept", "application/vnd.github+json")
        request.add_header("X-GitHub-Api-Version", "2022-11-28")
    opener = urllib.request.build_opener(SafeRedirect())
    with opener.open(request, timeout=12) as response:
        try:
            payload = response.read(limit + 1)
        except http.client.HTTPException as error:
            raise ValueError(f"Incomplete GitHub response: {error}") from error
    if len(payload) > limit:
        raise ValueError("Response exceeds the allowed size")
    return payload


def release_version(release, installed):
    if not isinstance(release, dict) or release.get("draft") or (release.get("prerelease") and "-" not in installed):
        return None
    tag = release.get("tag_name", "")
    if not isinstance(tag, str) or not tag.startswith("v"):
        return None
    version = tag[1:]
    if not RELEASE_VERSION.fullmatch(version):
        return None
    if bool(release.get("prerelease")) != ("-" in version):
        return None
    return version


def find_update(installed):
    best_key = version_key(installed)
    best = None
    page = 1
    page_size = 100
    while True:
        releases = json.loads(fetch(f"{API}?per_page={page_size}&page={page}", 8 * 1024 * 1024))
        if not isinstance(releases, list):
            raise ValueError("Unexpected GitHub response")
        if page == 1 and not releases:
            return {"status": "no_releases"}
        for release in releases:
            version = release_version(release, installed)
            if version is not None and (key := version_key(version)) > best_key:
                best_key = key
                best = (version, release)
        if len(releases) < page_size:
            break
        page += 1
    if best is None:
        return {"status": "current"}
    version, release = best
    status = "available" if matching_asset(release, version) else "unavailable"
    return {"status": status, "version": version}


def matching_asset(release, version):
    name = asset_name()
    url = f"{REPO}/releases/download/v{version}/{name}"
    assets = release.get("assets")
    if not isinstance(assets, list):
        return None
    for asset in assets:
        if not isinstance(asset, dict):
            continue
        digest = asset.get("digest")
        size = asset.get("size")
        if (asset.get("name") == name and asset.get("state") == "uploaded"
                and asset.get("browser_download_url") == url
                and type(size) is int and 0 < size <= MAX_SIZE
                and isinstance(digest, str) and re.fullmatch(r"sha256:[0-9a-f]{64}", digest)):
            return url, digest.removeprefix("sha256:"), size
    return None


def download_release(version, installed):
    if version_key(version) <= version_key(installed):
        raise ValueError("The chosen version is already installed or older")
    release = json.loads(fetch(API + f"/tags/v{version}", 4 * 1024 * 1024))
    if release_version(release, installed) != version:
        raise ValueError("The release tag or channel changed")
    asset = matching_asset(release, version)
    if asset is None:
        raise ValueError("The selected release has no verified package for this platform")
    url, digest, size = asset
    data = fetch(url, size, download=True)
    if len(data) != size or not hmac.compare_digest(hashlib.sha256(data).hexdigest(), digest):
        raise ValueError("The downloaded package does not match GitHub's SHA-256 digest")
    return package_files(io.BytesIO(data))


def validate(files, expected=None):
    if set(files) != set(FILES) or sum(map(len, files.values())) > MAX_SIZE:
        raise ValueError("Incomplete or oversized release")
    manifest = json.loads(files[MANIFEST])
    version = manifest["version"]
    version_key(version)
    arch = architecture()
    if manifest["format"] != 1 or manifest["arch"] != arch:
        raise ValueError("Incompatible TileFerry package")
    if expected is not None and version != expected:
        raise ValueError("Release archive version does not match the GitHub tag")
    for name in BINARIES:
        data = files[name]
        if (len(data) < 64 or not data.startswith(b"\x7fELF\x02\x01\x01")
                or int.from_bytes(data[18:20], "little") != ELF_MACHINES[arch]):
            raise ValueError(f"{name} must be a 64-bit Linux ELF for {arch}")
    if not files[ICON].startswith(b"\x89PNG\r\n\x1a\n"):
        raise ValueError("Invalid application icon")
    return version


def desktop_entry(template, executable):
    name = str(executable)
    if any(ord(char) < 32 or ord(char) == 127 for char in name):
        raise ValueError("Unsupported character in the executable path")
    quoted = '"' + "".join("\\" + char if char in '\\"$`' else char
                           for char in name.replace("%", "%%")) + '"'
    lines = template.decode().splitlines()
    for prefix in ("Exec=", "TryExec="):
        if sum(line.startswith(prefix) for line in lines) != 1:
            raise ValueError("Invalid desktop entry template")
    output = [
        "Exec=" + quoted.replace("\\", "\\\\") if line.startswith("Exec=")
        else "TryExec=" + name.replace("\\", "\\\\") if line.startswith("TryExec=")
        else line
        for line in lines
    ]
    return ("\n".join(output) + "\n").encode()


class Installation:
    def __init__(self):
        home = Path(os.environ.get("HOME", ""))
        if not home.is_absolute() or os.geteuid() == 0:
            raise ValueError("Run as a regular user with an absolute HOME")
        data = Path(os.environ.get("XDG_DATA_HOME", ""))
        if not data.is_absolute():
            data = home / ".local/share"
        data = data.resolve()
        self.root = data / "tileferry-install"
        self.releases = self.root / "releases"
        self.current = self.root / "current"
        self.bin = home.resolve() / ".local/bin"
        self.desktop = data / "applications" / DESKTOP
        self.icon = data / "icons/hicolor/256x256/apps" / ICON

    @contextlib.contextmanager
    def locked(self):
        for directory in (self.root, self.releases):
            directory.mkdir(mode=0o700, parents=True, exist_ok=True)
            info = directory.lstat()
            if not stat.S_ISDIR(info.st_mode) or info.st_uid != os.geteuid() or info.st_mode & 0o022:
                raise ValueError("Unsafe TileFerry install directory")
        descriptor = os.open(self.root / ".install.lock", os.O_CREAT | os.O_WRONLY | os.O_NOFOLLOW, 0o600)
        with os.fdopen(descriptor, "w") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            yield

    def current_release(self):
        if not self.current.is_symlink():
            if self.current.exists():
                raise ValueError("Invalid TileFerry installation pointer")
            return None
        release = self.current.resolve(strict=True)
        if release.parent != self.releases.resolve() or not release.name.startswith("release-"):
            raise ValueError("Invalid TileFerry installation pointer")
        return release

    def installed_version(self):
        with self.locked():
            release = self.current_release()
            if release is None:
                raise ValueError("Install TileFerry before checking for updates")
            version = json.loads(read_limited(release / MANIFEST, 4096))["version"]
            version_key(version)
            return version

    def links(self):
        return {
            **{self.bin / name: self.current / name for name in BINARIES},
            self.desktop: self.current / DESKTOP,
            self.icon: self.current / ICON,
        }

    def activate(self, files, expected=None, update=False):
        version = validate(files, expected)
        with self.locked():
            old = self.current_release()
            links = self.links()
            if update:
                if old is None or any(not path.is_symlink() or path.readlink() != target
                                      for path, target in links.items()):
                    raise ValueError("Run the installer to repair the TileFerry installation")
                installed = json.loads(read_limited(old / MANIFEST, 4096))["version"]
                if version_key(installed) >= version_key(version):
                    return installed
            else:
                for path in links:
                    path.parent.mkdir(parents=True, exist_ok=True)
                    if path.is_dir() and not path.is_symlink():
                        raise ValueError(f"Cannot install over a directory: {path}")
            files = {**files, DESKTOP: desktop_entry(files[DESKTOP], self.bin / "tileferry")}
            stage = Path(tempfile.mkdtemp(prefix="release-", dir=self.releases))
            committed = False
            try:
                for name, data in files.items():
                    write_file(stage / name, data, 0o755 if name in BINARIES else 0o644)
                for name in BINARIES:
                    result = subprocess.run([stage / name, "--version"],
                                            capture_output=True, text=True, timeout=10)
                    if result.returncode:
                        detail = result.stderr.strip().splitlines()
                        raise ValueError(f"Cannot run {name}: {detail[-1] if detail else result.returncode}")
                    if result.stdout.strip() != f"{name} {version}":
                        raise ValueError(f"Unexpected version from {name}")
                sync_directory(stage)
                sync_directory(self.releases)
                link(self.current, Path("releases") / stage.name)
                committed = True
                if not update:
                    for path, target in links.items():
                        link(path, target)
            finally:
                if not committed and (not self.current.is_symlink() or self.current.readlink() != Path("releases") / stage.name):
                    shutil.rmtree(stage)
            retained = {stage.name, old.name if old else stage.name}
            for path in self.releases.iterdir():
                if path.name not in retained and path.name.startswith("release-") and not path.is_symlink():
                    shutil.rmtree(path, ignore_errors=True)
        return version

    def uninstall(self, remove_helper):
        with self.locked():
            installed = self.current_release()
            helper = self.bin / "tileferry-run"
            if remove_helper:
                helper.unlink(missing_ok=True)
            elif helper.exists() or helper.is_symlink():
                atomic_entry(helper, lambda entry: write_file(entry, PASSTHROUGH, 0o755))
                print(f"Steam passthrough retained at {helper}")
            for path in (self.bin / "tileferry", self.desktop, self.icon, self.current):
                path.unlink(missing_ok=True)
            if installed:
                for path in self.releases.iterdir():
                    if path.name.startswith("release-") and not path.is_symlink():
                        shutil.rmtree(path, ignore_errors=True)
        print("TileFerry removed. Game profiles were kept.")


def main():
    parser = argparse.ArgumentParser(prog=INSTALLER)
    commands = parser.add_subparsers(dest="command", required=True)
    source = commands.add_parser("source")
    source.add_argument("repo", type=Path)
    source.add_argument("binaries", type=Path)
    install = commands.add_parser("install")
    install.add_argument("package", nargs="?", type=Path, default=Path(__file__).resolve().parent)
    package = commands.add_parser("package")
    package.add_argument("repo", type=Path)
    package.add_argument("binaries", type=Path)
    package.add_argument("destination", type=Path)
    commands.add_parser("check")
    update = commands.add_parser("update")
    update.add_argument("version")
    uninstall = commands.add_parser("uninstall")
    uninstall.add_argument("--remove-helper", action="store_true")
    args = parser.parse_args()
    if args.command == "package":
        make_archive(source_files(args.repo, args.binaries), args.destination)
        return
    installation = Installation()
    if args.command == "check":
        print(json.dumps(find_update(installation.installed_version())))
    elif args.command == "update":
        installed = installation.installed_version()
        if version_key(args.version) > version_key(installed):
            files = download_release(args.version, installed)
            installed = installation.activate(files, expected=args.version, update=True)
        print(installed)
    elif args.command == "uninstall":
        installation.uninstall(args.remove_helper)
    else:
        files = source_files(args.repo, args.binaries) if args.command == "source" else package_files(args.package)
        version = installation.activate(files)
        print(f"Installed TileFerry {version} at {installation.bin / 'tileferry'}")


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, KeyError, TypeError, zipfile.BadZipFile, subprocess.SubprocessError) as error:
        sys.exit(f"TileFerry: {error}")
