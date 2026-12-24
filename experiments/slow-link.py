"""Stands between two agents on one PC and behaves like a real network link.

    python slow-link.py LISTEN_PORT TARGET_PORT MBIT ONE_WAY_MS [CUT_FILE]

While CUT_FILE exists nothing passes, as if the cable were pulled.
Set the peer's "addr" in peers.json to 127.0.0.1:LISTEN_PORT.
"""
import os, socket, sys, threading, time
from collections import deque

listen, target = int(sys.argv[1]), int(sys.argv[2])
rate, delay = float(sys.argv[3]) * 1e6 / 8, float(sys.argv[4]) / 1000
cut = sys.argv[5] if len(sys.argv) > 5 else None


class Direction:
    """One direction of the cable, shared by all connections."""

    def __init__(self):
        self.lock, self.free_at = threading.Lock(), 0.0

    def arrival(self, n):
        with self.lock:
            self.free_at = max(self.free_at, time.perf_counter()) + n / rate
            return self.free_at + delay


def pump(src, dst, way):
    queue, ready = deque(), threading.Semaphore(0)
    room = threading.Semaphore(64)

    def deliver():
        while True:
            ready.acquire()
            at, data = queue.popleft()
            while (wait := at - time.perf_counter()) > 0:
                time.sleep(wait)
            while cut and os.path.exists(cut):
                time.sleep(0.05)
            try:
                if not data:
                    dst.shutdown(socket.SHUT_WR)
                    return
                dst.sendall(data)
            except OSError:
                src.close()
                return
            room.release()

    threading.Thread(target=deliver, daemon=True).start()
    while True:
        try:
            data = src.recv(16384)
        except OSError:
            data = b""
        room.acquire()
        queue.append((way.arrival(len(data)), data))
        ready.release()
        if not data:
            return


there, back = Direction(), Direction()
server = socket.create_server(("127.0.0.1", listen))
while True:
    a, _ = server.accept()
    try:
        b = socket.create_connection(("127.0.0.1", target))
    except OSError:
        a.close()
        continue
    for s in (a, b):
        s.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
    threading.Thread(target=pump, args=(a, b, there), daemon=True).start()
    threading.Thread(target=pump, args=(b, a, back), daemon=True).start()
