package app.tamma.companion.input

import android.view.KeyEvent
import app.tamma.companion.domain.contract.CompanionSurface

/** Hardware-keyboard shortcuts for unfolded foldables and tablets. */
sealed interface ShortcutAction {
    data object OpenPalette : ShortcutAction
    data class GoTo(val surface: CompanionSurface) : ShortcutAction
}

object KeyboardShortcuts {
    /** `Ctrl+K` opens the palette; `Ctrl+1..5` jumps to a surface. Anything else is ignored. */
    fun resolve(keyCode: Int, ctrl: Boolean, action: Int = KeyEvent.ACTION_DOWN): ShortcutAction? {
        if (!ctrl || action != KeyEvent.ACTION_DOWN) return null
        if (keyCode == KeyEvent.KEYCODE_K) return ShortcutAction.OpenPalette
        val digit = keyCode - KeyEvent.KEYCODE_0
        return CompanionSurface.forShortcutDigit(digit)?.let { ShortcutAction.GoTo(it) }
    }
}
