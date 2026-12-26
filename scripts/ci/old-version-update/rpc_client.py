"""Minimal framed JSON-RPC 2.0 client for tammad's local Unix domain socket.

Wire format (crates/tammad/src/ipc/codec.rs):
    +----------------------+-----------+----------------------+
    | u32 BE body length L | kind (u8) | payload (L - 1 bytes)|
    +----------------------+-----------+----------------------+
    kind = 0x01 (UTF-8 JSON-RPC 2.0), 2 <= L <= 1 MiB.
"""

from __future__ import annotations

import json
import socket
import struct
from pathlib import Path
from typing import Any

FRAME_KIND_JSON = 0x01
MAX_FRAME_BYTES = 1024 * 1024


class RpcError(RuntimeError):
    """Structured JSON-RPC error returned by tammad."""

    def __init__(self, method: str, code: int, message: str, data: Any = None) -> None:
        self.method = method
        self.code = code
        self.rpc_message = message
        self.data = data
        detail = f" (data={json.dumps(data, sort_keys=True)})" if data is not None else ""
        super().__init__(f"RPC {method} failed [{code}]: {message}{detail}")


def _recv_exact(sock: socket.socket, count: int) -> bytes:
    chunks: list[bytes] = []
    remaining = count
    while remaining > 0:
        chunk = sock.recv(remaining)
        if not chunk:
            raise ConnectionError("daemon closed the socket before the frame completed")
        chunks.append(chunk)
        remaining -= len(chunk)
    return b"".join(chunks)


class DaemonClient:
    """Synchronous framed JSON-RPC client over tammad's Unix domain socket."""

    def __init__(
        self,
        socket_path: Path | str,
        *,
        client_name: str = "tamma-upgrade-test",
        client_version: str = "1.0.0",
        user_session_secret: str | None = None,
        timeout: float = 30.0,
    ) -> None:
        self._socket_path = str(socket_path)
        self._timeout = timeout
        self._sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self._sock.settimeout(timeout)
        self._sock.connect(self._socket_path)
        self._next_id = 1
        self.hello_ack: dict[str, Any] = {}
        try:
            hello_params: dict[str, Any] = {
                "protocol": {"major": 1, "minor": 0},
                "client": {"name": client_name, "version": client_version},
                "encodings": ["json"],
                "features": [],
            }
            if user_session_secret is not None:
                hello_params["user_session"] = {
                    "kind": "capability",
                    "secret": user_session_secret,
                }
            ack = self.call("daemon.hello", hello_params)
            if not isinstance(ack, dict):
                raise RuntimeError(f"unexpected daemon.hello ack: {type(ack).__name__}")
            self.hello_ack = ack
        except Exception:
            self.close()
            raise

    def __enter__(self) -> "DaemonClient":
        return self

    def __exit__(self, *_: object) -> None:
        self.close()

    def close(self) -> None:
        try:
            self._sock.close()
        except OSError:
            pass

    def _send_json(self, obj: dict[str, Any]) -> None:
        payload = json.dumps(obj, separators=(",", ":")).encode("utf-8")
        body_len = len(payload) + 1
        if body_len > MAX_FRAME_BYTES:
            raise ValueError(f"frame body {body_len} exceeds {MAX_FRAME_BYTES} bytes")
        header = struct.pack(">IB", body_len, FRAME_KIND_JSON)
        self._sock.sendall(header + payload)

    def _recv_json(self) -> dict[str, Any]:
        raw_len = _recv_exact(self._sock, 4)
        (body_len,) = struct.unpack(">I", raw_len)
        if body_len < 2 or body_len > MAX_FRAME_BYTES:
            raise RuntimeError(f"invalid frame body length: {body_len}")
        body = _recv_exact(self._sock, body_len)
        kind = body[0]
        if kind != FRAME_KIND_JSON:
            raise RuntimeError(f"unsupported frame kind: 0x{kind:02x}")
        decoded = json.loads(body[1:].decode("utf-8"))
        if not isinstance(decoded, dict):
            raise RuntimeError(f"expected JSON object frame, got {type(decoded).__name__}")
        return decoded

    def call(self, method: str, params: dict[str, Any] | None = None) -> Any:
        req_id = self._next_id
        self._next_id += 1
        req: dict[str, Any] = {
            "jsonrpc": "2.0",
            "id": req_id,
            "method": method,
            "params": {} if params is None else params,
        }
        self._send_json(req)
        while True:
            msg = self._recv_json()
            # Ignore interleaved server-pushed notifications (no matching id).
            if "id" not in msg:
                continue
            if msg["id"] != req_id and msg["id"] is not None:
                continue
            if msg.get("error") is not None:
                err = msg["error"]
                raise RpcError(
                    method,
                    int(err.get("code", -1)),
                    str(err.get("message", "unknown error")),
                    err.get("data"),
                )
            return msg.get("result")
