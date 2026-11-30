package app.tamma.companion.ui

import app.tamma.companion.domain.contract.CommandGateway
import app.tamma.companion.domain.contract.CommandKind
import app.tamma.companion.domain.contract.CommandReceipt
import app.tamma.companion.domain.contract.OutgoingCommand
import app.tamma.companion.domain.contract.SendOutcome
import app.tamma.companion.domain.surfaces.DecisionResponse
import app.tamma.companion.domain.transport.CompanionTransportSupervisor
import app.tamma.companion.domain.transport.DaemonProjections
import app.tamma.companion.domain.transport.RpcCallResult
import app.tamma.companion.domain.transport.UuidV7
import kotlinx.coroutines.runBlocking
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put

/**
 * [CommandGateway] backed by [CompanionTransportSupervisor].
 *
 * Maps domain [OutgoingCommand]s to the exact `docs/spec/MOBILE-TRANSPORT.md`
 * RPC methods (`task.respond`, `orc.prompt`, `orc.steer`, `orc.stop`, etc.),
 * generates RFC 9562 UUIDv7 command IDs, and falls back to sealed offline
 * relay holding for holdable commands (`orc.prompt` / `orc.steer`) when the
 * host is offline over the relay.
 */
class LiveCommandGateway(
    private val supervisor: CompanionTransportSupervisor,
) : CommandGateway {

    override fun isOnline(): Boolean = supervisor.isOnline()

    override fun newCommandId(): String = UuidV7.generate(nowMs())

    override fun nowMs(): Long = System.currentTimeMillis()

    override fun send(command: OutgoingCommand): SendOutcome {
        if (!isOnline()) return SendOutcome.Unreachable("No workstation connected")
        return runBlocking { sendAsync(command) }
    }

    suspend fun sendAsync(command: OutgoingCommand): SendOutcome {
        val (method, paramsJson) = mapWireCommand(command)
        val result = supervisor.call(method, paramsJson, command.commandId)
        return when (result) {
            is RpcCallResult.Ok -> {
                val receipt = when (result.status) {
                    "accepted", "queued" -> CommandReceipt.Accepted(command.commandId, result.commandId, result.committedAtMs)
                    "conflict" -> CommandReceipt.Conflict(command.commandId, result.commandId, result.committedAtMs, "already decided elsewhere", null, null)
                    else -> CommandReceipt.Applied(command.commandId, result.commandId, result.committedAtMs)
                }
                SendOutcome.Receipt(receipt)
            }
            is RpcCallResult.HeldByRelay -> SendOutcome.Held(result.expiresAtMs)
            is RpcCallResult.SaqrError -> {
                when (result.code) {
                    "TASK.REVISION.CONFLICT" -> SendOutcome.Receipt(
                        CommandReceipt.Conflict(
                            commandId = command.commandId,
                            receiptId = command.commandId,
                            atMs = nowMs(),
                            reason = "already decided elsewhere",
                            resolvedBy = null,
                            resolvedAtMs = null,
                        ),
                    )
                    "HOST_OFFLINE" -> tryOfflineHold(command, method, paramsJson)
                    else -> SendOutcome.Receipt(
                        CommandReceipt.Rejected(command.commandId, command.commandId, nowMs(), result.code),
                    )
                }
            }
            is RpcCallResult.TransportFailed -> {
                if (command.kind.spec.holdable && supervisor.isOnline()) {
                    tryOfflineHold(command, method, paramsJson)
                } else {
                    SendOutcome.Unreachable(result.reason)
                }
            }
        }
    }

    private suspend fun tryOfflineHold(command: OutgoingCommand, method: String, paramsJson: String): SendOutcome {
        if (!command.kind.spec.holdable || method !in setOf("orc.prompt", "orc.steer")) {
            return SendOutcome.Unreachable("host offline — command requires a live connection")
        }
        return when (val held = supervisor.sendOfflineHoldable(method, paramsJson, command.commandId)) {
            is RpcCallResult.HeldByRelay -> SendOutcome.Held(held.expiresAtMs)
            is RpcCallResult.SaqrError -> SendOutcome.Receipt(
                CommandReceipt.Rejected(command.commandId, command.commandId, nowMs(), held.code),
            )
            is RpcCallResult.TransportFailed -> SendOutcome.Unreachable(held.reason)
            is RpcCallResult.Ok -> SendOutcome.Receipt(
                CommandReceipt.Applied(command.commandId, held.commandId, held.committedAtMs),
            )
        }
    }

    private fun mapWireCommand(command: OutgoingCommand): Pair<String, String> = when (command.kind) {
        CommandKind.OrcPrompt -> {
            val method = if (command.payload["mode"] == "steer") "orc.steer" else "orc.prompt"
            val params = DaemonProjections.orcPromptParams(
                threadId = command.payload["threadId"].orEmpty(),
                text = command.payload["text"].orEmpty(),
            )
            method to params
        }
        CommandKind.OrcSubThreadIntervene -> {
            val params = DaemonProjections.orcPromptParams(
                threadId = command.payload["subThreadId"] ?: command.payload["threadId"].orEmpty(),
                text = command.payload["text"].orEmpty(),
            )
            "orc.steer" to params
        }
        CommandKind.DecisionRespond -> {
            val params = if (command.payload["action"] == "request_revision") {
                DaemonProjections.taskRespondRequestChangesParams(
                    taskId = command.payload["decisionId"].orEmpty(),
                    expectedRevision = command.expectedRevision ?: 1L,
                    commandId = command.commandId,
                    feedback = command.payload["note"].orEmpty(),
                )
            } else {
                val response = when (command.payload["action"]) {
                    "reject" -> DecisionResponse.Reject(command.payload["note"])
                    "vote" -> DecisionResponse.Vote(command.payload["optionId"].orEmpty())
                    else -> DecisionResponse.Approve
                }
                DaemonProjections.taskRespondParams(
                    taskId = command.payload["decisionId"].orEmpty(),
                    expectedRevision = command.expectedRevision ?: 1L,
                    commandId = command.commandId,
                    response = response,
                )
            }
            "task.respond" to params
        }
        CommandKind.WorkflowStop -> {
            "orc.stop" to DaemonProjections.orcStopParams(command.payload["workflowId"].orEmpty())
        }
        else -> {
            val json = buildJsonObject {
                command.payload.forEach { (k, v) -> put(k, v) }
            }.toString()
            command.kind.wire to json
        }
    }
}
