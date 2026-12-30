# Tauri + React + Typescript

This template should help get you started developing with Tauri, React and Typescript in Vite.

## Recommended IDE Setup

- [VS Code](https://code.visualstudio.com/) + [Tauri](https://marketplace.visualstudio.com/items?itemName=tauri-apps.tauri-vscode) + [rust-analyzer](https://marketplace.visualstudio.com/items?itemName=rust-lang.rust-analyzer)

## Development setup

Install Node.js with npm, Rust through rustup, and the native build tools for your platform. From the repository root, run the following after cloning or pulling changes.

```sh
npm run setup
npm start
```

`npm run setup` updates the stable Rust toolchain selected by `rust-toolchain.toml`, reinstalls JavaScript packages from `package-lock.json`, and fetches Rust dependencies for this computer from `src-tauri/Cargo.lock`. The pinned Matrix SDK requires Rust 1.96 or newer.

Use `npm run update:all` when maintaining dependencies. It updates stable Rust, runs `npm update` and `cargo update` within the declared version ranges, checks release compatibility, and fetches the updated Rust packages. Review both lockfile diffs before committing. Node.js, npm, and native system tools are managed separately.

## Rust build storage

Development and test builds keep full debugger information for Pax and file and line numbers for dependencies. Incremental compilation is disabled to avoid accumulating object files on macOS. Cargo still reuses compiled dependencies between edits.

On macOS or Linux, run `du -sh src-tauri/target` to check disk usage. For an optional size budget, install `cargo-sweep` with `cargo install --locked cargo-sweep`. From `src-tauri`, run `cargo sweep --dry-run --maxsize 50GiB` to preview a trim. Rerun it without `--dry-run` between builds to prune older artifacts toward that size.

To reset the whole desktop debug profile with Cargo alone, run `cargo clean --profile dev --dry-run` from `src-tauri` to preview the cleanup. This includes packaged debug apps under `target/debug/bundle`, so copy any you want to keep before rerunning without `--dry-run`. The next clean build downloads the WebRTC library again when using the default configuration.

## Desktop release builds

Run `npm ci` from the checkout to install the JavaScript dependencies. For development, run `npm start` and keep that terminal open while Pax uses Vite at `http://localhost:1420`. `npm run build` type-checks the frontend and writes its production assets to `dist/`. The platform commands below embed those assets in the desktop app.

| Command | Run on | Release output |
| --- | --- | --- |
| `npm run build:mac` | macOS | A native `.app` and `.dmg` for the build Mac under `src-tauri/target/release/bundle/`. |
| `npm run build:linux` | Linux | One native AppImage under `src-tauri/target/release/bundle/appimage/`. |
| `npm run build:linux:deb` | Linux | A native Debian package under `src-tauri/target/release/bundle/deb/`. |
| `npm run build:linux:rpm` | Linux | A native RPM under `src-tauri/target/release/bundle/rpm/`. |
| `npm run build:linux:packages` | Linux with Docker | Debian and pacman packages for ARM64 and x86_64 under `src-tauri/target/linux-packages/`. |
| `npm run build:windows` | Windows ARM64 or x64 | One installer per architecture (x64 and ARM64) in `release/windows/` with automatic NVENC detection. |

### macOS Keychain and local builds

Run `npm run setup:mac-signing` once on each development Mac. It creates a self-signed **Pax Local Development** identity with a non-exportable private key in your login Keychain. It leaves system trust and existing Keychain permissions unchanged. If macOS asks to let `codesign` use this key, check the key name before choosing **Always Allow**. Run the setup command again to check for the existing identity.

With this identity installed, `npm start` and `tauri dev` sign the debug app as `com.carter.pax.dev`. The file-based Keychain can tie approval to a self-signed executable's code hash. Cargo's macOS runner therefore builds a small `pax-dev-keychain` executable next to `target/debug/pax` and reuses it across Rust rebuilds. It checks the requesting process's signature against your development certificate and the pax identifier before returning a key through a private socket. Only run development builds from trusted source code. [Apple’s explanation of Keychain partition checks](https://developer.apple.com/forums/thread/845980)

When prompted, choose **Unlock saved login** in pax. Check that the requester is your local `pax-dev-keychain` helper and the item is `com.carter.pax.session-v1` or `com.carter.pax.matrix-crypto`. Choose **Always Allow** for each item's approval to persist. Changing the helper or signing identity, locking the Keychain, or revoking access can require further approval. Canceling leaves both keys intact. [Apple’s Keychain access controls](https://developer.apple.com/documentation/security/access-control-lists)

Run `bash scripts/test-macos-keychain.sh` to verify access from two signed builds and rejection of a differently signed client using a disposable Keychain. The test requires the local signing identity.

Direct launches outside the Cargo runner, builds without a local identity and packaged apps access the Keychain directly. Local `npm run build:mac` bundles use the same certificate with the app identifier `com.carter.pax` unless you set `APPLE_SIGNING_IDENTITY`. Self-signed and ad hoc bundles may prompt again after a rebuild.

### macOS distribution

Share the DMG from `src-tauri/target/release/bundle/dmg/`. For distribution with Apple verification, set `APPLE_SIGNING_IDENTITY` to your installed Developer ID Application identity and configure notarization credentials. Use the same Apple team and bundle identifier for both architectures and future updates. Local self-signing does not provide Apple verification.

For GitHub Actions, supply `APPLE_CERTIFICATE` (base64-encoded Developer ID Application .p12), `APPLE_CERTIFICATE_PASSWORD` and `APPLE_SIGNING_IDENTITY` as repository secrets. For notarization, also supply `APPLE_ID`, `APPLE_PASSWORD` (app-specific) and `APPLE_TEAM_ID`. Keep the Tauri updater signing key separate. Without code-signing secrets, the workflow warns and builds ad hoc. Users may then need to approve each update in Keychain and allow the downloaded app under **System Settings → Privacy & Security → Open Anyway**. [Tauri macOS signing guide](https://v2.tauri.app/distribute/sign/macos/)

### Windows setup

In Visual Studio Installer, enable **Desktop development with C++**, the Windows SDK, and the MSVC C++ build tools for **both x64/x86 and ARM64**. Run the following command once from the checkout to add both targets to the active Rust toolchain.

```powershell
rustup target add x86_64-pc-windows-msvc aarch64-pc-windows-msvc
```

Run `npm run build:windows` to build both installers. The build checks for `cuda.h` beside `package.json` and in `CUDA_PATH\include`. If missing, it downloads NVIDIA's pinned Windows CUDA package from PyPI, verifies its SHA-256 checksum, and extracts just the header into the checkout. Run `npm run setup:cuda-header` to prepare it separately.

Open `release/windows/` and choose `x64` for an Intel or AMD PC or `arm64` for Windows on Arm. With the screen sharing codec set to Auto, Pax checks whether the installed NVIDIA driver can open an NVENC session for H.264. If unavailable, Pax uses software VP9. Users need no separate encoder download or CUDA toolkit.

### Linux release packages

Run `npm run build:linux` in a terminal. Before compiling, it checks for Rust and native build tools including `patchelf`. On Debian-based systems it also checks development libraries and GStreamer packages, then offers to install missing APT packages. Unattended builds require these dependencies to be installed in advance. This builds only the AppImage for the host architecture. The release workflow handles updater signing.

For Debian and pacman packages across both architectures, run `npm run build:linux:packages`. It writes four release files to `src-tauri/target/linux-packages/`: Debian packages for `arm64` and `amd64`, and pacman packages for `aarch64` and `x86_64`. The command publishes the files after both builds succeed.

Run the Docker build in a terminal. On elementary OS and Ubuntu it offers to install missing Docker or QEMU support through APT, requesting `sudo` when needed. It runs a small BusyBox container to check the second architecture before compiling. Accept the setup prompts to continue directly into the build. An unattended build requires a working Docker engine with emulation already configured.

Each architecture builds in a separate Debian 12 container using the repository's npm and Cargo lockfiles. The first run downloads the builder images and system packages. Allow time and disk space for two release compilations, especially the emulated one.

### AppImage installation

Open the downloaded AppImage and choose **Install Pax**. Installation needs no administrator privileges. Pax verifies the new file at `~/Applications/Pax.AppImage`, sets up the menu entry and starts the installed executable before removing the download. The updater runs from the installed location. If installation fails or another file occupies the destination, choose **Run once without installing**. This choice is temporary. Retry in **Settings → System → Installation** or reopen the installer.

The desktop entry lives at `$XDG_DATA_HOME/applications/pax.desktop` and the icon at `$XDG_DATA_HOME/icons/hicolor/256x256/apps/pax.png`. The data directory defaults to `~/.local/share`. Pax previews existing entries before replacing them. It also requests a custom AppImage file icon and writes thumbnails. File managers decide whether to display them.

Quit Pax before opening a different AppImage. When Pax recognizes an installation, the installer shows both file paths and versions. **Open installed Pax and delete installer** removes the download only after the installed executable starts. If cleanup fails, you can open the installed copy and keep the file. **Reinstall Pax** replaces the installed version and launcher after confirmation, including a warning for downgrades. **Uninstall Pax for this user** keeps the installer, account data and system packages. Pax can migrate the old `com.carter.pax/appimage/Pax.AppImage` installation when the original launcher is still present. It leaves an unknown destination file alone. If another launcher already points to the download, manage it through that launcher.

When a Debian, RPM or pacman package owns both `/usr/bin/pax` and the Pax system launcher, the installer offers **Switch to AppImage**. The switch updates your personal launcher and any recognized Pax login entry. It preserves account data. **Keep existing and quit** leaves your setup unchanged.

After **Switch to AppImage**, Pax asks whether to uninstall the system version. **Yes** is recommended and selected by default. Choose **No, keep both versions** if other users need the package. Each explicit switch asks again. Removal affects all users and requires a separate authorization step through PolicyKit after the installed AppImage starts. It removes only the `pax` package. If you keep both, the menu opens the AppImage and the system command still runs the packaged version. You can revisit removal in Settings.

From the installed app, use **Settings → System → Installation** to locate the file, repair its desktop entry or uninstall. Uninstall keeps account data and edited launchers. If the system package is still installed, removing the AppImage launcher makes its system counterpart visible again. Dock pins for `pax.desktop` can then open the system version. A repair replaces the displayed entry, so save any custom edits first.

## Linux media dependencies

On Debian-based Linux, install the Pax `.deb` with APT (for example, `sudo apt install ./pax_0.1.0_arm64.deb`) so it resolves the GStreamer dependencies. When running Pax from source, use `npm run setup:linux-media` before `npm start`. The setup command reads the same dependency list and uses APT to install missing packages. Restart Pax if it was already running.

## Room and space invitations

**Invite people → Email** uses Matrix third-party invitations. Pax checks the active account's identity-service preference and the homeserver's Matrix discovery information. If the identity service publishes terms, Pax asks the sender to review them before sending. The identity service handles delivery and controls where its emails open.

**Invite people → Room link** can copy a Matrix permalink or a `pax:` link. The Pax link opens the installed app in clients that support custom links. **Share by email** opens a draft with both links. Recipients sign in on their own homeserver and can join if the room's access settings allow it. Invite-only rooms require a Matrix invitation. Rooms that allow requests to join can receive them from Pax.

Verified HTTPS links that open an installed app require a domain associated with the app. The Pax link uses the native URL scheme and works independently of the recipient's homeserver.

## Room encryption

In **Add a Room → Create**, choose private access and a members-only history setting, then select **End-to-end encryption**. The button changes to **Create Encrypted Room**. This works for standalone rooms and rooms inside a space. Choosing **Public** switches encryption off for creation.

For an existing room, open **Room Settings → General → Enable encryption**. Pax checks your room permissions and asks for confirmation. This change is permanent and applies to new messages and files. It leaves earlier history, the room name, topic, and join rules unchanged. A public room stays public. If a bot participates, check that it supports encryption first.

## Verify someone’s encryption identity

Pax shares room keys only with devices signed by their owner’s Matrix encryption identity. You can send encrypted messages without manually verifying every contact. Anyone without a signed device will need to set up encryption or verify a device to receive new keys. For your own account, open **Settings → Encryption** to set up encryption, verify this device or restore your keys.

Pax no longer automatically requests missing room keys from other devices or forwards keys in response to those requests. To recover older messages, use encrypted backup or import a history backup file. Devices that already received a key can still read messages encrypted with it.

To verify a contact, open their profile and choose **Verify**, or select the shield in an encrypted direct chat. Check the full Matrix ID. In person or over a trusted call, ask them to read **Settings → Encryption → Your fingerprint** from their own device. Compare every character with **Their fingerprint**. If they match, tick the checkbox and choose **Verify identity**. For mutual verification, switch roles and repeat. Never share a recovery key for this comparison.

Encrypted chats show a warning when a member’s known identity changes. If you previously verified that member, Pax pauses encrypted sends until you verify their new identity. Choose **Review** to check their current fingerprint. If the fingerprint differs or you cannot confirm the change, close the dialog and avoid sharing sensitive information. Closing the dialog leaves the warning in place.

## Server notices and room announcements

Pax only shows **Server notice** messages in the room your homeserver designates for your account. Active notices appear in a separate banner above the conversation. Select a notice to jump to it. Ordinary pins and bot messages still work as usual.

In a group room, select the **megaphone** in the header to post a **Room announcement** of up to 4,000 characters. Room creators, administrators and moderators who can send messages have this option. **Pin this announcement** and **Notify everyone with @room** each require the corresponding room permission. Both start unchecked.

Pax checks the sender's room permissions at the time of the post before showing a role badge. An edited announcement or one whose permissions can't be verified appears as a regular message. Other Matrix clients can read the announcement as ordinary text.

## Read receipts

Small avatars under a message show who has publicly marked the conversation as read up to that point. Hover to see names or select the avatars to open the full list. Thread receipts appear inside the relevant thread.

In **Settings → Notifications → Read receipts**, **Show other people’s read receipts** is on by default. **Send read receipts to others** is off by default. Turning either option on or off leaves the other unchanged. Private read receipts still sync across your own devices.

## Room threads

Open a message's three-dot menu and choose **Start thread**. Send the first reply to create the thread. Select the reply count under a message or choose **Open thread** to continue the discussion. The regular **Reply** button keeps replies in the main conversation, except on RSS articles.

Reading to the bottom of a room clears the main conversation. The speech bubble beside the room name counts threads with unread replies. Select the bubble in the room header to open an unread thread, even if the original message has scrolled out of view. Reading to the bottom of that thread clears its indicator. To clear the conversation and all its threads together, right-click the room and choose **Mark room as read**.

Native Matrix threads use separate read receipts and respect your public receipt setting. Pax also groups ordinary replies to articles into threads. For those replies, Pax remembers which ones you have read on this device.

## Media previews

In **Settings → Privacy & Media**, choose **Always**, **Private rooms only**, or **Never** under **Automatically show media**. Private rooms require an invitation, approval or membership in another room. Encryption alone does not make a room private. **Show room invitation avatars** controls room icons and direct chat invitation avatars separately. Both settings default to on.

Open **Room Settings → Media previews** to choose a different policy for one room. **Use global setting** clears that override and follows future changes to your global preference. These settings sync through your Matrix account and affect only you.

Custom Matrix emoji appear inline at the surrounding text size. Select an emoji to hide it or select its text label to show it. When media previews are disabled, Pax shows the label first.

When you show or hide a preview, Pax remembers that choice for your account on this device after restart. It applies only to that item in that message, even if someone posts the same file or link again.

In encrypted rooms, external images and link previews still require a fresh click after restart. Pax also waits for confirmation that a room is unencrypted before automatically loading external previews.

## Unavailable encrypted messages

Encrypted events that cannot currently be decrypted remain in the timeline as **Message unavailable on this device**, with their sender and timestamp. Opening a chat with such messages shows a notice rather than silently hiding a reply.

- **Clear notification** sends a private Matrix read receipt through the newest observed server event, independently of decryption. It clears the room, sidebar and tray counts without publishing a read receipt. The placeholders remain, and new incoming messages still notify normally. Jump to recent first if viewing older history.
- **Try recovery** opens the existing encryption recovery controls. Restored keys replace the placeholders with readable content.
- **Ignore** hides the warning for that conversation on this device, including after reopening it or restarting Pax. It does not clear notifications or remove message placeholders.
- Selecting a room with a red badge clears its notification, including when the room is already open. When threads are unread, opening the room leaves them unread. Right-click a room and choose **Mark room as read** to clear everything. Tapping an Android message notification opens the originating room at that message.

Unacknowledged unavailable incoming messages block automatic read receipts. A timeline containing unavailable messages uses private receipts even when public receipts are enabled. Acknowledged event IDs are stored in private room account data and survive reopening the chat or using another installation. No message contents or encryption keys are stored in that record.

Validation: `npm run test:unavailable-messages` and `cd src-tauri && cargo test --lib unavailable_messages`. The native integration tests cover undecrypted SDK events, private-only receipts, persistent acknowledgement, failed requests, a new message arriving while clearing is in flight, and clearing readable/unavailable/empty conversations from the room menu.

## Sign-in and registration

A nonempty `PAX_HOMESERVER` build setting selects the HTTPS client endpoint and skips the server step. Otherwise, enter a domain, a full Matrix ID or an explicit HTTPS URL. Pax uses Matrix `.well-known` discovery for domains and IDs and shows the resolved server before asking for credentials. Use **Change** to choose another server. The former `PAX_HIDE_SERVER_CONFIG` flag is no longer needed.

Pax checks the server's login flows and OAuth metadata. A password-only server opens the password form directly. SSO and OAuth use the system browser and a temporary loopback callback. OAuth requires dynamic client registration and support for native app redirects. A server can direct OAuth clients to browser authentication exclusively. Browser sessions use recovery keys or device verification and have no Pax conversion controls.

Pax usually detects your password sign-in method. If the server hides your profile or the profile has no sign-in setting, Pax checks this device for a record of Pax enrollment. If the method is still unknown, Pax asks you to choose before sending a login request. Check **Settings → Account** on a signed-in device if you're unsure.

- Choose **Pax sign-in** if your password also unlocks encrypted history. Your password stays on this device. You can try this first without triggering a Standard Matrix retry.
- Choose **Standard Matrix** if you use the password that works in other Matrix apps. Check the server address and confirm sending the password for this attempt. The server can read it even if sign-in fails. Sending a Pax password this way could expose your encrypted history.

If you shared a Standard Matrix password by mistake, change it with your homeserver. If your recovery key was also exposed, replace it under **Settings → Encryption** on a verified device. For an exposed Pax password, stay signed in on a trusted device, back up your available history and contact your server administrator. A server-side password reset can break Pax sign-in and cannot revoke access to previously copied recovery data.

The username availability endpoint can explicitly deny signup. Otherwise the homeserver decides at registration time. Pax handles registration tokens, email verification links and codes, policy acceptance and server-hosted CAPTCHA or phone challenges. A configured registration token is used only with the configured homeserver. Browser registration follows the provider's policy.

## Encrypted history and recovery

Eligible password signups default to **Pax sign-in**. The password unlocks backed-up encrypted messages on new devices. Choose a homeserver you trust, or select **Standard Matrix** to manage a separate recovery key. See [Authentication.md](Authentication.md) for the algorithm, formats, trust assumptions and migration behavior.

Pax signup needs stable custom public profile fields, private account data, password authentication, and key backup. The profile feature is detected from Matrix 1.16+ support or the explicit `uk.tcpip.msc4133.stable` capability flag, which is also advertised by Synapse versions that claim an earlier Matrix specification. No custom homeserver code is used. It requires HTTPS and uses the configured `PAX_HOMESERVER`. Account IDs are resolved using `/_matrix/key/v2/server`; if that endpoint is unavailable at the client URL, set `PAX_SERVER_NAME` in the app's build environment to the Matrix account domain (which may differ from the URL host). Builds without a configured homeserver trust the HTTPS server explicitly entered by the user. Discovery is unsigned in this first version and trusts that server.

The homeserver can assign a different username during registration. Pax shows the assigned Matrix ID for future sign-ins. Servers that change usernames need to allow Matrix password changes so Pax can finish setting up the account.

To test Pax signup with a dummy account:

1. Choose **Create account**, leave **Pax (recommended)** selected, and use a new username and a password of at least 12 characters.
2. Create the account and confirm **Settings → Encryption** shows recovery ready, without asking you to save a recovery key.
3. Exchange encrypted messages and wait for message keys to finish backing up (or use **Back up keys now**).
4. Sign out, sign back in using the same password, and open older encrypted messages. Repeat on another computer or a separate app installation, with no recovery key and with the first device offline.
5. If the account was created but setup was interrupted, sign in on that original installation with the assigned Matrix ID and the same Pax password.

To test conversion, sign into a standard Matrix dummy account and open **Settings → Account → Switch to Pax sign-in**. Enter its current Matrix password and choose a different new Pax password. No registration token or separate recovery-key ceremony is needed when the existing encryption secrets are unlocked. If Pax asks you to unlock recovery or verify the device first, do that under **Encryption**, then retry. The switch preserves the current identity, backup, SDK store, and available message keys; it cannot recover keys already lost. Test older encrypted messages, sign out/in with the new password, and repeat on a separate installation. If interrupted, use **Finish switching** with the same new Pax password (and the old Matrix password if the change has not taken effect yet). After the password change takes effect, another installation can also finish using the new Pax password alone.

This version does not implement reverse conversion, Pax password changes, credential/emergency exports, importing superseded recovery snapshots, or signed discovery. The memorable Pax password does not work in other Matrix clients. A server-side password reset does not recover the encrypted history. These are testing-stage accounts pending cryptographic review and device benchmarking.

The instructions below apply to **standard Matrix** accounts.

Pax uses the Matrix Rust SDK for encrypted key backup, recovery, and verification of your own devices. Open **Settings → Encryption** to set up recovery, restore with an existing recovery key or passphrase, verify another device using emojis or numbers, and check backup progress. Recovery setup is also offered after signing in.

If recovery was never configured but setup asks you to verify another device, the account can still have an existing encryption identity or an automatically created message backup. When no device has those secrets, choose **Settings → Encryption → Set up recovery from this device**. The confirmation explains that missing verification keys require a new identity and that only history this device can decrypt will be protected. Enter the current Matrix password, save the resulting recovery key, and then test the switch to Pax sign-in. Older backup versions and their encrypted contents are retained; this action cannot unlock them. If interrupted, choose **Finish recovery setup on this device**. This option is explicit, applies to standard accounts without configured Secret Storage, and never runs automatically during login or conversion.

Save the recovery key outside Pax. Your account password alone does not unlock encrypted history on a new installation. Keys are backed up while Pax is running; historical keys are downloaded as you read conversations. Recovery setup preserves existing backups and identities. Creating a replacement recovery key requires a separate explicit action.

Pax renews access automatically when the homeserver provides a refresh token. If the server requests reauthentication for the same device, signing in again reuses its local encryption store. Revocation or sign-out clears that device's local session. Sign-out checks recovery and attempts to finish pending uploads before asking the homeserver to revoke the device.

If you do not have a recovery key or account recovery cannot be unlocked, open **Settings → Encryption → Back up available history → Back up this device’s history**. Choose and confirm a backup file password of at least 12 characters. Pax saves an encrypted `pax-history-….txt` file to **Downloads** and shows how many message keys it contains. Move a copy somewhere safe and keep its password in your password manager. Both the file and its password are needed to restore it. This option is available for standard Matrix and Pax accounts even when the server recovery-status check fails.

On another installation, sign in to the same account, open **Settings → Encryption → Restore from backup file**, select the file, and enter its backup password. Pax adds the keys without resetting account verification or replacing the existing server backup. This uses the standard Matrix encrypted message-key export format and also accepts compatible exports from other Matrix apps.

File backups are snapshots of message keys present on that device. They do not include future keys, account identity secrets, message bodies, or attachments. Messages/media must still be available on the homeserver; already-lost keys cannot be recreated. Files are limited to 64 MiB, and imports reject unsupported or excessively costly key-derivation parameters. Export/import works offline once the account’s local store is open.

To validate against a homeserver:

1. On the original device, set up recovery, save the key, and choose **Back up keys now**. Check that the stored keys have finished backing up.
2. Sign in to the same account on another computer or a separate installation. Restore with the recovery key, or choose **Verify with another device** and compare the emojis or numbers on both devices.
3. Open an existing encrypted conversation and scroll through older messages. Restored keys should update the displayed history without reopening the room.
4. Restart Pax on each device and confirm the history remains readable. Repeat with a fresh installation using only the saved recovery key.

Local regression checks: `npm run build` and, from `src-tauri`, `cargo test --lib --offline`. Pax integration tests start a local loopback HTTP server and need permission to bind a port. They exercise real Secret Storage/backup encryption and restoration on a fresh device, interrupted setup, and rejection of malformed discovery and recovery records. The encryption tests also exercise key persistence, encrypted transfer to a new device, account isolation, and guards against replacing existing recovery data. These checks do not replace the homeserver test above.

## Desktop message notifications

While Pax is running, incoming messages that earn a notification or highlight badge show a banner, including keyword matches and unread messages in unmuted DMs. This also applies while the room is focused. The first sync establishes the unread baseline silently. Clicking a message banner on Windows, macOS, or a Linux desktop that supports notification actions brings Pax forward and jumps to that message. When the homeserver supplies only a room-level count, clicking the banner opens the room. The macOS `tauri dev` executable displays a clickable native panel because it runs outside an application bundle.

## Call media and encryption

Pax uses LiveKit for voice channels and group calls. For direct calls, the peer must first advertise LiveKit support. Two-party Matrix VoIP remains available with native WebRTC audio, optional camera video and the homeserver's TURN service. The member menu uses two-party Matrix VoIP to call a specific member.

### MatrixRTC on Android and desktop

For new calls Pax checks the homeserver's Matrix version and authenticated `GET /_matrix/client/v1/rtc/transports` response. The [Matrix v1.20 framework](https://spec.matrix.org/v1.20/client-server-api/#real-time-communication-matrixrtc) defines slots, sticky memberships and encryption. Pax uses the room-wide `m.call#room` application and the [MSC4195 LiveKit transport](https://github.com/matrix-org/matrix-spec-proposals/pull/4195). This transport requires an `m.livekit` entry with a secure WebSocket URL and support for `POST /_matrix/client/v1/rtc/livekit/get_token`. Pax connects to one SFU per call.

A client with permission can open a missing `m.rtc.slot`. Other members can then join by sending sticky `m.rtc.member` messages. Each join gets a fresh member ID. Pax renews the five-minute membership and schedules a delayed leave when the homeserver advertises sufficient capacity. Closing the slot ends the call. A group caller sends one notification referencing the membership event.

Pax follows an active session's protocol and keeps it during reconnection. Existing MSC3401 sessions, older direct-call peers and deployments without the new transport can still use the older state memberships, MSC4143 focus discovery, `/sfu/get` and MSC4140 delayed leave. The legacy voice service uses `<Matrix user ID>:<device ID>` identities for its snapshots and confirmed cross-device handoffs. MatrixRTC uses pseudonymous participant IDs and does not offer that handoff API.

### Encryption

In encrypted rooms Pax requires end-to-end encryption for LiveKit audio, camera video and screen sharing. Participating devices must be cross-signed. In MatrixRTC, the slot requires `m.per_member` and Megolm protects the membership. Pax sends each media key over Olm to the device that encrypted the corresponding membership. Legacy calls use Pax's membership confirmation exchange. Both paths rotate sender keys when participants change and every ten minutes. Pax ends the local call if it detects unencrypted media or cannot establish keys within 30 seconds.

In unencrypted rooms the LiveKit service can access the media. Enabling encryption invalidates a clear call slot. It must be reopened with encryption before members rejoin.

## Incoming call notifications

Windows and Linux show call alerts while Pax runs in the background. An installed Windows build uses the Windows notification center. Linux exposes Answer and Decline on desktop notification services that support actions. A bundled macOS `.app` can show the system banner even while Pax has focus. An unbundled macOS development build shows an actionable floating alert.

Android registers its FCM token with the signed-in homeserver when `PAX_PUSH_GATEWAY_URL` is set at build time. Set it to the HTTPS origin or the full `/_matrix/push/v1/notify` URL of a gateway authorized to send to that build's Firebase project. If the variable is absent, Pax skips push registration. Android retries transient registration failures and replaces old pushers when FCM rotates its token. Pax uses saved room keys to resolve encrypted calls and apply Matrix push rules to decrypted messages. When the keys are unavailable, Android can show a silent generic notification.

Android notifications show message text by default. To show “New message” on this device, turn off **Show message text in notifications** under **Settings → Notifications**. This preference also applies when Pax is closed.

The iOS CallKit integration can present calls received by a running app. To deliver calls while the app is suspended, sign the `com.carter.pax` iOS target with an APNs-enabled provisioning profile and set `PAX_IOS_VOIP_PUSH_GATEWAY_URL`. Pax registers a separate Matrix pusher with app ID `com.carter.pax.voip`. The gateway must send APNs pushes only for verified new calls, with push type `voip`, topic `com.carter.pax.voip`, and a short APNs expiration. The payload contains `callPolicyVersion: 1`, the Matrix call UUID, caller label, and absolute deadline in milliseconds in `callId`, `caller`, and `expiresAt`. Include `video: true` for a video invitation so CallKit can display the call type before the app syncs. Call-end updates use Matrix sync. An ordinary Sygnal push cannot identify a call in encrypted Matrix traffic. Waking iOS for those calls requires a notification service extension with device-side decryption and Apple’s notification-filtering entitlement, or a separate verified call-delivery service.

For this pusher Pax uses `/pax/call-policy/v1/_matrix/push/v1/notify`. A gateway implementing this route must verify that the caller and recipient are joined, that the caller can start the call under the room power levels, and that the recipient can answer. Before sending a VoIP push it must check the recipient’s current private `ca.brandxtech.pax.notification_settings` account data on their homeserver. In `calls`, combine `global`, `rooms[roomId]` and `users[senderId]` using the most restrictive of `ring`, `silent` and `block`. Missing settings allow ringing except that public rooms default to silent when neither the room nor the caller has an explicit setting. Suppress the push for ignored users, for silent or blocked calls, or if verification fails. The gateway needs authorized access to this information on the recipient’s homeserver.

For a standard `m.call.invite`, derive the CallKit `callId` with UUIDv5 in the OID namespace. The UTF-8 input is `matrix-voip`, a NUL byte, the room ID, a NUL byte, then the event's `content.call_id`. For a targeted invite, deliver the alert only to the account in `content.invitee`. For a group ring, verify the referenced caller membership and the recipient in `m.mentions.user_ids`. Derive its UUID the same way using `matrix-rtc`, a NUL byte, the room ID, a NUL byte, and the notification’s Matrix event ID. These IDs link system call actions to the invitation received through sync.

### App icon badges

While Pax is running on desktop or iOS, the icon badge follows the unread notification count from Matrix sync. Linux needs a dock that supports Unity LauncherEntry updates and associates Pax with `pax.desktop`. On Android, launcher badges follow active notifications and the device’s badge settings.

To update the iOS badge while Pax is suspended, set `PAX_IOS_BADGE_PUSH_GATEWAY_URL` for a gateway that accepts the `com.carter.pax.badge` Matrix pusher. Pax registers a regular APNs token for this pusher with `event_id_only` format. For both event pushes and count-only updates, send `{"aps":{"badge":<notification.counts.unread>}}` to that token using APNs push type `alert` and topic `com.carter.pax`. Forward zero to clear the badge and skip payloads that omit the count. This badge route uses the standard APNs token and runs alongside the VoIP gateway.
