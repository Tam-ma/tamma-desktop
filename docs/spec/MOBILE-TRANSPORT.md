# Mobile transport v1

## Discovery and pairing

Local desktop IPC `device.pair.start {}` returns `uri`, `bundle`, `expiresAt` (Unix ms) and `invitationId`. Scan the URI using `parse_pairing_qr(uri, now_ms)`. Query keys in `tamma://pair?v=1` are host (logical host ID), hfp and nfp (signing and Noise pins), inv (one-use invitation), exp (Unix ms), and r (percent-encoded comma-separated route hints). The decoded LAN address is a complete WebSocket URL, e.g. `ws://192.168.1.3:47321/saqr`. Relay address is `wss://tamma-relay.tamma.workers.dev/v1/hosts/<signing-jwk-thumbprint>/connect`. Use this URL's host handle for relay routing, and the QR host ID for Noise. Existing identities can have different IDs. QR hints work without discovery. A Bonjour advertisement, when present, uses `_tamma-saqr._tcp.local.` and path /saqr.

## Live binary messages

Send one operation per binary WebSocket message. Byte 0 is the operation. Remaining bytes are its payload, with no additional length or base64. Success replies repeat the operation. Byte FF instead carries an ASCII Saqr error code. Serialize requests, with one outstanding at a time.

| Op (hex) | Request payload | Success payload |
|---|---|---|
| 01 | empty | UTF-8 JSON signed bundle with v, hostId, signingKey, noiseKey, signature |
| 02 | SaqrPairingSession.request_message(now_ms) | Noise IK message 2 for read_response(bytes) |
| 03 | SaqrNoiseSession.handshake_message() | Noise IK message 2 for finish(bytes) |
| 04 | SaqrNoiseSession.command(method, params_json, command_id, now_ms) | records for read_reply(bytes, now_ms) |

Use SaqrPairingSession.new(device, uri, bundle, label, platform, now_ms) to verify pins before sending op 02. Display sas(). read_response returns {"t":"pair.pending","requestId":"…","expiresAt":0}. Only local IPC can approve with device.pair.approve after SAS comparison. Try op 03 with a fresh SaqrNoiseSession.open(device, host_id, decoded_noise_key_32_bytes, now_ms, optional_cursor) each time. During approval back off from 1 to 5 seconds on DEVICE.UNKNOWN or PAIRING.PENDING until expiry. A verified session grant confirms approval. On reconnect use the stored verified bundle.

Op 04 payload is concatenated u16 big-endian length-prefixed Noise records. command() constructs authenticated JSON with method, params, UUIDv7 commandId and dpop. read_reply yields {"commandId":"…","deviceId":"…","status":"committed","origin":"live","committedAt":0,"duplicate":false,"result":{}}. Consume result. Preserve the command ID across ambiguous delivery. Reconnect with fresh handshake and proofs on session loss. Stop on revocation, key mismatch or repair-required. Transport errors are advisory until authenticated. Maximum WS message size is 1 MiB.

## Screen methods

| Screen | Method | Params |
|---|---|---|
| Inbox | inbox.list, task.respond | {} or {task_id,expected_revision,response,feedback?,answers?}. Decisions use accept, reject, request_revision or escalate. |
| Threads | thread.list, thread.read, orc.prompt, orc.steer, orc.stop | {}, {thread_id}, {thread_id,text}, {thread_id,text}, {thread_id} respectively |
| Workflows | workflow.list, workflow.read | {}, {workflow_id} |
| Diff | diff.read | workspace diff parameters per local workspace handler |
| Quotas | quota.read | {} or {account_id} |
| Settings | device.list, remote.ping | {} |
| Live updates | events.resume | {storeId,after_seq} (last applied sequence). Poll sequentially with fresh command IDs. Result {storeId,seq,events:[{seq,type}],snapshot:boolean}. Refresh screen data on relevant event or snapshot. |

Results for domain methods follow their local daemon handlers. Requests outside the allowlist fail with REMOTE.METHOD_FORBIDDEN. Terminal requests fail with REMOTE.PTY_FORBIDDEN. Sessions and approvals are live-only.

## Cloudflare relay

Upgrade the advertised URL with query role=host (daemon), role=device&deviceId=<device ID>, or role=pairing&pairingHandle=<base64url SHA256 of UTF-8 invitation>. Pairing uses a distinct routing handle so the Worker never sees the invitation. Include DPoP header from build_dpop_proof with htm GET, htu HTTPS connect URL without query, current Unix ms, unique jti and null nonce/ath. Host signs with host Ed25519 key and supplies x-tamma-allowlist-generation. The relay assigns a new host generation per connection. Host sends allowlist.sync and hold.sync after connecting. Control messages are text JSON. On pairing success reconnect as device for op 03. Retry transient admission failures during approval.

For live messages call encode_relay_envelope with v=1, hostId from relay URL, deviceId (device signing JWK thumbprint for provisional pairing), frameType=pairing for provisional op 01/02 or command for device op 03/04, holdable=false. Body is the op-prefixed packet above. Decode replies using decode_relay_envelope and consume its body. Response frameType is pairing or response. Envelope layout: ASCII TR, byte 01, u16be routing JSON length (1..2048), JSON, opaque body. Total <= 1 MiB.

For offline orc.prompt/steer only, wrap the complete output of seal_offline in an outer relay envelope with frameType=command, holdable=true and matching commandId/deviceId. The inner sealed envelope addresses the logical host ID. A response envelope containing the sealed receipt is passed by body to open_receipt. Relay delivered means host acknowledgment. Use the authenticated receipt to confirm execution. Other methods require live delivery (REMOTE.LIVE_REQUIRED).
