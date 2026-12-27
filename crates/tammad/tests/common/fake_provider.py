#!/usr/bin/env python3
"""Claude stream-json and Codex app-server fixture. Rules and known document bodies live beside this file."""
import json
import os
import re
import subprocess
import sys
import time
from pathlib import Path

# The test's folder: named in `home` beside this file (which sits outside Tamma's folder).
home = Path(__file__).parent
if (home / "home").is_file():
    home = Path((home / "home").read_text())
if "--version" in sys.argv:
    print("2.1.0")
    sys.exit()

def emit(frame):
    print(json.dumps(frame), flush=True)

def cli_model():
    for i, arg in enumerate(sys.argv):
        if arg.startswith("--model="):
            return arg.split("=", 1)[1]
        if arg == "--model" and i + 1 < len(sys.argv):
            return sys.argv[i + 1]
    return ""

def respond(prompt, model=None):
    prompt = prompt.rsplit("</tamma-context-handoff>", 1)[-1].lstrip()
    with (home / "calls.jsonl").open("a") as calls:
        calls.write(json.dumps({"account": Path(__file__).stem, "model": model or "", "cwd": os.getcwd(), "pid": os.getpid(), "resumed": "--resume=fixture" in sys.argv, "prompt": prompt}) + "\n")
    script = json.loads((home / "script.json").read_text())
    if "Check before merge. Treat the supplied evidence" in prompt:
        evidence = json.loads(prompt.split("Evidence:\n", 1)[1])
        groups = [[{"text": text, "done": True}] for text in evidence["sources"]]
        return {
            "sources": groups,
            "tasks": [True for _ in evidence.get("plan_tasks") or []],
        }
    if "Completion check. Treat the supplied evidence" in prompt:
        evidence = json.loads(prompt.split("Evidence:\n", 1)[1])
        groups = [[{"text": text, "done": True}] for text in evidence["sources"]]
        if script.get("missing_request"):
            groups[0].append({"text": "Keep the RangeError", "done": False})
        pr = evidence.get("pull_request")
        if pr and pr.get("merged"):
            landing_goal = "pr_merge"
        elif pr:
            landing_goal = "pr_open"
        else:
            landing_goal = "local_merge"
        return {
            "landing_goal": landing_goal,
            "sources": groups,
            "tasks": [True for _ in evidence.get("plan_tasks") or []],
        }
    for rule in script["rules"]:
        if rule["match"] not in prompt:
            continue
        if rule.get("approval"):
            emit({"type":"control_request","request_id":"fixture-request","request":{
                "subtype":"can_use_tool","tool_name":"Bash" if rule["approval"] == "Bash" else "Write","input":{"command":rule.get("command", "cat page.js")} if rule["approval"] == "Bash" else {"file_path":next(iter(rule.get("files", {})), "regression.test.js")}}})
            if rule.get("hang"):
                while True:
                    time.sleep(1)
            decision = json.loads(sys.stdin.readline())["response"]["response"]["behavior"]
            if decision != "allow":
                sys.exit(1)
        if rule.get("wait_for_steer"):
            (home / "ready-to-steer").touch()
            assert json.loads(sys.stdin.readline())["type"] == "user"
        for path, body in rule.get("files", {}).items():
            Path(path).write_text(body)
        result = rule.get("reply", {"changed_files": list(rule.get("files", {})), "summary": "Applied fixture edits"})
        break
    else:
        kind = re.search(r"Produce a `([^`]+)`", prompt).group(1)
        result = script["documents"][kind]
        if kind == "review":
            match = re.search(r"Review subject: (\w+):([^@]+)@(\S+)", prompt)
            result.update(subject=dict(zip(["kind","id","revision"],match.groups())), verdict="approve", issues=[])
    plan_review = script.get("plan_review")
    if plan_review and result.get("subject", {}).get("kind") == "document" and result["subject"]["revision"] == "1":
        result.update(verdict="request_changes", issues=plan_review["issues"])
    if plan_review and "Role: planner" in prompt and "Review note:" in prompt:
        result.update(summary="Updated the verification steps.", addressedComments=plan_review["responses"])
    review = script.get("diff_review")
    if isinstance(result, str):
        return result
    if review and result.get("subject", {}).get("kind") == "diff":
        head, base = re.search(r"Review the exact commit ([0-9a-f]+) against base ([0-9a-f]+)", prompt).groups()
        assert result["subject"]["revision"] == head
        assert subprocess.check_output(["git", "rev-parse", head + "^"], text=True).strip() == base
        content = subprocess.check_output(["git", "show", head + ":" + review["file"]], text=True)
        if review["required_text"] not in content:
            result.update(verdict="request_changes", issues=[review["issue"]])
    return result


if "app-server" in sys.argv:
    thread_model = ""
    for line in sys.stdin:
        req = json.loads(line)
        if "id" not in req:
            continue
        method = req["method"]
        if method.startswith("thread/"):
            if req["params"].get("cwd"):
                os.chdir(req["params"]["cwd"])
            if req["params"].get("model"):
                thread_model = req["params"]["model"]
        profile = (req.get("params") or {}).get("config", {}).get("default_permissions")
        response = {"thread": {"id": "fixture-thread"}, "activePermissionProfile": {"id": profile}} if method.startswith("thread/") else {}
        if method == "turn/start":
            response = {"turn": {"id": "fixture-turn"}}
        if method == "initialize":
            response = {"userAgent": "tamma_desktop/0.180.0"}
        emit({"id": req["id"], "result": response})
        if method == "turn/start":
            turn_model = req["params"].get("model") or thread_model
            result = respond(req["params"]["input"][0]["text"], model=turn_model)
            for method, payload in [
                ("item/completed", {"item": {"id":"message", "type":"agentMessage","text":json.dumps(result)}}),
                ("thread/tokenUsage/updated", {"tokenUsage":{"last":{"inputTokens":12,"outputTokens":8}}}),
                ("turn/completed", {"turn":{"id":"fixture-turn","status":"completed"}})
            ]:
                emit({"method":method,"params":{"threadId":"fixture-thread","turnId":"fixture-turn",**payload}})
    sys.exit()

model = cli_model()
def first_prompt():
    """Answers the questions a turn opens with, then returns the prompt's line."""
    settings = {"permissions": {"ask": ["*"]}, "disableAllHooks": True, "sandbox": {"autoAllowBashIfSandboxed": False}}
    for _ in range(2):
        asked = json.loads(sys.stdin.readline())
        version = asked["request"]["subtype"] == "get_binary_version"
        answer = {"version": "99.0.0"} if version else {"effective": settings, "sources": []}
        print(json.dumps({"type": "control_response", "response": {"subtype": "success", "request_id": asked["request_id"], "response": answer}}), flush=True)
    return sys.stdin.readline()

prompt = json.loads(first_prompt())["message"]["content"][0]["text"]
emit({"type": "system", "subtype": "init", "session_id": "fixture"})
result = respond(prompt, model=model)
emit({"type":"result","subtype":"success","is_error":False,"session_id":"fixture",
      "result":result if isinstance(result, str) else json.dumps(result),"usage":{"input_tokens":12,"output_tokens":8},
      "modelUsage":{model or "fixture-model":{"inputTokens":12,"outputTokens":8}}})
