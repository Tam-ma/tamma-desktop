package app.tamma.companion.platform

import app.tamma.companion.domain.transport.SaqrWebSocket
import app.tamma.companion.domain.transport.SaqrWebSocketFactory
import app.tamma.companion.domain.transport.WsConnectException
import app.tamma.companion.domain.transport.WsEvent
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.channels.Channel
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okio.ByteString
import okio.ByteString.Companion.toByteString
import java.util.concurrent.TimeUnit

/**
 * OkHttp-backed [SaqrWebSocketFactory] for both direct LAN (`ws://`) and
 * Cloudflare Relay (`wss://` with `DPoP` upgrade header) connections.
 */
class OkHttpSaqrWebSocketFactory(
    private val client: OkHttpClient = defaultClient(),
) : SaqrWebSocketFactory {

    override suspend fun connect(url: String, headers: Map<String, String>): SaqrWebSocket {
        val opened = CompletableDeferred<SaqrWebSocket>()
        val incoming = Channel<WsEvent>(capacity = Channel.UNLIMITED)
        val reqBuilder = Request.Builder().url(url)
        headers.forEach { (k, v) -> reqBuilder.header(k, v) }

        val listener = object : WebSocketListener() {
            override fun onOpen(webSocket: WebSocket, response: Response) {
                opened.complete(OkHttpSaqrWebSocket(webSocket, incoming))
            }

            override fun onMessage(webSocket: WebSocket, bytes: ByteString) {
                incoming.trySend(WsEvent.Binary(bytes.toByteArray()))
            }

            override fun onMessage(webSocket: WebSocket, text: String) {
                incoming.trySend(WsEvent.Text(text))
            }

            override fun onClosing(webSocket: WebSocket, code: Int, reason: String) {
                webSocket.close(code, reason)
            }

            override fun onClosed(webSocket: WebSocket, code: Int, reason: String) {
                if (!opened.isCompleted) {
                    opened.completeExceptionally(WsConnectException("WebSocket closed during connect ($code): $reason"))
                }
                incoming.trySend(WsEvent.Closed(code, reason))
                incoming.close()
            }

            override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) {
                val httpCode = response?.code
                val errorCode = parseRelayHttpErrorCode(response)
                val msg = t.message ?: response?.message ?: "WebSocket connection failed"
                if (!opened.isCompleted) {
                    opened.completeExceptionally(WsConnectException(msg, httpCode, errorCode))
                } else {
                    incoming.trySend(WsEvent.Failure(msg, httpCode, errorCode))
                    incoming.close()
                }
            }
        }

        val ws = client.newWebSocket(reqBuilder.build(), listener)
        return try {
            opened.await()
        } catch (t: Throwable) {
            ws.cancel()
            throw t
        }
    }

    private fun parseRelayHttpErrorCode(response: Response?): String? {
        val body = try {
            response?.body?.string()
        } catch (_: Exception) {
            null
        } ?: return null
        return runCatching {
            val obj = json.parseToJsonElement(body).jsonObject
            obj["error"]?.jsonObject?.get("code")?.jsonPrimitive?.content
        }.getOrNull()
    }

    companion object {
        private val json = Json { ignoreUnknownKeys = true }

        fun defaultClient(): OkHttpClient = OkHttpClient.Builder()
            .connectTimeout(5, TimeUnit.SECONDS)
            .readTimeout(0, TimeUnit.MILLISECONDS) // WebSocket streams stay open indefinitely
            .writeTimeout(10, TimeUnit.SECONDS)
            .pingInterval(15, TimeUnit.SECONDS)
            .retryOnConnectionFailure(false)
            .build()
    }
}

private class OkHttpSaqrWebSocket(
    private val socket: WebSocket,
    private val incoming: Channel<WsEvent>,
) : SaqrWebSocket {
    override suspend fun sendBinary(bytes: ByteArray): Boolean = socket.send(bytes.toByteString())
    override suspend fun sendText(text: String): Boolean = socket.send(text)
    override suspend fun receive(): WsEvent =
        incoming.receiveCatching().getOrNull() ?: WsEvent.Closed(1000, "closed")

    override fun close(code: Int, reason: String) {
        socket.close(code, reason)
    }
}
