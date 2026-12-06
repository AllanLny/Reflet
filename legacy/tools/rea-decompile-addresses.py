import json
import os
import subprocess
import sys

REA = "/Users/allan/project/rea/scripts/rea.mjs"
OUT = sys.argv[1]
TARGET = sys.argv[2]
ADDRESSES = sys.argv[3:]

env = os.environ.copy()
env["GHIDRA_INSTALL_DIR"] = os.path.expanduser("~/Applications/ghidra_12.2_PUBLIC")
env["JAVA_HOME"] = os.path.expanduser("~/Applications/jdk-25.0.5.1+2/Contents/Home")
env["PATH"] = env["JAVA_HOME"] + "/bin:" + env["PATH"]
env["REA_GHIDRA_STARTUP_TIMEOUT_MS"] = "2700000"

proc = subprocess.Popen(
    ["node", REA, "mcp"],
    stdin=subprocess.PIPE,
    stdout=subprocess.PIPE,
    stderr=open(os.path.join(OUT, "server.err"), "w"),
    text=True,
    bufsize=1,
    env=env,
)

counter = [0]


def send(obj):
    proc.stdin.write(json.dumps(obj) + "\n")
    proc.stdin.flush()


def recv_for(msg_id):
    while True:
        line = proc.stdout.readline()
        if not line:
            raise EOFError("server closed")
        line = line.strip()
        if not line:
            continue
        try:
            msg = json.loads(line)
        except json.JSONDecodeError:
            continue
        if msg.get("id") == msg_id:
            return msg


def call(name, args, label):
    counter[0] += 1
    mid = counter[0]
    print("->", label, flush=True)
    send({"jsonrpc": "2.0", "id": mid, "method": "tools/call",
          "params": {"name": name, "arguments": args}})
    msg = recv_for(mid)
    with open(os.path.join(OUT, label + ".json"), "w") as fh:
        json.dump(msg, fh, indent=1)
    result = msg.get("result", {})
    if result.get("isError"):
        print("   tool error:", str(result.get("content"))[:200], flush=True)
        return None
    normalized = (result.get("structuredContent") or {}).get("normalized_result")
    print("   <=", label, "->", type(normalized).__name__, flush=True)
    return result


try:
    send({"jsonrpc": "2.0", "id": 900, "method": "initialize", "params": {
        "protocolVersion": "2025-06-18", "capabilities": {},
        "clientInfo": {"name": "rea-driver", "version": "1"}}})
    recv_for(900)
    send({"jsonrpc": "2.0", "method": "notifications/initialized"})

    opened = call("open_binary", {"path": TARGET, "provider_id": "ghidra"}, "01_open")
    if opened is None:
        raise SystemExit("open failed")

    for index, address in enumerate(ADDRESSES, start=2):
        call("procedure_pseudo_code", {"procedure": address, "detail": "complete"},
             "0%d_pseudo_%s" % (index, address.replace("0x", "")))
finally:
    proc.terminate()
    try:
        proc.wait(timeout=15)
    except subprocess.TimeoutExpired:
        proc.kill()
