package app.tamma.companion.domain.transport

import app.tamma.companion.domain.surfaces.ComputerOnlyApproval
import app.tamma.companion.domain.surfaces.CostProvenance
import app.tamma.companion.domain.surfaces.DecisionResponse
import app.tamma.companion.domain.surfaces.DecisionSource
import app.tamma.companion.domain.surfaces.LineKind
import app.tamma.companion.domain.surfaces.OrcThread
import app.tamma.companion.domain.surfaces.QuotaTier
import app.tamma.companion.domain.surfaces.Role
import app.tamma.companion.domain.surfaces.StageStatus
import app.tamma.companion.domain.surfaces.SubThreadStatus
import app.tamma.companion.domain.surfaces.WorkflowState
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

class DaemonProjectionsTest {
    private val json = Json { ignoreUnknownKeys = true }

    @Test
    fun parsesInboxTasksAndBuildsTaskRespondParams() {
        val raw = json.parseToJsonElement(
            """
            {
              "tasks": [
                {
                  "task_id": "tsk-1",
                  "kind": "approval",
                  "title": "Approve prod deploy",
                  "summary": "Deploy v0.2.0",
                  "action_key": "deploy.prod",
                  "reason": "Always escalate production deploys",
                  "severity": "always_escalate",
                  "revision": 3,
                  "state": "pending",
                  "created_at": "2026-11-30T10:00:00Z",
                  "updated_at": "2026-11-30T10:00:00Z",
                  "subject": {"dial": 82}
                }
              ],
              "pending_count": 1
            }
            """.trimIndent(),
        )
        val cards = DaemonProjections.parseInbox(raw, 1_800_000_000_000L)
        assertEquals(1, cards.size)
        val c = cards.first()
        assertEquals("tsk-1", c.id)
        assertEquals(DecisionSource.TaskView, c.source)
        assertEquals("deploy.prod", c.alwaysEscalateClass)
        assertEquals(3L, c.revision)
        assertEquals(82, c.dialAtEscalation)

        val params = json.parseToJsonElement(
            DaemonProjections.taskRespondParams("tsk-1", 3L, "cmd-7", DecisionResponse.Approve),
        ).jsonObject
        assertEquals("tsk-1", params["task_id"]?.jsonPrimitive?.content)
        assertEquals("3", params["expected_revision"]?.jsonPrimitive?.content)
        assertEquals("cmd-7", params["command_id"]?.jsonPrimitive?.content)
        assertEquals("accept", params["response"]?.jsonPrimitive?.content)

        val reviseParams = json.parseToJsonElement(
            DaemonProjections.taskRespondRequestChangesParams("tsk-1", 3L, "cmd-8", "Please add tests"),
        ).jsonObject
        assertEquals("request_revision", reviseParams["response"]?.jsonPrimitive?.content)
        assertEquals("Please add tests", reviseParams["feedback"]?.jsonPrimitive?.content)
    }

    @Test
    fun parsesComputerOnlyPackageInstallAndChangedCommandCards() {
        val raw = json.parseToJsonElement(
            """
            {
              "tasks": [
                {
                  "task_id": "tsk-deps",
                  "kind": "action",
                  "title": "Install dependencies with build scripts",
                  "summary": "Needs fresh npm install",
                  "action_key": "deps.install.scripts",
                  "reason": "2 packages run install scripts",
                  "severity": "always_escalate",
                  "revision": 1,
                  "state": "pending",
                  "subject": {"kind": "deps_install"}
                },
                {
                  "task_id": "tsk-cmd",
                  "kind": "escalation",
                  "title": "Confirm changed command",
                  "summary": "Test command changed",
                  "action_key": "platform-task:workflow.control",
                  "reason": "Command changed",
                  "severity": "always_escalate",
                  "revision": 2,
                  "state": "pending",
                  "subject": {"kind": "not_done", "needs_confirmation": true}
                }
              ],
              "pending_count": 2
            }
            """.trimIndent(),
        )
        val cards = DaemonProjections.parseInbox(raw, 1_800_000_000_000L)
        assertEquals(2, cards.size)
        assertEquals(ComputerOnlyApproval.PackageInstall, cards[0].computerOnlyKind)
        assertEquals(ComputerOnlyApproval.ChangedCommand, cards[1].computerOnlyKind)
    }

    @Test
    fun parsesThreadsWithDuplicateProjectIdsSafelyAndMergesDetail() {
        val listRaw = json.parseToJsonElement(
            """
            {
              "threads": [
                {"thread_id": "th-root-1", "parent_thread_id": null, "project_id": "proj-a", "title": "Alpha", "work_state": "running", "summary": "Working"},
                {"thread_id": "th-root-2", "parent_thread_id": null, "project_id": "proj-a", "title": "Alpha 2", "work_state": "idle", "summary": "Idle"},
                {"thread_id": "th-child-1", "parent_thread_id": "th-root-1", "project_id": "proj-a", "title": "Reviewer", "work_state": "waiting", "requires_approval": true, "summary": "Need input"}
              ]
            }
            """.trimIndent(),
        )
        val threads = DaemonProjections.parseThreadList(listRaw)
        assertEquals(2, threads.size)
        // Unique projectIds guaranteed so OrcThreadsViewModel.requireOneResidentPerProject never throws
        assertEquals(2, threads.map { it.projectId }.toSet().size)
        assertEquals("th-root-1", threads[0].activeTurnId)
        assertEquals(1, threads[0].subThreads.size)
        assertEquals(SubThreadStatus.NeedsIntervention, threads[0].subThreads[0].status)

        val detailRaw = json.parseToJsonElement(
            """
            {
              "thread": {"thread_id": "th-root-1", "work_state": "running"},
              "messages": [
                {"message_id": "m1", "sender_kind": "user", "text": "Ship it", "created_at": "2026-11-30T10:01:00Z"}
              ],
              "outputs": [
                {"output_id": 1, "payload": {"text": "Tests passed"}, "created_at": "2026-11-30T10:02:00Z"}
              ]
            }
            """.trimIndent(),
        )
        val merged = DaemonProjections.mergeThreadDetail(threads, detailRaw)
        assertEquals(2, merged[0].messages.size)
        assertEquals("Ship it", merged[0].messages[0].text)
        assertEquals("Tests passed", merged[0].messages[1].text)
    }

    @Test
    fun mergesTheOutputsOfARealServerThreadReadReply() {
        // Written by tammad's `thread_read_reply_matches_the_mobile_fixture`, so it cannot drift
        // from what the daemon sends: `output_id` is the SQLite row id, a JSON number.
        val text = checkNotNull(javaClass.getResource("/fixtures/saqr/thread_read_reply.json")).readText()
        val detail = json.parseToJsonElement(text)
        val threadId = detail.jsonObject.getValue("thread").jsonObject.getValue("thread_id").jsonPrimitive.content
        val existing = listOf(OrcThread(threadId, "p", "Fixture thread", emptyList(), emptyList(), null))

        val merged = DaemonProjections.mergeThreadDetail(existing, detail)

        // The fixture holds the person's message, a system no-sandbox notice, and a `summary`
        // plus `review` output (only the summary has text).
        val output = merged[0].messages.single { it.id.startsWith("out-") }
        assertEquals("out-1", output.id)
        assertEquals(Role.Orc, output.role)
        assertTrue(output.text.startsWith("Tests passed"), output.text)
        val userMessage = merged[0].messages.single { it.role == Role.User }
        assertEquals("Run the tests", userMessage.text)
        val notice = merged[0].messages.single { it.role == Role.System }
        assertTrue(notice.text.contains("without Tamma's command sandbox"), notice.text)
        assertEquals("out-1", merged[0].latestPreviewMessage()?.id)
    }

    @Test
    fun systemNoticesDecodeAsSystemAndDoNotBecomeListPreview() {
        val existing = listOf(OrcThread("th-1", "p", "Thread", emptyList(), emptyList(), null))
        val detail = json.parseToJsonElement(
            """
            {
              "thread": {"thread_id": "th-1", "work_state": "idle"},
              "messages": [
                {"message_id": "m1", "sender_kind": "user", "mode": "queue", "text": "Hello", "created_at": "2026-11-30T10:01:00Z"},
                {"message_id": "m2", "sender_kind": "system", "mode": "notice", "text": "Notice text", "created_at": "2026-11-30T10:02:00Z"}
              ],
              "outputs": []
            }
            """.trimIndent(),
        )
        val merged = DaemonProjections.mergeThreadDetail(existing, detail)[0]
        assertEquals(listOf(Role.User, Role.System), merged.messages.map { it.role })
        assertEquals("Hello", merged.latestPreviewMessage()?.text)
    }

    @Test
    fun skipsAnOutputWithANonNumericIdAndKeepsTheValidOneBesideIt() {
        val existing = listOf(OrcThread("th-1", "p", "Thread", emptyList(), emptyList(), null))
        val detail = json.parseToJsonElement(
            """
            {
              "thread": {"thread_id": "th-1", "work_state": "idle"},
              "outputs": [
                {"output_id": "o1", "payload": {"text": "Odd id"}, "created_at": "2026-11-30T10:02:00Z"},
                {"output_id": 2, "payload": {"text": "Valid"}, "created_at": "2026-11-30T10:03:00Z"}
              ]
            }
            """.trimIndent(),
        )

        val messages = DaemonProjections.mergeThreadDetail(existing, detail)[0].messages

        assertEquals(listOf("out-2" to "Valid"), messages.map { it.id to it.text })
    }

    @Test
    fun parsesWorkflowsDiffQuotasDevicesAndEventsResume() {
        val wfRaw = json.parseToJsonElement(
            """{"workflows":[{"workflow_id":"wf-1","definition_id":"full-pipeline","status":"running","issue_id":"TAM-42","stage":"review"}]}""",
        )
        val wfs = DaemonProjections.parseWorkflowList(wfRaw)
        assertEquals(1, wfs.size)
        assertEquals(WorkflowState.Running, wfs[0].state)
        assertEquals("review", wfs[0].phase)

        val wfDetailRaw = json.parseToJsonElement(
            """{"workflow_id":"wf-1","status":"running","generation":4,"stages":[{"stage_id":"plan","state":"done"},{"stage_id":"review","state":"running"}]}""",
        )
        val mergedWf = DaemonProjections.mergeWorkflowDetail(wfs, wfDetailRaw)
        assertEquals(50, mergedWf[0].progressPercent)
        assertEquals(StageStatus.Active, mergedWf[0].stages[1].status)
        assertEquals(4L, mergedWf[0].runGeneration)

        val diffRaw = json.parseToJsonElement(
            """
            {
              "checkpoint_id": "cp-9",
              "total_files": 1,
              "files": [
                {
                  "path": "src/main.rs",
                  "hunks": [
                    {
                      "old_start": 1, "old_lines": 1, "new_start": 1, "new_lines": 2, "section": "fn main()",
                      "rows": [
                        {"kind": "ctx", "old_line": 1, "new_line": 1, "text": "fn main() {"},
                        {"kind": "add", "old_line": null, "new_line": 2, "text": "    println!(\"hi\");"}
                      ]
                    }
                  ]
                }
              ],
              "next_cursor": null
            }
            """.trimIndent(),
        )
        val diff = assertNotNull(DaemonProjections.parseDiffPage("wf-1", "cp-9", diffRaw))
        assertEquals("+1 −0", diff.turnDiff.totals)
        val fileId = diff.turnDiff.files.first().fileId
        assertEquals(LineKind.Add, diff.hunksByFileId[fileId]!!.first().lines[1].kind)

        val quotaRaw = json.parseToJsonElement(
            """
            {
              "accounts": [
                {
                  "instance_id": "claude_work",
                  "unavailable": false,
                  "projection": {"provider": "claude", "display_name": "Claude Work"},
                  "windows": [
                    {"id": "w1", "kind": "session", "used_percent": 34.0, "resets_at_ms": 1800001000000}
                  ]
                }
              ],
              "spend": [{"amount_micros": 12400000, "provenance": "actual"}],
              "requests": 19
            }
            """.trimIndent(),
        )
        val quotas = DaemonProjections.parseQuotas(quotaRaw)
        assertEquals(1, quotas.accounts.size)
        assertEquals(QuotaTier.FiveHour, quotas.accounts[0].windows[0].tier)
        assertEquals(CostProvenance.Actual, quotas.spendEntries[0].provenance)
        assertEquals(19L, quotas.requests)

        val devicesRaw = json.parseToJsonElement(
            """{"devices":[{"deviceId":"d1","label":"Pixel Fold","status":"approved","lastSeenAt":123},{"deviceId":"d2","label":"Old","status":"revoked","lastSeenAt":100}]}""",
        )
        val devices = DaemonProjections.parseDevices(devicesRaw, "d1")
        assertEquals(1, devices.size)
        assertTrue(devices[0].isThisDevice)

        val eventsRaw = json.parseToJsonElement(
            """{"storeId":"st-1","seq":99,"snapshot":false,"events":[{"seq":98,"type":"TASK.CREATED"},{"seq":99,"type":"WORKFLOW.UPDATED"}]}""",
        )
        val resumed = assertNotNull(DaemonProjections.parseEventsResume(eventsRaw))
        assertEquals("st-1", resumed.storeId)
        assertEquals(99L, resumed.seq)
        assertFalse(resumed.snapshot)
        assertEquals(2, resumed.events.size)
    }

    @Test
    fun parsesDeviceListHostNameAndRejectsRawIpOrLoopback() {
        val withName = json.parseToJsonElement(
            """{"hostName":"Studio MacBook Pro","devices":[{"deviceId":"d1","label":"Pixel","status":"approved","lastSeenAt":123}]}""",
        )
        val parsed = DaemonProjections.parseDeviceList(withName, "d1")
        assertEquals("Studio MacBook Pro", parsed.hostName)
        assertEquals(1, parsed.devices.size)

        val withLoopback = json.parseToJsonElement(
            """{"hostName":"127.0.0.1","devices":[]}""",
        )
        assertNull(DaemonProjections.parseDeviceList(withLoopback, null).hostName)

        assertNull(DaemonProjections.sanitizeHostName("127.0.0.1"))
        assertNull(DaemonProjections.sanitizeHostName("192.168.1.42"))
        assertNull(DaemonProjections.sanitizeHostName("::1"))
        assertNull(DaemonProjections.sanitizeHostName("localhost"))
        assertNull(DaemonProjections.sanitizeHostName("ws://127.0.0.1:9443/saqr"))
        assertNull(DaemonProjections.sanitizeHostName("   "))
        assertEquals("Office Mac", DaemonProjections.sanitizeHostName("  Office Mac  "))
    }

    @Test
    fun mapsKnownErrorsToFriendlyCopyWithNextStepAndUnknownToGenericWithDetails() {
        val revoked = UserFacingErrors.fromCode("DEVICE.REVOKED", "revoked by host")
        assertTrue(revoked.message.contains("no longer paired", ignoreCase = true))
        assertTrue(revoked.nextStep.contains("QR", ignoreCase = true))
        assertNotNull(revoked.details)

        val expired = UserFacingErrors.fromCode("INVITATION.EXPIRED")
        assertTrue(expired.message.contains("expired", ignoreCase = true))
        assertTrue(expired.nextStep.isNotBlank())

        val forbidden = UserFacingErrors.fromRaw("RPC failed: REMOTE.METHOD_FORBIDDEN")
        assertTrue(forbidden.message.contains("only available directly on your computer", ignoreCase = true))
        assertTrue(forbidden.nextStep.isNotBlank())

        val offline = UserFacingErrors.fromRaw("HOST_OFFLINE")
        assertTrue(offline.message.contains("offline", ignoreCase = true))
        assertTrue(offline.nextStep.isNotBlank())

        val unknown = UserFacingErrors.fromRaw("unexpected frame 0x99 from socket")
        assertEquals("Something went wrong.", unknown.message)
        assertTrue(unknown.nextStep.isNotBlank())
        assertEquals("unexpected frame 0x99 from socket", unknown.details)
    }
}
