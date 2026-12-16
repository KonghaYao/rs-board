"""Exercise the host release build or a specific unpacked release binary."""
from pathlib import Path
import os
import sys
import subprocess

root = Path(__file__).resolve().parents[1]
if __name__ == '__main__':
    binary = (Path(sys.argv[1]) if len(sys.argv) > 1 else
              root / "target" / "release" / ("vb.exe" if os.name == "nt" else "vb"))
    print("Testing", binary, flush=True)
    subprocess.run([str(binary), "--version"], check=True)
    out = root / "target"
    out.mkdir(exist_ok=True)
    subprocess.run([sys.executable, str(root / "acceptance" / "dogfood.py"),
                    str(out / "dogfood.json"), "--native", str(binary)], check=True)
