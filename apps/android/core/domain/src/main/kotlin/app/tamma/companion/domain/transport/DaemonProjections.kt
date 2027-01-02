package app.tamma.companion.domain.transport

import app.tamma.companion.domain.surfaces.CheckStatus
import app.tamma.companion.domain.surfaces.CiCheck
import app.tamma.companion.domain.surfaces.ComputerOnlyApproval
import app.tamma.companion.domain.surfaces.CostProvenance
import app.tamma.companion.domain.surfaces.DecisionCard
import app.tamma.companion.domain.surfaces.DecisionResponse
import app.tamma.companion.domain.surfaces.DecisionSource
import app.tamma.companion.domain.surfaces.DiffFileSummary
import app.tamma.companion.domain.surfaces.DiffHunk
import app.tamma.companion.domain.surfaces.DiffLine
import app.tamma.companion.domain.surfaces.HunkPage
import app.tamma.companion.domain.surfaces.LineKind
import app.tamma.companion.domain.surfaces.ModelUsage
import app.tamma.companion.domain.surfaces.OrcMessage
import app.tamma.companion.domain.surfaces.OrcThread
import app.tamma.companion.domain.surfaces.PairedDevice
import app.tamma.companion.domain.surfaces.ProviderAccount
import app.tamma.companion.domain.surfaces.PullRequest
import app.tamma.companion.domain.surfaces.QuotaTier
import app.tamma.companion.domain.surfaces.QuotaWindow
import app.tamma.companion.domain.surfaces.Resolution
import app.tamma.companion.domain.surfaces.Role
import app.tamma.companion.domain.surfaces.SpendEntry
import app.tamma.companion.domain.surfaces.Stage
import app.tamma.companion.domain.surfaces.StageStatus
import app.tamma.companion.domain.surfaces.SubThread
import app.tamma.companion.domain.surfaces.SubThreadStatus
import app.tamma.companion.domain.surfaces.TurnDiff
import app.tamma.companion.domain.surfaces.VoteOption
import app.tamma.companion.domain.surfaces.WorkflowState
import app.tamma.companion.domain.surfaces.WorkflowSummary
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.buildJsonArray
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.doubleOrNull
import kotlinx.serialization.json.intOrNull
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.longOrNull
import kotlinx.serialization.json.put
import java.time.Instant

/** Parsed result of `events.resume`. */
public data class EventsResumeResult(
    val storeId: String,
    val seq: Long,
    val events: List<ResumedEvent>,
    val snapshot: Boolean,
)

public data class ResumedEvent(val seq: Long, val type: String)

/** Parsed result of `quota.read`. */
public data class QuotaProjection(
    val accounts: List<ProviderAccount>,
    val models: List<ModelUsage>,
    val spendEntries: List<SpendEntry>,
    val requests: Long,
)

/** Parsed `device.list` response including optional friendly `hostName` (`2f46a26`). */
public data class DeviceListResult(
    val devices: List<PairedDevice>,
    val hostName: String?,
)

/** Parsed `diff.read` page containing both file summaries and hunks per file. */
public data class ParsedDiffPage(
    val checkpointId: String,
    val turnDiff: TurnDiff,
    val hunksByFileId: Map<String, List<DiffHunk>>,
    val nextCursorJson: String?,
)

/**
 * Pure-JVM JSON parsers and parameter builders mapping `tammad` RPC responses
 * (matching `crates/tamma-workflows`, `crates/tamma-threads`, `crates/tamma-git`,
 * `crates/tamma-providers`, `crates/tamma-saqr`, and `docs/spec/MOBILE-TRANSPORT.md`)
 * into `:core:domain` view models. Zero demo or synthetic data.
 */
public object DaemonProjections {

    // -------------------------------------------------------------------------
    // Parameter builders
    // -------------------------------------------------------------------------

    public fun taskRespondParams(
        taskId: String,
        expectedRevision: Long,
        commandId: String,
        response: DecisionResponse,
    ): String = buildJsonObject {
        put("task_id", taskId)
        put("expected_revision", expectedRevision)
        put("command_id", commandId)
        when (response) {
            DecisionResponse.Approve -> put("response", "accept")
            is DecisionResponse.Reject -> {
                put("response", "reject")
                response.note?.takeIf { it.isNotBlank() }?.let { put("feedback", it) }
            }
            is DecisionResponse.Vote -> {
                put("response", "accept")
                put(
                    "answers",
                    buildJsonArray {
                        add(
                            buildJsonObject {
                                put("questionId", "vote")
                                put("answer", response.optionId)
                            },
                        )
                    },
                )
            }
        }
    }.toString()

    public fun taskRespondRequestChangesParams(
        taskId: String,
        expectedRevision: Long,
        commandId: String,
        feedback: String,
    ): String = buildJsonObject {
        put("task_id", taskId)
        put("expected_revision", expectedRevision)
        put("command_id", commandId)
        put("response", "request_revision")
        put("feedback", feedback.trim().ifEmpty { "Changes requested from mobile companion" })
    }.toString()

    public fun orcPromptParams(threadId: String, text: String): String = buildJsonObject {
        put("thread_id", threadId)
        put("text", text)
    }.toString()

    public fun orcStopParams(threadId: String): String = buildJsonObject {
        put("thread_id", threadId)
    }.toString()

    public fun threadReadParams(threadId: String): String = buildJsonObject {
        put("thread_id", threadId)
    }.toString()

    public fun workflowReadParams(workflowId: String): String = buildJsonObject {
        put("workflow_id", workflowId)
    }.toString()

    public fun diffReadParams(
        checkpointId: String? = null,
        worktreeId: String? = null,
        turnId: String? = null,
        cursorJson: String? = null,
    ): String = buildJsonObject {
        checkpointId?.let { put("checkpoint_id", it) }
        worktreeId?.let { put("worktree_id", it) }
        turnId?.let { put("turn_id", it) }
        if (cursorJson != null) {
            runCatching { kotlinx.serialization.json.Json.parseToJsonElement(cursorJson) }
                .getOrNull()?.let { put("cursor", it) }
        }
    }.toString()

    public fun eventsResumeParams(storeId: String?, afterSeq: Long): String = buildJsonObject {
        if (!storeId.isNullOrBlank()) put("storeId", storeId)
        put("after_seq", afterSeq)
    }.toString()

    // -------------------------------------------------------------------------
    // Inbox (`inbox.list`)
    // -------------------------------------------------------------------------

    public fun parseInbox(result: JsonElement, nowMs: Long): List<DecisionCard> {
        val obj = result.asObj() ?: return emptyList()
        val tasks = obj.arr("tasks") ?: return emptyList()
        return tasks.mapNotNull { el ->
            val t = el.asObj() ?: return@mapNotNull null
            val id = t.str("task_id") ?: t.str("id") ?: return@mapNotNull null
            val kind = t.str("kind").orEmpty()
            val title = t.str("title") ?: id
            val summary = t.str("summary").orEmpty()
            val actionKey = t.str("action_key").orEmpty()
            val reason = t.str("reason").orEmpty()
            val severity = t.str("severity").orEmpty()
            val revision = t.long("revision") ?: 1L
            val state = t.str("state") ?: "pending"
            val createdAtMs = parseTimestampMs(t.str("created_at"))
                ?: t.long("age_ms")?.let { (nowMs - it).coerceAtLeast(0L) }
                ?: nowMs
            val updatedAtMs = parseTimestampMs(t.str("updated_at")) ?: nowMs
            val subjectEl = t["subject"]
            val subjectObj = subjectEl?.asObj()
            val options = subjectObj?.arr("options").orEmpty().mapNotNull { opt ->
                val o = opt.asObj() ?: return@mapNotNull null
                val oid = o.str("id") ?: return@mapNotNull null
                val olabel = o.str("label") ?: oid
                VoteOption(oid, olabel)
            }
            val source = if (kind.equals("lawh", ignoreCase = true) || options.isNotEmpty()) {
                DecisionSource.Lawh
            } else {
                DecisionSource.TaskView
            }
            val alwaysEscalate = if (severity == "always_escalate") actionKey.ifBlank { "always_escalate" } else null
            val subjectKind = subjectObj?.str("kind")
            val computerOnlyKind = when {
                subjectKind == "deps_install" -> ComputerOnlyApproval.PackageInstall
                subjectKind == "not_done" && subjectObj.bool("needs_confirmation") == true ->
                    ComputerOnlyApproval.ChangedCommand
                else -> null
            }
            val dial = subjectObj?.int("dial") ?: t.int("dial_at_escalation") ?: 0
            val resolution = if (state != "pending") {
                Resolution(by = t.str("resolved_by") ?: "workstation", atMs = updatedAtMs)
            } else {
                null
            }
            DecisionCard(
                id = id,
                source = source,
                title = title,
                subject = summary.ifBlank { actionKey.ifBlank { kind } },
                whyLine = reason.ifBlank { summary.ifBlank { title } },
                revision = revision,
                createdAtMs = createdAtMs,
                dialAtEscalation = dial,
                alwaysEscalateClass = alwaysEscalate,
                computerOnlyKind = computerOnlyKind,
                options = options,
                agreement = null,
                resolution = resolution,
            )
        }
    }

    // -------------------------------------------------------------------------
    // Threads (`thread.list`, `thread.read`)
    // -------------------------------------------------------------------------

    public fun parseThreadList(result: JsonElement, existing: List<OrcThread> = emptyList()): List<OrcThread> {
        val obj = result.asObj() ?: return emptyList()
        val rows = obj.arr("threads") ?: return emptyList()
        val existingById = existing.associateBy { it.id }

        val parsedRows = rows.mapNotNull { el ->
            val r = el.asObj() ?: return@mapNotNull null
            val id = r.str("thread_id") ?: return@mapNotNull null
            val parentId = r.str("parent_thread_id")
            val projectId = r.str("project_id") ?: id
            val title = r.str("title").orEmpty().ifBlank { projectId }
            val workState = r.str("work_state").orEmpty()
            val summary = r.str("summary").orEmpty().ifBlank { r.str("task").orEmpty() }
            val requiresApproval = r.bool("requires_approval") ?: false
            ParsedThreadRow(id, parentId, projectId, title, workState, summary, requiresApproval)
        }

        val childrenByParent = parsedRows.filter { it.parentId != null }.groupBy { it.parentId!! }
        val roots = parsedRows.filter { it.parentId == null }.ifEmpty { parsedRows }

        // Ensure unique projectId per OrcThread to satisfy OrcThreadsViewModel.requireOneResidentPerProject.
        val usedProjects = hashSetOf<String>()
        return roots.map { r ->
            val uniqueProjectId = if (usedProjects.add(r.projectId)) r.projectId else "${r.projectId}:${r.id}"
            val subs = childrenByParent[r.id].orEmpty().map { c ->
                val status = when {
                    c.requiresApproval || c.workState in setOf("waiting", "waiting_approval", "escalated") -> SubThreadStatus.NeedsIntervention
                    c.workState in setOf("done", "completed", "cancelled", "failed") -> SubThreadStatus.Settled
                    else -> SubThreadStatus.Silent
                }
                SubThread(
                    id = c.id,
                    title = c.title,
                    status = status,
                    summary = c.summary.ifBlank { c.workState },
                    question = if (status == SubThreadStatus.NeedsIntervention) c.summary.ifBlank { null } else null,
                )
            }
            val prev = existingById[r.id]
            val activeTurn = if (r.workState in setOf("running", "active", "working", "streaming")) r.id else null
            val fallbackMsg = if (prev == null && r.summary.isNotBlank()) {
                listOf(OrcMessage("summary-${r.id}", Role.Orc, r.summary, 0L))
            } else {
                prev?.messages.orEmpty()
            }
            OrcThread(
                id = r.id,
                projectId = uniqueProjectId,
                projectName = r.title,
                messages = fallbackMsg,
                subThreads = subs,
                activeTurnId = activeTurn,
            )
        }
    }

    public fun mergeThreadDetail(threads: List<OrcThread>, detail: JsonElement): List<OrcThread> {
        val obj = detail.asObj() ?: return threads
        val threadObj = obj.obj("thread") ?: return threads
        val threadId = threadObj.str("thread_id") ?: return threads

        val messages = buildList {
            obj.arr("messages").orEmpty().forEach { el ->
                val m = el.asObj() ?: return@forEach
                val mid = m.str("message_id") ?: return@forEach
                val senderKind = m.str("sender_kind").orEmpty()
                val mode = m.str("mode").orEmpty()
                val role = when {
                    senderKind == "system" || mode == "notice" -> Role.System
                    senderKind in setOf("user", "human", "device") -> Role.User
                    else -> Role.Orc
                }
                val text = m.str("text")
                    ?: m.str("content")
                    ?: m.str("body")
                    ?: m.obj("payload")?.str("text")
                    ?: "${m.str("mode") ?: "message"} #${m.long("ordinal") ?: 0}"
                val atMs = parseTimestampMs(m.str("created_at")) ?: 0L
                val cmdId = m.str("command_id")
                add(OrcMessage(mid, role, text, atMs, cmdId))
            }
            obj.arr("outputs").orEmpty().forEach { el ->
                val o = el.asObj() ?: return@forEach
                val oid = o.id("output_id") ?: return@forEach
                val payloadText = o.obj("payload")?.let { p -> p.str("text") ?: p.str("summary") ?: p.str("message") }
                    ?: o.str("payload")
                if (!payloadText.isNullOrBlank()) {
                    add(OrcMessage("out-$oid", Role.Orc, payloadText, parseTimestampMs(o.str("created_at")) ?: 0L))
                }
            }
        }

        val children = obj.arr("children").orEmpty().mapNotNull { el ->
            val c = el.asObj() ?: return@mapNotNull null
            val cid = c.str("thread_id") ?: return@mapNotNull null
            val ws = c.str("work_state").orEmpty()
            val status = when (ws) {
                "waiting", "waiting_approval", "escalated" -> SubThreadStatus.NeedsIntervention
                "done", "completed", "cancelled", "failed" -> SubThreadStatus.Settled
                else -> SubThreadStatus.Silent
            }
            SubThread(cid, c.str("role_id") ?: cid, status, ws)
        }

        val workState = threadObj.str("work_state").orEmpty()
        val activeTurn = if (workState in setOf("running", "active", "working", "streaming")) threadId else null

        val idx = threads.indexOfFirst { it.id == threadId }
        if (idx < 0) return threads
        val existing = threads[idx]
        val updated = existing.copy(
            messages = if (messages.isNotEmpty()) messages else existing.messages,
            subThreads = if (children.isNotEmpty()) children else existing.subThreads,
            activeTurnId = activeTurn,
        )
        return threads.toMutableList().apply { set(idx, updated) }
    }

    private data class ParsedThreadRow(
        val id: String,
        val parentId: String?,
        val projectId: String,
        val title: String,
        val workState: String,
        val summary: String,
        val requiresApproval: Boolean,
    )

    // -------------------------------------------------------------------------
    // Workflows (`workflow.list`, `workflow.read`)
    // -------------------------------------------------------------------------

    public fun parseWorkflowList(result: JsonElement, existing: List<WorkflowSummary> = emptyList()): List<WorkflowSummary> {
        val obj = result.asObj() ?: return emptyList()
        val rows = obj.arr("workflows") ?: return emptyList()
        val existingById = existing.associateBy { it.id }
        return rows.mapNotNull { el ->
            val w = el.asObj() ?: return@mapNotNull null
            val id = w.str("workflow_id") ?: return@mapNotNull null
            val prev = existingById[id]
            val title = w.str("title")
                ?: w.str("issue_id")?.let { "${w.str("definition_id") ?: "workflow"} · $it" }
                ?: w.str("definition_id")
                ?: id
            val status = parseWorkflowState(w.str("status"))
            val stage = w.str("stage") ?: prev?.phase ?: status.label
            val stages = parseStages(w.arr("stages")) ?: prev?.stages.orEmpty()
            val progress = computeProgress(stages, status)
            val generation = w.long("generation") ?: prev?.runGeneration ?: 1L
            WorkflowSummary(
                id = id,
                title = title,
                state = status,
                phase = stage,
                progressPercent = progress,
                providerChain = prev?.providerChain.orEmpty(),
                failovers = prev?.failovers ?: 0,
                stages = stages,
                pr = parsePullRequest(w.obj("pr")) ?: prev?.pr,
                runGeneration = generation,
            )
        }
    }

    public fun mergeWorkflowDetail(workflows: List<WorkflowSummary>, detail: JsonElement): List<WorkflowSummary> {
        val w = detail.asObj() ?: return workflows
        val id = w.str("workflow_id") ?: return workflows
        val status = parseWorkflowState(w.str("status"))
        val stages = parseStages(w.arr("stages")).orEmpty()
        val phase = stages.firstOrNull { it.status == StageStatus.Active }?.name
            ?: w.str("stage")
            ?: status.label
        val progress = computeProgress(stages, status)
        val generation = w.long("generation") ?: 1L
        val idx = workflows.indexOfFirst { it.id == id }
        val updated = WorkflowSummary(
            id = id,
            title = w.str("title") ?: workflows.getOrNull(idx)?.title ?: w.str("definition_id") ?: id,
            state = status,
            phase = phase,
            progressPercent = progress,
            providerChain = workflows.getOrNull(idx)?.providerChain.orEmpty(),
            failovers = workflows.getOrNull(idx)?.failovers ?: 0,
            stages = stages,
            pr = parsePullRequest(w.obj("pr")) ?: workflows.getOrNull(idx)?.pr,
            runGeneration = generation,
        )
        return if (idx >= 0) {
            workflows.toMutableList().apply { set(idx, updated) }
        } else {
            workflows + updated
        }
    }

    private fun parseWorkflowState(raw: String?): WorkflowState = when (raw?.lowercase()) {
        "running", "active" -> WorkflowState.Running
        "suspended", "paused" -> WorkflowState.Suspended
        "waiting", "waiting_input" -> WorkflowState.WaitingInput
        "escalated" -> WorkflowState.Escalated
        "done", "completed", "dry_run_completed", "settled" -> WorkflowState.Done
        "failed", "error", "cancelled" -> WorkflowState.Error
        else -> WorkflowState.Suspended
    }

    private fun parseStages(arr: JsonArray?): List<Stage>? {
        if (arr == null) return null
        return arr.mapNotNull { el ->
            val s = el.asObj() ?: return@mapNotNull null
            val sid = s.str("stage_id") ?: s.str("id") ?: return@mapNotNull null
            val status = when (s.str("state")?.lowercase()) {
                "done", "completed" -> StageStatus.Done
                "running", "active", "waiting" -> StageStatus.Active
                "error", "failed" -> StageStatus.Failed
                "skipped", "planned" -> StageStatus.Skipped
                else -> StageStatus.Pending
            }
            Stage(sid, s.str("name") ?: sid, status)
        }
    }

    private fun computeProgress(stages: List<Stage>, state: WorkflowState): Int? {
        if (state == WorkflowState.Done) return 100
        if (stages.isEmpty()) return null
        val done = stages.count { it.status == StageStatus.Done }
        return ((done * 100) / stages.size).coerceIn(0, 100)
    }

    private fun parsePullRequest(obj: JsonObject?): PullRequest? {
        if (obj == null) return null
        val number = obj.int("number") ?: return null
        val checks = obj.arr("checks").orEmpty().mapNotNull { el ->
            val c = el.asObj() ?: return@mapNotNull null
            val name = c.str("name") ?: return@mapNotNull null
            val status = when (c.str("status")?.lowercase()) {
                "pass", "passed", "success" -> CheckStatus.Pass
                "fail", "failed", "failure" -> CheckStatus.Fail
                else -> CheckStatus.Pending
            }
            CiCheck(name, status)
        }
        return PullRequest(number, checks)
    }

    // -------------------------------------------------------------------------
    // Turn Diff (`diff.read` -> `worktree.diff` DiffPage)
    // -------------------------------------------------------------------------

    public fun parseDiffPage(workflowId: String, turnId: String, result: JsonElement): ParsedDiffPage? {
        val obj = result.asObj() ?: return null
        val checkpointId = obj.str("checkpoint_id") ?: turnId
        val filesArr = obj.arr("files") ?: return null
        val summaries = mutableListOf<DiffFileSummary>()
        val hunksByFile = linkedMapOf<String, List<DiffHunk>>()

        filesArr.forEachIndexed { index, el ->
            val f = el.asObj() ?: return@forEachIndexed
            val path = f.str("path") ?: return@forEachIndexed
            val fileId = "$index:$path"
            var adds = 0
            var dels = 0
            val hunks = f.arr("hunks").orEmpty().mapNotNull { hel ->
                val h = hel.asObj() ?: return@mapNotNull null
                val header = "@@ -${h.int("old_start") ?: 0},${h.int("old_lines") ?: 0} +${h.int("new_start") ?: 0},${h.int("new_lines") ?: 0} @@ ${h.str("section").orEmpty()}".trim()
                val lines = h.arr("rows").orEmpty().mapNotNull { rel ->
                    val r = rel.asObj() ?: return@mapNotNull null
                    val kind = when (r.str("kind")?.lowercase()) {
                        "add", "added", "insert" -> {
                            adds++
                            LineKind.Add
                        }
                        "del", "delete", "removed", "remove" -> {
                            dels++
                            LineKind.Del
                        }
                        else -> LineKind.Ctx
                    }
                    DiffLine(kind, r.int("old_line"), r.int("new_line"), r.str("text").orEmpty())
                }
                DiffHunk(header, lines)
            }
            summaries += DiffFileSummary(fileId, path, adds, dels)
            hunksByFile[fileId] = hunks
        }

        val nextCursorJson = obj["next_cursor"]?.takeIf { it !is kotlinx.serialization.json.JsonNull }?.toString()
        val turnDiff = TurnDiff(workflowId, turnId, checkpointId, summaries)
        return ParsedDiffPage(checkpointId, turnDiff, hunksByFile, nextCursorJson)
    }

    public fun toHunkPage(hunks: List<DiffHunk>, nextCursor: String?): HunkPage {
        val bytes = hunks.sumOf { h -> h.header.length + h.lines.sumOf { it.text.length + 8 } }
        return HunkPage(hunks, bytes, nextCursor)
    }

    // -------------------------------------------------------------------------
    // Quotas (`quota.read`)
    // -------------------------------------------------------------------------

    public fun parseQuotas(result: JsonElement): QuotaProjection {
        val obj = result.asObj() ?: return QuotaProjection(emptyList(), emptyList(), emptyList(), 0L)
        val accounts = obj.arr("accounts").orEmpty().mapNotNull { el ->
            val a = el.asObj() ?: return@mapNotNull null
            val id = a.str("instance_id") ?: a.str("id") ?: return@mapNotNull null
            val proj = a.obj("projection")
            val provider = proj?.str("provider") ?: a.str("provider") ?: id.substringBefore('_').substringBefore('-')
            val display = proj?.str("display_name") ?: a.str("display_name") ?: id
            val unavailable = a.bool("unavailable") ?: false

            val windows = a.arr("windows").orEmpty().mapNotNull { wel ->
                val w = wel.asObj() ?: return@mapNotNull null
                val tier = when (w.str("kind")?.lowercase()) {
                    "session" -> QuotaTier.FiveHour
                    "weekly", "daily" -> QuotaTier.SevenDay
                    "monthly" -> QuotaTier.Monthly
                    else -> {
                        val mins = w.int("window_duration_mins")
                        when {
                            mins != null && mins <= 360 -> QuotaTier.FiveHour
                            mins != null && mins <= 10_080 -> QuotaTier.SevenDay
                            else -> QuotaTier.Monthly
                        }
                    }
                }
                val used = if (unavailable) null else w.double("used_percent")
                QuotaWindow(tier, used, w.long("resets_at_ms"))
            }
            val recoveredAt = proj?.long("recovered_at_ms") ?: a.long("recovered_at_ms")
            ProviderAccount(id, provider, display, windows, recoveredAt)
        }

        val models = obj.arr("models").orEmpty().mapNotNull { el ->
            val m = el.asObj() ?: return@mapNotNull null
            val name = m.str("model") ?: return@mapNotNull null
            ModelUsage(
                model = name,
                inputTokens = m.long("input_tokens") ?: 0L,
                outputTokens = m.long("output_tokens") ?: 0L,
                costMicros = m.long("cost_micros") ?: 0L,
            )
        }

        val spend = obj.arr("spend").orEmpty().mapNotNull { el ->
            val s = el.asObj() ?: return@mapNotNull null
            val micros = s.long("amount_micros") ?: return@mapNotNull null
            val prov = when (s.str("provenance")?.lowercase()) {
                "actual" -> CostProvenance.Actual
                "imputed" -> CostProvenance.Imputed
                else -> CostProvenance.Estimated
            }
            SpendEntry(micros, prov)
        }

        val requests = obj.long("requests") ?: 0L
        return QuotaProjection(accounts, models, spend, requests)
    }

    // -------------------------------------------------------------------------
    // Settings / Devices (`device.list`)
    // -------------------------------------------------------------------------

    public fun parseDevices(result: JsonElement, thisDeviceId: String?): List<PairedDevice> =
        parseDeviceList(result, thisDeviceId).devices

    public fun parseDeviceList(result: JsonElement, thisDeviceId: String?): DeviceListResult {
        val obj = result.asObj() ?: return DeviceListResult(emptyList(), null)
        val devices = obj.arr("devices").orEmpty().mapNotNull { el ->
            val d = el.asObj() ?: return@mapNotNull null
            val id = d.str("deviceId") ?: d.str("device_id") ?: return@mapNotNull null
            if (d.str("status") == "revoked") return@mapNotNull null
            val label = d.str("label") ?: id
            val lastSeen = d.long("lastSeenAt") ?: d.long("approvedAt") ?: 0L
            PairedDevice(id, label, id == thisDeviceId, lastSeen)
        }
        val rawHostName = obj.str("hostName")?.trim()?.takeIf { it.isNotEmpty() }
        return DeviceListResult(devices, sanitizeHostName(rawHostName))
    }

    /**
     * Filters out IP addresses, loopback literals (`127.0.0.1`, `::1`, `localhost`),
     * and WebSocket URLs so the UI never displays a raw network address as a computer name.
     */
    public fun sanitizeHostName(raw: String?): String? {
        val trimmed = raw?.trim()?.takeIf { it.isNotEmpty() } ?: return null
        val lower = trimmed.lowercase()
        if (lower == "localhost" || lower == "::1" || lower.startsWith("ws://") || lower.startsWith("wss://") || lower.startsWith("http://") || lower.startsWith("https://")) {
            return null
        }
        val withoutPort = trimmed.substringBefore(':')
        val ipv4Parts = withoutPort.split('.')
        if (ipv4Parts.size == 4 && ipv4Parts.all { p -> p.toIntOrNull()?.let { it in 0..255 } == true }) {
            return null
        }
        if (trimmed.contains(':') && trimmed.all { it in '0'..'9' || it in 'a'..'f' || it in 'A'..'F' || it == ':' || it == '[' || it == ']' }) {
            return null
        }
        return trimmed
    }

    // -------------------------------------------------------------------------
    // Live events (`events.resume`)
    // -------------------------------------------------------------------------

    public fun parseEventsResume(result: JsonElement, fallbackStoreId: String = ""): EventsResumeResult? {
        val obj = result.asObj() ?: return null
        val storeId = obj.str("storeId") ?: obj.str("store_id") ?: fallbackStoreId
        val seq = obj.long("seq") ?: 0L
        val snapshot = obj.bool("snapshot") ?: false
        val events = obj.arr("events").orEmpty().mapNotNull { el ->
            val e = el.asObj() ?: return@mapNotNull null
            val eseq = e.long("seq") ?: return@mapNotNull null
            val type = e.str("type") ?: return@mapNotNull null
            ResumedEvent(eseq, type)
        }
        return EventsResumeResult(storeId, seq, events, snapshot)
    }

    // -------------------------------------------------------------------------
    // JSON helpers
    // -------------------------------------------------------------------------

    private fun JsonElement.asObj(): JsonObject? = this as? JsonObject
    private fun JsonObject.obj(key: String): JsonObject? = this[key] as? JsonObject
    private fun JsonObject.arr(key: String): JsonArray? = this[key] as? JsonArray
    private fun JsonObject.str(key: String): String? = (this[key] as? JsonPrimitive)?.takeIf { it.isString }?.content
    // Row ids the daemon takes from SQLite INTEGER keys go out as JSON numbers; keep the digits.
    private fun JsonObject.id(key: String): String? =
        (this[key] as? JsonPrimitive)?.takeIf { !it.isString && it.longOrNull != null }?.content
    private fun JsonObject.long(key: String): Long? = (this[key] as? JsonPrimitive)?.longOrNull
    private fun JsonObject.int(key: String): Int? = (this[key] as? JsonPrimitive)?.intOrNull
    private fun JsonObject.double(key: String): Double? = (this[key] as? JsonPrimitive)?.doubleOrNull
    private fun JsonObject.bool(key: String): Boolean? = (this[key] as? JsonPrimitive)?.booleanOrNull

    private fun parseTimestampMs(iso: String?): Long? {
        if (iso.isNullOrBlank()) return null
        return runCatching { Instant.parse(iso).toEpochMilli() }.getOrNull()
    }
}
