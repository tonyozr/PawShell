import json
import subprocess
import sys
import tomllib
from pathlib import Path

version = tomllib.loads(Path("Cargo.toml").read_text())["workspace"]["package"]["version"]
if sys.argv[1] != f"v{version}":
    sys.exit(f"Tag {sys.argv[1]} does not match workspace version v{version}")

metadata = json.loads(subprocess.check_output(
    ["cargo", "metadata", "--format-version", "1", "--no-deps", "--locked"]
))
packages = {p["id"]: p for p in metadata["packages"]}
lock = tomllib.loads(Path("Cargo.lock").read_text())["package"]
for member in metadata["workspace_members"]:
    package = packages[member]
    name = package["name"]
    if package["version"] != version:
        sys.exit(f"{name} resolves to {package['version']}, expected {version}")
    locked = [p["version"] for p in lock if p["name"] == name and "source" not in p]
    if locked != [version]:
        sys.exit(f"{name} has local Cargo.lock versions {locked}, expected {version}")
