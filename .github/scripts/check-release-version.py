import argparse
import json
import re
import subprocess
import tomllib
from pathlib import Path


def read_toml(path):
    return tomllib.loads(path.read_text())


def check_members(version):
    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--format-version", "1", "--no-deps", "--locked"]
    ))
    packages = {p["id"]: p for p in metadata["packages"]}
    lock = read_toml(lock_path)["package"]
    names = set()
    for member in metadata["workspace_members"]:
        package = packages[member]
        name = package["name"]
        names.add(name)
        if package["version"] != version:
            raise SystemExit(f"{name} resolves to {package['version']}, expected {version}")
        locked = [p["version"] for p in lock if p["name"] == name and "source" not in p]
        if locked != [version]:
            raise SystemExit(f"{name} has local Cargo.lock versions {locked}, expected {version}")
    return names


def replace_version(block, current, requested):
    line = f'version = "{current}"'
    updated, count = re.subn(f"(?m)^{re.escape(line)}$", f'version = "{requested}"', block)
    if count != 1:
        raise SystemExit("Expected one matching version line in the Cargo table")
    return updated


def version_tuple(value):
    component = r"(?:0|[1-9][0-9]*)"
    if not re.fullmatch(rf"{component}\.{component}\.{component}", value):
        raise SystemExit("Version must be X.Y.Z with no leading zeroes")
    return tuple(map(int, value.split(".")))


def prepare(current, requested):
    if version_tuple(requested) < version_tuple(current):
        raise SystemExit(f"Refusing downgrade from {current} to {requested}")
    names = check_members(current)
    if current == requested:
        return

    manifest = manifest_path.read_text()
    table = re.search(r"(?ms)^\[workspace\.package\]\n[^\[]*", manifest)
    if table is None:
        raise SystemExit("Missing workspace.package table")
    manifest = manifest[:table.start()] + replace_version(table[0], current, requested) + manifest[table.end():]
    blocks = re.split(r"(?m)(?=^\[\[package\]\]$)", lock_path.read_text())
    for index, block in enumerate(blocks):
        if block.startswith("[[package]]"):
            package = tomllib.loads(block)["package"][0]
            if "source" not in package and package["name"] in names:
                blocks[index] = replace_version(block, current, requested)
    manifest_path.write_text(manifest)
    lock_path.write_text("".join(blocks))
    if read_toml(manifest_path)["workspace"]["package"]["version"] != requested:
        raise SystemExit("Workspace version update failed")
    check_members(requested)


manifest_path = Path("Cargo.toml")
lock_path = Path("Cargo.lock")
parser = argparse.ArgumentParser()
parser.add_argument("--prepare", action="store_true")
parser.add_argument("value")
args = parser.parse_args()
version = read_toml(manifest_path)["workspace"]["package"]["version"]
if args.prepare:
    prepare(version, args.value)
elif args.value != f"v{version}":
    raise SystemExit(f"Tag {args.value} does not match workspace version v{version}")
else:
    check_members(version)
