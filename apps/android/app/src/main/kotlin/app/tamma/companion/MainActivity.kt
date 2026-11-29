package app.tamma.companion

import android.content.Intent
import android.os.Bundle
import android.view.KeyEvent
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.viewModels
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.lifecycleScope
import androidx.lifecycle.repeatOnLifecycle
import app.tamma.companion.input.KeyboardShortcuts
import app.tamma.companion.ui.CompanionApp
import app.tamma.companion.ui.CompanionViewModel
import app.tamma.companion.window.WindowPostureAdapter
import kotlinx.coroutines.launch

/**
 * Single Activity. Fold/unfold arrives as a configuration change (see the
 * manifest's `configChanges`) plus a new `WindowLayoutInfo` emission — never a
 * recreation — so the ViewModel's session, queue and connection are untouched.
 */
class MainActivity : ComponentActivity() {
    private val vm: CompanionViewModel by viewModels()

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        // Seed synchronously so the first frame already has a posture.
        vm.onWindow(WindowPostureAdapter.toDomain(this, androidx.window.layout.WindowLayoutInfo(emptyList())))
        lifecycleScope.launch {
            repeatOnLifecycle(Lifecycle.State.STARTED) {
                WindowPostureAdapter.postureInputs(this@MainActivity).collect(vm::onWindow)
            }
        }
        handleIntent(intent)
        setContent { CompanionApp(vm) }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        handleIntent(intent)
    }

    private fun handleIntent(intent: Intent?) {
        val data = intent?.data ?: return
        vm.openDeepLink(data.toString())
    }

    /** Ctrl+K / Ctrl+1..5 for unfolded and tablet hardware keyboards. */
    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        val action = KeyboardShortcuts.resolve(event.keyCode, event.isCtrlPressed, event.action)
        if (action != null) {
            vm.onShortcut(action)
            return true
        }
        return super.dispatchKeyEvent(event)
    }
}
