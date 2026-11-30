#if canImport(TammaSaqrFFI)
import Foundation
import TammaCore

private typealias Row = [String: Any]

extension CompanionConnection {
    func refreshSurfaces(deviceID: String) async throws {
        // Independent services can be unavailable on a partially configured desktop.
        for method in ["inbox.list", "thread.list", "workflow.list", "quota.read", "device.list"] {
            do {
                let result = try await rpc(method)
                switch method {
                case "inbox.list":
                    let decisions = (result["tasks"] as? [Row] ?? []).compactMap { row -> Decision? in
                        guard let id = row["task_id"] as? String, let project = row["project_id"] as? String,
                              let title = row["title"] as? String, let revision = row["revision"] as? Int else { return nil }
                        return Decision(id: id, title: title, summary: row["summary"] as? String ?? "", source: .taskView,
                            projectId: project, revision: revision, alwaysEscalate: row["severity"] as? String == "always_escalate",
                            createdAt: Date().addingTimeInterval(-((row["age_ms"] as? Double ?? 0) / 1000)))
                    }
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
                        return OrcThread(id: id, projectId: project, projectName: row["title"] as? String ?? project)
                    })
                case "workflow.list":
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
                        return Workflow(id: id, title: [name, row["issue_id"] as? String].compactMap { $0 }.joined(separator: " · "),
                                        state: state, stages: [], providerChain: [])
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
                default:
                    store.settings.devices = (result["devices"] as? [Row] ?? []).compactMap { row in
                        guard let id = row["deviceId"] as? String, let label = row["label"] as? String,
                              let approved = row["approvedAt"] as? Double else { return nil }
                        return .init(id: id, name: label, platform: row["platform"] as? String ?? "",
                                     pairedAt: Date(timeIntervalSince1970: approved / 1000), isThisDevice: id == deviceID)
                    }
                }
            } catch let error as SaqrError where ["REMOTE.METHOD_FORBIDDEN", "REMOTE.COMMAND_FAILED"].contains(error.code) {
                store.settings.transportMessage = "\(method) unavailable (\(error.code))"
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
                return .init(id: key, author: .user, text: row["text"] as? String ?? "Message · " + state, at: date(row))
            }
            let replies = outputs.compactMap { row -> ThreadMessage? in
                guard let key = row["output_id"] as? Int, let payload = row["payload"] as? Row,
                      let text = payload["text"] as? String else { return nil }
                return .init(id: "output-\(key)", author: .orc, text: text, at: date(row))
            }
            thread.messages = (messages + replies).sorted { $0.at < $1.at }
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
                        for h in file["hunks"] as? [Row] ?? [] {
                            let lines = (h["rows"] as? [Row] ?? []).map { row in
                                let prefix = ["add": "+", "delete": "-"][row["kind"] as? String ?? ""] ?? " "
                                return prefix + (row["text"] as? String ?? "")
                            }
                            files[path, default: []].append(.init(id: String(files[path]?.count ?? 0),
                                header: h["section"] as? String ?? "", lines: lines))
                        }
                    }
                    params["cursor"] = page["next_cursor"] as? Row
                } while params["cursor"] != nil
                store.workflows.setDiff(.init(workflowId: id, turnId: checkpoint,
                    files: files.keys.sorted().map { .init(path: $0, hunks: files[$0] ?? []) }))
            }
        }
    }

    func drainQueue() async throws {
        let outbox = store.outbox
        outbox.mutateQueue { queue, now in _ = queue.expire(now: now) }
        for item in outbox.queue.ordered where item.state == .queuedLocal {
            guard let payload = try JSONSerialization.jsonObject(with: Data(item.payload.utf8)) as? Row else { continue }
            let method: String
            let params: Row
            switch item.kind {
            case "orc.prompt", "orc.steer":
                method = item.kind
                params = ["thread_id": payload["threadId"] ?? "", "text": payload["text"] ?? ""]
            case "decision.respond":
                method = "task.respond"
                let responses = ["approve": "accept", "reject": "reject", "revise": "request_revision"]
                params = ["task_id": payload["decisionId"] ?? "", "expected_revision": payload["expectedRevision"] ?? -1,
                          "response": responses[payload["verdict"] as? String ?? ""] ?? ""]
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
