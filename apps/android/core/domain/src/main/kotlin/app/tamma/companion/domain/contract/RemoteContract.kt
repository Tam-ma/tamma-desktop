package app.tamma.companion.domain.contract

import app.tamma.companion.domain.queue.Supersede

/**
 * The phone's remote contract: an explicit allowlist of surfaces, deep links
 * and command kinds (MOBILE-REMOTE §1, §6). There is deliberately **no**
 * terminal, PTY or shell entry anywhere in this file — mobile talks to the
 * resident `orc`. [ZeroPtyContract] and its unit test enforce that.
 */

/** The five primary surfaces, in navigation order (Ctrl+1..5). */
public enum class CompanionSurface(public val wire: String, public val label: String) {
    Inbox("inbox", "Inbox"),
    Orc("orc", "orc"),
    Workflows("workflows", "Workflows"),
    Quotas("quotas", "Quotas"),
    Settings("settings", "Settings"),
    ;

    /** The Ctrl+N shortcut digit (1-based). */
    public val shortcutDigit: Int get() = ordinal + 1

    public companion object {
        public fun forShortcutDigit(digit: Int): CompanionSurface? = entries.getOrNull(digit - 1)
    }
}

public enum class FrameKind { Command, Prompt }

public data class CommandSpec(
    val frameKind: FrameKind,
    /** May the relay hold it (≤ 24 h) for an offline host? */
    val holdable: Boolean,
    /** May it wait in the phone's offline queue? Live-only kinds report "unreachable". */
    val queueable: Boolean,
    val supersede: Supersede,
)

/** The mobile command allowlist (mirrors `apps/mobile/src/commands/kinds.ts`). */
public enum class CommandKind(public val wire: String, public val spec: CommandSpec) {
    OrcPrompt("orc.prompt", CommandSpec(FrameKind.Prompt, holdable = true, queueable = true, Supersede.Additive)),
    OrcSubThreadIntervene("orc.subthread.intervene", CommandSpec(FrameKind.Prompt, holdable = true, queueable = true, Supersede.LatestWins)),
    DecisionRespond("decision.respond", CommandSpec(FrameKind.Command, holdable = false, queueable = true, Supersede.LatestWins)),
    PolicyDialSet("policy.dial.set", CommandSpec(FrameKind.Command, holdable = false, queueable = false, Supersede.LatestWins)),
    WorkflowStop("workflow.stop", CommandSpec(FrameKind.Command, holdable = false, queueable = false, Supersede.LatestWins)),
    ProviderInstanceSwitch("provider.instance.switch", CommandSpec(FrameKind.Command, holdable = false, queueable = false, Supersede.LatestWins)),
    DeviceRevoke("device.revoke", CommandSpec(FrameKind.Command, holdable = false, queueable = false, Supersede.LatestWins)),
    PushTokenRegister("push.token.register", CommandSpec(FrameKind.Command, holdable = true, queueable = true, Supersede.LatestWins)),
    SyncRequest("sync.request", CommandSpec(FrameKind.Command, holdable = false, queueable = false, Supersede.LatestWins)),
    ;

    public companion object {
        public fun fromWire(wire: String): CommandKind? = entries.firstOrNull { it.wire == wire }
    }
}

/** Transport routes in preference order, plus the honest Offline state. */
public enum class RouteKind(public val wire: String, public val label: String) {
    Lan("lan", "LAN"),
    Tailscale("tailscale", "Tailscale"),
    Tunnel("tunnel", "Tunnel"),
    Relay("relay", "Relay"),
    Offline("offline", "Offline"),
}

/** A typed refusal the UI renders verbatim. */
public data class RemoteRefusal(val code: String, val message: String)

public object RemoteErrorCodes {
    public const val PTY_FORBIDDEN: String = "REMOTE.PTY_FORBIDDEN"
    public const val COMMAND_NOT_ALLOWED: String = "REMOTE.COMMAND_NOT_ALLOWED"
    public const val LIVE_ONLY: String = "REMOTE.LIVE_ONLY"
}

/** Who is asking for terminal access (mirrors `tamma_saqr::pty_guard::Principal`). */
public sealed interface Principal {
    public data object LocalDesktop : Principal
    public data object LocalCli : Principal
    public data class LocalOther(val name: String) : Principal
    public data class RemoteDevice(val deviceId: String) : Principal

    public companion object {
        public const val REMOTE_PREFIX: String = "device:"

        public fun fromName(name: String): Principal = when {
            name.startsWith(REMOTE_PREFIX) -> RemoteDevice(name.removePrefix(REMOTE_PREFIX))
            name == "desktop" || name == "tamma-desktop" -> LocalDesktop
            name == "cli" || name == "tamma" || name == "tamma-cli" -> LocalCli
            else -> LocalOther(name)
        }
    }
}

public enum class PtyOp { Attach, AcquireLease, Takeover, Write }

/**
 * The strict zero-PTY contract, enforced at three levels:
 * - **route**: [DeepLinks.parse] never yields a terminal route;
 * - **command**: [authorizeCommand] refuses any wire kind outside [CommandKind];
 * - **domain**: [authorizePty] refuses every remote principal.
 */
public object ZeroPtyContract {
    private val forbiddenWords = listOf("pty", "terminal", "shell", "tty", "console")

    /** True when an identifier names a terminal-ish capability (matched on word segments). */
    public fun namesTerminal(identifier: String): Boolean {
        val segments = identifier.lowercase().split('.', '/', '-', '_', ':', ' ').filter { it.isNotEmpty() }
        return segments.any { seg -> forbiddenWords.any { seg == it || seg.startsWith(it) } }
    }

    public fun authorizePty(principal: Principal, op: PtyOp): RemoteRefusal? = when (principal) {
        is Principal.RemoteDevice -> RemoteRefusal(
            RemoteErrorCodes.PTY_FORBIDDEN,
            "Terminal ${op.name.lowercase()} is not available from a paired device — message orc instead.",
        )
        else -> null
    }

    /** Resolves a wire command kind, refusing PTY-ish and unknown kinds with a typed code. */
    public fun authorizeCommand(wire: String): Result<CommandKind> {
        if (namesTerminal(wire)) {
            return Result.failure(RemoteRefusalException(RemoteRefusal(RemoteErrorCodes.PTY_FORBIDDEN, "terminal commands are not part of the mobile contract")))
        }
        val kind = CommandKind.fromWire(wire)
            ?: return Result.failure(RemoteRefusalException(RemoteRefusal(RemoteErrorCodes.COMMAND_NOT_ALLOWED, "command is not on the mobile allowlist")))
        return Result.success(kind)
    }
}

public class RemoteRefusalException(public val refusal: RemoteRefusal) : RuntimeException(refusal.code)

/** A parsed `tamma://` deep link. Notification, widget and Live Update taps share these. */
public sealed interface DeepLink {
    public val surface: CompanionSurface

    public data class Inbox(val decisionId: String?) : DeepLink {
        override val surface: CompanionSurface get() = CompanionSurface.Inbox
    }

    public data class Orc(val threadId: String?, val subThreadId: String?) : DeepLink {
        override val surface: CompanionSurface get() = CompanionSurface.Orc
    }

    public data class Workflows(val workflowId: String?, val turnId: String?) : DeepLink {
        override val surface: CompanionSurface get() = CompanionSurface.Workflows
    }

    public data object Quotas : DeepLink {
        override val surface: CompanionSurface get() = CompanionSurface.Quotas
    }

    public data class Settings(val section: String?) : DeepLink {
        override val surface: CompanionSurface get() = CompanionSurface.Settings
    }
}

public object DeepLinks {
    private const val SCHEME = "tamma://"
    private val settingsSections = setOf("pairing", "devices", "queue", "privacy", "notifications")

    private fun isId(value: String?): Boolean =
        value != null && value.length in 1..128 && value.all { it.isLetterOrDigit() && it.code < 128 || it in "_.:-" }

    /** `null` for anything that is not an allowlisted route — including any terminal path. */
    public fun parse(url: String): DeepLink? {
        if (!url.startsWith(SCHEME)) return null
        val path = url.removePrefix(SCHEME).substringBefore('?').split('/').filter { it.isNotEmpty() }
        val head = path.firstOrNull() ?: return null
        // Explicit (and redundant with the allowlist below): no terminal route head, ever.
        if (ZeroPtyContract.namesTerminal(head)) return null
        val a = path.getOrNull(1)
        val c = path.getOrNull(3)
        return when (head) {
            "inbox" -> if (path.size == 1) DeepLink.Inbox(null) else null
            "decision" -> if (path.size == 2 && isId(a)) DeepLink.Inbox(a) else null
            "orc" -> when {
                path.size == 1 -> DeepLink.Orc(null, null)
                path.size == 2 && isId(a) -> DeepLink.Orc(a, null)
                path.size == 4 && isId(a) && path[2] == "sub" && isId(c) -> DeepLink.Orc(a, c)
                else -> null
            }
            "workflows" -> if (path.size == 1) DeepLink.Workflows(null, null) else null
            "workflow" -> when {
                path.size == 2 && isId(a) -> DeepLink.Workflows(a, null)
                path.size == 4 && isId(a) && path[2] == "diff" && isId(c) -> DeepLink.Workflows(a, c)
                else -> null
            }
            "quotas", "cost" -> if (path.size == 1) DeepLink.Quotas else null
            "settings" -> when {
                path.size == 1 -> DeepLink.Settings(null)
                path.size == 2 && a in settingsSections -> DeepLink.Settings(a)
                else -> null
            }
            else -> null
        }
    }
}
