package app.tamma.companion.reading

import android.annotation.SuppressLint
import android.content.Intent
import android.net.Uri
import android.webkit.CookieManager
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebSettings
import android.webkit.WebView
import android.webkit.WebViewClient
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.viewinterop.AndroidView
import app.tamma.companion.R
import java.io.ByteArrayInputStream

/** What the Reading Room does with a navigation or sub-resource request. */
sealed interface ReadingRoomDecision {
    /** In-document anchors and the initial opaque document. */
    data object Allow : ReadingRoomDecision

    /** An https link the user clicked: confirm, then open outside the app. */
    data class ConfirmExternal(val url: String) : ReadingRoomDecision

    /** Everything else (file:, content:, javascript:, intent:, http:, data: navigations…). */
    data object Block : ReadingRoomDecision
}

/**
 * Policy for the Lawh Reading Room host. Documents load with a **null base
 * URL** (opaque origin), so they have no same-origin network, no cookies and no
 * file access; links never navigate in place.
 */
object ReadingRoomPolicy {
    fun forNavigation(url: String, userGesture: Boolean): ReadingRoomDecision {
        val uri = url.trim()
        return when {
            uri == "about:blank" || uri.startsWith("about:blank#") -> ReadingRoomDecision.Allow
            uri.startsWith("https://", ignoreCase = true) && userGesture -> ReadingRoomDecision.ConfirmExternal(uri)
            else -> ReadingRoomDecision.Block
        }
    }

    /** Sub-resources: zero ambient network. Only inline `data:` images/fonts render. */
    fun allowsSubresource(url: String): Boolean = url.startsWith("data:image/") || url.startsWith("data:font/")

    @SuppressLint("SetJavaScriptEnabled")
    fun configure(webView: WebView) {
        webView.settings.apply {
            javaScriptEnabled = true // Lawh documents render interactive decision widgets.
            allowFileAccess = false
            allowContentAccess = false
            @Suppress("DEPRECATION")
            allowFileAccessFromFileURLs = false
            @Suppress("DEPRECATION")
            allowUniversalAccessFromFileURLs = false
            domStorageEnabled = false
            javaScriptCanOpenWindowsAutomatically = false
            setSupportMultipleWindows(false)
            setGeolocationEnabled(false)
            mixedContentMode = WebSettings.MIXED_CONTENT_NEVER_ALLOW
            cacheMode = WebSettings.LOAD_NO_CACHE
            safeBrowsingEnabled = true
        }
        val cookies = CookieManager.getInstance()
        cookies.setAcceptCookie(false)
        cookies.setAcceptThirdPartyCookies(webView, false)
    }
}

/** WebViewClient enforcing [ReadingRoomPolicy]. */
class ReadingRoomClient(private val onExternal: (String) -> Unit) : WebViewClient() {
    override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest): Boolean =
        when (val d = ReadingRoomPolicy.forNavigation(request.url.toString(), request.hasGesture())) {
            ReadingRoomDecision.Allow -> false
            is ReadingRoomDecision.ConfirmExternal -> {
                onExternal(d.url)
                true
            }
            ReadingRoomDecision.Block -> true
        }

    override fun shouldInterceptRequest(view: WebView, request: WebResourceRequest): WebResourceResponse? {
        if (ReadingRoomPolicy.allowsSubresource(request.url.toString())) return null
        return WebResourceResponse("text/plain", "utf-8", 403, "Forbidden", emptyMap(), ByteArrayInputStream(ByteArray(0)))
    }
}

/** Compose host for a Lawh document, with the link-confirmation dialog. */
@Composable
fun ReadingRoom(html: String, modifier: Modifier = Modifier) {
    var pending by remember { mutableStateOf<String?>(null) }
    AndroidView(
        modifier = modifier,
        factory = { ctx ->
            WebView(ctx).apply {
                ReadingRoomPolicy.configure(this)
                webViewClient = ReadingRoomClient { pending = it }
            }
        },
        update = { it.loadDataWithBaseURL(null, html, "text/html", "utf-8", null) },
    )
    pending?.let { url ->
        val ctx = androidx.compose.ui.platform.LocalContext.current
        AlertDialog(
            onDismissRequest = { pending = null },
            title = { Text(stringResource(R.string.reading_room_open_link)) },
            text = { Text(url) },
            confirmButton = {
                TextButton(onClick = {
                    pending = null
                    ctx.startActivity(Intent(Intent.ACTION_VIEW, Uri.parse(url)).addCategory(Intent.CATEGORY_BROWSABLE).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
                }) { Text(stringResource(R.string.reading_room_open)) }
            },
            dismissButton = { TextButton(onClick = { pending = null }) { Text(stringResource(R.string.cancel)) } },
        )
    }
}
