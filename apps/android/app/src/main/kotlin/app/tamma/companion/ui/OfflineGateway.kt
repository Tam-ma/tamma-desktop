package app.tamma.companion.ui

import app.tamma.companion.domain.contract.CommandGateway
import app.tamma.companion.domain.contract.OutgoingCommand
import app.tamma.companion.domain.contract.SendOutcome
import java.util.UUID

internal object OfflineGateway : CommandGateway {
    override fun isOnline(): Boolean = false
    override fun newCommandId(): String = UUID.randomUUID().toString()
    override fun nowMs(): Long = System.currentTimeMillis()
    override fun send(command: OutgoingCommand): SendOutcome = SendOutcome.Unreachable("No workstation connected")
}
