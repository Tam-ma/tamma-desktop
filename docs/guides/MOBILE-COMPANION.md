# Tamma Mobile Companion

Tamma's iPhone, iPad, and Android apps let you follow work on your computer, answer decisions, review changes, send messages, and check usage while you are away from your desk. The apps connect to **your Tamma Desktop computer**, not to a shared Tamma account. No Tamma account is required for pairing or remote access.

**There is no terminal in the mobile apps.** They cannot give you a shell or direct terminal input on your computer.

## Install the app

Mobile distribution is currently through testing and release automation, rather than a public store listing.

### iPhone and iPad: TestFlight

Tamma has a TestFlight build-and-upload workflow. A maintainer must configure the Apple team, App Store Connect, distribution certificate, and provisioning-profile credentials, then manually run **Mobile — iOS companion** on the `main` branch. If any credential is missing, the upload is skipped.

After a build is uploaded, an invited tester can install it through TestFlight. Ask your Tamma administrator for an invitation; the repository does not provide a public TestFlight link.

### Android: Google Play internal testing

The Android release workflow can upload a signed app bundle as a **draft** to the Google Play **internal** track. This requires all four Android signing secrets and the Play service-account secret. Without the complete set, the upload is skipped.

You need access to the app's internal tester program to install through Play. This is not a public Google Play release.

### Android: APK from GitHub Releases

On a successful Android release run for a `v*` tag, the workflow attaches an APK to that tag's [GitHub Release](https://github.com/Tam-ma/tamma-desktop/releases):

- `tamma-android-<tag>.apk` when the Android signing secrets are configured;
- `tamma-android-<tag>-unsigned.apk` when they are not.

Open the release and check its **Assets** section. A release without one of these files does not include an Android app. Download the APK to your phone, open it, and follow Android's prompts to allow installation from your browser or file manager. An unsigned APK has not been signed with Tamma's release key; install one only when you trust the release and its source.

For build-from-source instructions, see the [iOS](../../apps/ios/README.md) and [Android](../../apps/android/README.md) developer guides.

## Turn on phone access

On your computer:

1. Open **Tamma Desktop → Settings → Devices**.
2. Under **Access & transport**, turn on **Allow phones on local network** for direct connections over the same Wi-Fi or local network.
3. If you want to connect while away, also turn on **Use Tamma relay when away**.

Both settings are off by default. You can use either one or both. The relay URL is already set to the Tamma relay; leave it unchanged unless your administrator gave you a different relay address.

Your computer must be running Tamma Desktop and able to reach the network. Live screens and actions need the computer to be awake and reachable.

## Pair your phone

Pairing creates a private connection between one phone and one computer.

1. On the computer, open **Settings → Devices** and select **Pair a phone**.
2. A QR code appears with a five-minute countdown. Keep this screen open.
3. On the phone:
   - **iOS:** open **Settings → Pair a workstation**, then choose **Scan desktop QR code**. You can also choose **Use pairing link**.
   - **Android:** open **Settings → Pair a computer**, then choose **Scan pairing QR**. You can instead paste the **Pairing link** and select **Pair**.
4. Point the phone's camera at the computer's QR code. If you use the link instead, select **Copy pairing URI** on the computer and send it to the phone through a channel you trust.
5. Compare the **4-character verification code** on both screens. On iOS, confirm with **Codes match**. On Android, confirm the code as instructed on the pairing screen.
6. On the computer, find the phone under **Waiting for approval** and select **Approve** only if its **Verification code** is exactly the same.
7. Wait until the phone shows that the computer is connected.

The QR code is single-use and expires. If it expires, select **Generate new code** on the computer and start again.

**If the codes differ, stop.** Do not approve the phone. Select **Reject** on the computer, generate a new code, and repeat the pairing from the beginning. A mismatch can mean the phone is not talking to the computer you intended.

## The screens

The iOS and Android names differ slightly, but they show live information from the same paired computer.

| iOS | Android | What you can do |
|---|---|---|
| **Inbox** | **Inbox** | See decisions and work that needs attention. Approve or reject eligible decisions, request changes, and review unsent items. |
| **Threads** | **Chat** | Read conversations, send a message to your computer, and guide work already in progress. Open related changes or workflows. |
| **Workflows** | **Workflows** | Follow workflow stages, inspect file changes, page through a diff, request changes or approve a pending review, and stop running work after confirmation. |
| **Quotas** | **Usage** | Check provider usage, limits, and cost or spend. Values the computer cannot supply are shown as unavailable or unknown rather than invented. |
| **Settings** | **Settings** | See the connection route, pair or disconnect a computer, review paired devices and waiting messages, and open privacy and speech options. |

On larger iPad, tablet, and foldable screens, lists and details can appear side by side. Folding or resizing the Android app does not discard your draft, selected thread, diff position, or queued items.

## What is approved on the computer

Package installs and changed commands are approved in **Tamma Desktop on the computer** where the work runs, never from a paired phone.

- On your phone, the card shows which kind is waiting (**Package install** or **Changed command**) and notes that approval is done on the computer.
- From your phone, you can still **decline** it, **stop the run**, or **ask for a change**.
- While you are away, the run with that question waits and other work goes on.

## Offline messages and the Unsent queue

When a supported message cannot be sent immediately, the phone keeps it in its offline queue. **Inbox → Unsent — sends on reconnect** makes these items visible. Their status changes as the phone tries to send them and the computer confirms them.

- A queued item has **not** taken effect on the computer yet.
- Reconnecting the phone and computer sends waiting items in order, using the same request identity so a retry does not intentionally repeat an applied command.
- A newer unsent message for the same target can replace an older one. The app labels the older item as replaced rather than sending both.
- If the computer handles a decision first, a waiting response can fail with a conflict. Review the latest decision instead of assuming your response was applied.
- Items can expire. An expired item was not delivered; send it again only if it is still needed.

There are two different waiting behaviors:

1. **On the phone:** supported messages and decision responses can wait in the app's queue and send when a live connection returns.
2. **In the relay:** when relay access is enabled, messages and thread guidance can be encrypted and held for an offline computer for up to 24 hours. Decisions and **Stop** are never held this way; they require a live connection.

## Revoke a phone

Use the computer to remove a phone's access:

1. Open **Settings → Devices → Paired devices**.
2. Find the phone and select **Revoke**.
3. Confirm with **Revoke access**.

The computer closes that phone's active sessions immediately and destroys the keys used to open its held offline messages. The phone must pair again before it can reconnect. Revoking access cannot erase information the phone already displayed or that its user copied elsewhere.

## Troubleshooting

### The phone cannot find or reach the computer on Wi-Fi

- Check that both devices are on the same Wi-Fi or local network.
- On the computer, check **Settings → Devices → Allow phones on local network** is on.
- Keep Tamma Desktop running and the computer awake while pairing or using live screens.
- Select **Generate new code** and scan the new QR code. It contains the computer's current connection address.
- Some guest networks and routers block connections between devices. Try a normal private network if the devices cannot reach each other.
- If you use a VPN or network filter, temporarily check whether it is blocking local connections.

### Windows or macOS shows a firewall prompt

Allow Tamma Desktop to accept connections on **private/local networks**. If the firewall lists Tamma's background service separately, allow that as well. You do not need to enable access on public networks.

If you previously declined the prompt, open the operating system's firewall settings and allow Tamma Desktop there, then try pairing again.

### The computer works on Wi-Fi but not away from it

- Turn on **Use Tamma relay when away** on the computer.
- Check that both the phone and computer have internet access.
- Leave the relay URL at its default unless you intentionally use another relay.
- Check the route shown in the phone's **Settings**. **Offline** means there is no live connection, even if queued messages are waiting.
- The relay does not keep the computer itself awake. Live data and actions resume when the computer reconnects; supported queued messages can wait for up to 24 hours.

### The pairing code expired or cannot be used

On the computer, select **Generate new code**. Scan the new QR code and complete approval before the countdown ends. Do not reuse an old pairing link.

### The verification codes do not match

Stop. Do not select **Approve**. Reject the request on the computer and repeat pairing with a newly generated QR code.

### The phone says access was revoked or pairing needs repair

Pair the phone again from the computer's **Settings → Devices** screen. If the phone still has the old computer saved, remove or replace that saved pairing when the app asks.

### An item stays in Unsent

Open the phone's **Settings** and check the connection. Reconnect the computer and keep it awake while the queue sends. Review any failed or expired item before sending it again; a conflict usually means the work changed on the computer in the meantime.

### The camera cannot scan the QR code

Allow camera access for Tamma in the phone's system settings, or use the pairing-link option. On the computer, select **Copy pairing URI** and paste the link into the phone's pairing screen.

## How it stays private

- **Encryption is between your phone and your computer.** Messages, decisions, diffs, and replies are encrypted before they leave either device. The relay forwards encrypted data but does not have the keys to read it.
- **The relay still sees connection metadata.** This includes host and device identifiers, the kind of frame, a deduplication key, and technical information such as timing and size. It should not contain your prompts, code, diffs, or decision text.
- **Pairing checks both sides.** The short-lived QR code identifies the computer, the 4-character code lets you check that both devices have the same pairing, and approval on the computer is mandatory.
- **Offline messages are also encrypted.** The relay can hold supported encrypted messages for up to 24 hours, but it cannot read their contents. Revoking a phone destroys the computer's keys for its held messages.
- **Your phone protects saved connection data with the operating system.** iOS uses its Keychain and Secure Enclave support; Android uses the Android Keystore.
- **Remote access is limited.** The computer allows only the companion's listed screens and actions. Terminal access is refused, and pairing approval, device revocation, and backup operations are not available as remote phone commands.

For the implementation and the features that are still incomplete, see [Mobile Remote Companion and End-to-End Encrypted Relay](../architecture/MOBILE-REMOTE-AND-E2EE-RELAY.md).
