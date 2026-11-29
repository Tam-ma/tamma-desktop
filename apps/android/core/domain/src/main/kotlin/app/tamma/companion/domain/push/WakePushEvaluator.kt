package app.tamma.companion.domain.push

import app.tamma.companion.domain.saqr.Handles

/**
 * Content-free wake evaluator (MOBILE-REMOTE §7). The only push payload the
 * phone accepts is exactly `{ wakeCode }` — an opaque code the daemon chose.
 * Anything else (a title, body, prompt snippet, repo name, an extra key of any
 * kind) is refused, so content can never ride the push path.
 */
public sealed interface WakeVerdict {
    public data class Wake(val wakeCode: String) : WakeVerdict
    public data class Refused(val reason: WakeRefusal) : WakeVerdict
}

public enum class WakeRefusal { EMPTY, EXTRA_FIELDS, MISSING_WAKE_CODE, NOT_A_STRING, NOT_OPAQUE }

public object WakePushEvaluator {
    public const val WAKE_CODE_KEY: String = "wakeCode"

    public fun evaluate(payload: Map<String, Any?>): WakeVerdict {
        if (payload.isEmpty()) return WakeVerdict.Refused(WakeRefusal.EMPTY)
        if (payload.keys.any { it != WAKE_CODE_KEY }) return WakeVerdict.Refused(WakeRefusal.EXTRA_FIELDS)
        val raw = payload[WAKE_CODE_KEY] ?: return WakeVerdict.Refused(WakeRefusal.MISSING_WAKE_CODE)
        val code = raw as? String ?: return WakeVerdict.Refused(WakeRefusal.NOT_A_STRING)
        if (!Handles.isWakeCode(code)) return WakeVerdict.Refused(WakeRefusal.NOT_OPAQUE)
        return WakeVerdict.Wake(code)
    }
}

/** The generic, content-free local notification copy shown after a wake (never payload text). */
public object WakeCopy {
    public const val TITLE: String = "Tamma"
    public const val BODY: String = "Tamma needs attention"
}
