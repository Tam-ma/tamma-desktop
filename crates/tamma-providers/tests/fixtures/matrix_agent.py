#!/usr/bin/python3
"""A local account with a version, a catalog, a quota, and a completed turn."""
import json
import sys
from pathlib import Path


def emit(value):
    print(json.dumps(value), flush=True)


def notify(method, params):
    emit({"jsonrpc": "2.0", "method": method, "params": params})


session = "fixture-session"
reply = "fixture reply"
args = sys.argv[1:]
if args == ["--version"]:
    print("fixture 1.0.0")
elif args in (["fixture-status"], ["login", "status"], ["auth", "status"]):
    print("Logged in as fixture")
elif args == ["fixture-login"]:
    print("Login successful")
elif args == ["models"]:
    print("fixture/test-model")
elif args == ["--list-models"]:
    print("provider model\nfixture test-model")
elif "--no-session-persistence" in args:
    query = json.loads(sys.stdin.readline())
    emit({"type": "control_response", "response": {"subtype": "success",
          "request_id": query["request_id"], "response": {"rate_limits_available": True,
          "rate_limits": {"five_hour": {"utilization": 37}}}}})
elif args[:2] == ["--mode", "rpc"]:
    json.loads(sys.stdin.readline())
    emit({"type": "message_update", "assistantMessageEvent": {"type": "text_delta", "delta": reply}})
    emit({"type": "agent_end"})
    state = json.loads(sys.stdin.readline())
    emit({"type": "response", "id": state["id"], "command": "get_state", "success": True,
          "data": {"sessionFile": "/fixture/session.jsonl"}})
elif args[:1] == ["run"]:
    emit({"type": "text", "sessionID": session, "part": {"id": "p1", "type": "text", "text": reply}})
    emit({"type": "step_finish", "sessionID": session, "part": {"type": "step-finish"}})
elif args[:1] == ["--output-format=stream-json"]:
    emit({"type": "init", "session_id": session})
    emit({"type": "message", "role": "assistant", "content": reply, "delta": True})
    emit({"type": "result", "status": "success"})
elif "-p" in args or "--print" in args:
    emit({"type": "result", "subtype": "success", "result": "fixture reply",
          "session_id": "fixture-session", "is_error": False})
else:
    for line in sys.stdin:
        message = json.loads(line)
        if "id" not in message:
            continue
        method = message.get("method")
        refusal = Path(__file__).with_name("refuse-method")
        if refusal.exists() and refusal.read_text(encoding="utf8") == method:
            emit({"jsonrpc": "2.0", "id": message["id"],
                  "error": {"code": -32601, "message": "method not found"}})
            continue
        if method == "initialize":
            result = {"protocolVersion": 1, "userAgent": "fixture/0.180.0",
                      "authMethods": [{"id": "fixture"}],
                      "agentCapabilities": {"_meta": {"models": ["fixture/test-model"],
                                                      "quotaMethod": "_fixture/quota"}}}
        elif method == "_fixture/quota":
            result = {"windows": [{"id": "weekly", "usedPercent": 37}]}
        elif method == "account/rateLimits/read":
            result = {"rateLimits": {"primary": {"usedPercent": 37, "windowDurationMins": 300}}}
        elif method == "model/list":
            if message["params"].get("cursor") == "page-two":
                result = {"data": [{"id": "fixture/first"}, {"id": "fixture/test-model"}]}
            else:
                result = {"data": [{"id": "fixture/first"}], "nextCursor": "page-two"}
        elif method == "session/new":
            result = {
                "sessionId": session,
                "modes": {
                    "currentModeId": "default",
                    "availableModes": [
                        {"id": "default", "name": "Default"},
                        {"id": "plan", "name": "Plan"},
                    ],
                },
            }
        elif method in ("session/set_model", "session/set_mode"):
            result = {}
        elif method == "session/prompt":
            notify("session/update", {"sessionId": session, "update": {"sessionUpdate": "agent_message_chunk",
                   "content": {"type": "text", "text": reply}}})
            result = {"stopReason": "end_turn"}
        elif method == "turn/start":
            emit({"jsonrpc": "2.0", "id": message["id"], "result": {"turn": {"id": "turn-1"}}})
            notify("item/agentMessage/delta", {"threadId": session, "turnId": "turn-1",
                   "itemId": "item-1", "delta": reply})
            notify("turn/completed", {"threadId": session, "turn": {"id": "turn-1", "status": "completed"}})
            continue
        elif method == "config/read":
            result = {"config": {}, "layers": []}
        elif method == "mcpServerStatus/list":
            result = {"data": [], "nextCursor": None}
        elif method in ("authenticate", "thread/rollback", "thread/resume", "thread/start"):
            wanted = ((message.get("params") or {}).get("config") or {}).get("default_permissions")
            result = {"thread": {"id": "fixture-session"}, "activePermissionProfile": {"id": wanted}}
        else:
            emit({"jsonrpc": "2.0", "id": message["id"],
                  "error": {"code": -32000, "message": "fixture request refused"}})
            continue
        emit({"jsonrpc": "2.0", "id": message["id"], "result": result})
