#!/usr/bin/env python3
"""Minimal fake of mpv's JSON IPC, for testing the engine without audio/network.
Tracks 'play' for FAKE_TRACK_SECS (default 2) then emits eof; URLs containing FAIL emit an error."""
import json, os, socket, sys, threading, time

path = next(a.split("=", 1)[1] for a in sys.argv if a.startswith("--input-ipc-server="))
secs = float(os.environ.get("FAKE_TRACK_SECS", "2"))
if os.path.exists(path): os.unlink(path)
srv = socket.socket(socket.AF_UNIX); srv.bind(path); srv.listen(8)
clients, lock = [], threading.Lock()
S = {"pause": False, "volume": 100, "idle": True, "dur": 0.0, "t0": 0.0, "gen": 0, "start": 0.0, "paused_at": 0.0}

def send(c, o):
    try: c.sendall((json.dumps(o) + "\n").encode())
    except Exception: pass
def bcast(o):
    with lock:
        for c in list(clients): send(c, o)
def pos():
    if S["idle"]: return 0.0
    return S["paused_at"] if S["pause"] else S["start"] + time.time() - S["t0"]
def finish(gen, url):
    time.sleep(0.3 if "FAIL" in url else secs)
    if S["gen"] != gen: return
    S["idle"] = True
    bcast({"event": "property-change", "name": "idle-active", "data": True})
    bcast({"event": "end-file", "reason": "error" if "FAIL" in url else "eof"})
def handle(c):
    f = c.makefile("r")
    with lock: clients.append(c)
    for line in f:
        try: m = json.loads(line)
        except Exception: continue
        cmd, rid, data, err = m["command"], m.get("request_id"), None, "success"
        if cmd[0] == "observe_property":
            n = cmd[2]; data0 = {"pause": S["pause"], "duration": None, "volume": S["volume"], "idle-active": S["idle"]}[n]
            send(c, {"event": "property-change", "id": cmd[1], "name": n, "data": data0})
        elif cmd[0] == "set_property":
            if cmd[1] == "pause": S["pause"] = cmd[2]; S["paused_at"] = pos() if cmd[2] else 0; bcast({"event": "property-change", "name": "pause", "data": cmd[2]})
            if cmd[1] == "volume": S["volume"] = cmd[2]; bcast({"event": "property-change", "name": "volume", "data": cmd[2]})
        elif cmd[0] == "cycle":
            S["pause"] = not S["pause"]; S["paused_at"] = pos()
            bcast({"event": "property-change", "name": "pause", "data": S["pause"]})
        elif cmd[0] == "get_property":
            data = pos() if not S["idle"] else None
            if data is None: err = "property unavailable"
        elif cmd[0] == "seek":
            S["start"] = cmd[1]; S["t0"] = time.time(); S["paused_at"] = cmd[1]
        elif cmd[0] in ("stop",):
            S["gen"] += 1; S["idle"] = True
            bcast({"event": "end-file", "reason": "stop"}); bcast({"event": "property-change", "name": "idle-active", "data": True})
        elif cmd[0] == "loadfile":
            url = cmd[1]; opts = cmd[4] if len(cmd) > 4 else ""
            if not S["idle"]: bcast({"event": "end-file", "reason": "stop"})
            S["gen"] += 1; g = S["gen"]; S["idle"] = False
            S["start"] = float(opts.split("start=")[1]) if "start=" in opts else 0.0
            S["t0"] = time.time()
            bcast({"event": "start-file"}); bcast({"event": "property-change", "name": "idle-active", "data": False})
            if "FAIL" not in url:
                bcast({"event": "file-loaded"}); bcast({"event": "property-change", "name": "duration", "data": secs})
            threading.Thread(target=finish, args=(g, url), daemon=True).start()
        r = {"error": err, "request_id": rid}
        if data is not None: r["data"] = data
        send(c, r)
    with lock:
        if c in clients: clients.remove(c)
while True:
    c, _ = srv.accept(); threading.Thread(target=handle, args=(c,), daemon=True).start()
