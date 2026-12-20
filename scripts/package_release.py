"""Package one native target and test the actual contents of its archive."""
from pathlib import Path
import hashlib
import os
import platform
import subprocess
import sys
import tempfile
import zipfile

ROOT = Path(__file__).resolve().parents[1]
PLATFORMS = {
    "aarch64-apple-darwin": "macos-arm64",
    "x86_64-unknown-linux-musl": "linux-amd64",
    "aarch64-unknown-linux-musl": "linux-arm64",
    "x86_64-pc-windows-msvc": "windows-amd64",
}


def main():
    os.chdir(ROOT)
    target = os.getenv("VB_TARGET")
    if not target:
        host = subprocess.check_output(["rustc", "-vV"], text=True)
        target = next(v.split()[1] for v in host.splitlines() if v.startswith("host:"))
        target = target.replace("linux-gnu", "linux-musl")
    label = PLATFORMS[target]
    name = "vb.exe" if label.startswith("windows-") else "vb"
    print("Packaging", label, "on", platform.system(), platform.machine(), flush=True)
    subprocess.run(["cargo", "build", "--release", "--locked", "--bin", "vb", "--target", target], check=True)
    binary = Path(os.environ.get("CARGO_TARGET_DIR", "target")) / target / "release" / name
    out = ROOT / "dist" / f"rs-board-{label}.zip"
    out.parent.mkdir(exist_ok=True)
    with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as archive:
        archive.write(binary, name)
        for doc in ("LICENSE", "NOTICE", "THIRD-PARTY-NOTICES.txt", "QUICKSTART.md"):
            archive.write(doc)
    with tempfile.TemporaryDirectory(prefix="board release ") as tmp:
        with zipfile.ZipFile(out) as archive:
            archive.extractall(tmp)
        exe = Path(tmp) / name
        exe.chmod(0o755)
        subprocess.run([str(exe), "mcp", "--help"], check=True)
        subprocess.run([sys.executable, "acceptance/native.py", str(exe)], check=True)
    print(hashlib.sha256(out.read_bytes()).hexdigest(), out.name)


if __name__ == "__main__":
    main()
