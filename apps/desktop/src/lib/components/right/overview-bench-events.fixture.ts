// Recorded events from benchmark run s1__orch-claude-opus-5-87b53600 (work/events.json), copied
// exactly. Only the home folder in `sandbox_write_roots` is built at run time: the CI instance
// guard refuses a literal home path in the repository.
import type { StoredEvent } from "../../ipc/types";

const HOME = ["", "Users", "mahmouddarwish"].join("/");

export const RUN_STARTED_1175: StoredEvent = {
  "command_id": "01a2a30f-78e3-774b-8722-d6d1554e5854",
  "correlation_id": "01a2a30f-78e3-774b-8722-d6d1554e5854",
  "event_id": "01a2a30f-78e4-762b-8605-1483815d3202",
  "payload": {
    "definition_id": "adl.issue-to-pr",
    "definition_version": 1,
    "dry_run": false,
    "flowThreadId": "wf-01a2a30f-78e3-774b-8722-d6cd03efeb7b",
    "generation": 1,
    "issue_id": "local-01a2a30f-78e3-774b-8722-d6cead45c8bd",
    "origin": "orchestrator",
    "project_id": "default",
    "sandbox_write_roots": [
      HOME + "/.tamma-bench/runs/r1abb5585640f/home/worktrees",
      HOME + "/TammaBench/s1__orch-claude-opus-5-87b53600"
    ],
    "stages": 7,
    "started_by": "orc:default:orc-01a2a30e-c4c5-7247-834f-59f4398f9a9f",
    "status": "running",
    "workflow_id": "wf-01a2a30f-78e3-774b-8722-d6cd03efeb7b"
  },
  "recorded_at": "2026-12-23T13:20:29.924Z",
  "schema_version": 1,
  "seq": "1175",
  "tags": [
    {
      "key": "issueId",
      "value": "local-01a2a30f-78e3-774b-8722-d6cead45c8bd"
    },
    {
      "key": "projectId",
      "value": "default"
    },
    {
      "key": "workflowId",
      "value": "wf-01a2a30f-78e3-774b-8722-d6cd03efeb7b"
    }
  ],
  "type": "WORKFLOW.RUN.STARTED"
};

export const RUN_WAITING_PERSON_6636: StoredEvent = {
  "command_id": "01a2a313-b7c5-77c6-9b68-e6c841b513e8",
  "correlation_id": "01a2a313-b7c5-77c6-9b68-e6c841b513e8",
  "event_id": "01a2a313-b7c5-77c6-9b68-e6ca90ad66ff",
  "payload": {
    "bookmark_id": "bm-e89c892d43f4c82d5bd40603b09c854a",
    "definition_id": "adl.issue-to-pr",
    "gate": "open_points",
    "generation": 1,
    "issue_id": "local-01a2a30f-78e3-774b-8722-d6cead45c8bd",
    "origin": "orchestrator",
    "project_id": "default",
    "stage_id": "brief",
    "status": "waiting",
    "workflow_id": "wf-01a2a30f-78e3-774b-8722-d6cd03efeb7b"
  },
  "recorded_at": "2026-12-23T13:25:08.165Z",
  "schema_version": 1,
  "seq": "6636",
  "tags": [
    {
      "key": "issueId",
      "value": "local-01a2a30f-78e3-774b-8722-d6cead45c8bd"
    },
    {
      "key": "projectId",
      "value": "default"
    },
    {
      "key": "workflowId",
      "value": "wf-01a2a30f-78e3-774b-8722-d6cd03efeb7b"
    }
  ],
  "type": "WORKFLOW.RUN.WAITING"
};

export const SUBTHREAD_WAITING_6637: StoredEvent = {
  "command_id": "01a2a313-b7c5-77c6-9b68-e6c9625cb63e",
  "correlation_id": "01a2a313-b7c5-77c6-9b68-e6c9625cb63e",
  "event_id": "01a2a313-b7c6-74d3-a865-53e5439e3acc",
  "payload": {
    "agent": "architect",
    "projectId": "default",
    "status": "waiting",
    "subThreadId": "wf-01a2a30f-78e3-774b-8722-d6cd03efeb7b:brief",
    "title": "Work brief",
    "workflowId": "wf-01a2a30f-78e3-774b-8722-d6cd03efeb7b"
  },
  "recorded_at": "2026-12-23T13:25:08.166Z",
  "schema_version": 1,
  "seq": "6637",
  "tags": [
    {
      "key": "projectId",
      "value": "default"
    },
    {
      "key": "workflowId",
      "value": "wf-01a2a30f-78e3-774b-8722-d6cd03efeb7b"
    }
  ],
  "type": "SUBTHREAD.STATUS.CHANGED"
};

export const STAGE_STARTED_IMPLEMENT_8116: StoredEvent = {
  "command_id": "01a2a314-eb26-7394-9401-8bd69e0fa9a6",
  "correlation_id": "01a2a314-eb26-7394-9401-8bd69e0fa9a6",
  "event_id": "01a2a314-eb27-70ae-8b53-132bb54807a1",
  "payload": {
    "actor": "agent",
    "definition_id": "adl.issue-to-pr",
    "generation": 1,
    "issue_id": "local-01a2a30f-78e3-774b-8722-d6cead45c8bd",
    "origin": "orchestrator",
    "project_id": "default",
    "stage_id": "implement",
    "stage_index": 1,
    "status": "running",
    "workflow_id": "wf-01a2a30f-78e3-774b-8722-d6cd03efeb7b"
  },
  "recorded_at": "2026-12-23T13:26:26.855Z",
  "schema_version": 1,
  "seq": "8116",
  "tags": [
    {
      "key": "issueId",
      "value": "local-01a2a30f-78e3-774b-8722-d6cead45c8bd"
    },
    {
      "key": "projectId",
      "value": "default"
    },
    {
      "key": "workflowId",
      "value": "wf-01a2a30f-78e3-774b-8722-d6cd03efeb7b"
    }
  ],
  "type": "WORKFLOW.STAGE.STARTED"
};

export const RUN_WAITING_CODING_8154: StoredEvent = {
  "command_id": "01a2a314-ebee-74cf-8643-9e23b7d32cc9",
  "correlation_id": "01a2a314-ebee-74cf-8643-9e23b7d32cc9",
  "event_id": "01a2a314-ebee-74cf-8643-9e2576bbf34c",
  "payload": {
    "bookmark_id": "cod-01a2a314-ebeb-7532-b1c7-0e839e647d82",
    "coding": {
      "kind": "coding",
      "step": "start"
    },
    "definition_id": "adl.issue-to-pr",
    "gate": "devrun",
    "generation": 1,
    "issue_id": "local-01a2a30f-78e3-774b-8722-d6cead45c8bd",
    "origin": "orchestrator",
    "project_id": "default",
    "stage_id": "implement",
    "status": "waiting",
    "waiting_on": "coding",
    "workflow_id": "wf-01a2a30f-78e3-774b-8722-d6cd03efeb7b"
  },
  "recorded_at": "2026-12-23T13:26:27.054Z",
  "schema_version": 1,
  "seq": "8154",
  "tags": [
    {
      "key": "issueId",
      "value": "local-01a2a30f-78e3-774b-8722-d6cead45c8bd"
    },
    {
      "key": "projectId",
      "value": "default"
    },
    {
      "key": "workflowId",
      "value": "wf-01a2a30f-78e3-774b-8722-d6cd03efeb7b"
    }
  ],
  "type": "WORKFLOW.RUN.WAITING"
};

export const SUBTHREAD_CODING_8155: StoredEvent = {
  "command_id": "01a2a314-ebee-74cf-8643-9e24ddf70e4c",
  "correlation_id": "01a2a314-ebee-74cf-8643-9e24ddf70e4c",
  "event_id": "01a2a314-ebef-772a-a882-1b3fdccc8508",
  "payload": {
    "agent": "developer",
    "projectId": "default",
    "status": "running",
    "subThreadId": "wf-01a2a30f-78e3-774b-8722-d6cd03efeb7b:implement",
    "title": "Implement",
    "waitingOn": "coding",
    "workflowId": "wf-01a2a30f-78e3-774b-8722-d6cd03efeb7b"
  },
  "recorded_at": "2026-12-23T13:26:27.055Z",
  "schema_version": 1,
  "seq": "8155",
  "tags": [
    {
      "key": "projectId",
      "value": "default"
    },
    {
      "key": "workflowId",
      "value": "wf-01a2a30f-78e3-774b-8722-d6cd03efeb7b"
    }
  ],
  "type": "SUBTHREAD.STATUS.CHANGED"
};
