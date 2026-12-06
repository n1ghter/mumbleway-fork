# Upstream state (generated, do not edit)

| PR | state | merge | head | branch | title |
|---|---|---|---|---|---|
| #62 | open | dirty | 70b521b | `claude/project-thread-wnpxil` | Probe a live link at once when the network changes |
| #61 | merged |  | 2c799ce | `docs/align-docs-licences-lockfiles` | docs: align docs and licences with code, drop unused aes-gcm |
| #55 | open | clean | 583786c | `claude/project-thread-op3td3` | Keep the client identity instead of losing it to a bad write |
| #52 | open | dirty | 06d986d | `fix/android-scoped-mediasession` | fix(android): scope MediaSession lifecycle to active calls |
| #51 | open | dirty | 6944365 | `fix/paydown-speech-gated-refill` | fix(audio): gate Paydown debt repayment and refill on speech |
| #50 | open | unstable | 4a3ce18 | `fix/session-abort-sync-and-talking-timeout` | fix(session): abort connect promptly and expire talking indicators |
| #49 | open | clean | 4e342a0 | `docs/fix-drift-licences-and-release-gate` | docs(ci): align FEC/latency/privacy/licences, drop .rej files & stage partial releases |
| #48 | open | dirty | 41b633f | `fix/secure-password-storage` | fix(security): store secrets in Android Keystore, Apple Keychain & Windows DPAPI |
| #47 | open | dirty | 3d39c64 | `chore/remove-unused-tflite` | chore(app): remove unused TFLite / YAMNet plugin, binaries, and build workarounds |
| #44 | merged |  | 08bfcdb | `fix/audio-paydown-rt-cpal` | fix(audio): reuse dehiss scratch buffers, drop idle preview & sync cpal docs |
| #43 | merged |  | 1817008 | `fix/crypto-varint-net-hardening` | fix(core): harden OCB2 replay history, ResyncGuard, varints, UDP pings & proxy URLs |
| #42 | open | dirty | 0d58e4b | `fix/jitter-catchup-and-finished` | fix(audio): keep overlapping speech intact during jitter catch-up and reset finished state across utterances |
| #38 | merged |  | e44c8c6 | `claude/project-thread-8u68tw-overlay-nag` | Ask for the overlay permission at most once at launch |
| #36 | open | dirty | b470128 | `claude/project-thread-dechr1` | Add an Auto voice bitrate and a fixed-rate slider to Settings |
| #33 | merged |  | 875af73 | `claude/project-thread-kv4q76-nick-hint` | feat(app): say when the suggested username was made up |
| #31 | merged |  | 6301bb8 | `claude/project-thread-kv4q76-short-build-dir` | fix(windows): build the Rust library from a short target dir |
| #30 | open | dirty | 0f1a687 | `claude/project-thread-js27gt` | Pin Rust and every action, and let Dependabot move them |
| #29 | open | dirty | 239fcfb | `claude/project-thread-jly6v3-remote-unmute` | Tighten remote unmute: off by default, muter may undo for 10 min |
| #19 | open | unstable | fb3eeb3 | `fix/bt-headset-reclaim` | Put the call back on a Bluetooth headset that comes back |
| #16 | closed |  | 27f843b | `claude/project-thread-s7z5ty-network` | Let a returning network cut the reconnect backoff short (#6, core half) |
| #15 | merged |  | 41eea18 | `claude/project-thread-s7z5ty-reader` | Abort the control reader when a connection ends, and enable TCP keepalive (#10) |

Closed/merged: #13, #14, #17, #22, #45, #46, #53, #60

## New comments since previous snapshot

### #15 review COMMENTED by zavitax at 2026-11-27T22:34:12Z

The abort-on-drop guard fixes the ownerless reader without changing the app's reconnect timeout. Keepalive is best-effort. Please regenerate `app/rust/Cargo.lock` too: the dependency edge from `mumbleway-core` to `socket2` is updated only in the core lockfile. This guard should land before #50 and be retained when that PR moves the reader.

### #16 review COMMENTED by zavitax at 2026-11-27T22:34:13Z

A network-return hint is useful, and the debounce/cooldown are good safeguards. Please verify the motivating Android scenario with the app backgrounded and the screen locked, not just while Flutter is foregrounded.

### #16 inline app/lib/services/network_watch.dart:61 by zavitax at 2026-11-27T22:34:13Z

`connectivity_plus` documents that Android 8+ apps don't receive connectivity changes while in the background. This listener alone doesn't establish the claimed tunnel-exit improvement while the rider is looking at navigation or has the screen off. Please test that case with the call foreground service running. If the stream doesn't fire, use a service-level Android network callback or scope the fix to the foreground and recheck connectivity on resume.

### #16 comment  by zavitax at 2026-11-28T16:14:15Z

I'm closing this one, since it opens the door to another more serious issue: mumble servers can treat reconnection attempts spaced less than 10 seconds apart as hammering, and ban the connection for a relatively long period from an IP address.

10 seconds retry cooldown is a small price to pay to avoid being banned for 60.

### #31 review COMMENTED by zavitax at 2026-11-27T22:34:10Z

The short Cargo target directory directly addresses the documented cl.exe/CMake failure. Good low-risk candidate once a clean Windows build from a long checkout path verifies the DLL is copied/bundled correctly. Please land before #30 or coordinate the overlapping `builder.dart` change so Cargo keeps its manifest-directory working directory.

### #33 review COMMENTED by zavitax at 2026-11-27T22:34:11Z

Explaining the fallback name is useful, and moving the inherited-state lookup out of `initState` makes sense. The following is a small accuracy issue, not an app-operation blocker.

### #33 inline app/lib/screens/add_server_screen.dart:359 by zavitax at 2026-11-27T22:34:11Z

This tests whether a name *could* have been generated, not where the current value actually came from. A typed, prefilled, or real OS username matching the word pair still gets described as made up. Could the suggestion carry its source and show the hint only while that fallback is the active suggestion? Add a typed/prefilled dictionary-pair case.

### #38 review COMMENTED by zavitax at 2026-11-27T22:34:15Z

Stopping the launch permission nag is a real usability fix, and keeping the foreground service separate is right. Please keep a clear settings path to grant the permission after dismissing the one-time prompt.

### #38 inline app/lib/screens/settings_screen.dart:1527 by zavitax at 2026-11-27T22:34:15Z

With the default preference on but permission denied, the switch now looks enabled and its next tap disables the feature rather than opening Android settings. The rider has to toggle it off and then on to get the requested grant. Keep showing the stored preference if desired, but expose a separate permission action/status and test the denied-launch -> Settings recovery path.

### #42 comment  by zavitax at 2026-11-30T19:29:12Z

I found one more ordering case to cover before merging #42. Once `next_burst` is nonempty, `SpeakerBuffer::push` diverts all subsequent packets there. An old-tail packet can still arrive in time for a slot in the active utterance, but it no longer gets into that utterance.

A focused test on this head queued a new zero-sequence burst, then delivered an in-time packet for the old burst whose terminator was still pending. On the next pop the buffer concealed the old slot instead of decoding its packet (one concealed and one decoded instead of zero concealed and two decoded). The existing re-key tests do not interleave an outstanding old-tail packet.

Please keep still-playable old-tail packets in their original burst when they can be identified, and add a regression covering that interleaving. The overlapping-number case may need an explicit policy where the bursts can't be distinguished from numbering alone.

### #43 review COMMENTED by zavitax at 2026-11-27T22:34:18Z

The varint, proxy, and malformed-ping fixes are useful independent hardening. Please split out or fix the replay-history reset, review against upstream expectations, and coordinate the `voice.rs` overlap with #14 before merging the bundle.

### #43 inline core/src/crypto/ocb2.rs:134 by zavitax at 2026-11-27T22:34:18Z

Changing the receive nonce doesn't change the key. Clearing all history on every nonce resync discards the replay protections for recently accepted packets still inside the receiver's reorder window. The new test records just the current slot and doesn't cover that invariant. Please preserve accepted-packet history for the active reorder window on a same-key resync, and add a regression test that replay rejection survives it.

### #43 inline core/src/crypto/ocb2.rs:134 by zavitax at 2026-11-28T19:44:10Z

Confirmed the same-key resync now retains history. The new test covers both rejecting a previously accepted packet and accepting an unseen late one only once, and all 65 focused crypto, voice, profile and varint tests passed locally against current main. This resolves my blocker. I'd put #43 ahead of #14 and have #14 rebase its overlapping UDP work afterward.

### #44 review COMMENTED by zavitax at 2026-11-27T22:34:20Z

The scratch-buffer reuse is a straightforward real-time win, and retiring the idle preview worker fixes retained resources. No functional blocker found. Please exercise pause/resume and seeking around the idle boundary and keep the test additions when resolving the overlap with #42.

### #52 comment  by zavitax at 2026-11-30T21:31:14Z

I tested the exact release APK on a clean Android 35 emulator. The idle app had no MediaSession, Learn acquired one, a real Android media-key event saved the binding and released the session, leaving Settings during Learn released it, and a live local call acquired the session and released it on disconnect.

Two things to address before merging:

- After learning, Settings says "Listening for a remote" while `dumpsys media_session` confirms there is no MumbleWay session. Please make the diagnostic reflect idle vs genuinely listening rather than implying the saved binding owns the idle media keys.
- Please cover ending the last call while a physical hold-to-talk media button is down, then releasing the button and calling again. Releasing `MediaSession` can remove the path for the key-up; the hold action depends on that event to clear transmit. Please ensure a teardown cannot leave transmit latched. The emulator's synthetic long key press did not enter the real hold path, so I have not claimed that case passed or that a live leak was observed.

### #55 comment  by zavitax at 2026-11-30T17:28:38Z

Could you revise the stale-lock recovery in `IdentityLock::acquire` before we merge this? The metadata check and unlink are separate operations. With two starts recovering the same stale lock, one can recreate the lock after the other checked its age, and the other can then unlink that new lock. Both starts can end up writing the identity pair concurrently, which this PR is meant to prevent.

Please use an OS-held exclusive lock for the lifetime of the read/write transaction. Keep the lock file in place so all processes lock the same file, and let the OS release the lock when its owner exits. `core` declares Rust 1.82, so the implementation should not require newer standard-library file-lock APIs unless we separately decide to change that minimum.

The focused identity tests passed on Windows. The current stale-lock test uses one recovering start, and the concurrent test starts from an empty directory. Please add coverage for concurrent starts after an abandoned lock, while keeping the existing identity-preservation tests.

### #61 comment  by zavitax at 2026-11-30T21:07:15Z

Please regenerate both Cargo lockfiles before we merge this. On the exact staged #61 tree, `cargo test --offline --locked --lib` refuses both `core/Cargo.lock` and `app/rust/Cargo.lock`. The normal build job can regenerate them because it does not use `--locked`, so the green PR run did not catch it.

In a scratch checkout, `cargo tree --offline --depth 0` changes exactly one dependency edge in each lockfile: `crypto-common` no longer lists `rand_core` after AES-GCM is removed. No versions change. The regenerated app lock passes all 14 library tests with `--locked`.

Please include the regenerated locks and verify both crates with `--locked` on the updated head.

## Issues

- #54 open (0 comments, n1ghter): Client identity can be lost or lock out every connection after a bad write
- #41 open (0 comments, n1ghter): app/ffi: prune closed outgoing senders, scope Android MediaSession & propagate iOS sessionRebuilt
- #40 open (0 comments, n1ghter): audio: reuse dehiss scratch buffers, drop idle preview chain, sync cpal docs & gate Paydown refill
- #35 open (0 comments, n1ghter): Voice bitrate setting: Auto that follows the link, or a fixed rate
- #28 open (0 comments, n1ghter): Tagged release claims all stores even when some uploads failed
- #25 open (0 comments, n1ghter): Remove the unused TFLite / YAMNet stack from the app
- #24 open (1 comments, n1ghter): CI: pin the Rust toolchain and actions, set permissions, audit deps
- #23 open (0 comments, n1ghter): Passwords are stored in plain prefs and backed up; privacy.md says Keystore
- #20 open (1 comments, n1ghter): Use case: MumbleWay for team car quests (Encounter)
- #18 open (1 comments, n1ghter): Android: call falls back to the phone speaker after a headset recharge or server reconnect
- #11 open (0 comments, trvkn): Publish downloadable releases
- #8 open (0 comments, trvkn): Jitter buffer keeps `finished` from the previous transmission, so reordered packets on a bad link wipe the buffer
- #7 open (0 comments, trvkn): Overlapping speech gets chopped when one speaker's buffer is catching up
- #6 open (0 comments, trvkn): Reconnect doesn't happen when the network comes back, it waits for the countdown
