#!/usr/bin/env python3
"""Stand-in Codex, OpenCode, Claude and ACP (kimi) CLIs for the quiet-check tests: each call is
logged next to the script, and each answers only what a quiet check asks."""
import json
import os
import sys

name = os.path.basename(sys.argv[0])
args = sys.argv[1:]
with open(os.path.join(os.path.dirname(os.path.realpath(__file__)), "calls"), "a") as log:
    log.write(" ".join([name] + args) + "\n")

if args == ["--version"]:
    print({"codex": "codex-cli 0.80.0", "opencode": "1.0.0", "kimi": "kimi 2.8.1",
           "claude": "2.3.4 (Claude Code)"}[name])
    sys.exit(0)
if name == "codex" and args == ["login", "status"]:
    print("Logged in using ChatGPT")
    sys.exit(0)
if name == "opencode" and args == ["auth", "list"]:
    print("OpenAI oauth")
    sys.exit(0)
if name == "opencode" and args == ["models"]:
    print("openai/gpt-5")
    sys.exit(0)
if (name, args) not in [("codex", ["app-server"]), ("kimi", ["acp"])]:
    sys.exit(2)
for line in sys.stdin:
    message = json.loads(line)
    if "id" not in message:
        continue
    method = message.get("method")
    if method == "initialize":
        result = {"protocolVersion": 1, "userAgent": "tamma_desktop/0.180.0", "agentCapabilities": {}, "authMethods": []}
    elif method == "model/list":
        result = {"data": [{"id": "gpt-5-codex"}]}
    else:
        # A quiet check never opens a session or starts a turn.
        print(json.dumps({"jsonrpc": "2.0", "id": message["id"],
                          "error": {"code": -32601, "message": "not in a quiet check"}}), flush=True)
        continue
    print(json.dumps({"jsonrpc": "2.0", "id": message["id"], "result": result}), flush=True)
