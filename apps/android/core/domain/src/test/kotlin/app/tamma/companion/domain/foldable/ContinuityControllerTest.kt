package app.tamma.companion.domain.foldable

import app.tamma.companion.domain.contract.CommandKind
import app.tamma.companion.domain.contract.CompanionSurface
import app.tamma.companion.domain.queue.OfflineQueue
import app.tamma.companion.domain.queue.QueueItem
import app.tamma.companion.domain.queue.QueueState
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertIs
import kotlin.test.assertSame

class ContinuityControllerTest {
    private val window = Devices.foldInner

    private fun inputFor(p: DevicePosture): WindowPostureInput = when (p) {
        DevicePosture.CompactSinglePane -> WindowPostureInput(Devices.phone, null)
        DevicePosture.ExpandedDualPane -> WindowPostureInput(window, Devices.crease(window, FoldState.FLAT, FoldOrientation.VERTICAL))
        DevicePosture.BookPosture -> WindowPostureInput(window, Devices.crease(window, FoldState.HALF_OPENED, FoldOrientation.VERTICAL))
        DevicePosture.TabletopPosture -> WindowPostureInput(window, Devices.crease(window, FoldState.HALF_OPENED, FoldOrientation.HORIZONTAL))
    }

    private fun richSession(): CompanionSession {
        val queue = OfflineQueue()
            .enqueue(QueueItem("cmd-00000001", CommandKind.OrcPrompt, "thread:t1", "run the migration", 1_000))
            .enqueue(QueueItem("cmd-00000002", CommandKind.OrcPrompt, "thread:t1", "then open a PR", 2_000))
            .transition("cmd-00000002", QueueState.Sending)
            .markHeld("cmd-00000002")
        return CompanionSession(
            surface = CompanionSurface.Orc,
            projectId = "p-tamma",
            threadId = "t1",
            orcDraft = "half-typed steer: keep the API stable and",
            diff = DiffCursor("wf-1", "turn-7", fileIndex = 3, scrollOffsetPx = 1_842),
            selectedDecisionId = "dec-42",
            queue = queue,
            connectionGeneration = 9,
        )
    }

    @Test
    fun `every ordered posture transition preserves the full session with zero disconnect`() {
        val postures = DevicePosture.entries
        for (from in postures) {
            for (to in postures) {
                if (from == to) continue
                val before = richSession()
                val c = ContinuityController(before)
                assertEquals(from, c.onWindowChanged(inputFor(from)).to)
                val t = c.onWindowChanged(inputFor(to))
                assertEquals(from, t.from, "$from → $to")
                assertEquals(to, t.to, "$from → $to")
                assertEquals(before, t.session, "session changed on $from → $to")
                assertSame(before, c.session, "session identity must survive $from → $to")
                assertEquals(9, c.session.connectionGeneration, "a posture change must never reconnect")
                assertEquals("half-typed steer: keep the API stable and", c.session.orcDraft)
                assertEquals(DiffCursor("wf-1", "turn-7", 3, 1_842), c.session.diff)
                assertEquals(true, c.session.queue.get("cmd-00000002")?.heldByRelay)
            }
        }
    }

    @Test
    fun `a long fold-unfold journey keeps edits made in each posture`() {
        val c = ContinuityController(CompanionSession())
        val journey = listOf(
            DevicePosture.CompactSinglePane, DevicePosture.ExpandedDualPane, DevicePosture.BookPosture,
            DevicePosture.TabletopPosture, DevicePosture.CompactSinglePane, DevicePosture.TabletopPosture,
            DevicePosture.ExpandedDualPane, DevicePosture.CompactSinglePane, DevicePosture.BookPosture,
        )
        journey.forEachIndexed { i, p ->
            c.onWindowChanged(inputFor(p))
            c.update { it.copy(orcDraft = it.orcDraft + "$i", diff = DiffCursor("wf", "turn", i, i * 100)) }
        }
        assertEquals("012345678", c.session.orcDraft)
        assertEquals(DiffCursor("wf", "turn", 8, 800), c.session.diff)
        assertEquals(journey.size, c.transitions.size)
        assertEquals(journey, c.transitions.map { it.to })
    }

    @Test
    fun `compact shows the deepest selection, dual-pane shows list plus detail`() {
        val c = ContinuityController(richSession())
        val compact = c.onWindowChanged(inputFor(DevicePosture.CompactSinglePane)).panes
        assertIs<PaneAssignment.Single>(compact)
        assertEquals(Destination.Thread("p-tamma", "t1"), compact.destination)

        val expanded = c.onWindowChanged(inputFor(DevicePosture.ExpandedDualPane)).panes
        assertIs<PaneAssignment.ListDetail>(expanded)
        assertEquals(CompanionSurface.Orc, expanded.list)
        assertEquals(Destination.Thread("p-tamma", "t1"), expanded.detail)

        val book = c.onWindowChanged(inputFor(DevicePosture.BookPosture)).panes
        assertEquals(expanded, book)

        val tabletop = c.onWindowChanged(inputFor(DevicePosture.TabletopPosture)).panes
        assertIs<PaneAssignment.Tabletop>(tabletop)
        assertEquals(TabletopSlot.UPPER, tabletop.upper)
        assertEquals(TabletopSlot.LOWER, tabletop.lower)
        assertEquals(Destination.Thread("p-tamma", "t1"), tabletop.focus)
    }

    @Test
    fun `selected decision card and diff survive surface switches across postures`() {
        val c = ContinuityController(richSession())
        c.onWindowChanged(inputFor(DevicePosture.TabletopPosture))
        c.update { it.copy(surface = CompanionSurface.Inbox) }
        c.onWindowChanged(inputFor(DevicePosture.CompactSinglePane))
        assertEquals(PaneAssignment.Single(Destination.Decision("dec-42")), c.panes())
        c.update { it.copy(surface = CompanionSurface.Workflows) }
        c.onWindowChanged(inputFor(DevicePosture.ExpandedDualPane))
        assertEquals(PaneAssignment.ListDetail(CompanionSurface.Workflows, Destination.Diff(DiffCursor("wf-1", "turn-7", 3, 1_842))), c.panes())
    }

    @Test
    fun `repeated identical window emissions are idempotent`() {
        val c = ContinuityController(richSession())
        val a = c.onWindowChanged(inputFor(DevicePosture.BookPosture))
        val b = c.onWindowChanged(inputFor(DevicePosture.BookPosture))
        assertEquals(a.layout, b.layout)
        assertEquals(a.panes, b.panes)
        assertEquals(a.session, b.session)
    }
}
