#!/usr/bin/env python3
"""Minimal local HTTP wrapper around the vendored blocks.v1 reference server (`server.py`).

Listens on 127.0.0.1:0 (ephemeral port), prints `READY http://127.0.0.1:<port>` on stdout,
and routes `/v1/capabilities`, `/v1/workflows/active`, and `/v1/runs/{start,report,where,end}`
directly to `Server(..., piece=1).do(...)` so Rust tests exercise the real HTTP client and
strict 200 response parser against the unmodified reference server.
"""

import http.server
import json
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, "server"))

from server import Server, Who  # noqa: E402


def load_flow(rel_path: str) -> dict:
    with open(os.path.join(HERE, rel_path), "r", encoding="utf-8") as fh:
        return json.load(fh)


def main() -> None:
    flow_rel = sys.argv[1] if len(sys.argv) > 1 else "valid/two-steps-of-one-name.json"
    flow = load_flow(flow_rel)
    srv = Server((flow, "1.0.0"), piece=1)
    who = Who("person-1", True)
    faults = {
        "drop_next_report_reply": False,
        "override_next_where_number": None,
        "next_report_raw": None,
    }

    class Handler(http.server.BaseHTTPRequestHandler):
        def log_message(self, format: str, *args: object) -> None:
            return

        def _send_json(self, status: int, body: dict) -> None:
            raw = json.dumps(body).encode("utf-8")
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(raw)))
            self.send_header("Connection", "close")
            self.end_headers()
            self.wfile.write(raw)

        def do_GET(self) -> None:
            if self.path == "/v1/capabilities":
                self._send_json(200, {"capabilities": ["reads_stages", "blocks_v1"]})
            else:
                self._send_json(404, {"code": "unknown_message"})

        def do_POST(self) -> None:
            length = int(self.headers.get("Content-Length", "0"))
            raw = self.rfile.read(length) if length > 0 else b"{}"
            try:
                body = json.loads(raw.decode("utf-8"))
            except Exception:
                self._send_json(400, {"code": "invalid_state"})
                return

            if self.path == "/__test/fault":
                if "drop_next_report_reply" in body:
                    faults["drop_next_report_reply"] = bool(body["drop_next_report_reply"])
                if "override_next_where_number" in body:
                    faults["override_next_where_number"] = body["override_next_where_number"]
                if "next_report_raw" in body:
                    faults["next_report_raw"] = body["next_report_raw"]
                self._send_json(200, {"ok": True})
                return

            route_map = {
                "/v1/workflows/active": "active",
                "/v1/runs/start": "start",
                "/v1/runs/report": "report",
                "/v1/runs/where": "where",
                "/v1/runs/end": "end",
            }
            what = route_map.get(self.path)
            if what is None:
                self._send_json(404, {"code": "unknown_message"})
                return

            if what == "report" and faults["next_report_raw"] is not None:
                spec = faults["next_report_raw"]
                faults["next_report_raw"] = None
                payload = spec.get("body", "").encode("utf-8")
                self.send_response(int(spec.get("status", 502)))
                self.send_header("Content-Type", spec.get("content_type", "text/html"))
                self.send_header("Content-Length", str(len(payload)))
                self.send_header("Connection", "close")
                self.end_headers()
                self.wfile.write(payload)
                return

            ans = srv.do(what, body, who)
            status = int(ans.pop("status", 500))
            if what == "report" and faults["drop_next_report_reply"] and status == 200:
                faults["drop_next_report_reply"] = False
                # Server accepted the report (200); close socket without sending HTTP reply.
                self.close_connection = True
                return
            if what == "where" and faults["override_next_where_number"] is not None:
                ans["number"] = int(faults["override_next_where_number"])
                faults["override_next_where_number"] = None
            self._send_json(status, ans)

    httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    port = httpd.server_address[1]
    sys.stdout.write(f"READY http://127.0.0.1:{port}\n")
    sys.stdout.flush()
    try:
        httpd.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        httpd.server_close()


if __name__ == "__main__":
    main()
