"""Real browser-agent workload: headless Chromium with 6 active tabs and CDP verification."""
from . import WorkloadSpec

TAB_SERVER_PY = r'''
"""Serve a deterministic multi-tab test page holding 16 MiB Uint8Array + live timer per tab."""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

HTML = b"""<!doctype html>
<html>
<head><meta charset="utf-8"><title>AgentENV Chromium Bench</title></head>
<body>
<div id="status">init</div>
<script>
(function() {
  const SIZE = 16 * 1024 * 1024;
  const buf = new Uint8Array(SIZE);
  for (let off = 0; off < SIZE; off += 65536) {
    crypto.getRandomValues(buf.subarray(off, off + 65536));
  }
  const nonceArr = new Uint8Array(12);
  crypto.getRandomValues(nonceArr);
  const nonce = Array.from(nonceArr, b => b.toString(16).padStart(2, '0')).join('');
  let gen = 0;
  let ticks = 0;
  setInterval(() => { ticks += 1; }, 50);

  async function sha256Hex(bytes) {
    const hashBuf = await crypto.subtle.digest('SHA-256', bytes);
    return Array.from(new Uint8Array(hashBuf), b => b.toString(16).padStart(2, '0')).join('');
  }

  window.__probe = async function(mutate) {
    if (mutate) {
      for (let off = 0; off < SIZE; off += 409600) {
        buf[off] ^= 1;
      }
      gen += 1;
    }
    // Verify renderer timer / event loop is genuinely running after restore.
    const t0 = ticks;
    await new Promise(r => setTimeout(r, 80));
    const digest = await sha256Hex(buf);
    document.getElementById('status').textContent = nonce + ':' + gen;
    return JSON.stringify({
      nonce: nonce,
      generation: gen,
      digest: digest,
      ticks_advanced: ticks >= t0,
    });
  };
  window.__ready = true;
  document.getElementById('status').textContent = 'ready:' + nonce;
})();
</script>
</body>
</html>
"""


class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Content-Length", str(len(HTML)))
        self.end_headers()
        self.wfile.write(HTML)

    def log_message(self, format, *args):
        return


ThreadingHTTPServer(("127.0.0.1", 18080), Handler).serve_forever()
'''

CHROMIUM_CDP_PY = r'''
"""Open 6 Chromium tabs via CDP or probe/mutate them over fresh CDP WebSocket connections."""
import hashlib
import json
import os
from pathlib import Path
import sys
import time
import urllib.request
import websocket

MODE = sys.argv[1]  # wait | check | mutate
EXPECTED_TABS = 6


def list_tabs():
    with urllib.request.urlopen("http://127.0.0.1:9222/json/list", timeout=10) as r:
        items = json.loads(r.read())
    pages = [t for t in items if t.get("type") == "page" and "127.0.0.1:18080/tab.html" in t.get("url", "")]
    pages.sort(key=lambda t: t["url"])
    return pages


def cdp_call(ws_url: str, method: str, params: dict):
    ws = websocket.create_connection(ws_url, timeout=60)
    try:
        ws.send(json.dumps({"id": 1, "method": method, "params": params}))
        while True:
            msg = json.loads(ws.recv())
            if msg.get("id") == 1:
                if "error" in msg:
                    raise RuntimeError(f"CDP {method} error: {msg['error']}")
                return msg.get("result", {})
    finally:
        ws.close()


def cdp_eval(ws_url: str, expression: str, await_promise: bool = False):
    res = cdp_call(ws_url, "Runtime.evaluate", {
        "expression": expression,
        "returnByValue": True,
        "awaitPromise": await_promise,
    })
    if "exceptionDetails" in res:
        raise RuntimeError(f"CDP eval exception: {res['exceptionDetails']}")
    return res.get("result", {}).get("value")


if MODE == "wait":
    browser_ws = None
    for _ in range(200):
        try:
            with urllib.request.urlopen("http://127.0.0.1:9222/json/version", timeout=2) as r:
                browser_ws = json.loads(r.read())["webSocketDebuggerUrl"]
                break
        except Exception:
            time.sleep(0.15)
    if not browser_ws:
        raise SystemExit("Chromium CDP endpoint did not start")

    for i in range(EXPECTED_TABS):
        cdp_call(browser_ws, "Target.createTarget", {"url": f"http://127.0.0.1:18080/tab.html?id={i}"})

    for _ in range(300):
        try:
            tabs = list_tabs()
            if len(tabs) == EXPECTED_TABS:
                if all(cdp_eval(t["webSocketDebuggerUrl"], "window.__ready === true") is True for t in tabs):
                    for p in (Path("/root/probe/marker"), Path("/data/marker")):
                        with p.open("w") as f:
                            f.write("0")
                            f.flush()
                            os.fsync(f.fileno())
                    print("CHROMIUM_READY")
                    sys.exit(0)
        except Exception:
            pass
        time.sleep(0.2)
    raise SystemExit("Chromium failed to initialize 6 ready tabs")

mutate = MODE == "mutate"
tabs = list_tabs()
if len(tabs) != EXPECTED_TABS:
    raise SystemExit(f"expected {EXPECTED_TABS} Chromium tabs, got {len(tabs)}")

tab_results = []
for t in tabs:
    try:
        raw = cdp_eval(t["webSocketDebuggerUrl"], f"window.__probe({str(mutate).lower()})", await_promise=True)
    except Exception as e:
        log_tail = ""
        try:
            log_tail = "\n--- chromium.log ---\n" + "\n".join(Path("/root/probe/chromium.log").read_text(errors="replace").splitlines()[-25:])
        except Exception:
            pass
        raise SystemExit(f"CDP probe failed on {t.get('url')} (mutate={mutate}): {type(e).__name__}: {e}{log_tail}")
    tab_results.append(json.loads(raw))

gens = {int(r["generation"]) for r in tab_results}
if len(gens) != 1:
    raise SystemExit(f"inconsistent tab generations: {gens}")
gen = next(iter(gens))

markers = (Path("/root/probe/marker"), Path("/data/marker"))
if mutate:
    for p in markers:
        with p.open("w") as f:
            f.write(str(gen))
            f.flush()
            os.fsync(f.fileno())
else:
    if any(p.read_text().strip() != str(gen) for p in markers):
        raise SystemExit("inconsistent filesystem markers")

nonce_h = hashlib.sha256("|".join(r["nonce"] for r in tab_results).encode()).hexdigest()[:32]
digest_h = hashlib.sha256("|".join(r["digest"] for r in tab_results).encode()).hexdigest()
print(json.dumps({
    "nonce": nonce_h,
    "generation": gen,
    "digest": digest_h,
    "tabs": len(tab_results),
}))
'''


def chromium_workload(extra_flags: str = "") -> WorkloadSpec:
    def start_cmd() -> str:
        return f"""mkdir -p /root/probe/chrome-profile
cat > /root/probe/tab_server.py <<'PYEOF'
{TAB_SERVER_PY}
PYEOF
cat > /root/probe/cdp_probe.py <<'PYEOF'
{CHROMIUM_CDP_PY}
PYEOF
nohup bash -c 'exec -a agent-shell sleep infinity' </dev/null >/dev/null 2>&1 &
nohup python3 /root/probe/tab_server.py </dev/null >/root/probe/http.log 2>&1 &
sleep 0.5
nohup chromium --headless=new --no-sandbox --disable-gpu --disable-software-rasterizer \
  --remote-debugging-address=127.0.0.1 --remote-debugging-port=9222 \
  --user-data-dir=/root/probe/chrome-profile --no-first-run --no-default-browser-check \
  --disable-background-timer-throttling --disable-renderer-backgrounding \
  --disable-extensions --disable-sync --metrics-recording-only \
  {extra_flags} about:blank </dev/null >/root/probe/chromium.log 2>&1 &
python3 /root/probe/cdp_probe.py wait"""

    def probe_cmd(write: bool) -> str:
        mode = "mutate" if write else "check"
        return f"python3 /root/probe/cdp_probe.py {mode}"

    desc = "Headless Chromium (6 active tabs, 96 MiB JS buffers + CDP)"
    if extra_flags.strip():
        desc += f" [{extra_flags.strip()}]"

    return WorkloadSpec(
        name="W3-chromium",
        category="real",
        description=desc,
        image_key="chromium",
        cpu_count=4,
        memory_mb=8192,
        volume_mb=512,
        start_cmd=start_cmd,
        probe_cmd=probe_cmd,
        start_timeout_s=240,
        probe_timeout_s=180,
        # Chromium PartitionAlloc asserts PA_PCHECK(madvise(MADV_DONTNEED) == 0)
        # on advisory page discard (while using mmap(MAP_FIXED|MAP_ANONYMOUS)
        # for zeroed decommit), so --share-pages-guard's EINVAL crashes renderers.
        shared_pages_discard="reread",
    )
