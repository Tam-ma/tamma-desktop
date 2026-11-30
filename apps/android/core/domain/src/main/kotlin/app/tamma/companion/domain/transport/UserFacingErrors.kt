package app.tamma.companion.domain.transport

/**
 * Plain-language user-facing error with a clear next step and optional hidden technical details.
 *
 * Known protocol codes map to friendly, actionable copy; unknown codes or transport exceptions
 * always produce a calm generic message with the raw detail tucked under an optional "Details" row.
 */
public data class FriendlyError(
    val message: String,
    val nextStep: String,
    val details: String? = null,
)

public object UserFacingErrors {

    public fun fromCode(code: String?, rawDetail: String? = null): FriendlyError {
        val normalized = code?.trim()?.uppercase()
        val detail = listOfNotNull(code?.takeIf { it.isNotBlank() }, rawDetail?.takeIf { it.isNotBlank() && it != code })
            .joinToString(" — ")
            .ifBlank { null }

        return when (normalized) {
            "DEVICE.REVOKED", "HOST_REVOKED" -> FriendlyError(
                message = "This phone is no longer paired with your computer.",
                nextStep = "Open Settings on your computer and scan a new QR code to pair again.",
                details = detail,
            )
            "DEVICE.REPAIR_REQUIRED" -> FriendlyError(
                message = "Your computer's security keys changed.",
                nextStep = "Scan a fresh QR code on your computer to reconnect.",
                details = detail,
            )
            "PAIRING.HOST_BUNDLE_INVALID", "HOST_KEY_MISMATCH", "HOST_MISMATCH" -> FriendlyError(
                message = "Could not verify your computer's identity.",
                nextStep = "Stop and check that you are scanning the code directly from your own computer.",
                details = detail,
            )
            "INVITATION.EXPIRED", "EXPIRED" -> FriendlyError(
                message = "That pairing code expired.",
                nextStep = "Generate a new QR code on your computer and scan it again.",
                details = detail,
            )
            "INVITATION.USED" -> FriendlyError(
                message = "That pairing code was already used.",
                nextStep = "Generate a new QR code on your computer and scan it again.",
                details = detail,
            )
            "PAIRING.REJECTED" -> FriendlyError(
                message = "Pairing was declined on your computer.",
                nextStep = "If this was a mistake, scan a new QR code and tap Approve on your computer.",
                details = detail,
            )
            "NOT_A_PAIRING_CODE" -> FriendlyError(
                message = "That QR code is not a Tamma pairing code.",
                nextStep = "Open Tamma on your computer, go to Settings → Devices, and scan the code shown there.",
                details = null,
            )
            "UNSUPPORTED_VERSION" -> FriendlyError(
                message = "This pairing code requires a newer version of the app.",
                nextStep = "Update the Tamma app and try scanning again.",
                details = detail,
            )
            "MALFORMED" -> FriendlyError(
                message = "Could not read that pairing code.",
                nextStep = "Show a fresh QR code on your computer and scan it again.",
                details = detail,
            )
            "ROUTE.NONE" -> FriendlyError(
                message = "This pairing code has no connection route.",
                nextStep = "Make sure your computer is online and generate a new QR code.",
                details = detail,
            )
            "HOST_OFFLINE" -> FriendlyError(
                message = "Your computer is offline right now.",
                nextStep = "Messages you send will wait on this phone and deliver automatically once it comes back online.",
                details = detail,
            )
            "TASK.REVISION.CONFLICT" -> FriendlyError(
                message = "This decision was already answered elsewhere.",
                nextStep = "Refresh Inbox to see the latest status.",
                details = detail,
            )
            "REMOTE.METHOD_FORBIDDEN" -> FriendlyError(
                message = "That action is only available directly on your computer.",
                nextStep = "Open Tamma on your computer to make this change.",
                details = detail,
            )
            "REMOTE.PTY_FORBIDDEN" -> FriendlyError(
                message = "Direct terminal access is not available from a phone.",
                nextStep = "Send a message in Chat instead.",
                details = detail,
            )
            "REMOTE.LIVE_ONLY", "REMOTE.LIVE_REQUIRED" -> FriendlyError(
                message = "This action needs a live connection to your computer.",
                nextStep = "Reconnect to your computer and try again.",
                details = detail,
            )
            "RATE_LIMITED" -> FriendlyError(
                message = "Too many requests in a short time.",
                nextStep = "Wait a few seconds and try again.",
                details = detail,
            )
            "QUEUE_FULL" -> FriendlyError(
                message = "Too many messages are waiting for your computer.",
                nextStep = "Bring your computer back online so waiting messages can deliver.",
                details = detail,
            )
            "FRAME.TOO_LARGE" -> FriendlyError(
                message = "That item is too large to send at once.",
                nextStep = "Try sending a shorter message or viewing smaller sections.",
                details = detail,
            )
            "NATIVE.UNAVAILABLE" -> FriendlyError(
                message = "Secure connection module is missing from this build.",
                nextStep = "Reinstall the full release build of the app.",
                details = detail,
            )
            else -> FriendlyError(
                message = "Something went wrong.",
                nextStep = "Check your connection and try again.",
                details = detail,
            )
        }
    }

    /** Formats a raw transport/RPC error string into a [FriendlyError]. */
    public fun fromRaw(raw: String?): FriendlyError {
        val text = raw?.trim().orEmpty()
        if (text.isEmpty()) return fromCode(null, null)
        // Extract known dotted or uppercase codes embedded in raw error strings.
        val codeToken = Regex("""\b([A-Z]+(?:\.[A-Z_]+)+|HOST_OFFLINE|HOST_REVOKED|HOST_KEY_MISMATCH|HOST_MISMATCH|DEVICE_UNKNOWN|RATE_LIMITED|QUEUE_FULL|ALLOWLIST_STALE)\b""")
            .find(text)?.value
        return if (codeToken != null) fromCode(codeToken, text) else fromCode(null, text)
    }
}
