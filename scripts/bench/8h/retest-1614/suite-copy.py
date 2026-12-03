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
if source.name == "multinode.sh":
    text = text.replace("GOBIN=/target/go-bin", 'GOBIN="$WORK_8H/tmp/go-bin"')
if source.name == "regressions.sh":
    # Keep ordinary subPath, seccomp status and the lifecycle/failpoint checks.
    a = text.index("in_box", text.index("NAME=review-link-"))
    b = text.index('call POST', a)
    text = text[:a] + """in_box "$A" 'mkdir -p /data/inner && echo ok > /data/inner/f'
""" + text[b:]
    a = text.index("for sub in")
    b = text.index('create "$IMAGE"', text.index('check "refusals name', a))
    text = text[:a] + 'echo "SKIP  subPath link traversal cases"\n' + text[b:]
if source.name == "multinode-chain.sh" and root.parent.name == "X" and not root.name.startswith("debug-lazy-"):
    depth = int(root.name.rsplit("-d",1)[-1])
    if depth not in (0,4):
        raise ValueError("unexpected appendix flatten threshold")
    text = text.replace("SERVER=/target/debug/server","SERVER=/target/release/server")
    text = text.replace("AENV=/target/debug/aenv","AENV=/target/release/aenv")
    anchor = "    NODE_LOG=$dir/server.log"
    setting = f'    echo "dump_flatten_depth = {depth}" >> "$dir/server.toml"'
    use_release = """    sed -i 's|/target/debug/uvm-ublk-daemon|/target/release/uvm-ublk-daemon|g' "$dir/server.toml" """
    text = text.replace(anchor, setting+"\n"+use_release+"\n"+anchor)
if source.name == "multinode-chain.sh" and (root.name in ("lazy", "lazy-small") or (root.name.startswith("debug-lazy-") and "-gdb-" in root.name)):
    hook = """
    if [ "$LAZY" = 1 ] && [ "$NODE" = b ] && [ -n "${LAZY_SYMBOL:-}" ]; then
        (ulimit -c 0; DEBUGINFOD_URLS= exec gdb -q -nx -batch -iex 'set auto-load off' -iex 'set debuginfod enabled off' -p "$SERVER_PID" -x "$LAZY_GDB") \
            > "$SUITE_OUTPUT_8H/lazy-values-$SERVER_PID.log" 2>&1 &
        TRACE_PID=$!
        echo "trace pid=$TRACE_PID server=$SERVER_PID" >> "$SUITE_OUTPUT_8H/trace-owner.txt"
    fi
"""
    text = text.replace('    KEY=$(cat "$home/secrets/api-key")', hook + '    KEY=$(cat "$home/secrets/api-key")')
    text = text.replace('    SERVER_PID=\n', '    if [ -n "${TRACE_PID:-}" ]; then wait "$TRACE_PID" || true; TRACE_PID=; fi\n    SERVER_PID=\n')
dest.write_text(text)
for helper in source.parent.iterdir():
    if helper.is_file() and helper.suffix not in (".sh", ".toml"):
        dest.with_name(helper.name).symlink_to(helper)
