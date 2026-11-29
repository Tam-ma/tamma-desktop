package app.tamma.companion.domain.contract

import java.time.Instant
import java.time.ZoneOffset
import java.time.format.DateTimeFormatter

/** Which surface resolved something elsewhere (for honest conflict copy). */
public enum class SurfaceKind(public val wire: String) { Desktop("desktop"), Cli("cli"), Mobile("mobile"), Automation("automation") }

/** The daemon's verdict for a command id (idempotent: a replay returns the original). */
public sealed interface CommandReceipt {
    public val commandId: String
    public val receiptId: String
    public val atMs: Long

    /** Delivered but not yet executed — never rendered as "done". */
    public data class Accepted(override val commandId: String, override val receiptId: String, override val atMs: Long) : CommandReceipt
    public data class Applied(override val commandId: String, override val receiptId: String, override val atMs: Long) : CommandReceipt
    public data class Conflict(
        override val commandId: String,
        override val receiptId: String,
        override val atMs: Long,
        val reason: String,
        val resolvedBy: SurfaceKind?,
        val resolvedAtMs: Long?,
    ) : CommandReceipt
    public data class Rejected(override val commandId: String, override val receiptId: String, override val atMs: Long, val reason: String) : CommandReceipt
}

public sealed interface SendOutcome {
    public data class Receipt(val receipt: CommandReceipt) : SendOutcome

    /** The relay stored ciphertext for an offline host: proves storage only, not delivery. */
    public data class Held(val expiresAtMs: Long) : SendOutcome

    /** No receipt; the command may or may not have arrived. Retrying the same id is safe. */
    public data class Unreachable(val reason: String) : SendOutcome
}

/** An outgoing command (payload is routing-free plaintext; sealing happens in the transport). */
public data class OutgoingCommand(
    val commandId: String,
    val kind: CommandKind,
    val payload: Map<String, String>,
    val expectedRevision: Long? = null,
)

/**
 * The transport seam. The `:app` module implements it over the Saqr channel
 * (on a background dispatcher); tests use deterministic fakes.
 */
public interface CommandGateway {
    public fun isOnline(): Boolean
    public fun newCommandId(): String
    public fun nowMs(): Long
    public fun send(command: OutgoingCommand): SendOutcome
}

public object Clock {
    private val hhmm: DateTimeFormatter = DateTimeFormatter.ofPattern("HH:mm")

    public fun formatClock(atMs: Long, tzOffsetMinutes: Int = 0): String =
        hhmm.format(Instant.ofEpochMilli(atMs).atOffset(ZoneOffset.ofTotalSeconds(tzOffsetMinutes * 60)))

    public fun minuteOfDay(atMs: Long, tzOffsetMinutes: Int = 0): Int {
        val t = Instant.ofEpochMilli(atMs).atOffset(ZoneOffset.ofTotalSeconds(tzOffsetMinutes * 60))
        return t.hour * 60 + t.minute
    }
}
