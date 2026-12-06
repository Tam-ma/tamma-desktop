#!/usr/bin/env python3
"""Tiny ACP executable that checks the launch command and project directory."""
import json
import os
import sys
from pathlib import Path
import time

if sys.argv[1:] == ["--version"]:
    print("kimi 2.8.1")
    sys.exit(0)

assert sys.argv[1:] == ["acp"]
for line in sys.stdin:
    message = json.loads(line)
    method = message.get("method")
    if method == "initialize":
        result = {"protocolVersion": 1, "agentCapabilities": {}, "authMethods": []}
    elif method == "session/new":
        pause = Path(__file__).with_name("pause-login")
        if pause.exists():
            pause.with_name("verifying").touch()
            while pause.exists():
                time.sleep(0.01)
        assert os.path.samefile(message["params"]["cwd"], os.getcwd())
        result = {"sessionId": "test-session"}
    elif method == "session/prompt":
        with open("reply.txt", "w", encoding="utf-8") as reply:
            reply.write(message["params"]["prompt"][0]["text"])
        Path("account-folder.txt").write_text(os.environ["KIMI_CODE_HOME"], encoding="utf-8")
        # A real agent says what it did; a silent one is an empty reply, a failed turn.
        update = {"sessionId": message["params"]["sessionId"], "update": {
            "sessionUpdate": "agent_message_chunk",
            "content": {"type": "text", "text": "Wrote reply.txt."}}}
        print(json.dumps({"jsonrpc": "2.0", "method": "session/update", "params": update}),
              flush=True)
        result = {"stopReason": "end_turn"}
    else:
        continue
    print(json.dumps({"jsonrpc": "2.0", "id": message["id"], "result": result}), flush=True)
