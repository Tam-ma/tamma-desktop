package app.tamma.companion

import android.app.Application
import androidx.test.core.app.ApplicationProvider
import app.tamma.companion.domain.contract.CompanionSurface
import app.tamma.companion.domain.foldable.DevicePosture
import app.tamma.companion.domain.foldable.DpRect
import app.tamma.companion.domain.foldable.FoldOrientation
import app.tamma.companion.domain.foldable.FoldState
import app.tamma.companion.domain.foldable.FoldingFeatureSpec
import app.tamma.companion.domain.foldable.OcclusionType
import app.tamma.companion.domain.foldable.WindowGeometry
import app.tamma.companion.domain.foldable.WindowPostureInput
import app.tamma.companion.input.ShortcutAction
import app.tamma.companion.ui.CompanionViewModel
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner

@RunWith(RobolectricTestRunner::class)
class CompanionViewModelContinuityTest {
    private val inner = WindowGeometry(841, 701)

    private fun input(p: DevicePosture) = when (p) {
        DevicePosture.CompactSinglePane -> WindowPostureInput(WindowGeometry(411, 914), null)
        DevicePosture.ExpandedDualPane -> WindowPostureInput(inner, null)
        DevicePosture.BookPosture -> WindowPostureInput(inner, FoldingFeatureSpec(FoldState.HALF_OPENED, FoldOrientation.VERTICAL, true, OcclusionType.NONE, DpRect(420, 0, 420, 701)))
        DevicePosture.TabletopPosture -> WindowPostureInput(inner, FoldingFeatureSpec(FoldState.HALF_OPENED, FoldOrientation.HORIZONTAL, true, OcclusionType.NONE, DpRect(0, 350, 841, 350)))
    }

    @Test
    fun draftQueueSelectionAndDiffSurviveEveryFold() {
        val vm = CompanionViewModel(ApplicationProvider.getApplicationContext<Application>())
        vm.onWindow(input(DevicePosture.CompactSinglePane))
        vm.orc.replaceThreads(listOf(app.tamma.companion.domain.surfaces.OrcThread("thread", "project", "project", emptyList(), emptyList(), null)))
        vm.selectThread("project", "thread")
        vm.setDraft("queued while folded")
        vm.sendDraft()
        vm.setDraft("half-typed steer")
        vm.selectDecision("dec-docs")
        vm.openDiff("wf-relay", "turn-12")
        vm.onDiffScroll(1, 420)
        val before = vm.session
        val generation = before.connectionGeneration

        for (p in listOf(DevicePosture.ExpandedDualPane, DevicePosture.BookPosture, DevicePosture.TabletopPosture, DevicePosture.CompactSinglePane, DevicePosture.TabletopPosture, DevicePosture.ExpandedDualPane)) {
            vm.onWindow(input(p))
            assertEquals(p, vm.layout?.posture)
            assertEquals("session changed on fold to $p", before, vm.session)
        }
        assertEquals("half-typed steer", vm.session.orcDraft)
        assertEquals("dec-docs", vm.session.selectedDecisionId)
        assertEquals(1, vm.session.diff?.fileIndex)
        assertEquals(420, vm.session.diff?.scrollOffsetPx)
        assertEquals(generation, vm.session.connectionGeneration)
        assertTrue(vm.session.queue.items.any { it.text == "queued while folded" })
    }

    @Test
    fun shortcutsAndDeepLinksDriveTheSession() {
        val vm = CompanionViewModel(ApplicationProvider.getApplicationContext<Application>())
        vm.onShortcut(ShortcutAction.OpenPalette)
        assertTrue(vm.paletteOpen)
        vm.onShortcut(ShortcutAction.GoTo(CompanionSurface.Quotas))
        assertFalse(vm.paletteOpen)
        assertEquals(CompanionSurface.Quotas, vm.session.surface)
        assertTrue(vm.openDeepLink("tamma://decision/dec-deploy"))
        assertEquals("dec-deploy", vm.session.selectedDecisionId)
        assertFalse("no terminal route", vm.openDeepLink("tamma://terminal"))
    }
}
