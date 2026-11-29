package app.tamma.companion.domain

import app.tamma.companion.domain.contract.CommandGateway
import app.tamma.companion.domain.contract.CommandReceipt
import app.tamma.companion.domain.contract.OutgoingCommand
import app.tamma.companion.domain.contract.SendOutcome

/** Deterministic gateway: scripted outcomes, recorded commands, fixed clock. */
internal class FakeGateway(
    var online: Boolean = true,
    var now: Long = 1_800_000_000_000,
    var respond: (OutgoingCommand) -> SendOutcome = { SendOutcome.Receipt(CommandReceipt.Applied(it.commandId, "rcpt-${it.commandId}", 1_800_000_000_500)) },
) : CommandGateway {
    val sent = mutableListOf<OutgoingCommand>()
    private var seq = 0

    override fun isOnline(): Boolean = online
    override fun newCommandId(): String = "cmd-%08d".format(++seq)
    override fun nowMs(): Long = now
    override fun send(command: OutgoingCommand): SendOutcome {
        sent += command
        return respond(command)
    }
}
