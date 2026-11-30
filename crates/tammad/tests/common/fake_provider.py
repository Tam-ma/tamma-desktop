#!/usr/bin/env python3
"""Claude stream-json fixture. Rules and known document bodies live beside this file."""
import json
import os
import re
import sys
import time
from pathlib import Path

home = Path(__file__).parent
if "--version" in sys.argv:
    print("2.1.0")
    sys.exit()

def emit(frame):
    print(json.dumps(frame), flush=True)

prompt = json.loads(sys.stdin.readline())["message"]["content"][0]["text"]
prompt = prompt.rsplit("</tamma-context-handoff>", 1)[-1].lstrip()
with (home / "calls.jsonl").open("a") as calls:
    calls.write(json.dumps({"account": Path(__file__).name, "cwd": os.getcwd(), "pid": os.getpid(), "prompt": prompt}) + "\n")
script = json.loads((home / "script.json").read_text())
emit({"type": "system", "subtype": "init", "session_id": "fixture"})
for rule in script["rules"]:
    if rule["match"] not in prompt:
        continue
    if rule.get("approval"):
        emit({"type":"control_request","request_id":"fixture-request","request":{
            "subtype":"can_use_tool","tool_name":"Write","input":{"path":"regression.test.js"}}})
        if rule.get("hang"):
            while True:
                time.sleep(1)
        decision = json.loads(sys.stdin.readline())["response"]["response"]["behavior"]
        if decision != "allow":
            sys.exit(1)
    for path, body in rule.get("files", {}).items():
        Path(path).write_text(body)
    result = {"changed_files": list(rule.get("files", {})), "summary": "Applied fixture edits"}
    break
else:
    kind = re.search(r"Produce a `([^`]+)`", prompt).group(1)
    result = script["documents"][kind]
    if kind == "review":
        match = re.search(r"Review subject: (\w+):([^@]+)@(\S+)", prompt)
        result.update(subject=dict(zip(["kind","id","revision"],match.groups())), verdict="approve", issues=[])
emit({"type":"result","subtype":"success","is_error":False,"session_id":"fixture",
      "result":json.dumps(result),"usage":{"input_tokens":12,"output_tokens":8},
      "modelUsage":{"fixture-model":{"inputTokens":12,"outputTokens":8}}})
