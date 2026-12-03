"""Stage one regression script with its fixed output paths redirected."""
import re
import sys
from pathlib import Path

source, dest, root = map(Path, sys.argv[1:])
text = source.read_text()
text = re.sub(r"/state/(?=(?:[\w-]+\.log|c6\b|[\w-]+\.XXXXXX))", f"{root}/", text)
text = text.replace("/root/.config", str(dest.parent.parent / "cli"))
text = text.replace("head -c 1048576 /dev/urandom",
                    "python3 -c 'import secrets,sys; sys.stdout.buffer.write(secrets.token_bytes(1048576))'")
if source.name == "multinode-chain.sh":
    inventory = r'''
    if [ "$LAZY" = 1 ] && [ -n "$SERVER_PID" ]; then
        cache=$ISO/$LAYOUT/$NODE/home/container/dump-cache
        {
            printf '\n=== %s node=%s pid=%s cache=%s\n' "$(date -Is)" "$NODE" "$SERVER_PID" "$cache"
            find "$cache" -type l -printf '%p -> %l\n'
            find "$cache" -xtype l -printf 'unresolved %p -> %l\n'
            find "$cache" -name 'pages-*.img' -printf '%y %p %s\n'
        } >> "$SUITE_OUTPUT_8H/lazy-file-inventory.txt" 2>&1
    fi
'''
    text = text.replace("stop_node() {\n", "stop_node() {\n" + inventory, 1)
dest.write_text(text)
for helper in source.parent.iterdir():
    if helper.is_file() and helper.suffix not in (".sh", ".toml"):
        dest.with_name(helper.name).symlink_to(helper)
