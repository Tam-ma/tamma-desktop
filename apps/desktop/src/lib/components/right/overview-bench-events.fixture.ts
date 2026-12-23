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

/** One whole status check as recorded, seqs 349-376: its run, its 5 sub-threads, and every event it wrote. */
export const STATUS_CHECK_349_376: StoredEvent[] = [
  {
    "command_id": "01a2a30e-e2e8-7265-b3c6-fe9c87798784",
    "correlation_id": "01a2a30e-e2e8-7265-b3c6-fe9c87798784",
    "event_id": "01a2a30e-e2e8-7265-b3c6-fe9e8b56b294",
    "payload": {
      "definition_id": "status-answer",
      "definition_version": 1,
      "dry_run": false,
      "flowThreadId": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4",
      "generation": 1,
      "issue_id": "status-overview-01a2a30e-e2e5-749f-a8ad-9eeb208848ca",
      "origin": "direct",
      "project_id": "default",
      "sandbox_write_roots": [
        HOME + "/.tamma-bench/runs/r1abb5585640f/home/worktrees",
        HOME + "/TammaBench/s1__orch-claude-opus-5-87b53600"
      ],
      "stages": 5,
      "started_by": "local-uid:501",
      "status": "running",
      "workflow_id": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
    },
    "recorded_at": "2026-12-23T13:19:51.528Z",
    "schema_version": 1,
    "seq": "349",
    "tags": [
      {
        "key": "issueId",
        "value": "status-overview-01a2a30e-e2e5-749f-a8ad-9eeb208848ca"
      },
      {
        "key": "projectId",
        "value": "default"
      },
      {
        "key": "workflowId",
        "value": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
      }
    ],
    "type": "WORKFLOW.RUN.STARTED"
  },
  {
    "command_id": "01a2a30e-e2e8-7265-b3c6-fe9d83d905c2",
    "correlation_id": "01a2a30e-e2e8-7265-b3c6-fe9d83d905c2",
    "event_id": "01a2a30e-e2e8-7265-b3c6-fe9f0ff78570",
    "payload": {
      "agent": "Tamma",
      "projectId": "default",
      "status": "running",
      "subThreadId": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4:classify",
      "title": "classify",
      "workflowId": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
    },
    "recorded_at": "2026-12-23T13:19:51.528Z",
    "schema_version": 1,
    "seq": "350",
    "tags": [
      {
        "key": "projectId",
        "value": "default"
      },
      {
        "key": "workflowId",
        "value": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
      }
    ],
    "type": "SUBTHREAD.SPAWN.RECORDED"
  },
  {
    "command_id": "01a2a30e-e2e9-7760-970f-1b9eb0c4d979",
    "correlation_id": "01a2a30e-e2e9-7760-970f-1b9eb0c4d979",
    "event_id": "01a2a30e-e2e9-7760-970f-1b9fe027aae4",
    "payload": {
      "actor": "tamma",
      "definition_id": "status-answer",
      "generation": 1,
      "issue_id": "status-overview-01a2a30e-e2e5-749f-a8ad-9eeb208848ca",
      "origin": "direct",
      "project_id": "default",
      "stage_id": "classify",
      "stage_index": 0,
      "status": "running",
      "workflow_id": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
    },
    "recorded_at": "2026-12-23T13:19:51.529Z",
    "schema_version": 1,
    "seq": "351",
    "tags": [
      {
        "key": "issueId",
        "value": "status-overview-01a2a30e-e2e5-749f-a8ad-9eeb208848ca"
      },
      {
        "key": "projectId",
        "value": "default"
      },
      {
        "key": "workflowId",
        "value": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
      }
    ],
    "type": "WORKFLOW.STAGE.STARTED"
  },
  {
    "command_id": "01a2a30e-e2e9-7760-970f-1ba09333d5fb",
    "correlation_id": "01a2a30e-e2e9-7760-970f-1ba09333d5fb",
    "event_id": "01a2a30e-e2ea-7523-8f14-9c5f260d3936",
    "payload": {
      "owner_role": "orchestrator",
      "stage": "classify"
    },
    "recorded_at": "2026-12-23T13:19:51.53Z",
    "schema_version": 1,
    "seq": "352",
    "tags": [
      {
        "key": "projectId",
        "value": "default"
      },
      {
        "key": "workflowId",
        "value": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
      }
    ],
    "type": "CHECKPOINT.CAPTURE.SUCCEEDED"
  },
  {
    "command_id": "01a2a30e-e2e9-7760-970f-1ba101cd74d8",
    "correlation_id": "01a2a30e-e2e9-7760-970f-1ba101cd74d8",
    "event_id": "01a2a30e-e2ea-7523-8f14-9c608bc6906a",
    "payload": {
      "definition_id": "status-answer",
      "generation": 1,
      "issue_id": "status-overview-01a2a30e-e2e5-749f-a8ad-9eeb208848ca",
      "origin": "direct",
      "project_id": "default",
      "stage_id": "classify",
      "stage_index": 0,
      "status": "running",
      "workflow_id": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
    },
    "recorded_at": "2026-12-23T13:19:51.53Z",
    "schema_version": 1,
    "seq": "353",
    "tags": [
      {
        "key": "issueId",
        "value": "status-overview-01a2a30e-e2e5-749f-a8ad-9eeb208848ca"
      },
      {
        "key": "projectId",
        "value": "default"
      },
      {
        "key": "workflowId",
        "value": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
      }
    ],
    "type": "WORKFLOW.STAGE.COMPLETED"
  },
  {
    "command_id": "01a2a30e-e2e9-7760-970f-1ba2b87832e6",
    "correlation_id": "01a2a30e-e2e9-7760-970f-1ba2b87832e6",
    "event_id": "01a2a30e-e2ea-7523-8f14-9c6166ae8364",
    "payload": {
      "agent": "Tamma",
      "projectId": "default",
      "status": "done",
      "subThreadId": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4:classify",
      "title": "classify",
      "workflowId": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
    },
    "recorded_at": "2026-12-23T13:19:51.53Z",
    "schema_version": 1,
    "seq": "354",
    "tags": [
      {
        "key": "projectId",
        "value": "default"
      },
      {
        "key": "workflowId",
        "value": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
      }
    ],
    "type": "SUBTHREAD.STATUS.CHANGED"
  },
  {
    "command_id": "01a2a30e-e2e9-7760-970f-1ba3126f8db5",
    "correlation_id": "01a2a30e-e2e9-7760-970f-1ba3126f8db5",
    "event_id": "01a2a30e-e2ea-7523-8f14-9c628cb17d6e",
    "payload": {
      "agent": "Tamma",
      "projectId": "default",
      "status": "running",
      "subThreadId": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4:gather",
      "title": "gather",
      "workflowId": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
    },
    "recorded_at": "2026-12-23T13:19:51.53Z",
    "schema_version": 1,
    "seq": "355",
    "tags": [
      {
        "key": "projectId",
        "value": "default"
      },
      {
        "key": "workflowId",
        "value": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
      }
    ],
    "type": "SUBTHREAD.SPAWN.RECORDED"
  },
  {
    "command_id": "01a2a30e-e2ea-7523-8f14-9c6357fac327",
    "correlation_id": "01a2a30e-e2ea-7523-8f14-9c6357fac327",
    "event_id": "01a2a30e-e2eb-74c2-b0c4-91b8acb079da",
    "payload": {
      "actor": "tamma",
      "definition_id": "status-answer",
      "generation": 1,
      "issue_id": "status-overview-01a2a30e-e2e5-749f-a8ad-9eeb208848ca",
      "origin": "direct",
      "project_id": "default",
      "stage_id": "gather",
      "stage_index": 1,
      "status": "running",
      "workflow_id": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
    },
    "recorded_at": "2026-12-23T13:19:51.531Z",
    "schema_version": 1,
    "seq": "356",
    "tags": [
      {
        "key": "issueId",
        "value": "status-overview-01a2a30e-e2e5-749f-a8ad-9eeb208848ca"
      },
      {
        "key": "projectId",
        "value": "default"
      },
      {
        "key": "workflowId",
        "value": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
      }
    ],
    "type": "WORKFLOW.STAGE.STARTED"
  },
  {
    "command_id": "01a2a30e-e2ec-7625-84a7-b53ac6787dc6",
    "correlation_id": "01a2a30e-e2ec-7625-84a7-b53ac6787dc6",
    "event_id": "01a2a30e-e2ec-7625-84a7-b53e294e3858",
    "payload": {
      "access_level": 0,
      "loop": 1,
      "owner_role": "researcher",
      "read_only": true,
      "sources_count": 42
    },
    "recorded_at": "2026-12-23T13:19:51.532Z",
    "schema_version": 1,
    "seq": "357",
    "tags": [
      {
        "key": "projectId",
        "value": "default"
      },
      {
        "key": "workflowId",
        "value": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
      }
    ],
    "type": "CHECKPOINT.CAPTURE.SUCCEEDED"
  },
  {
    "command_id": "01a2a30e-e2ec-7625-84a7-b53b80620de1",
    "correlation_id": "01a2a30e-e2ec-7625-84a7-b53b80620de1",
    "event_id": "01a2a30e-e2ec-7625-84a7-b53fc1b97b19",
    "payload": {
      "definition_id": "status-answer",
      "generation": 1,
      "issue_id": "status-overview-01a2a30e-e2e5-749f-a8ad-9eeb208848ca",
      "origin": "direct",
      "project_id": "default",
      "stage_id": "gather",
      "stage_index": 1,
      "status": "running",
      "workflow_id": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
    },
    "recorded_at": "2026-12-23T13:19:51.532Z",
    "schema_version": 1,
    "seq": "358",
    "tags": [
      {
        "key": "issueId",
        "value": "status-overview-01a2a30e-e2e5-749f-a8ad-9eeb208848ca"
      },
      {
        "key": "projectId",
        "value": "default"
      },
      {
        "key": "workflowId",
        "value": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
      }
    ],
    "type": "WORKFLOW.STAGE.COMPLETED"
  },
  {
    "command_id": "01a2a30e-e2ec-7625-84a7-b53c8a864cc7",
    "correlation_id": "01a2a30e-e2ec-7625-84a7-b53c8a864cc7",
    "event_id": "01a2a30e-e2ec-7625-84a7-b540599358f4",
    "payload": {
      "agent": "Tamma",
      "projectId": "default",
      "status": "done",
      "subThreadId": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4:gather",
      "title": "gather",
      "workflowId": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
    },
    "recorded_at": "2026-12-23T13:19:51.532Z",
    "schema_version": 1,
    "seq": "359",
    "tags": [
      {
        "key": "projectId",
        "value": "default"
      },
      {
        "key": "workflowId",
        "value": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
      }
    ],
    "type": "SUBTHREAD.STATUS.CHANGED"
  },
  {
    "command_id": "01a2a30e-e2ec-7625-84a7-b53d59d7e882",
    "correlation_id": "01a2a30e-e2ec-7625-84a7-b53d59d7e882",
    "event_id": "01a2a30e-e2ec-7625-84a7-b541658e8cf3",
    "payload": {
      "agent": "Tamma",
      "projectId": "default",
      "status": "running",
      "subThreadId": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4:reconcile",
      "title": "reconcile",
      "workflowId": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
    },
    "recorded_at": "2026-12-23T13:19:51.532Z",
    "schema_version": 1,
    "seq": "360",
    "tags": [
      {
        "key": "projectId",
        "value": "default"
      },
      {
        "key": "workflowId",
        "value": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
      }
    ],
    "type": "SUBTHREAD.SPAWN.RECORDED"
  },
  {
    "command_id": "01a2a30e-e2ee-75c8-9d5d-1dfc01ea2b6d",
    "correlation_id": "01a2a30e-e2ee-75c8-9d5d-1dfc01ea2b6d",
    "event_id": "01a2a30e-e2ee-75c8-9d5d-1dfd12b1c681",
    "payload": {
      "actor": "tamma",
      "definition_id": "status-answer",
      "generation": 1,
      "issue_id": "status-overview-01a2a30e-e2e5-749f-a8ad-9eeb208848ca",
      "origin": "direct",
      "project_id": "default",
      "stage_id": "reconcile",
      "stage_index": 2,
      "status": "running",
      "workflow_id": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
    },
    "recorded_at": "2026-12-23T13:19:51.534Z",
    "schema_version": 1,
    "seq": "361",
    "tags": [
      {
        "key": "issueId",
        "value": "status-overview-01a2a30e-e2e5-749f-a8ad-9eeb208848ca"
      },
      {
        "key": "projectId",
        "value": "default"
      },
      {
        "key": "workflowId",
        "value": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
      }
    ],
    "type": "WORKFLOW.STAGE.STARTED"
  },
  {
    "command_id": "01a2a30e-e2ef-719e-8b34-b776601d70b1",
    "correlation_id": "01a2a30e-e2ef-719e-8b34-b776601d70b1",
    "event_id": "01a2a30e-e2ef-719e-8b34-b77af06e4c4c",
    "payload": {
      "claims": 3,
      "owner_role": "researcher",
      "stale_items": 0
    },
    "recorded_at": "2026-12-23T13:19:51.535Z",
    "schema_version": 1,
    "seq": "362",
    "tags": [
      {
        "key": "projectId",
        "value": "default"
      },
      {
        "key": "workflowId",
        "value": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
      }
    ],
    "type": "CHECKPOINT.CAPTURE.SUCCEEDED"
  },
  {
    "command_id": "01a2a30e-e2ef-719e-8b34-b777b4583d0e",
    "correlation_id": "01a2a30e-e2ef-719e-8b34-b777b4583d0e",
    "event_id": "01a2a30e-e2ef-719e-8b34-b77b06942a7f",
    "payload": {
      "definition_id": "status-answer",
      "generation": 1,
      "issue_id": "status-overview-01a2a30e-e2e5-749f-a8ad-9eeb208848ca",
      "origin": "direct",
      "project_id": "default",
      "stage_id": "reconcile",
      "stage_index": 2,
      "status": "running",
      "workflow_id": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
    },
    "recorded_at": "2026-12-23T13:19:51.535Z",
    "schema_version": 1,
    "seq": "363",
    "tags": [
      {
        "key": "issueId",
        "value": "status-overview-01a2a30e-e2e5-749f-a8ad-9eeb208848ca"
      },
      {
        "key": "projectId",
        "value": "default"
      },
      {
        "key": "workflowId",
        "value": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
      }
    ],
    "type": "WORKFLOW.STAGE.COMPLETED"
  },
  {
    "command_id": "01a2a30e-e2ef-719e-8b34-b778881a6830",
    "correlation_id": "01a2a30e-e2ef-719e-8b34-b778881a6830",
    "event_id": "01a2a30e-e2ef-719e-8b34-b77ce5a12724",
    "payload": {
      "agent": "Tamma",
      "projectId": "default",
      "status": "done",
      "subThreadId": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4:reconcile",
      "title": "reconcile",
      "workflowId": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
    },
    "recorded_at": "2026-12-23T13:19:51.535Z",
    "schema_version": 1,
    "seq": "364",
    "tags": [
      {
        "key": "projectId",
        "value": "default"
      },
      {
        "key": "workflowId",
        "value": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
      }
    ],
    "type": "SUBTHREAD.STATUS.CHANGED"
  },
  {
    "command_id": "01a2a30e-e2ef-719e-8b34-b779919a096c",
    "correlation_id": "01a2a30e-e2ef-719e-8b34-b779919a096c",
    "event_id": "01a2a30e-e2ef-719e-8b34-b77d0061c9a4",
    "payload": {
      "agent": "Tamma",
      "projectId": "default",
      "status": "running",
      "subThreadId": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4:answer",
      "title": "answer",
      "workflowId": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
    },
    "recorded_at": "2026-12-23T13:19:51.535Z",
    "schema_version": 1,
    "seq": "365",
    "tags": [
      {
        "key": "projectId",
        "value": "default"
      },
      {
        "key": "workflowId",
        "value": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
      }
    ],
    "type": "SUBTHREAD.SPAWN.RECORDED"
  },
  {
    "command_id": "01a2a30e-e2f0-7370-8ac6-331359dc57fd",
    "correlation_id": "01a2a30e-e2f0-7370-8ac6-331359dc57fd",
    "event_id": "01a2a30e-e2f0-7370-8ac6-33141246748a",
    "payload": {
      "actor": "tamma",
      "definition_id": "status-answer",
      "generation": 1,
      "issue_id": "status-overview-01a2a30e-e2e5-749f-a8ad-9eeb208848ca",
      "origin": "direct",
      "project_id": "default",
      "stage_id": "answer",
      "stage_index": 3,
      "status": "running",
      "workflow_id": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
    },
    "recorded_at": "2026-12-23T13:19:51.536Z",
    "schema_version": 1,
    "seq": "366",
    "tags": [
      {
        "key": "issueId",
        "value": "status-overview-01a2a30e-e2e5-749f-a8ad-9eeb208848ca"
      },
      {
        "key": "projectId",
        "value": "default"
      },
      {
        "key": "workflowId",
        "value": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
      }
    ],
    "type": "WORKFLOW.STAGE.STARTED"
  },
  {
    "command_id": "01a2a30e-e2f0-7370-8ac6-3315132e5da5",
    "correlation_id": "01a2a30e-e2f0-7370-8ac6-3315132e5da5",
    "event_id": "01a2a30e-e2f0-7370-8ac6-3316da1d4416",
    "payload": {
      "claims": 3,
      "computedCheckOk": true,
      "flowId": "status-answer",
      "gatherLoops": 1,
      "projectId": "default",
      "staleCount": 0,
      "workflowId": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
    },
    "recorded_at": "2026-12-23T13:19:51.536Z",
    "schema_version": 1,
    "seq": "367",
    "tags": [
      {
        "key": "projectId",
        "value": "default"
      },
      {
        "key": "workflowId",
        "value": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
      }
    ],
    "type": "STATUS.ANSWER.COMPLETED"
  },
  {
    "command_id": "01a2a30e-e2f1-7686-a76a-c1e9b47010d0",
    "correlation_id": "01a2a30e-e2f1-7686-a76a-c1e9b47010d0",
    "event_id": "01a2a30e-e2f1-7686-a76a-c1eda4810a05",
    "payload": {
      "computed_check_ok": true,
      "gather_loops": 1,
      "owner_role": "orchestrator"
    },
    "recorded_at": "2026-12-23T13:19:51.537Z",
    "schema_version": 1,
    "seq": "368",
    "tags": [
      {
        "key": "projectId",
        "value": "default"
      },
      {
        "key": "workflowId",
        "value": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
      }
    ],
    "type": "CHECKPOINT.CAPTURE.SUCCEEDED"
  },
  {
    "command_id": "01a2a30e-e2f1-7686-a76a-c1ea37889b1b",
    "correlation_id": "01a2a30e-e2f1-7686-a76a-c1ea37889b1b",
    "event_id": "01a2a30e-e2f1-7686-a76a-c1ee9f715c28",
    "payload": {
      "definition_id": "status-answer",
      "generation": 1,
      "issue_id": "status-overview-01a2a30e-e2e5-749f-a8ad-9eeb208848ca",
      "origin": "direct",
      "project_id": "default",
      "stage_id": "answer",
      "stage_index": 3,
      "status": "running",
      "workflow_id": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
    },
    "recorded_at": "2026-12-23T13:19:51.537Z",
    "schema_version": 1,
    "seq": "369",
    "tags": [
      {
        "key": "issueId",
        "value": "status-overview-01a2a30e-e2e5-749f-a8ad-9eeb208848ca"
      },
      {
        "key": "projectId",
        "value": "default"
      },
      {
        "key": "workflowId",
        "value": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
      }
    ],
    "type": "WORKFLOW.STAGE.COMPLETED"
  },
  {
    "command_id": "01a2a30e-e2f1-7686-a76a-c1eb90d5b2c9",
    "correlation_id": "01a2a30e-e2f1-7686-a76a-c1eb90d5b2c9",
    "event_id": "01a2a30e-e2f1-7686-a76a-c1efddff698f",
    "payload": {
      "agent": "Tamma",
      "projectId": "default",
      "status": "done",
      "subThreadId": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4:answer",
      "title": "answer",
      "workflowId": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
    },
    "recorded_at": "2026-12-23T13:19:51.537Z",
    "schema_version": 1,
    "seq": "370",
    "tags": [
      {
        "key": "projectId",
        "value": "default"
      },
      {
        "key": "workflowId",
        "value": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
      }
    ],
    "type": "SUBTHREAD.STATUS.CHANGED"
  },
  {
    "command_id": "01a2a30e-e2f1-7686-a76a-c1ec18f9b557",
    "correlation_id": "01a2a30e-e2f1-7686-a76a-c1ec18f9b557",
    "event_id": "01a2a30e-e2f2-757d-9e10-60d00e14aa69",
    "payload": {
      "agent": "Tamma",
      "projectId": "default",
      "status": "running",
      "subThreadId": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4:fix-stale",
      "title": "fix-stale",
      "workflowId": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
    },
    "recorded_at": "2026-12-23T13:19:51.538Z",
    "schema_version": 1,
    "seq": "371",
    "tags": [
      {
        "key": "projectId",
        "value": "default"
      },
      {
        "key": "workflowId",
        "value": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
      }
    ],
    "type": "SUBTHREAD.SPAWN.RECORDED"
  },
  {
    "command_id": "01a2a30e-e2f2-757d-9e10-60d1707a2479",
    "correlation_id": "01a2a30e-e2f2-757d-9e10-60d1707a2479",
    "event_id": "01a2a30e-e2f2-757d-9e10-60d2a98f7aaa",
    "payload": {
      "actor": "tamma",
      "definition_id": "status-answer",
      "generation": 1,
      "issue_id": "status-overview-01a2a30e-e2e5-749f-a8ad-9eeb208848ca",
      "origin": "direct",
      "project_id": "default",
      "stage_id": "fix-stale",
      "stage_index": 4,
      "status": "running",
      "workflow_id": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
    },
    "recorded_at": "2026-12-23T13:19:51.538Z",
    "schema_version": 1,
    "seq": "372",
    "tags": [
      {
        "key": "issueId",
        "value": "status-overview-01a2a30e-e2e5-749f-a8ad-9eeb208848ca"
      },
      {
        "key": "projectId",
        "value": "default"
      },
      {
        "key": "workflowId",
        "value": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
      }
    ],
    "type": "WORKFLOW.STAGE.STARTED"
  },
  {
    "command_id": "01a2a30e-e2f3-7224-b51f-04112381611c",
    "correlation_id": "01a2a30e-e2f3-7224-b51f-04112381611c",
    "event_id": "01a2a30e-e2f3-7224-b51f-04149832022e",
    "payload": {
      "bookkeeping": true,
      "flagged": 0,
      "owner_role": "orchestrator",
      "uncertain": 0,
      "updated": 0
    },
    "recorded_at": "2026-12-23T13:19:51.539Z",
    "schema_version": 1,
    "seq": "373",
    "tags": [
      {
        "key": "projectId",
        "value": "default"
      },
      {
        "key": "workflowId",
        "value": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
      }
    ],
    "type": "CHECKPOINT.CAPTURE.SUCCEEDED"
  },
  {
    "command_id": "01a2a30e-e2f3-7224-b51f-041228a2dc40",
    "correlation_id": "01a2a30e-e2f3-7224-b51f-041228a2dc40",
    "event_id": "01a2a30e-e2f3-7224-b51f-04151fa193ca",
    "payload": {
      "definition_id": "status-answer",
      "generation": 1,
      "issue_id": "status-overview-01a2a30e-e2e5-749f-a8ad-9eeb208848ca",
      "origin": "direct",
      "project_id": "default",
      "stage_id": "fix-stale",
      "stage_index": 4,
      "status": "running",
      "workflow_id": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
    },
    "recorded_at": "2026-12-23T13:19:51.539Z",
    "schema_version": 1,
    "seq": "374",
    "tags": [
      {
        "key": "issueId",
        "value": "status-overview-01a2a30e-e2e5-749f-a8ad-9eeb208848ca"
      },
      {
        "key": "projectId",
        "value": "default"
      },
      {
        "key": "workflowId",
        "value": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
      }
    ],
    "type": "WORKFLOW.STAGE.COMPLETED"
  },
  {
    "command_id": "01a2a30e-e2f3-7224-b51f-041346186301",
    "correlation_id": "01a2a30e-e2f3-7224-b51f-041346186301",
    "event_id": "01a2a30e-e2f3-7224-b51f-04165d0bf3e1",
    "payload": {
      "agent": "Tamma",
      "projectId": "default",
      "status": "done",
      "subThreadId": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4:fix-stale",
      "title": "fix-stale",
      "workflowId": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
    },
    "recorded_at": "2026-12-23T13:19:51.539Z",
    "schema_version": 1,
    "seq": "375",
    "tags": [
      {
        "key": "projectId",
        "value": "default"
      },
      {
        "key": "workflowId",
        "value": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
      }
    ],
    "type": "SUBTHREAD.STATUS.CHANGED"
  },
  {
    "command_id": "01a2a30e-e2f4-7224-88f3-df7db2e3f6ad",
    "correlation_id": "01a2a30e-e2f4-7224-88f3-df7db2e3f6ad",
    "event_id": "01a2a30e-e2f4-7224-88f3-df7e86a4abc5",
    "payload": {
      "accepted": 0,
      "definition_id": "status-answer",
      "generation": 1,
      "issue_id": "status-overview-01a2a30e-e2e5-749f-a8ad-9eeb208848ca",
      "origin": "direct",
      "project_id": "default",
      "status": "completed",
      "workflow_id": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
    },
    "recorded_at": "2026-12-23T13:19:51.54Z",
    "schema_version": 1,
    "seq": "376",
    "tags": [
      {
        "key": "issueId",
        "value": "status-overview-01a2a30e-e2e5-749f-a8ad-9eeb208848ca"
      },
      {
        "key": "projectId",
        "value": "default"
      },
      {
        "key": "workflowId",
        "value": "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4"
      }
    ],
    "type": "WORKFLOW.RUN.COMPLETED"
  }
];
