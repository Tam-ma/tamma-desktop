#if canImport(TammaSaqrFFI)
import Foundation
import TammaCore
#if canImport(WidgetKit)
import WidgetKit
#endif

private typealias Row = [String: Any]

extension CompanionConnection {
    func refreshSurfaces(deviceID: String) async throws {
        // Independent services can be unavailable on a partially configured desktop.
        for method in ["inbox.list", "thread.list", "workflow.list", "quota.read", "device.list"] {
            do {
                let result = try await rpc(method, params: method == "inbox.list" ? ["state": "all"] : [:])
                switch method {
                case "inbox.list":
                    var settled: [Decision] = []
                    let decisions = (result["tasks"] as? [Row] ?? []).compactMap { row -> Decision? in
                        guard let id = row["task_id"] as? String, let project = row["project_id"] as? String,
                              let title = row["title"] as? String, let revision = row["revision"] as? Int else { return nil }
                        var decision = Decision(id: id, title: title, summary: row["summary"] as? String ?? "", source: .taskView,
                            projectId: project, revision: revision, alwaysEscalate: row["severity"] as? String == "always_escalate",
                            createdAt: Date().addingTimeInterval(-((row["age_ms"] as? Double ?? 0) / 1000)))
                        decision.workflowId = row["workflow_id"] as? String
                        if let subject = row["subject"] as? Row {
                            let subjectKind = subject["kind"] as? String
                            if subjectKind == "diff" {
                                decision.diffRevision = subject["revision"] as? String
                            } else if subjectKind == "deps_install" {
                                decision.computerOnlyKind = .packageInstall
                            } else if subjectKind == "not_done" && (subject["needs_confirmation"] as? Bool) == true {
                                decision.computerOnlyKind = .changedCommand
                            }
                        }
                        if row["state"] as? String != "pending" { settled.append(decision); return nil }
                        return decision
                    }
                    store.inbox.settled = settled
                    store.inbox.replacePending(decisions)
                case "thread.list":
                    let rows = result["threads"] as? [Row] ?? []
                    workflowThreads.removeAll()
                    for row in rows where row["parent_thread_id"] is NSNull {
                        guard let id = row["thread_id"] as? String else { continue }
                        if let workflow = row["root_workflow_id"] as? String { workflowThreads[workflow] = id }
                    }
                    store.threads.replace(rows.compactMap { row in
                        guard let id = row["thread_id"] as? String, let project = row["project_id"] as? String,
                              row["parent_thread_id"] is NSNull else { return nil }
                        var thread = OrcThread(id: id, projectId: project, projectName: row["title"] as? String ?? project)
                        thread.workflowId = row["root_workflow_id"] as? String
                        thread.branch = row["branch"] as? String
                        thread.workState = row["work_state"] as? String
                        thread.lastErrorCode = row["last_error_code"] as? String
                        return thread
                    })
                case "workflow.list":
                    let catalog = result["definitions"] as? [Row] ?? []
                    let workflows = (result["workflows"] as? [Row] ?? []).compactMap { row -> Workflow? in
                        guard let id = row["workflow_id"] as? String, let name = row["definition_id"] as? String else { return nil }
                        let state: WorkflowState
                        switch row["status"] as? String {
                        case "running": state = .running
                        case "waiting": state = .waitingInput
                        case "completed", "dry_run_completed": state = .succeeded
                        case "failed": state = .failed
                        default: state = .stopped
                        }
                        let title = catalog.first { $0["id"] as? String == name }?["title"] as? String ?? "Workflow"
                        var workflow = Workflow(id: id, title: title, state: state, stages: [], providerChain: [])
                        workflow.projectId = row["project_id"] as? String
                        workflow.issueId = row["issue_id"] as? String
                        return workflow
                    }
                    store.workflows.replace(workflows)
                case "quota.read":
                    let cost = result["cost"] as? Row
                    let totals = cost?["totals"] as? [String: Row] ?? [:]
                    let buckets: [(String, CostBucket)] = [("actual_usd", .actual), ("estimated_usd", .estimated),
                                                          ("imputed_subscription_value_usd", .imputed)]
                    store.quotas.costLines = buckets.compactMap { name, bucket in
                        guard let micros = totals[name]?["micros"] as? Double else { return nil }
                        return CostLine(bucket: bucket, amountUSD: micros / 1_000_000)
                    }
                    store.quotas.accounts = (result["accounts"] as? [Row] ?? []).compactMap { row in
                        guard let id = row["instance_id"] as? String else { return nil }
                        let projection = row["projection"] as? Row
                        let limits = (row["windows"] as? [Row] ?? []).compactMap { item -> AccountLimit? in
                            let window: LimitWindow
                            switch item["kind"] as? String {
                            case "session" where item["window_duration_mins"] as? Int == 300: window = .fiveHour
                            case "weekly": window = .sevenDay
                            case "monthly": window = .monthly
                            default: return nil
                            }
                            return .init(window: window, used: item["used_percent"] as? Double, limit: 100)
                        }
                        return .init(id: id, displayName: projection?["account"] as? String ?? id,
                                     provider: projection?["provider"] as? String ?? "", limits: limits)
                    }
                    // Persist content-free UsageWidgetSnapshotV1 for Home & Lock Screen WidgetKit.
                    let widgetSnapshot: UsageWidgetSnapshotV1
                    if let widgetObj = result["widget"],
                       let data = try? JSONSerialization.data(withJSONObject: widgetObj),
                       let decoded = try? JSONDecoder().decode(UsageWidgetSnapshotV1.self, from: data),
                       decoded.version == 1
                    {
                        widgetSnapshot = decoded
                    } else {
                        widgetSnapshot = UsageWidgetAppGroupStore.fromAccounts(
                            store.quotas.accounts,
                            totalCostUSD: store.quotas.totalCostUSD
                        )
                    }
                    UsageWidgetAppGroupStore.save(widgetSnapshot)
                    #if canImport(WidgetKit)
                    WidgetCenter.shared.reloadTimelines(ofKind: "TammaUsageWidget")
                    #endif
                default:
                    updateComputerName(result["hostName"] as? String)
                    store.settings.devices = (result["devices"] as? [Row] ?? []).compactMap { row in
                        guard let id = row["deviceId"] as? String, let label = row["label"] as? String,
                              let approved = row["approvedAt"] as? Double else { return nil }
                        return .init(id: id, name: label, platform: row["platform"] as? String ?? "",
                                     pairedAt: Date(timeIntervalSince1970: approved / 1000), isThisDevice: id == deviceID)
                    }
                }
            } catch let error as SaqrError where ["REMOTE.METHOD_FORBIDDEN", "REMOTE.COMMAND_FAILED"].contains(error.code) {
                store.settings.transportIssue = .init(error)
            }
        }
    }

    func refreshDetails() async throws {
        if let id = store.threads.selectedThreadId, var thread = store.threads.threads.first(where: { $0.id == id }) {
            let detail = try await rpc("thread.read", params: ["thread_id": id])
            let outputs = detail["outputs"] as? [Row] ?? []
            func date(_ row: Row) -> Date {
                guard let value = row["created_at"] as? String else { return .distantPast }
                return (try? Date(value, strategy: .iso8601.time(includingFractionalSeconds: true)))
                    ?? (try? Date(value, strategy: .iso8601)) ?? .distantPast
            }
            let messages = (detail["messages"] as? [Row] ?? []).compactMap { row -> ThreadMessage? in
                guard let key = row["message_id"] as? String, let state = row["state"] as? String else { return nil }
                let author = ThreadMessage.author(
                    senderKind: row["sender_kind"] as? String,
                    mode: row["mode"] as? String)
                let text = row["text"] as? String ?? row["body"] as? String ?? "Message · " + state
                return .init(id: key, author: author, text: text, at: date(row))
            }
            let replies = outputs.compactMap { row -> ThreadMessage? in
                guard let key = row["output_id"] as? Int, let payload = row["payload"] as? Row,
                      let text = payload["text"] as? String else { return nil }
                var message = ThreadMessage(id: "output-\(key)", author: .orc, text: text, at: date(row))
                if let attemptID = row["attempt_id"] as? String,
                   let attempt = (detail["attempts"] as? [Row])?.first(where: { $0["attempt_id"] as? String == attemptID }) {
                    let start = date(["created_at": attempt["started_at"] as Any])
                    let end = date(["created_at": attempt["finished_at"] as Any])
                    if start != .distantPast && end >= start { message.durationSeconds = end.timeIntervalSince(start) }
                    message.provider = attempt["model_id"] as? String ?? attempt["provider_instance_id"] as? String
                }
                return message
            }
            var transcript = messages + replies
            if let threadRow = detail["thread"] as? Row,
               let issue = CompanionIssue.threadIssue(
                   workState: threadRow["work_state"] as? String,
                   code: threadRow["last_error_code"] as? String ?? (threadRow["last_error_code"] as? Int).map(String.init),
                   reason: threadRow["last_error"] as? String) {
                let attempt = (detail["attempts"] as? [Row])?.last
                let start = date(["created_at": attempt?["started_at"] as Any])
                let end = date(["created_at": attempt?["finished_at"] as Any])
                let attemptID = attempt?["attempt_id"] as? String ?? id
                var message = ThreadMessage(id: "failed-" + attemptID, author: .system, text: "",
                                            at: end == .distantPast ? date(["created_at": threadRow["updated_at"] as Any]) : end)
                message.issue = issue
                if start != .distantPast && end >= start { message.durationSeconds = end.timeIntervalSince(start) }
                transcript.append(message)
            }
            thread.messages = transcript.sorted { $0.at < $1.at }
            store.threads.upsert(thread)
            store.threads.reportedAutonomy[id] = (detail["thread"] as? Row)?["autonomy_level"] as? Int
        }
        if let id = store.workflows.selectedWorkflowId, var workflow = store.workflows.workflows.first(where: { $0.id == id }) {
            let detail = try await rpc("workflow.read", params: ["workflow_id": id])
            workflow.stages = (detail["stages"] as? [Row] ?? []).compactMap { row in
                guard let key = row["stage_id"] as? String else { return nil }
                let states: [String: WorkflowStage.Status] = ["done": .done, "running": .active, "waiting": .active, "error": .failed]
                return .init(id: key, name: key, status: states[row["state"] as? String ?? ""] ?? .pending)
            }
            store.workflows.upsert(workflow)
            let outputs = detail["outputs"] as? [String: Row] ?? [:]
            if let checkpoint = workflow.stages.reversed().compactMap({ outputs[$0.id]?["checkpoint_id"] as? String }).first,
               store.workflows.diffs[id]?.turnId != checkpoint {
                var files: [String: [DiffHunk]] = [:]
                var params: Row = ["checkpoint_id": checkpoint]
                repeat {
                    let page = try await rpc("diff.read", params: params)
                    for file in page["files"] as? [Row] ?? [] {
                        guard let path = file["path"] as? String else { continue }
                        if files[path] == nil { files[path] = [] }
                        for h in file["hunks"] as? [Row] ?? [] {
                            let lines = (h["rows"] as? [Row] ?? []).map { row in
                                let prefix = ["add": "+", "delete": "-"][row["kind"] as? String ?? ""] ?? " "
                                return prefix + (row["text"] as? String ?? "")
                            }
                            var chunk = DiffHunk(id: String(files[path]?.count ?? 0), header: h["section"] as? String ?? "", lines: lines)
                            let rows = h["rows"] as? [Row] ?? []
                            chunk.oldStart = rows.compactMap { $0["old_line"] as? Int }.first
                            chunk.newStart = rows.compactMap { $0["new_line"] as? Int }.first
                            files[path, default: []].append(chunk)
                        }
                    }
                    params["cursor"] = page["next_cursor"] as? Row
                } while params["cursor"] != nil
                var diff = TurnDiff(workflowId: id, turnId: checkpoint,
                    files: files.keys.sorted().map { .init(path: $0, hunks: files[$0] ?? []) })
                diff.revision = outputs.values.first(where: { $0["checkpoint_id"] as? String == checkpoint })?["head"] as? String
                store.workflows.setDiff(diff)
            }
        }
    }

    func drainQueue() async throws {
        let outbox = store.outbox
        outbox.mutateQueue { queue, now in _ = queue.expire(now: now) }
        for item in outbox.queue.ordered where item.state == .queuedLocal {
            guard let payload = try JSONSerialization.jsonObject(with: Data(item.payload.utf8)) as? Row else { continue }
            let method: String
            var params: Row
            switch item.kind {
            case "orc.prompt", "orc.steer":
                method = item.kind
                params = ["thread_id": payload["threadId"] ?? "", "text": payload["text"] ?? ""]
            case "decision.respond":
                method = "task.respond"
                let responses = ["approve": "accept", "reject": "reject", "revise": "request_revision"]
                params = ["task_id": payload["decisionId"] ?? "", "expected_revision": payload["expectedRevision"] ?? -1,
                          "response": responses[payload["verdict"] as? String ?? ""] ?? ""]
                params["feedback"] = payload["feedback"]
            default: continue
            }
            try outbox.mutateQueue { try $0.markSending(item.commandId, now: $1) }
            do {
                _ = try await rpc(method, params: params, id: item.commandId)
                try outbox.mutateQueue { try $0.markAcked(item.commandId, receiptId: item.commandId, now: $1) }
            } catch let error as SaqrError where ["REMOTE.COMMAND_FAILED", "REMOTE.METHOD_FORBIDDEN"].contains(error.code) {
                try outbox.mutateQueue { queue, now in
                    try queue.markFailed(item.commandId, failure: .init(code: .refused, reason: error.code, retryable: true), now: now)
                }
            } catch {
                try outbox.mutateQueue { try $0.requeue(item.commandId, now: $1) }
                throw error
            }
        }
        if let stop = pendingStop {
            pendingStop = nil
            _ = try await rpc("orc.stop", params: ["thread_id": stop.thread], id: stop.id)
        }
    }
}
#endif
