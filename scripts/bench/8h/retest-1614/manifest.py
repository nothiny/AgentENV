"""Digest a benchmark tree, distinguishing symlinks from regular files."""
from pathlib import Path
import hashlib
import json
import os
import sys
root=Path(sys.argv[1])
result={}
for path in sorted(root.rglob("*")):
    if path.is_symlink():
        value="symlink:"+os.readlink(path)
    elif path.is_file():
        value=hashlib.sha256(path.read_bytes()).hexdigest()
    else:
        continue
    result[str(path.relative_to(root))]=value
print(json.dumps(result,sort_keys=True,indent=1))
