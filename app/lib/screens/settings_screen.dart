import 'dart:async';
import 'dart:io' show Platform;

import 'package:flutter/material.dart';
import 'package:package_info_plus/package_info_plus.dart';
import 'package:flutter/services.dart';

import '../l10n/app_localizations.dart';
import '../services/button_controller.dart';
import '../services/cloud_sync.dart';
import '../services/noise_profiles.dart';
import '../services/overlay.dart';
import 'package:share_plus/share_plus.dart';

import '../services/proxy.dart';
import '../services/server_proxy.dart';
import '../widgets/proxy_editor.dart';
import '../services/site_links.dart';
import '../src/rust/api/mumbleway.dart';
import '../state/app_state.dart';
import '../theme.dart';
import '../widgets/error_snack.dart';
import '../widgets/experimental_badge.dart';
import '../widgets/language_button.dart';
import '../widgets/pocket_mode.dart';
import '../widgets/ptt_button.dart';
import '../widgets/watch.dart';

/// The audio settings, which hold the microphone open for as long as they are
/// on screen.
///
/// Every control here is about a signal: the gain slider, the noise profile,
/// the activation threshold, the de-hisser. Judging any of them means watching
/// the meter move while you talk, so the devices are opened on the way in
/// rather than waiting for the microphone test to be switched on — which would
/// leave the meter above the gain slider dead at exactly the moment somebody
/// is dragging it.
///
/// Released on the way out, unless a call or the microphone test still wants
/// them. Nothing else in the app holds them just for being looked at.
class SettingsScreen extends StatefulWidget {
  const SettingsScreen({super.key});

  @override
  State<SettingsScreen> createState() => _SettingsScreenState();
}

class _SettingsScreenState extends State<SettingsScreen> {
  AppState? _held;

  /// Why the microphone could not be opened, if it could not.
  ///
  /// Shown where the meter would have been. A dead meter with no explanation
  /// reads as a broken app; the reason is usually another application holding
  /// the device, which is something the user can go and undo.
  String? _audioError;

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    // Not initState: the state object is reached through an inherited widget,
    // which is not available that early. Guarded because this runs again on
    // every dependency change, and a second hold would never be released.
    if (_held != null) return;
    // **`read`.** This wants the object once, to take a hold on it; it does not
    // want to be told when something in it changes. `of` here subscribed the
    // screen's own element, which rebuilt all 875 widgets under it on every
    // notification — and did so invisibly, from a lifecycle method, long after
    // `build` had been cleaned up for exactly that.
    final state = AppStateScope.read(context);
    _held = state;
    unawaited(
      state.holdAudio().then((error) {
        if (mounted) setState(() => _audioError = error);
      }),
    );
  }

  @override
  void dispose() {
    // Learning lives on the singleton button controller, not on this screen.
    // Leaving Settings mid-Learn would otherwise keep it armed, and with it
    // the media session that takes play/pause away from the music player.
    // The controller directly, not AppState: notifying listeners while the
    // tree is being torn down would rebuild other widgets mid-unmount.
    final buttons = _held?.buttons;
    if (buttons != null && buttons.isLearning) buttons.cancelLearning();
    _held?.releaseAudio();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    // **`read`, not `of`.** This build wants three values that cannot change
    // while the app is running, and subscribing to the whole state object for
    // them rebuilt every widget on this screen each time anything moved. The
    // controls that genuinely follow the state subscribe for themselves, in
    // `_Watch`, below.
    final state = AppStateScope.read(context);
    final l = L.of(context);

    return Scaffold(
      appBar: AppBar(
        title: Text(l.settings),
        // Help last, so it sits at the outside edge and stays put as other
        // actions come and go.
        actions: [
          const LanguageButton(),
          IconButton(
            tooltip: l.helpForThisScreen,
            onPressed: () =>
                openSite(context, SiteLinks.settings(siteLanguage(context))),
            icon: const Icon(Icons.help_outline),
          ),
        ],
      ),
      body: ListView(
        children: [
          _SectionHeader(l.audioDevices),
          const _DeviceSection(),

          const Divider(height: 32),
          _SectionHeader(l.levels),
          _LevelsSection(audioError: _audioError),

          const Divider(height: 32),
          _SectionHeader(l.noiseCancellation),
          _Explainer(l.noiseCancellationBody),
          Watch<NoiseSetting>(
            (state) => state.noise,
            (context, state) => RadioGroup<NoiseSetting>(
              groupValue: state.noise,
              onChanged: (v) {
                if (v != null) state.updateNoise(v);
              },
              child: Column(
                children: [
                  for (final n in NoiseSetting.values)
                    RadioListTile<NoiseSetting>(
                      value: n,
                      title: Text(_noiseTitle(l, n)),
                      subtitle: Text(_noiseSubtitle(l, n)),
                      isThreeLine: true,
                    ),
                ],
              ),
            ),
          ),

          const Divider(height: 32),
          _SectionHeader(l.feedbackGuard),
          _Explainer(l.feedbackGuardBody),
          Watch<FeedbackGuardMode>(
            (state) => state.feedbackGuard,
            (context, state) => RadioGroup<FeedbackGuardMode>(
              groupValue: state.feedbackGuard,
              onChanged: (v) {
                if (v != null) state.updateFeedbackGuard(v);
              },
              child: Column(
                children: [
                  for (final m in FeedbackGuardMode.values)
                    RadioListTile<FeedbackGuardMode>(
                      value: m,
                      title: Text(_feedbackTitle(l, m)),
                      subtitle: Text(_feedbackSubtitle(l, m)),
                      isThreeLine: true,
                    ),
                ],
              ),
            ),
          ),

          const Divider(height: 32),
          _SectionHeader(l.dehiss),
          _Explainer(l.dehissBody),
          Watch<DehissOption>(
            (state) => state.dehiss,
            (context, state) => RadioGroup<DehissOption>(
              groupValue: state.dehiss,
              onChanged: (v) {
                if (v != null) state.updateDehiss(v);
              },
              child: Column(
                children: [
                  for (final m in DehissOption.values)
                    RadioListTile<DehissOption>(
                      value: m,
                      title: Text(_dehissTitle(l, m)),
                      subtitle: Text(_dehissSubtitle(l, m)),
                      isThreeLine: true,
                    ),
                ],
              ),
            ),
          ),

          const Divider(height: 32),
          _SectionHeader(l.micMode),
          _Explainer(l.micModeBody),
          Watch<(MicMode, bool, bool)>(
            (state) => (state.micMode, state.canChangeMicMode, state.pocketMode),
            (context, state) => RadioGroup<MicMode>(
              groupValue: state.micMode,
              // Always present, because `RadioGroup` requires it; the lock is
              // carried by each row's `enabled` below and refused again in
              // `updateMicMode`, which is the guard that matters.
              onChanged: (v) {
                if (v != null) state.updateMicMode(v);
              },
              child: Column(
                children: [
                  for (final m in MicMode.values)
                    RadioListTile<MicMode>(
                      value: m,
                      // Push-to-talk is unavailable while pocket mode is
                      // offered, and the two exclude each other in both
                      // directions. Push-to-talk exists to put the microphone
                      // on the wire the instant the button goes down; pocket
                      // mode means it is closed until tapped, so the button
                      // would do nothing until a gesture had been performed.
                      enabled:
                          state.canChangeMicMode &&
                          !(m == MicMode.pushToTalk && state.pocketMode),
                      title: Text(_micTitle(l, m)),
                      subtitle: Text(
                        m == MicMode.pushToTalk && state.pocketMode
                            ? l.micPushToTalkBlockedByPocket
                            : _micSubtitle(l, m),
                      ),
                    ),
                ],
              ),
            ),
          ),
          // Said once, under the group, rather than on each row: a mode locked
          // for the duration of a call is a fact about the call and not about
          // any one choice. It is locked because the mode is advertised in a
          // connect-time hello, and letting it change would leave every remote
          // roster describing something the rider is no longer doing.
          Watch<bool>(
            (state) => state.canChangeMicMode,
            (context, state) => state.canChangeMicMode
                ? const SizedBox.shrink()
                : _Explainer(l.micModeLockedWhileConnected),
          ),
          // With the microphone's other settings, because it is one: it
          // decides who besides the rider may open it.
          const _AllowRemoteUnmuteTile(),

          // **Its own section, where it used to be a switch under Microphone
          // mode.** Sitting there it read as a sub-setting of the mode — the
          // two do exclude each other, but one is *how* the microphone opens
          // and the other is *when the app holds the headset at all* — and the
          // cost of that placement was its explanation: with no section of its
          // own there was no explainer, so the why had to be crammed into the
          // switch's subtitle, where nobody reads it as instructions. Header,
          // explainer, control, like every other feature on this screen.
          const Divider(height: 32),
          _SectionHeader(l.pocketMode, experimental: true),
          _Explainer(l.pocketModeBody),
          _ExperimentalNote(l.pocketExperimentalBody),
          const _TapToCaptureTile(),

          if (state.overlaySupported) ...[
            const Divider(height: 32),
            _SectionHeader(l.floatingCallWindow),
            _Explainer(l.floatingCallWindowBody),
            const _OverlayTile(),
          ],

          const Divider(height: 32),
          _SectionHeader(l.buttons),
          _Explainer(l.buttonsBody),
          // Only where it is true. Android's media session reports a press and
          // a release like any other key, so the limitation is Apple's alone.
          if (state.remoteButtonsAreTapsOnly) _Explainer(l.buttonsIosNote),
          const _ButtonBindings(),
          const _ButtonDiagnostics(),

          const Divider(height: 32),
          _SectionHeader(l.network),
          _Explainer(l.networkBody),
          const _ProxyTile(),
          const _ServerProxyTile(),

          // Only where something can actually carry the data to another
          // device. On Windows there is nothing behind this at all, and a
          // permanently greyed row explaining an absence is worse than no row:
          // it reads as a feature that is broken rather than one that was never
          // offered, and it is the sort of thing a user taps at repeatedly.
          if (state.cloudKind == CloudKind.icloud) ...[
            const Divider(height: 32),
            _SectionHeader(l.syncTitle),
            const _SyncTile(),
          ],

          const Divider(height: 32),
          _SectionHeader(l.identity),
          _Explainer(l.identityBody),
          const _FingerprintTile(),
          const SizedBox(height: 28),
          const _VersionFooter(),
          const SizedBox(height: 28),
        ],
      ),
    );
  }

  static String _noiseTitle(L l, NoiseSetting n) => noiseProfileTitle(l, n);

  static String _noiseSubtitle(L l, NoiseSetting n) => switch (n) {
    NoiseSetting.off => l.noiseOffBody,
    NoiseSetting.light => l.noiseLightBody,
    NoiseSetting.standard => l.noiseStandardBody,
    NoiseSetting.helmet => l.noiseHelmetBody,
    NoiseSetting.auto => l.noiseAutoBody,
  };

  static String _feedbackTitle(L l, FeedbackGuardMode m) => switch (m) {
    FeedbackGuardMode.off => l.feedbackOff,
    FeedbackGuardMode.duck => l.feedbackDuck,
    FeedbackGuardMode.howlGuard => l.feedbackHowl,
    FeedbackGuardMode.residual => l.feedbackResidual,
  };

  static String _feedbackSubtitle(L l, FeedbackGuardMode m) => switch (m) {
    FeedbackGuardMode.off => l.feedbackOffBody,
    FeedbackGuardMode.duck => l.feedbackDuckBody,
    FeedbackGuardMode.howlGuard => l.feedbackHowlBody,
    FeedbackGuardMode.residual => l.feedbackResidualBody,
  };

  static String _dehissTitle(L l, DehissOption m) => switch (m) {
    DehissOption.off => l.dehissOff,
    DehissOption.expander => l.dehissExpander,
    DehissOption.spectral => l.dehissSpectral,
  };

  static String _dehissSubtitle(L l, DehissOption m) => switch (m) {
    DehissOption.off => l.dehissOffBody,
    DehissOption.expander => l.dehissExpanderBody,
    DehissOption.spectral => l.dehissSpectralBody,
  };

  static String _micTitle(L l, MicMode m) => switch (m) {
    MicMode.pushToTalk => l.micPushToTalk,
    MicMode.voiceActivity => l.micVoiceActivated,
    MicMode.continuous => l.micAlwaysOn,
  };

  static String _micSubtitle(L l, MicMode m) => switch (m) {
    MicMode.pushToTalk => l.micPushToTalkBody,
    MicMode.voiceActivity => l.micVoiceActivatedBody,
    MicMode.continuous => l.micAlwaysOnBody,
  };
}

/// Device pickers plus the two test controls.
class _DeviceSection extends StatelessWidget {
  const _DeviceSection();

  @override
  Widget build(BuildContext context) {
    final state = AppStateScope.of(context);
    final l = L.of(context);

    // Two different situations that look identical if you only count devices.
    //
    // A phone exposes one logical route and switches it itself as headsets
    // come and go: there is nothing to pick, and nothing a re-check could
    // turn up, so offering the button puts a control on screen that cannot do
    // anything. A desktop with one device is not that — plug in a headset and
    // the list really does change — so there the button is the whole point.
    final routesItself = !state.canPickAudioDevices;
    final canChoose =
        state.inputDevices.length > 1 || state.outputDevices.length > 1;

    return Column(
      children: [
        if (routesItself) _Explainer(l.platformRoutesAudio),
        if (!routesItself) ...[
          if (canChoose) ...[
            _DevicePicker(
              label: l.microphone,
              icon: Icons.mic_none,
              devices: state.inputDevices,
              selected: state.selectedInput,
              onChanged: state.chooseInputDevice,
            ),
            _DevicePicker(
              label: l.speakers,
              icon: Icons.speaker,
              devices: state.outputDevices,
              selected: state.selectedOutput,
              onChanged: state.chooseOutputDevice,
            ),
          ],
          ListTile(
            leading: const Icon(Icons.refresh),
            title: Text(l.recheckDevices),
            subtitle: Text(l.recheckDevicesBody),
            onTap: state.refreshDevices,
          ),
        ],
        const _MonitorTile(),
        const _EchoCancellationTile(),
        // Both phones, and it does a different thing on each — see the tile.
        // Desktop has no session to configure and no contest for the
        // microphone, so there is nothing behind it there.
        if (Platform.isAndroid || Platform.isIOS)
          const _VoiceCommunicationTile(),
        const _SimpleModelTile(),
        const _NormaliseTile(),
        const _JitterBufferTile(),
        const _VoiceBitrateTile(),
        const _ReverbTile(),
        const _TestOutputTile(),
      ],
    );
  }
}

class _DevicePicker extends StatelessWidget {
  const _DevicePicker({
    required this.label,
    required this.icon,
    required this.devices,
    required this.selected,
    required this.onChanged,
  });

  final String label;
  final IconData icon;
  final List<String> devices;
  final String? selected;
  final ValueChanged<String?> onChanged;

  @override
  Widget build(BuildContext context) {
    final l = L.of(context);
    // `null` is a first-class choice meaning "follow the system default",
    // which is what most users want and what survives replugging a headset.
    final items = <DropdownMenuItem<String?>>[
      DropdownMenuItem(value: null, child: Text(l.systemDefault)),
      for (final d in devices)
        DropdownMenuItem(
          value: d,
          child: Text(d, overflow: TextOverflow.ellipsis),
        ),
    ];

    final value = devices.contains(selected) ? selected : null;

    return Padding(
      padding: const EdgeInsets.fromLTRB(20, 6, 20, 6),
      child: Row(
        children: [
          Icon(icon, size: 20),
          const SizedBox(width: 14),
          Expanded(
            child: DropdownButtonFormField<String?>(
              initialValue: value,
              isExpanded: true,
              decoration: InputDecoration(
                labelText: label,
                contentPadding: const EdgeInsets.symmetric(
                  horizontal: 14,
                  vertical: 10,
                ),
              ),
              items: items,
              onChanged: onChanged,
            ),
          ),
        ],
      ),
    );
  }
}

class _MonitorTile extends StatelessWidget {
  const _MonitorTile();

  @override
  Widget build(BuildContext context) {
    return Watch<bool>((state) => state.monitoring, (context, state) {
      final l = L.of(context);
      return SwitchListTile(
        secondary: const Icon(Icons.hearing),
        title: Text(l.testMicrophone),
        subtitle: Text(l.testMicrophoneBody),
        value: state.monitoring,
        onChanged: (_) async {
          // Captured before the await: the switch can be gone by the time the
          // microphone answers, and this is the only place the reason appears.
          final messenger = ScaffoldMessenger.of(context);
          final error = await state.toggleMonitoring();
          if (error != null) {
            showError(messenger, error);
          }
        },
      );
    });
  }
}

/// Syncing the server list, and what that means on this platform.
///
/// Three sentences rather than one switch, because the facilities behind them
/// are genuinely different and a user who assumes iCloud behaviour on Android
/// will believe their phone is broken when the laptop does not catch up.
class _SyncTile extends StatelessWidget {
  const _SyncTile();

  @override
  Widget build(BuildContext context) {
    final l = L.of(context);
    final state = AppStateScope.of(context);

    switch (state.cloudKind) {
      // Both unreachable: the caller shows this section only where something
      // genuinely keeps two devices in step. Android's backup restores to a new
      // phone and never syncs between two that are in use; Windows has nothing
      // at all. Describing either under a heading called "Sync" promises
      // something that will not happen. Kept because the switch must be
      // exhaustive, and drawing nothing is the right answer by any other route.
      case CloudKind.none:
      case CloudKind.androidBackup:
        return const SizedBox.shrink();

      case CloudKind.icloud:
        final error = state.cloudError;
        return Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            SwitchListTile(
              secondary: Icon(
                state.cloudSync ? Icons.cloud_sync : Icons.cloud_off,
              ),
              title: Text(l.syncServers),
              subtitle: Text(
                state.cloudReady ? l.syncBodyICloud : l.syncSignedOut,
              ),
              isThreeLine: true,
              value: state.cloudSync,
              onChanged: (v) => state.setCloudSync(v),
            ),
            if (state.cloudSync && error != null)
              Padding(
                padding: const EdgeInsets.fromLTRB(16, 0, 16, 8),
                child: Text(
                  l.syncFailed(error),
                  style: const TextStyle(
                    fontSize: 11,
                    color: StatusColors.failed,
                  ),
                ),
              ),
            if (state.cloudSync && state.cloudReady)
              Align(
                alignment: Alignment.centerLeft,
                child: Padding(
                  padding: const EdgeInsets.fromLTRB(16, 0, 16, 8),
                  child: TextButton.icon(
                    onPressed: () => state.syncNow(),
                    icon: const Icon(Icons.sync, size: 18),
                    label: Text(l.syncNow),
                  ),
                ),
              ),
          ],
        );
    }
  }
}

/// Runs the light speech-enhancement model instead of the full one.
///
/// **Off by default, and worded as a trade rather than as a quality knob.** On
/// a rider talking normally in still air the full model is the better of the
/// two; the light one is three times cheaper and takes 4 to 6 dB more out of
/// the speech. It is here for phones that cannot afford the full one, where
/// the alternative is the performance ladder taking the rest of the chain
/// apart instead.
class _SimpleModelTile extends StatelessWidget {
  const _SimpleModelTile();

  @override
  Widget build(BuildContext context) {
    return Watch<bool>((state) => state.simpleModel, (context, state) {
      final l = L.of(context);
      return SwitchListTile(
        secondary: const Icon(Icons.speed),
        title: Text(l.simpleModel),
        subtitle: Text(l.simpleModelBody),
        isThreeLine: true,
        value: state.simpleModel,
        onChanged: (v) => state.setSimpleModelEnabled(value: v),
      );
    });
  }
}

/// Asks Android for the telephony capture preset.
///
/// **Off by default, and that is a measurement not yet made rather than a
/// preference.** It is the only way to stop another app capturing alongside
/// this one — from Android 10 two may record at once and the loser is handed
/// digital silence, which is what a navigation app listening for voice
/// commands does to a rider mid-conversation. But the same preset switches on
/// the device's own echo cancellation, noise suppression and gain control on
/// most phones, and this chain runs all three itself.
///
/// The subtitle says both halves. A switch whose only description was the good
/// half would be one riders turn on and then report the audio as worse for
/// reasons nothing on screen explains.
class _VoiceCommunicationTile extends StatelessWidget {
  const _VoiceCommunicationTile();

  @override
  Widget build(BuildContext context) {
    return Watch<bool>((state) => state.voiceCommunication, (context, state) {
      final l = L.of(context);
      return SwitchListTile(
        secondary: const Icon(Icons.phone_in_talk),
        title: Text(l.voiceCommunication),
        subtitle: Text(l.voiceCommunicationBody),
        isThreeLine: true,
        value: state.voiceCommunication,
        onChanged: (v) => state.setVoiceCommunicationEnabled(value: v),
      );
    });
  }
}

class _AllowRemoteUnmuteTile extends StatelessWidget {
  const _AllowRemoteUnmuteTile();

  @override
  Widget build(BuildContext context) {
    return Watch<bool>((state) => state.allowRemoteUnmute, (context, state) {
      final l = L.of(context);
      return SwitchListTile(
        secondary: const Icon(Icons.record_voice_over),
        title: Text(l.allowRemoteUnmute),
        subtitle: Text(l.allowRemoteUnmuteBody),
        isThreeLine: true,
        value: state.allowRemoteUnmute,
        onChanged: (v) => state.setAllowRemoteUnmuteEnabled(value: v),
      );
    });
  }
}

/// Tap the phone to start and stop capture, with its tap count and auto-stop.
///
/// **Nested, because auto-stop alone is a trap.** On its own it would release
/// capture after the silence timeout with nothing able to ask for it back, so it
/// is a sub-setting rather than a sibling — and nesting makes that dependency
/// visible in the interface rather than enforced by a guard the rider cannot
/// see. The Network section's proxy tile and its two dependent switches are the
/// shape this follows.
class _TapToCaptureTile extends StatelessWidget {
  const _TapToCaptureTile();

  @override
  Widget build(BuildContext context) {
    return Watch<(bool, int, bool, MicMode)>(
      (state) => (
        state.pocketMode,
        state.captureIdleSeconds,
        state.canChangeMicMode,
        state.micMode,
      ),
      (context, state) {
        final l = L.of(context);
        // **The exclusion has to run both ways, and only one of them was
        // built.** Push-to-talk was disabled in the radio group while the
        // gesture was on, but the gesture could still be switched on while
        // push-to-talk was selected — and then the derived flag resolved to
        // false, so the switch read "on" and the feature was inert. That is a
        // control that lies, which is worse than one that refuses.
        final blocked = state.micMode == MicMode.pushToTalk;
        final on = state.pocketMode && !blocked;
        return Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            // **One switch where there were three.** The count and the gesture
            // itself are no longer settings: it is always three taps inside
            // three seconds, measured, and the slider on the main screen is
            // what arms it. A setting that silently changed what connecting
            // did is how a rider came to be listening when they meant to talk.
            SwitchListTile(
              secondary: const Icon(Icons.phone_android),
              title: Text(l.pocketMode),
              // The how, not the why: the why is the section's explainer
              // above, where it is read before the control rather than
              // underneath it.
              subtitle: Text(
                blocked ? l.pocketBlockedByPushToTalk : l.pocketModeHint,
              ),
              isThreeLine: true,
              value: on,
              // Shares the mode's lock, and for the same reason: it changes
              // what the connect-time hello says about this rider.
              onChanged: state.canChangeMicMode && !blocked
                  ? (v) => state.updatePocketMode(v)
                  : null,
            ),
            if (on) ...[
              // **A duration where there was a switch.** It used to be
              // optional, off by default, because the way out of capture was
              // three taps on the helmet. That never worked, so this is the
              // way out — and a way out is not a thing to be able to turn
              // off.
              ListTile(
                contentPadding: const EdgeInsets.only(left: 72, right: 16),
                title: Text(l.captureIdle),
                subtitle: Text(l.captureIdleBody(state.captureIdleSeconds)),
                isThreeLine: true,
              ),
              Padding(
                padding: const EdgeInsets.only(left: 72, right: 16),
                child: Slider(
                  value: state.captureIdleSeconds.toDouble(),
                  min: 10,
                  max: 120,
                  // Five-second steps: the difference between thirty and
                  // thirty-one seconds of silence is not a thing anybody can
                  // judge from a ride, and twenty-three stops are reachable
                  // with gloves on.
                  divisions: 22,
                  label: '${state.captureIdleSeconds} s',
                  onChanged: (v) =>
                      state.updateCaptureIdleSeconds(v.round()),
                ),
              ),
            ],
            // **The slides, reachable again.** They are shown once, on the
            // way into pocket mode, and `pocketTutorialSeen` is persisted —
            // so the only explanation of the feature in the app was gone for
            // good after the first arm, which is how a rider comes to be
            // using a locked screen they no longer remember the way out of.
            //
            // Read-only from here: closing it arms nothing, and it does not
            // count as having been shown, because somebody who closes it on
            // the first slide has not been told what the locked screen means.
            // Offered with the switch off as well — understanding it is the
            // thing you do *before* turning it on.
            //
            // **A button, because as a `ListTile` nothing said it was one.**
            // Leading icon, title, subtitle — that is the exact shape of the
            // idle-timeout row three lines above, which opens nothing and
            // cannot be pressed. So the one row in this section that leads
            // somewhere was drawn as the rows that do not, and the only
            // account of the feature in the app stayed as unreachable as it
            // had been when it was shown once and never again.
            Padding(
              padding: const EdgeInsets.fromLTRB(20, 4, 20, 2),
              child: Text(
                l.pocketHowToBody,
                style: TextStyle(
                  fontSize: 12,
                  color: Theme.of(context).colorScheme.onSurfaceVariant,
                ),
              ),
            ),
            Padding(
              padding: const EdgeInsets.fromLTRB(20, 6, 20, 14),
              child: Align(
                alignment: AlignmentDirectional.centerStart,
                child: FilledButton.tonalIcon(
                  onPressed: () => showDialog<void>(
                    context: context,
                    builder: (_) => const PocketTutorial(readOnly: true),
                  ),
                  icon: const Icon(Icons.help_outline),
                  label: Text(l.pocketHowTo),
                ),
              ),
            ),
          ],
        );
      },
    );
  }
}

class _ReverbTile extends StatelessWidget {
  const _ReverbTile();

  @override
  Widget build(BuildContext context) {
    return Watch<bool>((state) => state.reverb, (context, state) {
      final l = L.of(context);
      return SwitchListTile(
        secondary: const Icon(Icons.blur_on),
        title: Text(l.reverb),
        subtitle: Text(l.reverbBody),
        isThreeLine: true,
        value: state.reverb,
        onChanged: (v) => state.setReverbEnabled(value: v),
      );
    });
  }
}

class _NormaliseTile extends StatelessWidget {
  const _NormaliseTile();

  @override
  Widget build(BuildContext context) {
    return Watch<bool>((state) => state.normaliseLevels, (context, state) {
      return SwitchListTile(
        secondary: const Icon(Icons.equalizer),
        title: Text(L.of(context).evenOutLoudness),
        subtitle: Text(L.of(context).evenOutLoudnessBody),
        isThreeLine: true,
        value: state.normaliseLevels,
        onChanged: (v) => state.setNormaliseLevels(value: v),
      );
    });
  }
}

/// The voice bitrate: "Auto", or a fixed rate on a slider.
///
/// "Auto" shows the rate in force right now, polled from the engine, because a
/// setting that moves by itself and does not say where it went is one a rider
/// cannot judge. The server's own allowance applies on top of either, which the
/// diagnostics panel already reports when it bites.
class _VoiceBitrateTile extends StatefulWidget {
  const _VoiceBitrateTile();

  @override
  State<_VoiceBitrateTile> createState() => _VoiceBitrateTileState();
}

class _VoiceBitrateTileState extends State<_VoiceBitrateTile> {
  Timer? _poll;
  int? _nowBps;

  @override
  void initState() {
    super.initState();
    _read();
    _poll = Timer.periodic(const Duration(seconds: 2), (_) => _read());
  }

  void _read() {
    int? bps;
    try {
      bps = voiceBitrateNowBps();
    } catch (_) {
      // No engine, as in a widget test: say nothing rather than a guess.
    }
    if (bps != _nowBps && mounted) setState(() => _nowBps = bps);
  }

  @override
  void dispose() {
    _poll?.cancel();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    return Watch<int>((state) => state.voiceBitrateBps, (context, state) {
      final l = L.of(context);
      final (lo, hi, step) = AppState.bitrateBounds;
      final auto = state.voiceBitrateBps == 0;
      final fixed =
          (auto ? AppState.defaultFixedBitrateBps : state.voiceBitrateBps)
              .clamp(lo, hi)
              .toDouble();
      final now = _nowBps;
      final label = auto
          ? (now != null && now > 0
                ? l.voiceBitrateAutoNow((now / 1000).round())
                : l.voiceBitrateAuto)
          : l.diagKbps((fixed / 1000).round());
      return Padding(
        padding: const EdgeInsets.fromLTRB(16, 8, 16, 4),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Row(
              children: [
                const Icon(Icons.graphic_eq, size: 20),
                const SizedBox(width: 12),
                Expanded(
                  child: Text(
                    l.voiceBitrate,
                    style: const TextStyle(fontSize: 15),
                  ),
                ),
                Text(
                  label,
                  style: const TextStyle(
                    fontSize: 12,
                    fontFeatures: [FontFeature.tabularFigures()],
                  ),
                ),
              ],
            ),
            SwitchListTile(
              contentPadding: EdgeInsets.zero,
              dense: true,
              title: Text(l.voiceBitrateAuto),
              value: auto,
              onChanged: (on) => state.setVoiceBitrateSetting(
                bps: on ? 0 : AppState.defaultFixedBitrateBps,
              ),
            ),
            if (!auto)
              Slider(
                value: fixed,
                min: lo.toDouble(),
                max: hi.toDouble(),
                divisions: (hi - lo) ~/ step,
                onChanged: (v) => state.setVoiceBitrateSetting(bps: v.round()),
              ),
            Text(
              l.voiceBitrateBody,
              style: TextStyle(
                fontSize: 11,
                color: Theme.of(context).colorScheme.onSurfaceVariant,
              ),
            ),
            const SizedBox(height: 4),
          ],
        ),
      );
    });
  }
}

/// How much incoming audio is held back before it is played.
///
/// Given its own tile with the explanation attached rather than dropped into
/// the level sliders, because it is the one audio control where the right
/// answer depends on something outside the app — the network the rider is on —
/// and a number with no explanation is a number nobody will touch.
class _JitterBufferTile extends StatelessWidget {
  const _JitterBufferTile();

  @override
  Widget build(BuildContext context) {
    return Watch<int>((state) => state.jitterBufferMs, (context, state) {
      final l = L.of(context);
      final (lo, hi, step) = AppState.jitterBounds;
      final value = state.jitterBufferMs.clamp(lo, hi).toDouble();
      return Padding(
        padding: const EdgeInsets.fromLTRB(16, 8, 16, 4),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Row(
              children: [
                const Icon(Icons.network_check, size: 20),
                const SizedBox(width: 12),
                Expanded(
                  child: Text(
                    l.jitterBuffer,
                    style: const TextStyle(fontSize: 15),
                  ),
                ),
                Text(
                  l.milliseconds(value.round()),
                  style: const TextStyle(
                    fontSize: 12,
                    fontFeatures: [FontFeature.tabularFigures()],
                  ),
                ),
              ],
            ),
            Slider(
              value: value,
              min: lo.toDouble(),
              max: hi.toDouble(),
              // One stop per whole packet. Voice arrives in 20 ms pieces and the
              // buffer counts in whole ones, so anything finer would be a
              // position the engine rounds away the moment it is let go of.
              divisions: (hi - lo) ~/ step,
              onChanged: (v) => state.setJitterBuffer(ms: v.round()),
            ),
            Text(
              l.jitterBufferBody,
              style: TextStyle(
                fontSize: 11,
                color: Theme.of(context).colorScheme.onSurfaceVariant,
              ),
            ),
            const SizedBox(height: 4),
          ],
        ),
      );
    });
  }
}

class _EchoCancellationTile extends StatelessWidget {
  const _EchoCancellationTile();

  @override
  Widget build(BuildContext context) {
    return Watch<bool>((state) => state.echoCancellation, (context, state) {
      final l = L.of(context);
      return SwitchListTile(
        secondary: const Icon(Icons.surround_sound),
        title: Text(l.echoCancellation),
        subtitle: Text(l.echoCancellationBody),
        isThreeLine: true,
        value: state.echoCancellation,
        onChanged: (v) => state.setEchoCancellationEnabled(value: v),
      );
    });
  }
}

class _TestOutputTile extends StatelessWidget {
  const _TestOutputTile();

  @override
  Widget build(BuildContext context) {
    final l = L.of(context);
    final state = AppStateScope.of(context);
    return ListTile(
      leading: const Icon(Icons.volume_up),
      title: Text(l.testSpeakers),
      subtitle: Text(l.testSpeakersBody),
      trailing: FilledButton.tonal(
        onPressed: () async {
          final messenger = ScaffoldMessenger.of(context);
          final error = await state.testOutput();
          if (error != null) {
            showError(messenger, error);
          }
        },
        child: Text(l.play),
      ),
    );
  }
}

/// Input gain and output volume, with the live meter alongside so the effect
/// of a change is immediately visible.
class _LevelsSection extends StatelessWidget {
  const _LevelsSection({this.audioError});

  /// Why the meter is not live, when it is not. The screen opens the devices
  /// itself, so this is a genuine failure rather than a state to wait out.
  final String? audioError;

  @override
  Widget build(BuildContext context) {
    final l = L.of(context);
    final state = AppStateScope.of(context);
    final minIn = state.gainRange[0];
    final maxIn = state.gainRange[1];
    final minOut = state.gainRange[2];
    final maxOut = state.gainRange[3];

    return Padding(
      padding: const EdgeInsets.symmetric(horizontal: 20),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          // This screen holds the devices open, so the meter is normally live
          // whether or not anything is connected. It being dead here means
          // the microphone could not be had at all — a bar that never moves
          // while somebody drags the gain slider under it is worse than
          // saying so. The sliders stay usable either way: they are
          // remembered settings, not live adjustments.
          // **A live meter reading zero is the thing this warns about.** The
          // devices are open, every stage is working, and the audio is digital
          // silence because another app took the microphone — which from
          // Android 10 costs no error and produces a chain that looks
          // perfectly healthy right up to nobody being able to hear you.
          if (state.micSilenced)
            Padding(
              padding: const EdgeInsets.only(bottom: 10),
              child: Row(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  const Icon(
                    Icons.mic_off,
                    size: 16,
                    color: StatusColors.connecting,
                  ),
                  const SizedBox(width: 8),
                  Expanded(
                    child: Text(
                      l.micTakenByAnotherApp,
                      style: TextStyle(
                        fontSize: 12,
                        color: Theme.of(context).colorScheme.onSurfaceVariant,
                      ),
                    ),
                  ),
                ],
              ),
            ),
          Padding(
            padding: const EdgeInsets.only(bottom: 10),
            child: state.audioActive
                ? const LevelMeter(showScale: true)
                : Row(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      const Icon(
                        Icons.mic_off,
                        size: 16,
                        color: StatusColors.failed,
                      ),
                      const SizedBox(width: 8),
                      Expanded(
                        child: Text(
                          // The platform's own words when it gave any: they
                          // name the app holding the device, which is the
                          // only version anybody can act on.
                          audioError ?? l.micUnavailable,
                          style: TextStyle(
                            fontSize: 12,
                            color: Theme.of(
                              context,
                            ).colorScheme.onSurfaceVariant,
                          ),
                        ),
                      ),
                    ],
                  ),
          ),
          _LabelledSlider(
            label: l.microphoneGain,
            value: state.inputGainDbValue.clamp(minIn, maxIn),
            min: minIn,
            max: maxIn,
            onChanged: state.updateInputGain,
          ),
          _LabelledSlider(
            label: l.speakerVolume,
            value: state.outputVolumeDbValue.clamp(minOut, maxOut),
            min: minOut,
            max: maxOut,
            onChanged: state.updateOutputVolume,
          ),
          const SizedBox(height: 4),
          Text(
            l.levelsHelp,
            style: TextStyle(
              fontSize: 11,
              color: Theme.of(context).colorScheme.onSurfaceVariant,
            ),
          ),
          const SizedBox(height: 12),
        ],
      ),
    );
  }
}

class _LabelledSlider extends StatelessWidget {
  const _LabelledSlider({
    required this.label,
    required this.value,
    required this.min,
    required this.max,
    required this.onChanged,
  });

  final String label;
  final double value;
  final double min;
  final double max;
  final ValueChanged<double> onChanged;

  @override
  Widget build(BuildContext context) {
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Row(
          children: [
            Expanded(child: Text(label, style: const TextStyle(fontSize: 13))),
            Text(
              '${value >= 0 ? '+' : ''}${value.toStringAsFixed(0)} dB',
              style: const TextStyle(
                fontSize: 12,
                fontFeatures: [FontFeature.tabularFigures()],
              ),
            ),
          ],
        ),
        Slider(
          value: value,
          min: min,
          max: max,
          divisions: (max - min).round(),
          onChanged: onChanged,
        ),
      ],
    );
  }
}

/// Lists bound buttons and learns new ones.
///
/// Learning captures whatever the device sends rather than offering a list of
/// keys: Bluetooth remotes report all sorts of codes, including ones Flutter
/// has no name for, and the only reliable way to know what a given remote
/// sends is to press it.
/// What the app is hearing from a Bluetooth remote.
///
/// Kept because it is the only way to tell two identical-looking failures
/// apart: a remote that sends nothing an app may see, and an app that is not
/// listening. iOS hands over only the transport buttons — volume and shutter
/// codes are consumed by the system before any third party sees them — so a
/// remote can be perfectly functional and still be invisible here, and the
/// only way to find out is to press one and watch.
class _ButtonDiagnostics extends StatelessWidget {
  const _ButtonDiagnostics();

  @override
  Widget build(BuildContext context) {
    final l = L.of(context);
    final buttons = AppStateScope.of(context).buttons;
    if (buttons.captureState == null) return const SizedBox.shrink();

    final heard = buttons.lastMediaKey ?? buttons.lastKey;
    return Padding(
      padding: const EdgeInsets.fromLTRB(20, 0, 20, 8),
      child: Text(
        '${buttons.captureState == 'idle' ? l.remoteIdle : l.remoteListening}  ·  '
        '${heard == null ? l.remoteNothingYet : l.remoteLastButton(heard)}',
        style: TextStyle(
          fontSize: 11,
          color: Theme.of(context).colorScheme.onSurfaceVariant,
        ),
      ),
    );
  }
}

class _ButtonBindings extends StatefulWidget {
  const _ButtonBindings();

  @override
  State<_ButtonBindings> createState() => _ButtonBindingsState();
}

class _ButtonBindingsState extends State<_ButtonBindings> {
  ButtonAction _action = ButtonAction.pushToTalk;

  @override
  Widget build(BuildContext context) {
    final l = L.of(context);
    final state = AppStateScope.of(context);
    final learning = state.buttons.isLearning;
    final supportsGlobal = ButtonController.supportsGlobalHotkeys;
    final scheme = Theme.of(context).colorScheme;

    return Column(
      children: [
        for (final b in state.buttonBindings)
          ListTile(
            leading: const Icon(Icons.radio_button_checked),
            title: Text(b.displayName),
            subtitle: supportsGlobal && state.buttons.isGlobalRejected(b)
                ? Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    mainAxisSize: MainAxisSize.min,
                    children: [
                      Text(b.action.label(l)),
                      Text(
                        l.globalHotkeyUnavailable,
                        style: TextStyle(fontSize: 11, color: scheme.error),
                      ),
                    ],
                  )
                : supportsGlobal &&
                      !ButtonController.isSyntheticMediaKey(b.keyId) &&
                      !ButtonController.isSafeGlobalKey(
                        keyId: b.keyId,
                        modifiers: b.modifiers,
                      )
                ? Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    mainAxisSize: MainAxisSize.min,
                    children: [
                      Text(b.action.label(l)),
                      Text(
                        l.globalHotkeyRequiresModifier,
                        style: TextStyle(
                          fontSize: 11,
                          color: scheme.onSurfaceVariant,
                        ),
                      ),
                    ],
                  )
                : Text(b.action.label(l)),
            trailing:
                supportsGlobal && !ButtonController.isSyntheticMediaKey(b.keyId)
                ? _buildDesktopTrailing(context, l, state, b)
                : IconButton(
                    icon: const Icon(Icons.close),
                    tooltip: l.removeBinding,
                    onPressed: () => state.removeButtonBinding(
                      b.keyId,
                      modifiers: b.modifiers,
                    ),
                  ),
          ),
        if (state.buttonBindings.isEmpty)
          Padding(
            padding: const EdgeInsets.symmetric(horizontal: 20, vertical: 4),
            child: Text(l.noButtonsBound, style: const TextStyle(fontSize: 12)),
          ),
        Padding(
          padding: const EdgeInsets.fromLTRB(20, 12, 20, 4),
          child: Row(
            children: [
              Expanded(
                child: DropdownButtonFormField<ButtonAction>(
                  initialValue: _action,
                  isExpanded: true,
                  decoration: InputDecoration(
                    labelText: l.action,
                    contentPadding: const EdgeInsets.symmetric(
                      horizontal: 14,
                      vertical: 10,
                    ),
                  ),
                  items: [
                    for (final a in ButtonAction.values)
                      DropdownMenuItem(value: a, child: Text(a.label(l))),
                  ],
                  onChanged: (v) => setState(() => _action = v ?? _action),
                ),
              ),
              const SizedBox(width: 10),
              FilledButton.tonal(
                onPressed: learning
                    ? state.cancelLearningButton
                    : () => state.learnButton(_action, (b) {
                        if (!context.mounted) return;
                        ScaffoldMessenger.of(context).showSnackBar(
                          SnackBar(content: Text(l.boundButton(b.displayName))),
                        );
                      }),
                child: Text(learning ? l.cancel : l.learn),
              ),
            ],
          ),
        ),
        if (learning)
          Padding(
            padding: const EdgeInsets.fromLTRB(20, 4, 20, 12),
            child: Row(
              children: [
                const SizedBox(
                  width: 14,
                  height: 14,
                  child: CircularProgressIndicator(strokeWidth: 2),
                ),
                const SizedBox(width: 10),
                Expanded(
                  child: Text(
                    l.pressButtonNow,
                    style: const TextStyle(fontSize: 12),
                  ),
                ),
              ],
            ),
          ),
      ],
    );
  }

  Widget _buildDesktopTrailing(
    BuildContext context,
    L l,
    AppState state,
    ButtonBinding b,
  ) {
    final safeGlobal = ButtonController.isSafeGlobalKey(
      keyId: b.keyId,
      modifiers: b.modifiers,
    );
    return Row(
      mainAxisSize: MainAxisSize.min,
      children: [
        Tooltip(
          message: safeGlobal
              ? l.globalHotkeyTooltip
              : l.globalHotkeyRequiresModifier,
          child: InkWell(
            borderRadius: BorderRadius.circular(8),
            onTap: safeGlobal
                ? () => state.setButtonBindingGlobal(
                    b.keyId,
                    b.modifiers,
                    !b.global,
                  )
                : null,
            child: Padding(
              padding: const EdgeInsets.symmetric(horizontal: 4, vertical: 2),
              child: Row(
                mainAxisSize: MainAxisSize.min,
                children: [
                  Checkbox(
                    value: safeGlobal && b.global,
                    visualDensity: VisualDensity.compact,
                    materialTapTargetSize: MaterialTapTargetSize.shrinkWrap,
                    onChanged: safeGlobal
                        ? (v) => state.setButtonBindingGlobal(
                            b.keyId,
                            b.modifiers,
                            v ?? false,
                          )
                        : null,
                  ),
                  Text(
                    l.globalHotkey,
                    style: TextStyle(
                      fontSize: 12,
                      color: safeGlobal
                          ? null
                          : Theme.of(context).disabledColor,
                    ),
                  ),
                ],
              ),
            ),
          ),
        ),
        IconButton(
          icon: const Icon(Icons.close),
          tooltip: l.removeBinding,
          onPressed: () =>
              state.removeButtonBinding(b.keyId, modifiers: b.modifiers),
        ),
      ],
    );
  }
}

/// The proxy line, in the rider's language.
///
/// `ProxyConfig.description` builds the same sentence in English and is kept
/// for logs, where English is wanted. It was being shown in the interface too,
/// so a Russian settings screen read "Direct connection" under a switch whose
/// own label was translated.
String _proxyLine(L l, ProxyConfig c) {
  final proxy = c.proxy ?? '';
  return switch (c.source) {
    ProxySource.none => l.proxyDirect,
    ProxySource.system => l.proxySystemAt(proxy),
    ProxySource.environment => l.proxyEnvironmentAt(proxy),
    ProxySource.manual => l.proxyManualAt(proxy),
  };
}

class _ProxyTile extends StatelessWidget {
  const _ProxyTile();

  @override
  Widget build(BuildContext context) {
    final l = L.of(context);
    final state = AppStateScope.of(context);
    return Column(
      children: [
        SwitchListTile(
          secondary: const Icon(Icons.vpn_lock),
          title: Text(l.useSystemProxy),
          subtitle: Text(
            state.proxyEnabled
                ? _proxyLine(l, state.proxyConfig)
                : l.proxyOffDirect,
          ),
          value: state.proxyEnabled,
          onChanged: state.setProxyEnabled,
        ),
        if (state.proxyEnabled)
          ListTile(
            leading: const Icon(Icons.edit_outlined),
            title: Text(l.overrideProxy),
            subtitle: Text(state.manualProxy ?? l.detectedAutomatically),
            onTap: () => _editOverride(context, state),
          ),
      ],
    );
  }

  Future<void> _editOverride(BuildContext context, AppState state) async {
    final l = L.of(context);
    final controller = TextEditingController(text: state.manualProxy ?? '');
    final value = await showDialog<String?>(
      context: context,
      builder: (c) => AlertDialog(
        title: Text(l.proxyOverride),
        content: TextField(
          controller: controller,
          autofocus: true,
          autocorrect: false,
          decoration: InputDecoration(
            labelText: l.proxyHostPort,
            hintText: l.proxyHostPortHint,
            helperText: l.proxyAutoDetect,
          ),
        ),
        actions: [
          TextButton(onPressed: () => Navigator.pop(c), child: Text(l.cancel)),
          FilledButton(
            onPressed: () => Navigator.pop(c, controller.text),
            child: Text(l.save),
          ),
        ],
      ),
    );
    controller.dispose();
    if (value != null) await state.setManualProxy(value);
  }
}

/// The proxy that dials *servers*, as opposed to the one above it, which
/// fetches the public directory and profile files.
///
/// **Two tiles rather than one switch, and the wording has to earn it.** The
/// older one detects — environment, then the Windows registry — and a proxy a
/// browser is configured with is usually an HTTP one whose allow-list stops at
/// 443, so adopting it for a Mumble port would break connections that work
/// today. This one is therefore explicit: Direct unless a rider says
/// otherwise, with "System proxy settings" offered as a choice rather than
/// taken as an assumption.
class _ServerProxyTile extends StatefulWidget {
  const _ServerProxyTile();

  @override
  State<_ServerProxyTile> createState() => _ServerProxyTileState();
}

class _ServerProxyTileState extends State<_ServerProxyTile> {
  @override
  Widget build(BuildContext context) {
    final l = L.of(context);
    final proxies = ServerProxies.instance;
    final state = AppStateScope.of(context);
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        ListTile(
          leading: const Icon(Icons.swap_horiz),
          title: Text(l.proxyForServers),
          subtitle: Text(
            defaultProxySummary(l, proxies.mode, proxies.custom),
          ),
          onTap: () async {
            final choice = await showProxyEditor(
              context,
              defaultMode: proxies.mode,
              proxy: proxies.custom,
            );
            if (choice?.defaultMode == null) return;
            await proxies.setDefault(
              mode: choice!.defaultMode!,
              proxy: choice.proxy,
            );
            // Idle servers pick the new route up at once; a live one would be
            // dropped mid-conversation by a settings screen, which is not a
            // thing a settings screen should do.
            await state.reregisterIdleServers();
            if (mounted) setState(() {});
          },
        ),
        Padding(
          padding: const EdgeInsets.fromLTRB(16, 0, 16, 8),
          child: Text(
            l.proxyServersHelp,
            style: TextStyle(
              fontSize: 12,
              color: Theme.of(context).colorScheme.onSurfaceVariant,
            ),
          ),
        ),
        if (proxies.custom case final p?)
          ListTile(
            leading: const Icon(Icons.qr_code_2),
            title: Text(l.proxyShare),
            onTap: () => _shareProxy(context, p),
          ),
        if (proxies.mode != DefaultProxyMode.direct)
          SwitchListTile(
            secondary: const Icon(Icons.alt_route),
            title: Text(l.proxyChainServers),
            subtitle: Text(l.proxyChainServersHelp),
            value: proxies.chainServerProxies,
            onChanged: (v) async {
              await proxies.setDefault(
                mode: proxies.mode,
                proxy: proxies.custom,
                chainServerProxies: v,
              );
              await state.reregisterIdleServers();
              if (mounted) setState(() {});
            },
          ),
      ],
    );
  }
}

/// Shares the app's proxy as a link somebody else can open.
///
/// The https form, like a server invitation, because a private scheme does not
/// survive a messenger — and the same question about credentials, since a proxy
/// login in a link can be used by whoever receives it for anything at all.
Future<void> _shareProxy(BuildContext context, ServerProxy proxy) async {
  final l = L.of(context);
  final messenger = ScaffoldMessenger.of(context);
  var includeCredentials = false;

  if ((proxy.username ?? '').isNotEmpty) {
    final choice = await showDialog<bool>(
      context: context,
      builder: (c) => AlertDialog(
        title: Text(l.includePasswordTitle),
        content: Text(
          l.proxyShareWarning('${proxy.host}:${proxy.port}'),
          style: const TextStyle(fontSize: 13),
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(c, false),
            child: Text(l.withoutPassword),
          ),
          FilledButton(
            onPressed: () => Navigator.pop(c, true),
            child: Text(l.includeIt),
          ),
        ],
      ),
    );
    if (choice == null) return;
    includeCredentials = choice;
  }

  try {
    final link = await buildProxyLink(
      proxy: proxy,
      includeCredentials: includeCredentials,
      web: true,
    );
    await SharePlus.instance.share(ShareParams(text: link));
  } catch (e) {
    messenger.showSnackBar(SnackBar(content: Text('$e')));
  }
}

class _OverlayTile extends StatefulWidget {
  const _OverlayTile();

  @override
  State<_OverlayTile> createState() => _OverlayTileState();
}

class _OverlayTileState extends State<_OverlayTile>
    with WidgetsBindingObserver {
  bool _busy = false;

  /// Whether Android lets the window draw over other apps. Read separately
  /// from the switch, which shows the rider's preference: with the preference
  /// on and the permission refused, tapping the switch would turn the feature
  /// off instead of asking for the grant, so the grant gets its own action.
  bool? _permitted;

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addObserver(this);
    WidgetsBinding.instance.addPostFrameCallback((_) => _refreshPermission());
  }

  @override
  void dispose() {
    WidgetsBinding.instance.removeObserver(this);
    super.dispose();
  }

  /// Coming back from Android's settings is how the grant arrives.
  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (state == AppLifecycleState.resumed) _refreshPermission();
  }

  Future<void> _refreshPermission() async {
    if (!mounted) return;
    final state = AppStateScope.read(context);
    if (state.overlayKind != FloatingKind.androidOverlay) return;
    bool? permitted;
    try {
      permitted = await state.overlay.hasPermission();
    } catch (_) {
      return;
    }
    if (!mounted || permitted == _permitted) return;
    setState(() => _permitted = permitted);
  }

  Future<void> _grantPermission(AppState state) async {
    setState(() => _busy = true);
    final messenger = ScaffoldMessenger.of(context);
    final error = await state.enableOverlay();
    if (!mounted) return;
    setState(() => _busy = false);
    await _refreshPermission();
    if (error != null) showError(messenger, error);
  }

  /// Each platform grants a different set of controls, and on iOS the system
  /// owns the buttons outright. Saying which is which up front is the only way
  /// the mapping is ever discoverable — there is nowhere to label them.
  String _subtitleFor(FloatingKind kind) {
    switch (kind) {
      case FloatingKind.androidOverlay:
        return L.of(context).floatingAndroidBody;
      case FloatingKind.iosPictureInPicture:
        return L.of(context).floatingIosBody;
      case FloatingKind.none:
        return L.of(context).notAvailableHere;
    }
  }

  @override
  Widget build(BuildContext context) {
    final l = L.of(context);
    final state = AppStateScope.of(context);
    final kind = state.overlayKind;
    return Column(
      mainAxisSize: MainAxisSize.min,
      children: [
        SwitchListTile(
          secondary: _busy
              ? const SizedBox(
                  width: 20,
                  height: 20,
                  child: CircularProgressIndicator(strokeWidth: 2),
                )
              : const Icon(Icons.picture_in_picture_alt),
          title: Text(l.floatingWindow),
          subtitle: Text(_subtitleFor(kind)),
          isThreeLine: kind == FloatingKind.iosPictureInPicture,
          value: state.wantOverlay,
          onChanged: _busy
              ? null
              : (want) async {
                  setState(() => _busy = true);
                  final messenger = ScaffoldMessenger.of(context);
                  String? error;
                  if (want) {
                    error = await state.enableOverlay();
                  } else {
                    await state.disableOverlay();
                  }
                  if (!mounted) return;
                  setState(() => _busy = false);
                  await _refreshPermission();
                  if (error != null) {
                    showError(messenger, error);
                  }
                },
        ),
        if (kind == FloatingKind.androidOverlay &&
            state.wantOverlay &&
            _permitted == false)
          ListTile(
            key: const ValueKey('overlay-permission-missing'),
            leading: const SizedBox(width: 24),
            title: Text(
              l.floatingPermissionMissing,
              style: TextStyle(
                fontSize: 12,
                color: Theme.of(context).colorScheme.error,
              ),
            ),
            trailing: TextButton(
              onPressed: _busy ? null : () => _grantPermission(state),
              child: Text(l.floatingPermissionGrant),
            ),
          ),
        // A snackbar is gone in four seconds and this arrives after one. What
        // the system said has to stay on screen beside the switch that asked
        // it — and that includes success, because a window that opened and
        // cannot be seen looks exactly like one that never opened.
        if (state.overlayStatus case final status?)
          Padding(
            padding: const EdgeInsets.fromLTRB(72, 0, 20, 10),
            child: Text(
              status,
              style: TextStyle(
                fontSize: 11,
                color: Theme.of(context).colorScheme.onSurfaceVariant,
              ),
            ),
          ),
      ],
    );
  }
}

class _FingerprintTile extends StatefulWidget {
  const _FingerprintTile();

  @override
  State<_FingerprintTile> createState() => _FingerprintTileState();
}

class _FingerprintTileState extends State<_FingerprintTile> {
  String? _fp;

  @override
  void initState() {
    super.initState();
    // `Future.sync` so a bridge that is not initialised (a widget test, or a
    // failed engine load) lands in `catchError` instead of throwing out of
    // `initState` and taking the whole settings list down with it.
    Future.sync(clientCertificateFingerprint)
        .then((v) {
          if (mounted) setState(() => _fp = v);
        })
        .catchError((Object _) {
          if (mounted) setState(() => _fp = 'unavailable');
        });
  }

  @override
  Widget build(BuildContext context) {
    final l = L.of(context);
    final fp = _fp;
    return ListTile(
      leading: const Icon(Icons.badge_outlined),
      title: Text(l.certificateFingerprint),
      subtitle: Text(
        fp ?? 'Loading…',
        style: const TextStyle(fontFamily: 'monospace', fontSize: 11),
      ),
      trailing: fp == null
          ? null
          : IconButton(
              icon: const Icon(Icons.copy),
              tooltip: l.copy,
              onPressed: () async {
                await Clipboard.setData(ClipboardData(text: fp));
                if (!context.mounted) return;
                ScaffoldMessenger.of(context).showSnackBar(
                  SnackBar(content: Text(L.of(context).fingerprintCopied)),
                );
              },
            ),
    );
  }
}

/// The part of a screen that follows the app state, and only that part.
///
/// [AppStateScope] is an `InheritedNotifier`, so reading it subscribes: a call
/// in a screen's own `build` rebuilds that screen's whole subtree on every
/// `notifyListeners()`. This screen has 875 widgets on it and four small
/// controls that actually follow the state, so it wrapped each of those four
/// rather than reading at the root — 13 ms a notification became 0.4 ms, on a
/// screen a rider may well have open while the audio engine is running and
/// notifying twice a second.
///
/// Not a general-purpose helper to reach for everywhere. Where the state is
/// read once for a value that cannot change, [AppStateScope.read] is cheaper
/// still and says so; this is for values that genuinely move.
class _SectionHeader extends StatelessWidget {
  const _SectionHeader(this.text, {this.experimental = false});
  final String text;

  /// Puts the experimental badge beside the heading.
  ///
  /// **On the heading rather than in the explainer below it**, because the
  /// explainer is the part a rider scrolling for a switch goes past. A heading
  /// is read even when nothing under it is, so that is where a word that
  /// changes whether somebody should turn the thing on belongs.
  final bool experimental;

  @override
  Widget build(BuildContext context) {
    final title = Text(
      text.toUpperCase(),
      style: TextStyle(
        fontSize: 12,
        fontWeight: FontWeight.w800,
        letterSpacing: 1.1,
        color: Theme.of(context).colorScheme.primary,
      ),
    );
    return Padding(
      padding: const EdgeInsets.fromLTRB(20, 20, 20, 4),
      child: experimental
          ? Row(
              children: [
                Flexible(child: title),
                const SizedBox(width: 8),
                const ExperimentalBadge(),
              ],
            )
          : title,
    );
  }
}

/// The explainer's cautious sibling: why a feature is badged experimental.
///
/// Same size and colour as `_Explainer` because it is the same kind of text —
/// the icon is the whole difference, and that is on purpose. Painting it in
/// `error` would say the feature is broken, and it is not; it is unmeasured,
/// which is a different claim and the one worth making.
class _ExperimentalNote extends StatelessWidget {
  const _ExperimentalNote(this.text);
  final String text;

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    return Padding(
      padding: const EdgeInsets.fromLTRB(20, 0, 20, 10),
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Padding(
            padding: const EdgeInsets.only(top: 1),
            child: Icon(
              Icons.science_outlined,
              size: 14,
              color: scheme.tertiary,
            ),
          ),
          const SizedBox(width: 6),
          Expanded(
            child: Text(
              text,
              style: TextStyle(fontSize: 12, color: scheme.onSurfaceVariant),
            ),
          ),
        ],
      ),
    );
  }
}

class _Explainer extends StatelessWidget {
  const _Explainer(this.text);
  final String text;

  @override
  Widget build(BuildContext context) {
    return Padding(
      padding: const EdgeInsets.fromLTRB(20, 0, 20, 10),
      child: Text(
        text,
        style: TextStyle(
          fontSize: 12,
          color: Theme.of(context).colorScheme.onSurfaceVariant,
        ),
      ),
    );
  }
}

/// Which build this is, at the foot of the settings screen.
///
/// The first question asked of any bug report, and until now the answer was
/// not in the app at all — a tester had to go to TestFlight or the Play
/// listing to find it, and on a sideloaded build there was nowhere to look.
/// The build number is the part that matters: the marketing version stays
/// still for months while the number underneath it changes with every upload.
class _VersionFooter extends StatefulWidget {
  const _VersionFooter();

  @override
  State<_VersionFooter> createState() => _VersionFooterState();
}

class _VersionFooterState extends State<_VersionFooter> {
  String? _text;

  @override
  void initState() {
    super.initState();
    unawaited(_load());
  }

  Future<void> _load() async {
    try {
      final info = await PackageInfo.fromPlatform();
      if (!mounted) return;
      setState(
        () => _text = '${info.appName} ${info.version} (${info.buildNumber})',
      );
    } catch (_) {
      // Nothing to show and nothing to say about it: an absent version line
      // is a smaller problem than an error where a version should be.
    }
  }

  @override
  Widget build(BuildContext context) {
    final text = _text;
    if (text == null) return const SizedBox(height: 16);

    return Center(
      // Selectable so it can be copied into a report rather than copied out
      // by eye, which is where build numbers get transposed.
      child: SelectableText(
        text,
        style: TextStyle(
          fontSize: 11,
          color: Theme.of(context).colorScheme.onSurfaceVariant,
        ),
      ),
    );
  }
}
