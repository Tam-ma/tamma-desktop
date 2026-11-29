package app.tamma.companion.domain.foldable

import app.tamma.companion.domain.contract.CompanionSurface
import app.tamma.companion.domain.queue.OfflineQueue

/**
 * Fold/unfold continuity.
 *
 * The session (draft, cursors, scroll, selection, queue, connection generation)
 * is owned here, *outside* any posture. A posture change only recomputes
 * [AdaptiveLayoutState] and re-derives which panes show what — it never touches
 * the session. Combined with the manifest's `configChanges` (no Activity
 * recreation on fold), that gives zero reload, zero disconnect, zero loss.
 */

/** Diff reader position — restored exactly after a fold. */
public data class DiffCursor(
    val workflowId: String,
    val turnId: String,
    val fileIndex: Int,
    val scrollOffsetPx: Int,
)

public data class CompanionSession(
    val surface: CompanionSurface = CompanionSurface.Inbox,
    val projectId: String? = null,
    val threadId: String? = null,
    val orcDraft: String = "",
    val diff: DiffCursor? = null,
    val selectedDecisionId: String? = null,
    val queue: OfflineQueue = OfflineQueue(),
    /** Bumps only on a real transport reconnect — a posture change must never bump it. */
    val connectionGeneration: Long = 0,
)

/** What each visible pane should render for the current posture + session. */
public sealed interface PaneAssignment {
    /** Compact: exactly one destination, chosen from the session's deepest selection. */
    public data class Single(val destination: Destination) : PaneAssignment

    /** Expanded / Book: list on the leading pane, detail (or placeholder) on the trailing one. */
    public data class ListDetail(val list: CompanionSurface, val detail: Destination?) : PaneAssignment

    /** Tabletop: glanceable content above the hinge, controls below. */
    public data class Tabletop(val upper: List<TabletopSlot>, val lower: List<TabletopSlot>, val focus: Destination?) : PaneAssignment
}

public sealed interface Destination {
    public data class SurfaceList(val surface: CompanionSurface) : Destination
    public data class Decision(val decisionId: String) : Destination
    public data class Thread(val projectId: String?, val threadId: String) : Destination
    public data class Diff(val cursor: DiffCursor) : Destination
}

public data class PostureTransition(
    val from: DevicePosture?,
    val to: DevicePosture,
    val layout: AdaptiveLayoutState,
    val panes: PaneAssignment,
    /** The session after the transition — always `==` the session before it. */
    val session: CompanionSession,
)

public class ContinuityController(initial: CompanionSession = CompanionSession()) {
    public var session: CompanionSession = initial
        private set

    public var layout: AdaptiveLayoutState? = null
        private set

    private val history = mutableListOf<PostureTransition>()
    public val transitions: List<PostureTransition> get() = history.toList()

    /** Called for every WindowManager emission; idempotent for repeated identical inputs. */
    public fun onWindowChanged(input: WindowPostureInput): PostureTransition {
        val next = AdaptiveLayoutState.compute(input)
        val transition = PostureTransition(
            from = layout?.posture,
            to = next.posture,
            layout = next,
            panes = assign(next, session),
            session = session,
        )
        layout = next
        history += transition
        return transition
    }

    /** Session edits go through here (from any posture); the layout is untouched. */
    public fun update(edit: (CompanionSession) -> CompanionSession): CompanionSession {
        session = edit(session)
        return session
    }

    /** Current pane assignment for the last known layout. */
    public fun panes(): PaneAssignment? = layout?.let { assign(it, session) }

    public companion object {
        /** The deepest selection for the active surface, if any. */
        public fun detailFor(session: CompanionSession): Destination? = when (session.surface) {
            CompanionSurface.Inbox -> session.selectedDecisionId?.let { Destination.Decision(it) }
            CompanionSurface.Orc -> session.threadId?.let { Destination.Thread(session.projectId, it) }
            CompanionSurface.Workflows -> session.diff?.let { Destination.Diff(it) }
            CompanionSurface.Quotas, CompanionSurface.Settings -> null
        }

        public fun assign(layout: AdaptiveLayoutState, session: CompanionSession): PaneAssignment {
            val detail = detailFor(session)
            return when (layout) {
                is AdaptiveLayoutState.CompactSinglePane ->
                    PaneAssignment.Single(detail ?: Destination.SurfaceList(session.surface))
                is AdaptiveLayoutState.ExpandedDualPane -> PaneAssignment.ListDetail(session.surface, detail)
                is AdaptiveLayoutState.BookPosture ->
                    if (layout.survivingSide != null) {
                        PaneAssignment.Single(detail ?: Destination.SurfaceList(session.surface))
                    } else {
                        PaneAssignment.ListDetail(session.surface, detail)
                    }
                is AdaptiveLayoutState.TabletopPosture ->
                    PaneAssignment.Tabletop(layout.upperSlots, layout.lowerSlots, detail)
            }
        }
    }
}
