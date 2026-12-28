# Pax Makepad migration plan

**Status** · Proposed. The first deliverable is an isolated Windows prototype. The current Tauri and React application remains the shipping build while we validate the design.

## Direction

Move Pax from the outside in. Makepad owns the application window and layout. The existing React app initially fills one child webview. As each region moves to Makepad, that rectangle shrinks. A user should be able to keep using Pax throughout the migration with the same appearance, shortcuts, settings and Matrix behavior.

| Milestone | Makepad owns | Remaining React surface |
| --- | --- | --- |
| Window | Window, sizing, focus coordination | Entire client area |
| Overlays | Shared dialogs, menus, drawers and overlay placement | Main layout and remaining in-panel controls |
| Navigation | Space rail, then room list, then member list | Center column |
| Conversation | Header, timeline and media previews | Composer and any remaining full-page routes |
| Native app | All ordinary Pax UI and navigation | None |

The end goal is normal startup, sync, chat and media browsing without a persistent browser engine. Keep a webview available on demand for features that require one, especially inline YouTube playback. A tenfold RAM reduction is an aspiration. Measure the result before committing to a full rewrite.

## 0. Establish a baseline and a way back

- [ ] Keep the existing startup and release paths intact. Give the prototype a separate entry point, test profile and synthetic conversations. Never open the same live Matrix store from both hosts.
- [ ] Capture reference screenshots, keyboard flows and performance measurements in the current release build. Include light and dark themes, compact and wide layouts, and multiple display scales.
- [ ] Inventory window, plugin, command and event dependencies before changing hosts. Start with [Tauri setup](src-tauri/src/setup.rs), [application startup](src-tauri/src/lib.rs), [App](src/App.tsx) and [MainLayout](src/layouts/MainLayout.tsx).
- [ ] Keep each supported migration stage selectable at startup during development. Roll back to the previous complete layout or the original Tauri build. Avoid maintaining arbitrary combinations of panels or two active copies of a feature.

## 1. Prove the Makepad window can host Pax

Start on Windows. Test [Wry child webviews](https://docs.rs/wry/latest/wry/struct.WebViewBuilder.html#method.build_as_child) inside a real Makepad window. This integration is unproven. Makepad must drive the window event loop, and WebView2 must receive its UI-thread messages without a competing loop or blocking calls.

1. Create the Makepad window and host a single child webview. Test a small local page first, then load Pax's production React assets with fixture data.
2. **Use the Makepad window size from the first embedded render.** Provide the full usable client width and height in logical units, display scale and child bounds before React mounts. Update them together on resize, maximize, restore and monitor changes.
3. Change [useIsMobile](src/hooks/useIsMobile.ts) and app-wide layout decisions in [MainLayout](src/layouts/MainLayout.tsx) to use the host width. Keep the browser fallback for the original build. Audit CSS breakpoints too. A menu confined to the webview still needs its local viewport for clipping.
4. Use a temporary native strip to shrink the child and exchange a real selection and acknowledgement with React. Test keyboard focus, text input including IME, shortcuts, scrolling, drag and drop, and repeated child creation and destruction.
5. Test a native popup spanning the child boundary **before** choosing an overlay implementation. Verify drawing order, hit testing, dismissal and focus restoration. A native child window may cover content drawn behind it.
6. Benchmark a small standalone Makepad timeline against the same React timeline fixtures, with identical images, viewport and scrolling. Run each renderer in isolation. Use the measured memory and responsiveness differences to decide whether to invest in the full migration.

**Proceed when** resizing only the child never switches Pax into compact mode, resizing the full window still does, the popup crosses the boundary correctly, and repeated teardown releases the child and its listeners. Record any platform-specific code required. If hosting fails, keep shipping the original build and evaluate the native timeline independently before expanding the integration.

## 2. Preserve Tauri behavior before changing ownership

Start this work alongside the prototype. **Move each dependency before the first step that removes its current provider.** A plain Wry child does not automatically inherit Tauri's command bridge, plugins or asset handling. Fixture data can prove window mechanics. A signed-in build needs the real services below.

| Area | Required behavior before switching |
| --- | --- |
| Window and lifecycle | Single instance, tray show and quit, close preferences and confirmation, minimize, restore, focus, badges, hidden-window memory policy and clean shutdown |
| Notifications and links | Incoming calls, notification clicks and deep links reach the correct account, room and event exactly once, including cold start and tray restore |
| React access to Rust | Commands, responses, errors, event subscriptions, cancellation, file access and media protocols work for every remaining React route |
| Session and background work | Credentials, encryption, sync, unread counts, push, voice signaling and downloads survive window visibility changes and UI replacement |
| Platform services | Preserve data and cache paths, permissions, file dialogs, external links, autostart, updates, packaging and restart behavior |

Keep existing Tauri handlers as adapters around reusable Rust services. Call those services directly from Makepad. For React, test which Tauri facilities can remain and provide a narrow compatibility layer wherever they cannot. Keep privileged commands restricted to trusted Pax content. A third-party player must never receive the Pax bridge.

**Proceed when** the embedded app can sign in, sync, open a notification from the tray, exchange messages, handle a call, restart and sign out using a test account. Verify each affected platform service before retiring its Tauri implementation. Keep a checklist of remaining callers.

## 3. Migrate overlays before permanent panels

Start with [ModalLayer](src/components/ModalLayer.tsx), then inventory direct portals, fixed-position menus, drawers and full-window viewers. A React portal still draws inside the webview. Treat an overlay as an independently managed interaction. It need not have its own OS window.

- [ ] Establish native theme values and reusable controls from [Pax themes](src/theme/themes.ts) and [theme types](src/theme/types.ts). Compare typography, spacing, icons, colors, animation and focus indicators against the references.
- [ ] Build one native confirmation dialog and one anchored context menu. Use the placement method proven in phase 1. Convert React anchor coordinates to host coordinates once, accounting for child offset and display scale.
- [ ] Give the shell responsibility for stacking, backdrops, input blocking, keyboard navigation, Escape, outside clicks and returning focus to the opener. Test nested dialogs and screen-reader behavior.
- [ ] Move app-wide dialogs, sidebar menus, drawers and the media viewer before shrinking the webview permanently. Keep a panel-local popover with its owner only if it can stay entirely inside the panel.

**Proceed when** overlays opened from either UI can cover the intended area without clipping, click-through, duplicate actions or lost typing focus. Test the quit prompt, settings, a space menu, a narrow-window drawer and an image viewer.

## 4. Move navigation one region at a time

Give each shared value one owner. Move active space, per-space room selection, navigation targets, sidebar widths and shared preferences into Rust as the first native consumer needs them. Reuse existing Matrix and cache services. Keep transient input and hover state local to the control.

For example, a native space click sends a selection request to Rust. Rust resolves the remembered room and publishes one update to both interfaces. A notification uses the same path. A recreated React view receives a current snapshot and subsequent changes without replaying old clicks.

1. **Space rail** — preserve ordering, cached icons on startup, unread badges, selection and context menus.
2. **Room sidebar** — preserve resizing, DMs, invitations, unread and mute state, voice activity and compact navigation.
3. **Member sidebar** — preserve presence, roles, profiles, moderation and drawers.
4. **Remaining routes** — migrate login, recovery, discovery, space home, invitations, settings and voice screens. Keep full-page React routes available until their replacements pass the same flows.

After each move, remove the corresponding React rendering and subscriptions in that layout. Verify the selected room, draft, scroll position and active call survive navigation. Keep the remaining web content in a single rectangle.

## 5. Replace the conversation and retire the persistent webview

- [ ] Migrate the header and variable-height timeline. Preserve pagination anchors, replies, threads, edits, reactions, search, selection, read receipts and notification jumps.
- [ ] Reserve image frames from metadata before decoding. Reuse Rust preview sizing, bounded downloads and cancellation. Budget decoded images and GPU textures, release offscreen resources and verify that loading media causes no scroll jumps.
- [ ] Preserve RSS and YouTube thumbnails, titles and author names. Create the isolated player on Play, verify one-click playback, and release it when finished or dismissed. Test inline audio, video, calls and screen sharing separately.
- [ ] Move the composer last. Check rich text, mentions, emoji, clipboard images, attachments, drafts, undo, shortcuts and IME composition.
- [ ] Audit background listeners in [App](src/App.tsx) and [MainLayout](src/layouts/MainLayout.tsx). With the React surface destroyed, verify sync, notifications, calls and downloads continue. Remove unused compatibility code only after the last consumer has moved.

## Measurement and rollout

Repeat the same release-build workload at each milestone. Match viewport, scale, data, cache state and idle intervals. Compare the full process tree, including browser helpers. Adapt the Windows profiler's process and window detection for the prototype before trusting its totals.

| Workload | Record |
| --- | --- |
| Signed-in startup, visible idle, minimize and restore | Time to usable UI, private resident MiB, private commit MiB and CPU |
| Scroll the same 20 rooms with 24 photos each, then return to text for 30 seconds | Peak and retained memory, GPU usage, frame times and scroll displacement |
| Open previews, play and dismiss video, repeat | Player process lifetime, first-click success and memory recovery |
| Switch rooms, open menus and type during sync | Input latency, missed frames, focus and draft preservation |

Record GPU memory separately from process commit. Compare changes against the current Pax release and the previous milestone. Running both renderers may temporarily increase RAM. Check the native-only timeline and the fully native app separately to isolate the benefit of removing the persistent webview.

Keep Windows, macOS, Linux including Wayland, and mobile rollout decisions independent. Validate hosting, overlays, input, accessibility, lifecycle and packaging on each target before changing its default. Keep the existing build available where the new host has not passed those checks.
