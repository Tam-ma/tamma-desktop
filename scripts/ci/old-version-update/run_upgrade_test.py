"""End-to-end macOS upgrade verification using published Tam-ma/tamma-desktop release assets.

Steps:
1. Download & verify `from` and `to` release assets against each release's SHA256SUMS.txt.
   Create a fresh throwaway macOS keychain and a short-path state folder.
   Start the real `from` daemon (`tammad run --home DIR`) and fill it via its own CLI and
   socket: a small Git project, Orchestrator identity, a thread with 2 messages, a waiting
   and a cancelled `repo-hygiene` workflow run (no AI calls), changed settings (automation
   dial, layered runtime config, routing choice), and dummy keychain secrets (provider secret
   + Fast-decisions key). Stop `from` cleanly.
2. Snapshot every SQLite DB (all tables & rows + integrity_check + foreign_key_check) and
   persistent files, plus the live CLI/socket report. Save a clean backup of the `from` folder.
3. Replace the app in place with `to`, start `to` on the same folder, verify via `to`'s own
   CLI/socket commands (including Orchestrator id and dummy keychain key existence without
   ever printing secrets), stop cleanly, snapshot, and strictly compare against `from`.
   Start `to` a second time and verify again.
4. Restore the clean `from` backup to the exact same path, `kill -9` `to` during its first
   start, start `to` again, and run the exact same verification and comparison.

NOTE: Intended for a throwaway macOS CI runner. Never touches ~/.tamma or real user keychains.
"""

from __future__ import annotations

import argparse
import fcntl
import json
import os
import secrets
import shutil
import signal
import subprocess
import sys
import tarfile
import tempfile
import time
from pathlib import Path
from typing import Any

# `python -I` leaves this folder out of the search path.
sys.path.insert(0, str(Path(__file__).resolve().parent))

from compare import compare_live_states, compare_snapshots
from rpc_client import DaemonClient
from snapshot import snapshot_state_dir, verify_snapshot_integrity
from verify_feed import validate_tag, verify_sha256sums

CLI_ASSET = "tamma-cli-macos-arm64.tar.gz"
APP_ASSET = "TammaDesktop-macos-arm64.app.tar.gz"
SUMS_ASSET = "SHA256SUMS.txt"

DUMMY_ACCOUNT_ID = "dummy-provider"
DUMMY_DRIVER = "claudeAgent"
DUMMY_MODEL = "claude-sonnet-4-6"
DUMMY_ENV_VAR = "DUMMY_PROVIDER_API_KEY"
TARGET_DIAL = 42


def _run(
    cmd: list[str],
    *,
    cwd: Path | None = None,
    env: dict[str, str] | None = None,
    input_text: str | None = None,
    timeout: float = 120.0,
    check: bool = True,
    redact: tuple[str, ...] = (),
) -> subprocess.CompletedProcess[str]:
    proc = subprocess.run(
        cmd,
        cwd=str(cwd) if cwd else None,
        env=env,
        input=input_text,
        text=True,
        capture_output=True,
        timeout=timeout,
    )
    if check and proc.returncode != 0:
        out = proc.stdout
        err = proc.stderr
        for secret in redact:
            if secret:
                out = out.replace(secret, "[REDACTED]")
                err = err.replace(secret, "[REDACTED]")
        raise RuntimeError(
            f"command failed (exit {proc.returncode}): {cmd[0]}\n"
            f"stdout:\n{out}\nstderr:\n{err}"
        )
    return proc


def _download_release(repo: str, tag: str, dest: Path) -> tuple[Path, Path]:
    """Download CLI + App archives and SHA256SUMS.txt for `tag`, and verify both hashes."""
    validate_tag(tag)
    dest.mkdir(parents=True, exist_ok=True)
    _run(
        [
            "gh",
            "release",
            "download",
            tag,
            "--repo",
            repo,
            "--dir",
            str(dest),
            "--pattern",
            CLI_ASSET,
            "--pattern",
            APP_ASSET,
            "--pattern",
            SUMS_ASSET,
            "--clobber",
        ],
        timeout=300.0,
    )
    cli_tar = dest / CLI_ASSET
    app_tar = dest / APP_ASSET
    sums = dest / SUMS_ASSET
    verified = verify_sha256sums(sums, [cli_tar, app_tar])
    print(f"Verified SHA256SUMS for {tag}: {sorted(verified.keys())}")
    return cli_tar, app_tar


def _safe_extract_tar(archive: Path, dest: Path) -> None:
    dest.mkdir(parents=True, exist_ok=True)
    with tarfile.open(archive, "r:gz") as tf:
        root = dest.resolve()
        for member in tf.getmembers():
            target = (root / member.name).resolve()
            if not str(target).startswith(str(root) + os.sep) and target != root:
                raise RuntimeError(f"refusing path traversal entry in {archive.name}: {member.name}")
        tf.extractall(dest)


def _unpack_and_check_release(cli_tar: Path, app_tar: Path, out_dir: Path) -> Path:
    """Unpack CLI + app archives, verify expected binaries exist, return `.app` path."""
    cli_dir = out_dir / "cli"
    app_dir = out_dir / "app"
    _safe_extract_tar(cli_tar, cli_dir)
    _safe_extract_tar(app_tar, app_dir)

    for name in ("tamma", "tammad"):
        p = cli_dir / name
        if not p.is_file():
            raise RuntimeError(f"{cli_tar.name} did not contain {name}")
        p.chmod(p.stat().st_mode | 0o111)

    apps = sorted(app_dir.glob("*.app"))
    if len(apps) != 1:
        raise RuntimeError(f"expected exactly one .app inside {app_tar.name}, found {len(apps)}")
    app_bundle = apps[0]
    macos_dir = app_bundle / "Contents" / "MacOS"
    for required in ("tamma", "tammad"):
        bin_path = macos_dir / required
        if not bin_path.is_file():
            raise RuntimeError(f"{app_bundle.name} missing Contents/MacOS/{required}")
        bin_path.chmod(bin_path.stat().st_mode | 0o111)

    desktop_bins = [
        p
        for p in macos_dir.iterdir()
        if p.is_file() and p.name not in ("tamma", "tammad")
    ]
    if not desktop_bins:
        raise RuntimeError(f"{app_bundle.name} missing desktop app executable in Contents/MacOS")
    return app_bundle


def _install_app_in_place(src_app: Path, install_app: Path) -> tuple[Path, Path]:
    """Replace `install_app` in place (matching how macOS app updates work) and return (tammad, tamma)."""
    if install_app.exists():
        shutil.rmtree(install_app)
    shutil.copytree(src_app, install_app, symlinks=True)
    macos_dir = install_app / "Contents" / "MacOS"
    tammad = macos_dir / "tammad"
    tamma = macos_dir / "tamma"
    for b in (tammad, tamma):
        if not b.is_file():
            raise RuntimeError(f"installed app missing {b}")
        b.chmod(b.stat().st_mode | 0o111)
    return tammad, tamma


class RunnerKeychain:
    """Isolated, unlocked throwaway macOS keychain set as the user's default during the test."""

    def __init__(self, path: Path) -> None:
        self.path = path
        self._password = secrets.token_hex(24)
        self._prev_default: str | None = None
        self._prev_list: list[str] = []

    def __enter__(self) -> "RunnerKeychain":
        if sys.platform != "darwin":
            raise RuntimeError("RunnerKeychain requires macOS (darwin)")
        prev_def = _run(["security", "default-keychain", "-d", "user"], check=False)
        if prev_def.returncode == 0 and prev_def.stdout.strip():
            self._prev_default = prev_def.stdout.strip().strip('"')
        prev_list = _run(["security", "list-keychains", "-d", "user"], check=False)
        if prev_list.returncode == 0:
            self._prev_list = [
                line.strip().strip('"')
                for line in prev_list.stdout.splitlines()
                if line.strip()
            ]
        _run(
            ["security", "create-keychain", "-p", self._password, str(self.path)],
            redact=(self._password,),
        )
        _run(["security", "set-keychain-settings", str(self.path)])
        _run(
            ["security", "unlock-keychain", "-p", self._password, str(self.path)],
            redact=(self._password,),
        )
        _run(["security", "list-keychains", "-d", "user", "-s", str(self.path)])
        _run(["security", "default-keychain", "-d", "user", "-s", str(self.path)])
        print(f"Activated throwaway macOS keychain at {self.path.name}")
        return self

    def __exit__(self, *_: object) -> None:
        try:
            if self._prev_list:
                _run(["security", "list-keychains", "-d", "user", "-s", *self._prev_list], check=False)
            if self._prev_default:
                _run(["security", "default-keychain", "-d", "user", "-s", self._prev_default], check=False)
        finally:
            _run(["security", "delete-keychain", str(self.path)], check=False)


class RunningDaemon:
    """Manages one `tammad run --home DIR --log-stderr --user-session-stdin` process."""

    def __init__(self, tammad: Path, state_dir: Path, log_path: Path) -> None:
        self.tammad = tammad
        self.state_dir = state_dir
        self.log_path = log_path
        self.secret = secrets.token_hex(32)  # 64 ASCII hex chars (256-bit)
        self.proc: subprocess.Popen[bytes] | None = None
        self._log_fh: Any = None

    def start(self, *, wait_ready: bool = True, ready_timeout: float = 60.0) -> None:
        env = os.environ.copy()
        env.pop("TAMMA_HOME", None)
        env.pop("TAMMA_TEST_NO_OS_KEYCHAIN", None)
        env["TAMMA_CONNECTORS_OFFLINE"] = "1"
        self.log_path.parent.mkdir(parents=True, exist_ok=True)
        self._log_fh = self.log_path.open("wb")
        self.proc = subprocess.Popen(
            [
                str(self.tammad),
                "run",
                "--home",
                str(self.state_dir),
                "--log-stderr",
                "--user-session-stdin",
            ],
            stdin=subprocess.PIPE,
            stdout=self._log_fh,
            stderr=subprocess.STDOUT,
            env=env,
        )
        assert self.proc.stdin is not None
        self.proc.stdin.write((self.secret + "\n").encode("ascii"))
        self.proc.stdin.flush()
        self.proc.stdin.close()

        if wait_ready:
            deadline = time.monotonic() + ready_timeout
            while time.monotonic() < deadline:
                if self.proc.poll() is not None:
                    raise RuntimeError(
                        f"tammad exited early with code {self.proc.returncode}; see {self.log_path}"
                    )
                status = subprocess.run(
                    [str(self.tammad), "status", "--home", str(self.state_dir)],
                    capture_output=True,
                    text=True,
                    env=env,
                    timeout=10.0,
                )
                if status.returncode == 0:
                    return
                time.sleep(0.25)
            raise RuntimeError(f"tammad did not become ready within {ready_timeout}s; see {self.log_path}")

    def client(self, *, privileged: bool = True) -> DaemonClient:
        return DaemonClient(
            self.state_dir / "daemon.sock",
            user_session_secret=self.secret if privileged else None,
        )

    def stop_cleanly(self, timeout: float = 30.0) -> None:
        if self.proc is None:
            return
        env = os.environ.copy()
        env.pop("TAMMA_HOME", None)
        if self.proc.poll() is None:
            _run(
                [str(self.tammad), "stop", "--home", str(self.state_dir)],
                env=env,
                timeout=timeout,
            )
        try:
            code = self.proc.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            self.proc.wait(timeout=10.0)
            raise RuntimeError(f"tammad did not exit within {timeout}s after stop")
        finally:
            self._close_log()
        if code != 0:
            raise RuntimeError(f"tammad exited with non-zero code {code} on clean stop")

    def kill_sigkill(self) -> int:
        if self.proc is None:
            raise RuntimeError("cannot SIGKILL daemon that was not started")
        if self.proc.poll() is not None:
            raise RuntimeError(
                f"tammad already exited (code {self.proc.returncode}) before kill -9 landed"
            )
        self.proc.send_signal(signal.SIGKILL)
        code = self.proc.wait(timeout=15.0)
        self._close_log()
        if code != -signal.SIGKILL:
            raise RuntimeError(f"expected SIGKILL exit (-9), got {code}")
        return code

    def terminate_if_alive(self) -> None:
        if self.proc is not None and self.proc.poll() is None:
            try:
                self.proc.kill()
                self.proc.wait(timeout=10.0)
            except Exception:
                pass
        self._close_log()

    def _close_log(self) -> None:
        if self._log_fh is not None:
            try:
                self._log_fh.close()
            except OSError:
                pass
            self._log_fh = None


def _create_sample_repo(repo_dir: Path) -> Path:
    """Create a small, neutral Git repository with one committed file and one untracked `.env`."""
    repo_dir.mkdir(parents=True, exist_ok=True)
    _run(["git", "init", "-b", "main"], cwd=repo_dir)
    _run(["git", "config", "user.name", "Upgrade Test"], cwd=repo_dir)
    _run(["git", "config", "user.email", "upgrade-test@example.invalid"], cwd=repo_dir)
    (repo_dir / "README.md").write_text("# Sample Project\n\nNeutral upgrade fixture.\n", encoding="utf-8")
    _run(["git", "add", "README.md"], cwd=repo_dir)
    _run(["git", "commit", "-m", "Initial commit"], cwd=repo_dir)
    # Untracked `.env` triggers repo-hygiene's `propose` + `approve` gate so the run stays `waiting`.
    (repo_dir / ".env").write_text("APP_MODE=demo\n", encoding="utf-8")
    return repo_dir.resolve()


def _run_tamma_json(tamma: Path, state_dir: Path, args: list[str]) -> dict[str, Any]:
    env = os.environ.copy()
    env.pop("TAMMA_HOME", None)
    proc = _run(
        [str(tamma), "--home", str(state_dir), "--no-bootstrap", "--json", *args],
        env=env,
        timeout=30.0,
    )
    text = proc.stdout.strip()
    if not text:
        raise RuntimeError(f"`tamma {' '.join(args)}` produced empty stdout")
    return json.loads(text)


def _check_provider_keychain_item_exists(state_dir: Path, account_id: str, env_var: str) -> bool:
    """Check macOS keychain metadata (without -w, never reading or printing the value)."""
    import hashlib

    scope = hashlib.sha256(str(state_dir.resolve()).encode("utf-8")).hexdigest()
    proc = subprocess.run(
        ["security", "dump-keychain"],
        capture_output=True,
        text=True,
        timeout=15.0,
    )
    if proc.returncode != 0:
        return False
    return (
        "app.tamma.desktop.provider-env" in proc.stdout
        and f"{scope}/{account_id.lower()}/" in proc.stdout
        and f"/{env_var}/" in proc.stdout
    )


def _fill_old_daemon(
    daemon: RunningDaemon,
    tamma: Path,
    state_dir: Path,
    repo_dir: Path,
    *,
    dummy_provider_key: str,
    dummy_decision_key: str,
) -> dict[str, Any]:
    """Populate `from` through its own CLI and socket, failing loudly if any step fails."""
    # 1. Register project via `tamma project add`.
    proj_res = _run_tamma_json(tamma, state_dir, ["project", "add", str(repo_dir)])
    project_id = proj_res.get("project_id")
    if not project_id:
        raise RuntimeError(f"project add did not return project_id: {proj_res}")
    print(f"Registered project: {project_id} ({proj_res.get('name')})")

    with daemon.client(privileged=True) as rpc:
        # 2. Materialize Orchestrator identity for the project (no AI turn).
        mirror = rpc.call(
            "orc.steer_mirror",
            {
                "project_id": project_id,
                "sub_thread_id": "upgrade-fixture-subthread",
                "agent": "implementer",
                "text": "Keep focus on deterministic upgrade verification.",
            },
        )
        orc_status = rpc.call("orc.status", {"project_id": project_id})
        orc_id = orc_status.get("orc_id")
        if not orc_id:
            raise RuntimeError(f"orc.status returned no orc_id after steer_mirror: {mirror}, {orc_status}")
        print(f"Created Orchestrator: {orc_id}")

        # 3. Register disabled dummy provider account + dummy secret env var in keychain + Fast-decisions key.
        rpc.call(
            "provider.account.register",
            {
                "instance_id": DUMMY_ACCOUNT_ID,
                "driver": DUMMY_DRIVER,
                "display_name": "Dummy Provider",
                "enabled": False,
                "models": [DUMMY_MODEL],
            },
        )
        rpc.call(
            "provider.account.env.set",
            {
                "instance_id": DUMMY_ACCOUNT_ID,
                "name": DUMMY_ENV_VAR,
                "value": dummy_provider_key,
                "secret": True,
            },
        )
        dk_set = rpc.call("decision.key.set", {"key": dummy_decision_key})
        if not dk_set.get("present"):
            raise RuntimeError("decision.key.set did not confirm key presence")
        dk_check = rpc.call("decision.key.check", {})
        if not dk_check.get("present"):
            raise RuntimeError("decision.key.check did not find stored dummy key")
        print("Stored dummy provider secret and dummy Fast-decisions key in runner keychain")

        # 4. Save routing choices (role rankings + non-default switching settings).
        rpc.call(
            "provider.roles.set",
            {
                "roles": [
                    {
                        "role": "chat",
                        "entries": [{"instance_id": DUMMY_ACCOUNT_ID, "model": DUMMY_MODEL}],
                    },
                    {
                        "role": "developer",
                        "entries": [{"instance_id": DUMMY_ACCOUNT_ID, "model": DUMMY_MODEL}],
                    },
                    {
                        "role": "reviewer",
                        "entries": [{"instance_id": DUMMY_ACCOUNT_ID, "model": DUMMY_MODEL}],
                    },
                ]
            },
        )
        rpc.call(
            "provider.routing.switching.set",
            {
                "mode": "ask_before_switch",
                "preemptive_threshold_pct": 80.0,
                "auto_return_on_recovery": False,
            },
        )

        # 5. Change settings: automation level + runtime catalog settings + per-project setting.
        dial_res = rpc.call("governance.dial.set", {"value": TARGET_DIAL, "surface": "desktop"})
        if dial_res.get("value") != TARGET_DIAL:
            raise RuntimeError(f"governance.dial.set failed: {dial_res}")
        for path, val in (
            ("agents.messaging.enabled", False),
            ("agents.messaging.cross_project", True),
            ("decisions.context_mode", "abstract"),
        ):
            rpc.call(
                "config.set_local",
                {"scope": "runtime", "path": path, "value": val},
            )
        rpc.call(
            "config.set_local",
            {
                "scope": "runtime",
                "repo_path": str(repo_dir),
                "path": "project.test_command",
                "value": ["true"],
            },
        )
        rpc.call("project.jev_reasoning.set", {"project_id": project_id, "enabled": True})

        # 6. Create a thread and queue two neutral messages (disabled account suspends with zero AI calls).
        created_thread = rpc.call(
            "thread.create",
            {
                "title": "Upgrade verification thread",
                "task": "Verify thread and messages survive direct upgrade",
                "project_id": project_id,
                "role": "orchestrator",
                "workspace_mode": "shared",
            },
        )
        thread_id = created_thread.get("thread_id")
        if not thread_id:
            raise RuntimeError(f"thread.create did not return thread_id: {created_thread}")
        m1 = rpc.call(
            "thread.queue",
            {"thread_id": thread_id, "text": "First neutral message before upgrade."},
        )
        m2 = rpc.call(
            "thread.queue",
            {"thread_id": thread_id, "text": "Second neutral message before upgrade."},
        )
        if not m1.get("message_id") or not m2.get("message_id"):
            raise RuntimeError(f"thread.queue did not return message_ids: {m1}, {m2}")

        # Wait for the background drive attempt (against the disabled dummy account) to settle.
        deadline = time.monotonic() + 20.0
        settled = False
        while time.monotonic() < deadline:
            activity = rpc.call("daemon.activity", {})
            msgs = rpc.call("thread.messages", {"thread_id": thread_id, "limit": 50})
            entries = msgs.get("messages", [])
            has_settled_attempt = any(
                e.get("kind") == "attempt" and e.get("state") in ("suspended", "failed", "completed")
                for e in entries
            )
            if activity == 0 and has_settled_attempt:
                settled = True
                break
            time.sleep(0.2)
        if not settled:
            # Even if activity already hit 0 without an attempt, check there is no active drive.
            activity = rpc.call("daemon.activity", {})
            if activity != 0:
                raise RuntimeError(f"thread background drive did not settle (daemon.activity={activity})")
        print(f"Created thread {thread_id} with 2 messages")

        # 7. Start two local-only `repo-hygiene` workflows (no AI accounts needed):
        #    one remains `waiting` on human approval; the second is cancelled via `tamma stop`.
        wf_waiting = rpc.call(
            "workflow.start",
            {
                "definition_id": "repo-hygiene",
                "project_id": project_id,
                "repo_path": str(repo_dir),
                "title": "Waiting hygiene check before upgrade",
                "wait": True,
            },
        )
        waiting_id = wf_waiting.get("workflow_id")
        if not waiting_id or wf_waiting.get("status") != "waiting":
            raise RuntimeError(
                f"expected repo-hygiene run to stay 'waiting', got: {wf_waiting}"
            )

        wf_to_cancel = rpc.call(
            "workflow.start",
            {
                "definition_id": "repo-hygiene",
                "project_id": project_id,
                "repo_path": str(repo_dir),
                "title": "Cancelled hygiene check before upgrade",
                "wait": True,
            },
        )
        cancelled_id = wf_to_cancel.get("workflow_id")
        if not cancelled_id:
            raise RuntimeError(f"second repo-hygiene run failed to start: {wf_to_cancel}")

    _run_tamma_json(tamma, state_dir, ["stop", cancelled_id, "--yes"])
    print(f"Created workflows: waiting={waiting_id}, cancelled={cancelled_id}")

    return {
        "project_id": project_id,
        "project_name": proj_res.get("name"),
        "project_path": proj_res.get("path"),
        "thread_id": thread_id,
        "waiting_workflow_id": waiting_id,
        "cancelled_workflow_id": cancelled_id,
    }


def _collect_live_state(
    daemon: RunningDaemon,
    tamma: Path,
    state_dir: Path,
    repo_dir: Path,
    ids: dict[str, Any],
    *,
    is_new_version: bool,
) -> dict[str, Any]:
    """Read every user-visible artifact through the daemon's own CLI and socket RPCs."""
    project_id = ids["project_id"]
    thread_id = ids["thread_id"]
    waiting_id = ids["waiting_workflow_id"]
    cancelled_id = ids["cancelled_workflow_id"]

    with daemon.client(privileged=True) as rpc:
        daemon_status = rpc.call("daemon.status", {})
        orc = rpc.call("orc.status", {"project_id": project_id})
        jev_reasoning = rpc.call("project.jev_reasoning.get", {"project_id": project_id})
        thread = rpc.call("thread.get", {"thread_id": thread_id})["thread"]
        threads_list = rpc.call("thread.list", {"project_id": project_id}).get("threads", [])
        thread_messages = rpc.call(
            "thread.messages", {"thread_id": thread_id, "limit": 100}
        ).get("messages", [])
        wf_waiting = rpc.call("workflow.status", {"workflow_id": waiting_id})
        wf_cancelled = rpc.call("workflow.status", {"workflow_id": cancelled_id})
        workflows_list = rpc.call("workflow.list", {}).get("workflows", [])
        inbox_tasks = rpc.call("task.inbox", {"state": "pending", "limit": 50}).get("tasks", [])
        dial = rpc.call("governance.dial.get", {})
        cfg_global = rpc.call("config.resolve", {}).get("value", {})
        cfg_project = rpc.call("config.resolve", {"repo_path": str(repo_dir)}).get("value", {})
        roles = rpc.call("provider.roles.get", {})
        chain = rpc.call("provider.routing.chain.get", {"role": "orchestrator"})
        accounts = rpc.call("provider.account.list", {"include_removed": False}).get("accounts", [])
        dk_check = rpc.call("decision.key.check", {})

        provider_secret_status: Any = None
        if is_new_version:
            sec_list = rpc.call(
                "provider.account.secret_env.list", {"instance_id": DUMMY_ACCOUNT_ID}
            )
            matching = [
                v for v in sec_list.get("vars", []) if v.get("name") == DUMMY_ENV_VAR
            ]
            provider_secret_status = matching[0] if matching else None
            provider_secret_present = bool(
                matching
                and matching[0].get("set") is True
                and matching[0].get("readable") is True
            )
        else:
            provider_secret_present = _check_provider_keychain_item_exists(
                state_dir, DUMMY_ACCOUNT_ID, DUMMY_ENV_VAR
            )
            provider_secret_status = {"keychain_entry_present": provider_secret_present}

    cli_status = _run_tamma_json(tamma, state_dir, ["status"])
    cli_dial = _run_tamma_json(tamma, state_dir, ["dial"])
    cli_threads = _run_tamma_json(tamma, state_dir, ["threads"])
    cli_accounts = _run_tamma_json(tamma, state_dir, ["accounts"])
    cli_inbox = _run_tamma_json(tamma, state_dir, ["inbox"])
    cli_config = _run_tamma_json(tamma, state_dir, ["config", "resolve"])

    switching_policy = chain.get("chain", {}).get("policy") or chain.get("policy") or {}

    return {
        "daemon": {
            "version": daemon_status.get("version"),
            "store_id": daemon_status.get("store_id"),
            "head": daemon_status.get("head"),
        },
        "project": {
            "project_id": project_id,
            "name": ids["project_name"],
            "path": ids["project_path"],
            "jev_reasoning_enabled": jev_reasoning.get("enabled"),
        },
        "orc": orc,
        "thread": thread,
        "threads_list": threads_list,
        "thread_messages": thread_messages,
        "workflows": {
            "waiting": wf_waiting,
            "cancelled": wf_cancelled,
        },
        "workflows_list": workflows_list,
        "inbox_tasks": inbox_tasks,
        "dial": {"value": dial.get("value"), "effective_value": dial.get("effective_value")},
        "cli_dial": {
            "value": cli_dial.get("autonomy", {}).get("value")
            if isinstance(cli_dial.get("autonomy"), dict)
            else cli_dial.get("value")
        },
        "config_global": cfg_global,
        "config_project": cfg_project,
        "roles": roles,
        "switching_policy": {
            "mode": switching_policy.get("mode"),
            "preemptive_threshold_pct": switching_policy.get("preemptive_threshold_pct"),
            "auto_return_on_recovery": switching_policy.get("auto_return_on_recovery"),
        },
        "dummy_account": {
            "instance_id": DUMMY_ACCOUNT_ID,
            "driver": DUMMY_DRIVER,
            "model": DUMMY_MODEL,
        },
        "accounts": accounts,
        "dummy_secret": {
            "env_var": DUMMY_ENV_VAR,
            "provider_secret_present": provider_secret_present,
            "provider_secret_status": provider_secret_status,
            "decision_key_present": bool(dk_check.get("present")),
        },
        "cli": {
            "status_ok": bool(cli_status.get("ok")),
            "threads_ok": bool(cli_threads.get("ok")),
            "accounts_ok": bool(cli_accounts.get("ok")),
            "inbox_ok": bool(cli_inbox.get("ok")),
            "config_ok": bool(cli_config.get("ok")),
        },
    }


def _assert_from_populated(
    live_from: dict[str, Any],
    snap_from: dict[str, Any],
    forbidden_secrets: tuple[str, ...],
) -> None:
    """Fail loudly if any required artifact was not actually created by `from`."""
    errors: list[str] = []
    errors.extend(verify_snapshot_integrity(snap_from))

    for secret in forbidden_secrets:
        if secret in json.dumps(live_from) or secret in json.dumps(snap_from):
            errors.append("SECRET LEAK: dummy secret appeared in `from` live state or snapshot")

    if not live_from.get("project", {}).get("project_id"):
        errors.append("no project was registered")
    if live_from.get("project", {}).get("jev_reasoning_enabled") is not True:
        errors.append("project.jev_reasoning was not persisted")
    if not live_from.get("orc", {}).get("orc_id"):
        errors.append("no Orchestrator orc_id was created")
    if not live_from.get("thread", {}).get("thread_id"):
        errors.append("no thread was created")
    user_msgs = [m for m in live_from.get("thread_messages", []) if m.get("kind") == "message"]
    if len(user_msgs) < 2:
        errors.append(f"expected >= 2 thread messages, found {len(user_msgs)}")
    if live_from.get("workflows", {}).get("waiting", {}).get("status") != "waiting":
        errors.append("waiting workflow was not created in waiting state")
    if live_from.get("workflows", {}).get("cancelled", {}).get("status") != "cancelled":
        errors.append("cancelled workflow was not created in cancelled state")
    if not live_from.get("inbox_tasks"):
        errors.append("no pending inbox task was created for the waiting workflow")
    if live_from.get("dial", {}).get("value") != TARGET_DIAL:
        errors.append(f"dial was not set to {TARGET_DIAL}")
    if live_from.get("dummy_secret", {}).get("provider_secret_present") is not True:
        errors.append("dummy provider secret was not found in runner keychain")
    if live_from.get("dummy_secret", {}).get("decision_key_present") is not True:
        errors.append("dummy Fast-decisions key was not found in runner keychain")

    for expected_db in ("tamma.db", "workflows/workflows.sqlite", "threads/threads.sqlite"):
        if expected_db not in snap_from.get("databases", {}):
            errors.append(f"expected SQLite database {expected_db} missing from `from` snapshot")

    if errors:
        for e in errors:
            print(f"ERROR (from setup): {e}", file=sys.stderr)
        raise RuntimeError(f"`from` state setup failed validation ({len(errors)} error(s))")


def _write_json(path: Path, data: Any) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(data, indent=2, sort_keys=True) + "\n", encoding="utf-8")


def _assert_comparison(
    label: str,
    before_snap: dict[str, Any],
    after_snap: dict[str, Any],
    before_live: dict[str, Any],
    after_live: dict[str, Any],
    *,
    phase: str,
    expected_to_version: str,
    forbidden_secrets: tuple[str, ...],
    report_path: Path,
) -> None:
    snap_res = compare_snapshots(before_snap, after_snap, phase=phase)
    live_errs = compare_live_states(
        before_live,
        after_live,
        expected_to_version=expected_to_version,
        phase=phase,
        forbidden_substrings=forbidden_secrets,
    )
    snap_res["live_errors"] = live_errs
    if live_errs:
        snap_res["ok"] = False
    _write_json(report_path, snap_res)

    print(
        f"[{label}] ok={snap_res['ok']}, snapshot_errors={len(snap_res['errors'])}, "
        f"live_errors={len(live_errs)}, allowed_changes={len(snap_res['allowed_changes'])}"
    )
    for ch in snap_res["allowed_changes"]:
        print(f"  [allowed] {ch['table']} ({ch['pk']}) {ch['column']}: {ch['before']} -> {ch['after']}")
    if not snap_res["ok"]:
        for err in snap_res["errors"] + live_errs:
            print(f"ERROR [{label}]: {err}", file=sys.stderr)
        raise RuntimeError(f"upgrade verification failed in [{label}]")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Run published macOS old->new upgrade verification.")
    parser.add_argument("--from-tag", required=True)
    parser.add_argument("--to-tag", required=True)
    parser.add_argument("--release-repo", default="Tam-ma/tamma-desktop")
    parser.add_argument("--artifacts-dir", type=Path, required=True)
    args = parser.parse_args(argv)

    # It changes the user's default keychain: never on a person's computer.
    if os.environ.get("GITHUB_ACTIONS") != "true":
        parser.error("this runs on a throwaway GitHub Actions runner only")

    from_tag = validate_tag(args.from_tag)
    to_tag = validate_tag(args.to_tag)
    artifacts = args.artifacts_dir.resolve()
    artifacts.mkdir(parents=True, exist_ok=True)

    # Invented dummy secrets generated per run; never logged or written to artifacts.
    dummy_provider_key = f"tamma_dummy_provider_{secrets.token_hex(12)}"
    dummy_decision_key = f"tamma_dummy_decision_{secrets.token_hex(12)}"
    forbidden_secrets = (dummy_provider_key, dummy_decision_key)

    # Short base path in /tmp so Unix domain socket path (<root>/s/daemon.sock) stays well under 104 bytes.
    with tempfile.TemporaryDirectory(prefix="tu-", dir="/tmp") as tmp_root:
        work = Path(tmp_root)
        state_dir = work / "s"
        backup_dir = work / "s-backup"
        step3_archive = work / "s-step3"
        repo_dir = _create_sample_repo(work / "sample-repo")
        install_app = work / "install" / "TammaDesktop.app"
        install_app.parent.mkdir(parents=True, exist_ok=True)
        logs_dir = artifacts / "logs"

        print(f"Downloading published release assets: {from_tag} -> {to_tag} ({args.release_repo})")
        from_cli_tar, from_app_tar = _download_release(args.release_repo, from_tag, work / "dl-from")
        to_cli_tar, to_app_tar = _download_release(args.release_repo, to_tag, work / "dl-to")

        from_app = _unpack_and_check_release(from_cli_tar, from_app_tar, work / "unpacked-from")
        to_app = _unpack_and_check_release(to_cli_tar, to_app_tar, work / "unpacked-to")

        with RunnerKeychain(work / "runner.keychain-db"):
            # --- STEP 1: Install & fill `from` ---
            tammad, tamma = _install_app_in_place(from_app, install_app)
            daemon_from = RunningDaemon(tammad, state_dir, logs_dir / "from.log")
            try:
                daemon_from.start()
                ids = _fill_old_daemon(
                    daemon_from,
                    tamma,
                    state_dir,
                    repo_dir,
                    dummy_provider_key=dummy_provider_key,
                    dummy_decision_key=dummy_decision_key,
                )
                live_from = _collect_live_state(
                    daemon_from, tamma, state_dir, repo_dir, ids, is_new_version=False
                )
                daemon_from.stop_cleanly()
            finally:
                daemon_from.terminate_if_alive()

            # --- STEP 2: Snapshot `from` + make clean backup for Step 4 ---
            snap_from = snapshot_state_dir(state_dir)
            _write_json(artifacts / "live-from.json", live_from)
            _write_json(artifacts / "snap-from.json", snap_from)
            _assert_from_populated(live_from, snap_from, forbidden_secrets)
            shutil.copytree(state_dir, backup_dir, symlinks=True)
            print(
                f"Step 1-2 complete: {snap_from['database_count']} dbs, "
                f"{snap_from['table_count']} tables, {snap_from['row_count']} rows"
            )

            # --- STEP 3: Replace app in place with `to`, start 1 + start 2 ---
            tammad, tamma = _install_app_in_place(to_app, install_app)

            daemon_to1 = RunningDaemon(tammad, state_dir, logs_dir / "to-start1.log")
            try:
                daemon_to1.start()
                live_to1 = _collect_live_state(
                    daemon_to1, tamma, state_dir, repo_dir, ids, is_new_version=True
                )
                daemon_to1.stop_cleanly()
            finally:
                daemon_to1.terminate_if_alive()

            snap_to1 = snapshot_state_dir(state_dir)
            _write_json(artifacts / "live-to-1.json", live_to1)
            _write_json(artifacts / "snap-to-1.json", snap_to1)
            _assert_comparison(
                "to-start-1",
                snap_from,
                snap_to1,
                live_from,
                live_to1,
                phase="upgrade",
                expected_to_version=to_tag,
                forbidden_secrets=forbidden_secrets,
                report_path=artifacts / "compare-to-1.json",
            )

            # Second start of `to` on the same folder.
            daemon_to2 = RunningDaemon(tammad, state_dir, logs_dir / "to-start2.log")
            try:
                daemon_to2.start()
                live_to2 = _collect_live_state(
                    daemon_to2, tamma, state_dir, repo_dir, ids, is_new_version=True
                )
                daemon_to2.stop_cleanly()
            finally:
                daemon_to2.terminate_if_alive()

            snap_to2 = snapshot_state_dir(state_dir)
            _write_json(artifacts / "live-to-2.json", live_to2)
            _write_json(artifacts / "snap-to-2.json", snap_to2)
            _assert_comparison(
                "to-start-2-vs-from",
                snap_from,
                snap_to2,
                live_from,
                live_to2,
                phase="upgrade",
                expected_to_version=to_tag,
                forbidden_secrets=forbidden_secrets,
                report_path=artifacts / "compare-to-2-vs-from.json",
            )
            _assert_comparison(
                "to-start-2-vs-1",
                snap_to1,
                snap_to2,
                live_to1,
                live_to2,
                phase="second_start",
                expected_to_version=to_tag,
                forbidden_secrets=forbidden_secrets,
                report_path=artifacts / "compare-to-2-vs-1.json",
            )

            # --- STEP 4: Restore clean `from` copy to exact same path, kill -9 during first start ---
            shutil.move(str(state_dir), str(step3_archive))
            shutil.copytree(backup_dir, state_dir, symlinks=True)

            daemon_kill = RunningDaemon(tammad, state_dir, logs_dir / "to-kill9.log")
            try:
                daemon_kill.start(wait_ready=False)
                # Poll flock on daemon.lock until `to` holds it (proving startup/migration began),
                # then land SIGKILL while the daemon is mid-start.
                lock_path = state_dir / "daemon.lock"
                lock_deadline = time.monotonic() + 10.0
                lock_held = False
                while time.monotonic() < lock_deadline:
                    if daemon_kill.proc and daemon_kill.proc.poll() is not None:
                        raise RuntimeError(
                            f"tammad exited ({daemon_kill.proc.returncode}) before acquiring daemon.lock"
                        )
                    if lock_path.exists():
                        with lock_path.open("r+b") as lfh:
                            try:
                                fcntl.flock(lfh.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
                                fcntl.flock(lfh.fileno(), fcntl.LOCK_UN)
                            except BlockingIOError:
                                lock_held = True
                                break
                    time.sleep(0.005)
                if not lock_held:
                    raise RuntimeError("tammad did not acquire daemon.lock within 10s")
                # Let it enter SQLite open/migration briefly, then land SIGKILL while alive.
                time.sleep(0.05)
                daemon_kill.kill_sigkill()
                print("Step 4: delivered SIGKILL during `to`'s first start")
            finally:
                daemon_kill.terminate_if_alive()

            daemon_recover = RunningDaemon(tammad, state_dir, logs_dir / "to-recover.log")
            try:
                daemon_recover.start()
                live_kill9 = _collect_live_state(
                    daemon_recover, tamma, state_dir, repo_dir, ids, is_new_version=True
                )
                daemon_recover.stop_cleanly()
            finally:
                daemon_recover.terminate_if_alive()

            snap_kill9 = snapshot_state_dir(state_dir)
            _write_json(artifacts / "live-kill9.json", live_kill9)
            _write_json(artifacts / "snap-kill9.json", snap_kill9)
            _assert_comparison(
                "to-after-kill9",
                snap_from,
                snap_kill9,
                live_from,
                live_kill9,
                phase="upgrade",
                expected_to_version=to_tag,
                forbidden_secrets=forbidden_secrets,
                report_path=artifacts / "compare-kill9.json",
            )

    print(f"ALL UPGRADE CHECKS PASSED: {from_tag} -> {to_tag}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
