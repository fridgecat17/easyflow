#!/usr/bin/env python3
"""easyflow 剪切板中转：只绑 127.0.0.1，经 SSH 隧道访问。"""

from __future__ import annotations

import hmac
import os
import socket
import socketserver
import struct
import threading
from pathlib import Path

HOST = "127.0.0.1"
PORT = int(os.environ.get("EASYFLOW_RELAY_PORT", "47657"))
TOKEN_PATH = Path(os.environ.get("EASYFLOW_RELAY_TOKEN", Path(__file__).with_name("token")))
MAGIC = "EASYRELAY1"
MAX_FRAME = 8 * 1024 * 1024 + 64
READ_TIMEOUT = 180
KIND_CLIP = 1
KIND_PING = 2
KIND_PRESENCE = 3

_lock = threading.Lock()
_rooms: dict[str, list["Client"]] = {}


def load_token() -> str:
    text = TOKEN_PATH.read_text(encoding="utf-8").strip()
    if len(text) < 16:
        raise SystemExit(f"token 太短或不存在: {TOKEN_PATH}")
    return text


TOKEN = load_token()


class Client:
    def __init__(self, sock: socket.socket, group: str, channel: str):
        self.sock = sock
        self.group = group
        self.channel = channel
        self.locked = False
        self.wlock = threading.Lock()

    def send_frame(self, kind: int, payload: bytes) -> None:
        frame = struct.pack("!BI", kind, len(payload)) + payload
        with self.wlock:
            self.sock.sendall(frame)


def read_line(sock: socket.socket, limit: int = 512) -> str:
    buf = bytearray()
    while len(buf) < limit:
        b = sock.recv(1)
        if not b:
            raise ConnectionError("handshake eof")
        if b == b"\n":
            return buf.decode("utf-8", "strict").rstrip("\r")
        buf.extend(b)
    raise ValueError("handshake line too long")


def read_exact(sock: socket.socket, n: int) -> bytes:
    buf = bytearray()
    while len(buf) < n:
        chunk = sock.recv(n - len(buf))
        if not chunk:
            raise ConnectionError("eof")
        buf.extend(chunk)
    return bytes(buf)


def join_room(client: Client) -> None:
    with _lock:
        room = _rooms.setdefault(client.group, [])
        # 同一通道只保留最新连接，避免重连残留
        stale = [c for c in room if c.channel == client.channel]
        for c in stale:
            room.remove(c)
            try:
                c.sock.close()
            except OSError:
                pass
        room.append(client)


def leave_room(client: Client) -> None:
    with _lock:
        room = _rooms.get(client.group)
        if not room:
            return
        if client in room:
            room.remove(client)
        if not room:
            _rooms.pop(client.group, None)


def peers_of(client: Client) -> list[Client]:
    with _lock:
        return [c for c in _rooms.get(client.group, []) if c is not client]


def room_channels(group: str) -> bytes:
    with _lock:
        # 同一通道以最新连接的锁屏状态为准（join_room 已保证去重）
        state: dict[str, bool] = {}
        for c in _rooms.get(group, []):
            if c.channel:
                state[c.channel] = c.locked
    parts = [f"{ch}:locked" if locked else ch for ch, locked in sorted(state.items())]
    return ",".join(parts).encode("utf-8")


def broadcast_presence(group: str) -> None:
    payload = room_channels(group)
    with _lock:
        targets = list(_rooms.get(group, []))
    for c in targets:
        try:
            c.send_frame(KIND_PRESENCE, payload)
        except OSError:
            pass


class Handler(socketserver.BaseRequestHandler):
    def handle(self) -> None:
        sock: socket.socket = self.request
        sock.settimeout(15)
        client: Client | None = None
        try:
            magic = read_line(sock)
            token = read_line(sock)
            group = read_line(sock, 128)
            channel = read_line(sock, 16)
            if magic != MAGIC or not hmac.compare_digest(token, TOKEN):
                print("reject auth", flush=True)
                sock.sendall(b"ERR auth\n")
                return
            if not group or len(group) > 64:
                print("reject group", flush=True)
                sock.sendall(b"ERR group\n")
                return
            sock.sendall(b"OK\n")
            sock.settimeout(READ_TIMEOUT)
            client = Client(sock, group, channel or "?")
            join_room(client)
            print(f"connect group={client.group} ch={client.channel}", flush=True)
            broadcast_presence(group)
            while True:
                hdr = read_exact(sock, 5)
                kind, n = struct.unpack("!BI", hdr)
                if n > MAX_FRAME:
                    print(f"drop oversized frame group={client.group} ch={client.channel} len={n}", flush=True)
                    break
                payload = read_exact(sock, n) if n else b""
                if kind == KIND_PING:
                    # 兼容旧版空 payload；新版带 1 字节锁屏标志（0/1）
                    if n >= 1:
                        locked = bool(payload[0] & 0x01)
                        if locked != client.locked:
                            client.locked = locked
                            broadcast_presence(client.group)
                    client.send_frame(KIND_PING, b"")
                    continue
                if kind != KIND_CLIP:
                    print(f"drop unknown kind group={client.group} ch={client.channel} kind={kind}", flush=True)
                    break
                for peer in peers_of(client):
                    try:
                        peer.send_frame(KIND_CLIP, payload)
                    except OSError:
                        pass
        except TimeoutError:
            tag = f"group={client.group} ch={client.channel}" if client else "handshake"
            print(f"timeout {tag}", flush=True)
        except ConnectionError as e:
            tag = f"group={client.group} ch={client.channel}" if client else "handshake"
            print(f"closed {tag}: {e}", flush=True)
        except (OSError, ValueError, UnicodeError) as e:
            tag = f"group={client.group} ch={client.channel}" if client else "handshake"
            print(f"error {tag}: {e}", flush=True)
        finally:
            if client is not None:
                leave_room(client)
                broadcast_presence(client.group)
                print(f"disconnect group={client.group} ch={client.channel}", flush=True)
            try:
                sock.close()
            except OSError:
                pass


class Server(socketserver.ThreadingTCPServer):
    allow_reuse_address = True
    daemon_threads = True


def main() -> None:
    with Server((HOST, PORT), Handler) as srv:
        print(f"easyflow-relay on {HOST}:{PORT}", flush=True)
        srv.serve_forever()


if __name__ == "__main__":
    main()
