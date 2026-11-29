package app.tamma.companion.domain.contract

import app.tamma.companion.domain.foldable.TabletopSlot
import app.tamma.companion.domain.push.WakePushEvaluator
import app.tamma.companion.domain.push.WakeRefusal
import app.tamma.companion.domain.push.WakeVerdict
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertIs
import kotlin.test.assertNull
import kotlin.test.assertTrue

class ZeroPtyContractTest {
    @Test
    fun `no route, surface, slot or command kind exposes a PTY or terminal`() {
        val identifiers = buildList {
            CompanionSurface.entries.forEach { add(it.name); add(it.wire); add(it.label) }
            CommandKind.entries.forEach { add(it.name); add(it.wire) }
            RouteKind.entries.forEach { add(it.name); add(it.wire) }
            TabletopSlot.entries.forEach { add(it.name) }
        }
        val offenders = identifiers.filter(ZeroPtyContract::namesTerminal)
        assertTrue(offenders.isEmpty(), "terminal-ish identifiers leaked into the mobile contract: $offenders")
        assertEquals(5, CompanionSurface.entries.size)
    }

    @Test
    fun `the detector itself catches terminal names`() {
        listOf("pty.write", "terminal.attach", "shell", "tty", "orc.pty_lease", "Console").forEach {
            assertTrue(ZeroPtyContract.namesTerminal(it), it)
        }
        listOf("orc.prompt", "decision.respond", "push.token.register", "workflow.stop").forEach {
            assertFalse(ZeroPtyContract.namesTerminal(it), it)
        }
    }

    @Test
    fun `remote principals are refused every PTY op with REMOTE_PTY_FORBIDDEN`() {
        val remote = Principal.fromName("device:pixel-fold-01")
        assertEquals(Principal.RemoteDevice("pixel-fold-01"), remote)
        PtyOp.entries.forEach { op ->
            assertEquals(RemoteErrorCodes.PTY_FORBIDDEN, ZeroPtyContract.authorizePty(remote, op)?.code, op.name)
        }
        assertNull(ZeroPtyContract.authorizePty(Principal.fromName("tamma-desktop"), PtyOp.Write))
        assertNull(ZeroPtyContract.authorizePty(Principal.fromName("tamma-cli"), PtyOp.Takeover))
    }

    @Test
    fun `command level - pty kinds are forbidden and unknown kinds are not allowed`() {
        val pty = ZeroPtyContract.authorizeCommand("pty.write").exceptionOrNull()
        assertIs<RemoteRefusalException>(pty)
        assertEquals(RemoteErrorCodes.PTY_FORBIDDEN, pty.refusal.code)
        val unknown = ZeroPtyContract.authorizeCommand("fs.delete").exceptionOrNull()
        assertIs<RemoteRefusalException>(unknown)
        assertEquals(RemoteErrorCodes.COMMAND_NOT_ALLOWED, unknown.refusal.code)
        assertEquals(CommandKind.OrcPrompt, ZeroPtyContract.authorizeCommand("orc.prompt").getOrThrow())
    }

    @Test
    fun `route level - no terminal deep link resolves`() {
        listOf("tamma://terminal", "tamma://terminal/abc", "tamma://pty/1", "tamma://shell", "tamma://orc/t1/pty").forEach {
            assertNull(DeepLinks.parse(it), it)
        }
        assertEquals(DeepLink.Inbox("dec_shell_fix"), DeepLinks.parse("tamma://decision/dec_shell_fix"), "ids are opaque, not route heads")
        assertEquals(DeepLink.Orc("t1", "s9"), DeepLinks.parse("tamma://orc/t1/sub/s9"))
        assertEquals(DeepLink.Workflows("wf-1", "turn-7"), DeepLinks.parse("tamma://workflow/wf-1/diff/turn-7"))
        assertEquals(DeepLink.Quotas, DeepLinks.parse("tamma://cost?failover=f1"))
        assertEquals(DeepLink.Settings("queue"), DeepLinks.parse("tamma://settings/queue"))
        assertNull(DeepLinks.parse("https://tamma.invalid/inbox"))
    }

    @Test
    fun `ctrl digit shortcuts map to the five surfaces in order`() {
        assertEquals(listOf(1, 2, 3, 4, 5), CompanionSurface.entries.map { it.shortcutDigit })
        assertEquals(CompanionSurface.Quotas, CompanionSurface.forShortcutDigit(4))
        assertNull(CompanionSurface.forShortcutDigit(6))
    }
}

class WakePushEvaluatorTest {
    @Test
    fun `only an exact opaque wakeCode payload wakes the app`() {
        assertEquals(WakeVerdict.Wake("wk_01HXYZabcdef"), WakePushEvaluator.evaluate(mapOf("wakeCode" to "wk_01HXYZabcdef")))
    }

    @Test
    fun `any content-bearing or extra field is refused`() {
        val refused = mapOf(
            mapOf("wakeCode" to "wk_01HXYZabcdef", "title" to "Deploy approved") to WakeRefusal.EXTRA_FIELDS,
            mapOf("wakeCode" to "wk_01HXYZabcdef", "body" to "") to WakeRefusal.EXTRA_FIELDS,
            mapOf("notification" to "x") to WakeRefusal.EXTRA_FIELDS,
            emptyMap<String, Any?>() to WakeRefusal.EMPTY,
            mapOf("wakeCode" to null) to WakeRefusal.MISSING_WAKE_CODE,
            mapOf("wakeCode" to 12345678) to WakeRefusal.NOT_A_STRING,
            mapOf("wakeCode" to "short") to WakeRefusal.NOT_OPAQUE,
            mapOf("wakeCode" to "approve deploy to prod") to WakeRefusal.NOT_OPAQUE,
        )
        refused.forEach { (payload, why) -> assertEquals(WakeVerdict.Refused(why), WakePushEvaluator.evaluate(payload), payload.toString()) }
    }
}
