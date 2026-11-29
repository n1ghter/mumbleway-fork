# Upstream state (generated, do not edit)

| PR | state | merge | head | branch | title |
|---|---|---|---|---|---|
| #61 | open | unstable | 967a0e7 | `docs/align-docs-licences-lockfiles` | docs: align docs and licences with code, drop unused aes-gcm |
| #60 | open | unstable | 2eeb8f7 | `fix/mute-lookahead` | fix(audio): keep audio captured under mute out of the look-ahead |
| #55 | open | unstable | 583786c | `claude/project-thread-op3td3` | Keep the client identity instead of losing it to a bad write |
| #53 | open | clean | 079276b | `fix/ios-resume-session-rebuilt` | fix(ios): mark sessionRebuilt on audio interruption resume |
| #52 | open | unstable | 06d986d | `fix/android-scoped-mediasession` | fix(android): scope MediaSession lifecycle to active calls |
| #51 | open | unstable | 6944365 | `fix/paydown-speech-gated-refill` | fix(audio): gate Paydown debt repayment and refill on speech |
| #50 | open | unstable | 4b5c8ca | `fix/session-abort-sync-and-talking-timeout` | fix(session): abort connect promptly and expire talking indicators |
| #49 | open | unstable | 4e342a0 | `docs/fix-drift-licences-and-release-gate` | docs(ci): align FEC/latency/privacy/licences, drop .rej files & stage partial releases |
| #48 | open | unstable | 41b633f | `fix/secure-password-storage` | fix(security): store secrets in Android Keystore, Apple Keychain & Windows DPAPI |
| #47 | open | unstable | 3d39c64 | `chore/remove-unused-tflite` | chore(app): remove unused TFLite / YAMNet plugin, binaries, and build workarounds |
| #46 | open | unstable | 5072abd | `feat/desktop-global-hotkey` | feat(app): add opt-in global hotkeys for Windows and macOS |
| #44 | merged |  | 08bfcdb | `fix/audio-paydown-rt-cpal` | fix(audio): reuse dehiss scratch buffers, drop idle preview & sync cpal docs |
| #43 | merged |  | 1817008 | `fix/crypto-varint-net-hardening` | fix(core): harden OCB2 replay history, ResyncGuard, varints, UDP pings & proxy URLs |
| #42 | open | unstable | 0d58e4b | `fix/jitter-catchup-and-finished` | fix(audio): keep overlapping speech intact during jitter catch-up and reset finished state across utterances |
| #38 | merged |  | e44c8c6 | `claude/project-thread-8u68tw-overlay-nag` | Ask for the overlay permission at most once at launch |
| #36 | open | unstable | b470128 | `claude/project-thread-dechr1` | Add an Auto voice bitrate and a fixed-rate slider to Settings |
| #33 | merged |  | 875af73 | `claude/project-thread-kv4q76-nick-hint` | feat(app): say when the suggested username was made up |
| #31 | merged |  | 6301bb8 | `claude/project-thread-kv4q76-short-build-dir` | fix(windows): build the Rust library from a short target dir |
| #30 | open | unstable | 0f1a687 | `claude/project-thread-js27gt` | Pin Rust and every action, and let Dependabot move them |
| #29 | open | unstable | 239fcfb | `claude/project-thread-jly6v3-remote-unmute` | Tighten remote unmute: off by default, muter may undo for 10 min |
| #22 | open | clean | a78079c | `claude/project-thread-5vllz9` | Let a desktop save the server QR code and copy the invite link |
| #19 | open | unstable | fb3eeb3 | `fix/bt-headset-reclaim` | Put the call back on a Bluetooth headset that comes back |
| #16 | closed |  | 27f843b | `claude/project-thread-s7z5ty-network` | Let a returning network cut the reconnect backoff short (#6, core half) |
| #15 | merged |  | 41eea18 | `claude/project-thread-s7z5ty-reader` | Abort the control reader when a connection ends, and enable TCP keepalive (#10) |
| #14 | open | unstable | 3e6eeed | `claude/project-thread-s7z5ty-udp` | Answer the server's crypt resync and get UDP back after a socket error (#4, #3) |

Closed/merged: #13, #17, #45

## New comments since previous snapshot

### #14 review COMMENTED by zavitax at 2026-11-27T22:34:10Z

Recovering UDP without dropping the control connection and answering the server's nonce request are both worth fixing. Please cover late cipher setup before merging, and retest UDP loss/rebind on an actual Mumble server. #43 overlaps this PR in `net/voice.rs`; reconcile and rerun both suites after the first one lands.

### #14 inline core/src/session/mod.rs:809 by zavitax at 2026-11-27T22:34:10Z

If the peer address is known but `CryptSetup` wasn't received by `ServerSync`, the initial bind skips UDP and never arms `udp_retry`. A complete `CryptSetup` arriving in this loop stores a cipher, but the health tick still won't open a socket. Please arm an initial probe when a usable cipher becomes available and there is no voice socket, and cover `ServerSync` followed by `CryptSetup`.

### #14 inline core/src/session/mod.rs:809 by zavitax at 2026-11-28T19:43:39Z

Thanks, the late `CryptSetup` with a known UDP peer now schedules a bind. One follow-up: `apply_pending_cipher` also arms when `voice_peer` is `None` (for example, an explicitly tunneled proxy). The retry's `(voice_peer, state.crypt.take())` eagerly takes and drops the cipher in that case, so a later server nonce request goes unanswered. Please schedule only with a peer and only take the cipher once a peer is available. Add a TCP-only test that keeps the cipher through a health tick. This also needs a rebase preserving #13 and #15.

### #15 review COMMENTED by zavitax at 2026-11-27T22:34:12Z

The abort-on-drop guard fixes the ownerless reader without changing the app's reconnect timeout. Keepalive is best-effort. Please regenerate `app/rust/Cargo.lock` too: the dependency edge from `mumbleway-core` to `socket2` is updated only in the core lockfile. This guard should land before #50 and be retained when that PR moves the reader.

### #16 review COMMENTED by zavitax at 2026-11-27T22:34:13Z

A network-return hint is useful, and the debounce/cooldown are good safeguards. Please verify the motivating Android scenario with the app backgrounded and the screen locked, not just while Flutter is foregrounded.

### #16 inline app/lib/services/network_watch.dart:61 by zavitax at 2026-11-27T22:34:13Z

`connectivity_plus` documents that Android 8+ apps don't receive connectivity changes while in the background. This listener alone doesn't establish the claimed tunnel-exit improvement while the rider is looking at navigation or has the screen off. Please test that case with the call foreground service running. If the stream doesn't fire, use a service-level Android network callback or scope the fix to the foreground and recheck connectivity on resume.

### #16 comment  by zavitax at 2026-11-28T16:14:15Z

I'm closing this one, since it opens the door to another more serious issue: mumble servers can treat reconnection attempts spaced less than 10 seconds apart as hammering, and ban the connection for a relatively long period from an IP address.

10 seconds retry cooldown is a small price to pay to avoid being banned for 60.

### #19 review COMMENTED by zavitax at 2026-11-27T22:34:15Z

The headset falling back to the phone speaker is a real rider-reported problem. The earlier M54 result is useful, but it predates the latest routing changes. Before merging, please confirm the current head recovers both input and output after recharge and server reconnect, including the delayed-SCO path, and that a pending reclaim doesn't switch the route after capture stops. Exercise the pre-31 path as well if hardware is available.

### #22 review COMMENTED by zavitax at 2026-11-27T22:34:16Z

Saving and copying an invite solve a real desktop limitation. Please make Save as work in the signed/sandboxed macOS build and ensure a pending share can't send a different invite.

### #22 inline app/lib/screens/server_qr_screen.dart:464 by zavitax at 2026-11-27T22:34:16Z

Both macOS runner configurations are sandboxed and neither declares `com.apple.security.files.user-selected.read-write`, which `file_selector` requires for saving to user-selected locations. Please add the entitlement and verify saving outside the container with the signed release (not just the PNG renderer).

### #22 inline app/lib/screens/server_qr_screen.dart:144 by zavitax at 2026-11-27T22:34:16Z

The delayed Windows share target reads the path after this method returns. The next share can overwrite or delete that same path while the first target is still reading it. Two channels on the same server already collide because the filename only reflects the server name. Use a unique per-share path (with the friendly basename inside it) and age out old temp files later.

### #22 inline app/lib/screens/server_qr_screen.dart:464 by zavitax at 2026-11-28T19:43:39Z

Verified the entitlement is now present in both configurations. That resolves the code finding. I'd put this in the next batch after saving outside the sandbox with the signed macOS build (including a no-extension filename) and green CI.

### #22 inline app/lib/screens/server_qr_screen.dart:144 by zavitax at 2026-11-28T19:43:41Z

The per-share directory and expiry address the overwritten-file race; the focused QR tests passed locally. Please keep the final Windows smoke test to two quick shares of different channels on the same server, checking the target gets the corresponding image for each.

### #29 review COMMENTED by zavitax at 2026-11-27T22:34:17Z

Defaulting broad remote unmute to off is worthwhile. The narrow undo still reopens the microphone, so please make the decision and state change atomic relative to a local mute and test that local intent always wins.

### #29 inline app/rust/src/api/mumbleway.rs:1421 by zavitax at 2026-11-27T22:34:18Z

The guard is unlocked after `decide`, before the actual `cue_shared.set_muted(mute)`. The local FFI mute path also updates the guard and microphone separately. Please serialize both paths so an already-authorized remote undo can't be applied after the rider's own mute, and cover the interleaving. Also avoid temporarily clearing the engine mute just to revoke an undo while pocket mode still requires capture to stay muted; a separate revocation call would not change transmit state.

### #29 inline app/rust/src/api/mumbleway.rs:1421 by zavitax at 2026-11-28T19:43:39Z

Agreed: the shared lock now covers decision and application, and the race test checks the right outcome. Please keep this out of the merge queue until the separate FFI revocation path replaces the temporary engine unmute in pocket mode and the branch is rebased. Local undo revocation should never change whether audio can go out.

### #30 review COMMENTED by zavitax at 2026-11-27T22:34:19Z

Pinning Rust and actions solves a real reproducibility/supply-chain problem. Please land #31 first or resolve the `builder.dart` overlap together, then show a clean Windows build with the pinned toolchain. There are also conflicts with #49 in `publish.yml`; preserve the action SHAs and artifact/release semantics when rebasing. The fork result is useful, but the store paths need a non-publishing validation of action resolution and workflow logic.

### #30 comment  by zavitax at 2026-11-28T19:43:42Z

#31 is merged and its long-path Windows package and bundled Rust DLL were verified. Please rebase this onto current `main`, preserving the manifest working directory and the short target path. I'd stage the pinning build on all platforms and validate the publisher workflow without submitting to a store; coordinate any `publish.yml` changes with #49.

### #31 review COMMENTED by zavitax at 2026-11-27T22:34:10Z

The short Cargo target directory directly addresses the documented cl.exe/CMake failure. Good low-risk candidate once a clean Windows build from a long checkout path verifies the DLL is copied/bundled correctly. Please land before #30 or coordinate the overlapping `builder.dart` change so Cargo keeps its manifest-directory working directory.

### #33 review COMMENTED by zavitax at 2026-11-27T22:34:11Z

Explaining the fallback name is useful, and moving the inherited-state lookup out of `initState` makes sense. The following is a small accuracy issue, not an app-operation blocker.

### #33 inline app/lib/screens/add_server_screen.dart:359 by zavitax at 2026-11-27T22:34:11Z

This tests whether a name *could* have been generated, not where the current value actually came from. A typed, prefilled, or real OS username matching the word pair still gets described as made up. Could the suggestion carry its source and show the hint only while that fallback is the active suggestion? Add a typed/prefilled dictionary-pair case.

### #36 review COMMENTED by zavitax at 2026-11-27T22:34:13Z

A bitrate control solves a real limitation. Land #17 first. I wouldn't switch all riders to Auto on the current evidence: please address the multi-link cases below and measure Auto on an actual ride or controlled lossy link, including TCP fallback, before making it the default.

### #36 inline core/src/audio/adaptive.rs:176 by zavitax at 2026-11-27T22:34:13Z

Taking the maximum before classifying loss breaks 'worst actionable link wins': an outage report at or above 50% can hide a different server with 15% loss that should trigger a step down. Please classify per link before combining (or retain separate outage and congestion signals), and test overlapping outage/moderate-congestion reports.

### #36 inline core/src/audio/adaptive.rs:458 by zavitax at 2026-11-27T22:34:13Z

One clean sample starts this clock; after a long silent/no-telemetry interval, the next clean sample can raise the rate immediately. That isn't 30 seconds of fresh clean observations. Expire the clean run on a gap longer than the evidence window and test two clean samples separated by a long pause.

### #36 inline core/src/audio/adaptive.rs:176 by zavitax at 2026-11-28T19:43:42Z

Confirmed that an outage no longer masks actionable congestion on another server. Keeping Balanced as the default also resolves the rollout concern. I found a separate race: `report_link` and `set_bitrate_mode` each release the mode lock before publishing `preferred_bitrate_bps`. An Auto update can therefore overwrite a just-selected Fixed rate and stay in force until another setting change. Please serialize publishing with the mode update and test the interleaving.

### #36 inline core/src/audio/adaptive.rs:458 by zavitax at 2026-11-28T19:45:52Z

The freshness reset and test cover the long-pause case I reported. For Auto, I'd still verify a controlled lossy link and TCP fallback before merging; it should remain opt-in.

### #38 review COMMENTED by zavitax at 2026-11-27T22:34:15Z

Stopping the launch permission nag is a real usability fix, and keeping the foreground service separate is right. Please keep a clear settings path to grant the permission after dismissing the one-time prompt.

### #38 inline app/lib/screens/settings_screen.dart:1527 by zavitax at 2026-11-27T22:34:15Z

With the default preference on but permission denied, the switch now looks enabled and its next tap disables the feature rather than opening Android settings. The rider has to toggle it off and then on to get the requested grant. Keep showing the stored preference if desired, but expose a separate permission action/status and test the denied-launch -> Settings recovery path.

### #42 review COMMENTED by zavitax at 2026-11-27T22:34:16Z

The overlapping-speech dropout and stale-terminator problems are real. Keep the PCM buffering fix, but please cover reset-to-zero senders with back-to-back bursts before merging. #44 also overlaps the test area in `engine.rs`.

### #42 inline core/src/audio/jitter.rs:412 by zavitax at 2026-11-27T22:34:16Z

A sender can start its next burst at sequence 0 while the prior terminator is still queued (for example, a quick PTT re-key inside the receive buffer). With the prior terminator present and a small backward sequence gap, this branch drops the new opening packets as late; the reset-to-zero special case only runs after the terminator drains. Please test that overlap and preserve the new burst without discarding the previous tail.

### #42 inline core/src/audio/jitter.rs:412 by zavitax at 2026-11-28T19:44:10Z

The new queue handles a zero re-key after the old burst has started. Please also test both bursts arriving before the first `pop`: `next_seq` is still `None`, so `behind` is false and inserting the new sequence 0 overwrites the old pending sequence 0. This is plausible while filling the receive buffer. Verify both bursts survive that case, then rebase on #44 and rerun the overlapping-speech tests.

### #43 review COMMENTED by zavitax at 2026-11-27T22:34:18Z

The varint, proxy, and malformed-ping fixes are useful independent hardening. Please split out or fix the replay-history reset, review against upstream expectations, and coordinate the `voice.rs` overlap with #14 before merging the bundle.

### #43 inline core/src/crypto/ocb2.rs:134 by zavitax at 2026-11-27T22:34:18Z

Changing the receive nonce doesn't change the key. Clearing all history on every nonce resync discards the replay protections for recently accepted packets still inside the receiver's reorder window. The new test records just the current slot and doesn't cover that invariant. Please preserve accepted-packet history for the active reorder window on a same-key resync, and add a regression test that replay rejection survives it.

### #43 inline core/src/crypto/ocb2.rs:134 by zavitax at 2026-11-28T19:44:10Z

Confirmed the same-key resync now retains history. The new test covers both rejecting a previously accepted packet and accepting an unseen late one only once, and all 65 focused crypto, voice, profile and varint tests passed locally against current main. This resolves my blocker. I'd put #43 ahead of #14 and have #14 rebase its overlapping UDP work afterward.

### #44 review COMMENTED by zavitax at 2026-11-27T22:34:20Z

The scratch-buffer reuse is a straightforward real-time win, and retiring the idle preview worker fixes retained resources. No functional blocker found. Please exercise pause/resume and seeking around the idle boundary and keep the test additions when resolving the overlap with #42.

### #46 review COMMENTED by zavitax at 2026-11-27T22:34:10Z

Desktop background PTT is useful, but failed registration must be visible and a held hotkey must reliably release. Please test on both real desktop platforms; the Dart method-channel tests can't validate native hotkey lifetimes.

### #46 inline app/macos/Runner/MainFlutterWindow.swift:276 by zavitax at 2026-11-27T22:34:10Z

Reapplying the set unregisters every Carbon hotkey and clears the held IDs, but only sends key-up for held specs absent from the next set. If an unchanged PTT chord is held while another binding is edited/reloaded, there may be no release for the old registration (and re-registration may fail). Keep unchanged registrations or explicitly release all held keys before replacing them, and test this while the app is unfocused.

### #46 inline app/windows/runner/flutter_window.cpp:478 by zavitax at 2026-11-27T22:34:10Z

A reserved or already-registered shortcut is silently dropped, while Flutter still displays Global as enabled. Please return registration status per binding and report the conflict/unsupported key in Settings. The same applies to a rejected Carbon registration.

### #46 inline app/macos/Runner/MainFlutterWindow.swift:276 by zavitax at 2026-11-28T19:44:09Z

The native synthetic key-up on re-registration is the right direction. One remaining path: Learn sets `_learner` before unregistering the global hotkeys, and `handleGlobalHotkey` returns while learning even for releases. A held global PTT chord can still miss the synthetic key-up here. Let a release clear active PTT while learning, or release the active chords before arming Learn; please test held chord -> Learn -> no transmit.

### #46 inline app/windows/runner/flutter_window.cpp:478 by zavitax at 2026-11-28T19:44:12Z

Confirmed the runners now return rejected registrations and Settings can display them. That addresses the silent-failure finding. Please verify reserved shortcuts and held PTT on both desktops after rebasing the Settings conflict.

### #47 review COMMENTED by zavitax at 2026-11-27T22:34:12Z

Confirmed the YAMNet/TFLite plugin is packaged but has no runtime loader in the current app. Removing it can shrink the app and remove a native packaging burden, but the draft is right to wait for the music-gate decision. If removal is chosen, reconcile the handover/licence docs (also touched by #49) and verify clean signed Apple and Windows packaging plus an app launch before merging.

### #48 review COMMENTED by zavitax at 2026-11-27T22:34:13Z

Moving passwords out of plaintext preferences solves a real problem. The healthy-store migration is promising, but failure recovery currently loses or resurrects user edits. Please fix before merge and test on the real platform stores as well as the mocked channel.

### #48 inline app/lib/state/app_state.dart:1465 by zavitax at 2026-11-27T22:34:13Z

If a password update fails to reach native storage, `_persist` writes the replacement to preferences and returns normally. On restart an older secure value wins here, so the successful-looking edit is lost. Failed clears have the same problem because `_pendingSecretDeletes` is in memory only. Don't acknowledge an edit until it is durable, or persist an explicit recovery state; test update and clear with a write/delete failure followed by a successful read after restart.

### #48 inline app/lib/services/server_proxy.dart:195 by zavitax at 2026-11-27T22:34:13Z

Success for one proxy deletes the entire fallback map, even when it still contains a different proxy whose migration/write failed. A successful read also gives stale secure entries priority over newer fallback edits. Reconcile by key or stop on failure and show a recoverable error; cover A failing, B succeeding, then restarting. On supported platforms, a transient store failure should not put fresh credentials in backup-eligible plaintext preferences.

### #48 inline app/lib/services/server_proxy.dart:195 by zavitax at 2026-11-28T19:44:41Z

Per-key reconciliation fixes the unrelated-write loss I reported. On supported platforms I'd prefer a visible save error for a new edit that can't be secured. Preserve existing plaintext only until migration succeeds. The current fallback still writes to backup-eligible preferences, while the privacy copy promises protected storage. If retaining the fallback is a deliberate product choice, please document it accurately in both languages and test the backup behavior before merging.

### #48 inline app/lib/state/app_state.dart:1465 by zavitax at 2026-11-28T19:45:52Z

The restart behavior is materially better: a failed update is re-migrated and a failed clear now has a persistent marker. Before merging, I'd test the real platform stores too, especially startup with an inaccessible store followed by a successful restart.

### #49 review COMMENTED by zavitax at 2026-11-27T22:34:15Z

The docs corrections and honest partial-release reporting solve real problems. Please split the low-risk docs cleanup from the release-policy change, or validate the workflow with simulated outcomes (no live submission). Reconcile `publish.yml` with #30. The `aes-gcm` removal also needs the corresponding lockfile updates in both Rust crates.

### #49 inline .github/workflows/publish.yml:1593 by zavitax at 2026-11-27T22:34:15Z

The portable ZIP and MSI are independent direct downloads; the workflow uploads both before the Partner Center submission. If that late submission fails, this condition discards both already-built packages and can even block creation of a draft. Collect the direct downloads on artifact availability, separately from the MSIX submission gate. Track artifact availability separately from store submission success in the notes/counts.

### #49 inline tool/push_play_listing.mjs:174 by zavitax at 2026-11-27T22:34:15Z

An in-progress staged rollout is live for some users, but listing copy goes live for everyone. This lets the version guard pass while most users can only install the previous version, the case the guard was written for. Show staged releases in the status, but require a matching completed production release for `--commit` without `--anyway`. Please compare the exact version token, not `startsWith` (`1.2.1` also matches `1.2.10`).

### #49 inline tool/push_play_listing.mjs:174 by zavitax at 2026-11-28T19:44:42Z

Confirmed the helper uses an exact version token and requires completed production rollout. All three `node --test` cases passed locally, with no Play calls. That addresses this listing-guard finding.

### #49 inline .github/workflows/publish.yml:1593 by zavitax at 2026-11-28T19:45:52Z

Confirmed the portable ZIP and MSI no longer depend on the submission result. One remaining reporting case: a store upload can succeed and the job later fail (for example, during artifact upload), but `describe_store` reports Not submitted unless both succeed. Please report the submit step's result independently of the job and asset availability; a missing asset can still make the GitHub release a draft. Please split the independent docs/lockfile cleanup from this release workflow change.

### #50 review COMMENTED by zavitax at 2026-11-27T22:34:17Z

Prompt cancellation and clearing stuck talking indicators are both useful. Please rebase onto the chosen session fixes and retest as a unit: I found actual merges conflicting with #13, #14, #15, #16, and #29. Also align the PR description with this head: I couldn't find the advertised `handshake_queue` bound in the diff.

### #50 inline core/src/session/mod.rs:505 by zavitax at 2026-11-27T22:34:17Z

This drains the bounded command channel into an unbounded `VecDeque` during a stalled handshake, and prioritizes that drain over polling the handshake. Repeated commands remove backpressure and can delay progress. Please coalesce state updates or bound pending commands while keeping Disconnect/Shutdown interruptible. Add a test with commands arriving while a handshake is stalled.

### #50 inline core/src/session/mod.rs:505 by zavitax at 2026-11-28T19:44:40Z

Confirmed the pending queue is now capped and state commands are coalesced. On the rebase, preserve #13's outgoing audio drain and #15's abort-on-drop reader guard: this head still starts the old reader. I'd land the selected smaller session fixes first, then test cancellation and reconnect against their combined behavior.

### #51 review COMMENTED by zavitax at 2026-11-27T22:34:19Z

Keeping the look-ahead available for later utterances is a plausible improvement, but the gain needs real-clip evidence against the existing onset/latency tradeoff. Please fix the mute boundary before considering merge.

### #51 inline core/src/audio/engine.rs:4257 by zavitax at 2026-11-27T22:34:19Z

While muted, this still pushes the real mic block into the delay ring (and refills it toward 240 ms). `allowed = false` only blocks the current output. If the rider speaks through unmute, the newly open gate can emit samples captured before unmute. Don't put muted samples into the transmit look-ahead, and clear or mark pending audio across the mute boundary. Please test distinguishable samples before/during/after mute at the engine output, not only Paydown's held sample count.

### #51 inline core/src/audio/engine.rs:4257 by zavitax at 2026-11-28T19:44:43Z

Confirmed muted blocks no longer enter the look-ahead and unmute starts with fresh audio. Please keep the end-to-end mute boundary test when integrating. I'd split that privacy fix from the refill policy so the latter can wait for a real-clip before/after measurement of onset recovery and added delay.

### #52 review COMMENTED by zavitax at 2026-11-27T22:34:21Z

Releasing Android media-button ownership when a call ends is a real issue. Please preserve explicit idle learning, but don't leave an idle app with a saved binding ahead of the music player.

### #52 inline app/android/app/src/main/kotlin/com/mumbleway/mumbleway/OverlayService.kt:382 by zavitax at 2026-11-27T22:34:21Z

`captureMediaButtons(true)` already means *either* a binding exists *or* learning is active. With a saved media binding, `mediaListening` therefore stays true after the last disconnect, and the service continues reporting an active `STATE_PLAYING` session. Send learning separately (e.g. `callActive || learning`) and test no-call startup, learning/cancel, and last disconnect while an external player owns play/pause.

### #52 inline app/android/app/src/main/kotlin/com/mumbleway/mumbleway/OverlayService.kt:382 by zavitax at 2026-11-28T19:45:10Z

Confirmed a saved binding no longer keeps the idle MediaSession active. One lifecycle gap remains: Settings can be backed out of while Learn is active, and its dispose currently only releases audio. The singleton learner then stays armed, so the native session can keep taking play/pause while idle. Please end learning when the Settings route closes, test that it sends `learnMediaButtons(false)`, and verify handoff to the music player on Android hardware.

### #53 review COMMENTED by zavitax at 2026-11-27T22:34:22Z

Reopening the engine streams after a successful iOS session reactivation addresses a real gap; the diff preserves the listening/capturing choice and skips restart on activation failure. Please get an Xcode iOS build plus a physical-device phone-call/Siri interruption check in both modes, including a call ended during interruption. The fork run didn't build iOS, and the simulator isn't a reliable audio-engine check for this repo.

### #53 comment  by zavitax at 2026-11-28T19:45:10Z

This is a candidate for the next batch once the current head passes CI and the physical iPhone check you outlined. Please verify both listening and capture recover after a phone call and Siri, and that ending the call during an interruption doesn't reopen the microphone.

### #55 comment  by zavitax at 2026-11-28T19:45:10Z

Validating and retaining damaged identity files fixes a real problem. Before merging, please serialize identity creation/recovery across processes (including two portable Windows launches sharing a profile). Each file is atomic by itself, but the same fixed `.tmp` names and two independent renames let two starts interfere or leave a mismatched pair. Cover two simultaneous starts on an empty directory and interruption between the key and certificate writes. Also keep owner-only permissions on a retained private key when just its certificate is unusable.

## Issues

- #54 open (0 comments, n1ghter): Client identity can be lost or lock out every connection after a bad write
- #41 open (0 comments, n1ghter): app/ffi: prune closed outgoing senders, scope Android MediaSession & propagate iOS sessionRebuilt
- #40 open (0 comments, n1ghter): audio: reuse dehiss scratch buffers, drop idle preview chain, sync cpal docs & gate Paydown refill
- #35 open (0 comments, n1ghter): Voice bitrate setting: Auto that follows the link, or a fixed rate
- #28 open (0 comments, n1ghter): Tagged release claims all stores even when some uploads failed
- #27 open (0 comments, n1ghter): Docs drift: 60 ms in README, privacy.md network list, stale files
- #26 open (0 comments, n1ghter): Licences: add sonora/WebRTC, drop aes-gcm, clarify store distribution
- #25 open (0 comments, n1ghter): Remove the unused TFLite / YAMNet stack from the app
- #24 open (1 comments, n1ghter): CI: pin the Rust toolchain and actions, set permissions, audit deps
- #23 open (0 comments, n1ghter): Passwords are stored in plain prefs and backed up; privacy.md says Keystore
- #21 open (0 comments, n1ghter): Windows: the server QR code cannot be saved, and the share sheet sometimes fails
- #20 open (1 comments, n1ghter): Use case: MumbleWay for team car quests (Encounter)
- #18 open (1 comments, n1ghter): Android: call falls back to the phone speaker after a headset recharge or server reconnect
- #12 open (0 comments, trvkn): Global hotkey for mute/unmute on Windows and macOS
- #11 open (0 comments, trvkn): Publish downloadable releases
- #9 open (0 comments, trvkn): Codec comments and README claim things the code doesn't do: no DTX, and FEC isn't adaptive
- #8 open (0 comments, trvkn): Jitter buffer keeps `finished` from the previous transmission, so reordered packets on a bad link wipe the buffer
- #7 open (0 comments, trvkn): Overlapping speech gets chopped when one speaker's buffer is catching up
- #6 open (0 comments, trvkn): Reconnect doesn't happen when the network comes back, it waits for the countdown
- #4 open (0 comments, trvkn): Client ignores the server's crypt resync request, UDP stays broken until reconnect
- #3 open (0 comments, trvkn): One UDP recv error drops voice to the TCP tunnel for the rest of the session
