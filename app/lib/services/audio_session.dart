import 'dart:io' show Platform;

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';

/// What the platform said when asked for a microphone.
class AudioSessionState {
  const AudioSessionState({
    required this.granted,
    required this.inputChannels,
    required this.sampleRate,
    this.route = 0,
    this.headset = false,
    this.error,
    this.capturing = true,
    this.sessionRebuilt = false,
  });

  /// Whether the platform tore its session down and built it again.
  ///
  /// **The engine's streams do not survive that**, and `AudioSession.swift`
  /// has said so in a comment all along: deactivating stops the audio unit and
  /// interrupts the stream the engine has open on it. Nothing acted on it, so
  /// stopping capture on a Bluetooth route left a rider with a dead microphone
  /// *and* a dead speaker — reported as capture stopping and then nothing
  /// happening at all: no cue, and no taps heard on either microphone.
  ///
  /// Commanded rather than observed, which is the point of carrying it: the
  /// platform deactivated the session, so it knows. The route code in the same
  /// reply is read immediately afterwards, when the route has by definition
  /// not settled, so keying the rebuild on that changing missed it.
  final bool sessionRebuilt;

  /// Whether the user has allowed recording.
  final bool granted;

  /// How many input channels the hardware offers once the session is live.
  ///
  /// Zero after a successful configuration means there is genuinely nothing to
  /// record from — no built-in microphone, or a headset that has just been
  /// unplugged. Worth distinguishing from a refusal, because the two need
  /// different things from the user.
  ///
  /// Negative means the question was never put, on a platform with no session
  /// to put it to. Not the same as zero, and treating it as zero would refuse
  /// to start the engine on every desktop.
  ///
  /// **And a third case now: zero is expected, not a fault, when the session is
  /// listening only.** See [capturing] — the listening state of
  /// `docs/CAPTURE_ON_DEMAND.md` has no input by design, so reading zero there
  /// as "nothing to record from" would have stopped the engine ever starting
  /// and made the state unreachable.
  final int inputChannels;

  final double sampleRate;

  /// Which microphone the platform put us on, as the code the decision log
  /// carries. See `Recorded::route` in `record.rs` for the table; 0 means it
  /// did not say, which is every platform without a session.
  final int route;

  /// Whether a headset is attached at all, whichever microphone is live.
  ///
  /// **Not [route], and the difference is the point.** The listening session
  /// prefers the phone's own microphone deliberately, so a rider in pocket
  /// mode with a helmet on their head reports route 1 — and pocket mode only
  /// makes sense when there is a helmet. The platform sides read the *output*
  /// route for this, which names the helmet whether or not its microphone is
  /// the live one.
  ///
  /// False on a platform with no session to ask, which is every desktop.
  final bool headset;

  /// What the platform said went wrong, if configuring the session failed
  /// outright rather than merely being refused.
  final String? error;

  /// Whether capture was asked for at all.
  ///
  /// True for everything that existed before the listening state, so no caller
  /// changes meaning by not mentioning it.
  final bool capturing;

  /// Whether the engine can be started on this session.
  ///
  /// The `capturing` term is what keeps the old meaning of zero intact: when
  /// capture was asked for, zero channels still means "nothing to record from"
  /// and still refuses. When it was not, zero is the expected answer and
  /// readiness is [AudioSessionBridge.startCapture]'s to report instead.
  bool get usable => granted && (!capturing || inputChannels != 0);

  /// The state on platforms that have no session to configure.
  static const notNeeded = AudioSessionState(
    granted: true,
    inputChannels: -1,
    sampleRate: 0,
  );
}

/// Prepares the iOS audio session before anything tries to open the microphone.
///
/// iOS starts every app in a playback-only category, and in that state it
/// reports zero input channels rather than an error. The audio engine then
/// fails inside CoreAudio with "channel count must be at least 1" — accurate
/// about the symptom, silent about the cause, and impossible to reproduce
/// anywhere but a real device, since no other platform has a session at all.
class AudioSessionBridge {
  AudioSessionBridge._();
  static final AudioSessionBridge instance = AudioSessionBridge._();

  static const _channel = MethodChannel('mumbleway/audioSession');

  /// Called when a phone call or a Siri request ended and the session came
  /// back. `sessionRebuilt` is true when the platform reactivated its audio
  /// session so the engine knows to reopen its streams.
  void Function(bool sessionRebuilt)? onResumed;

  void Function()? onInterruptionBegan;
  bool Function()? shouldResumeInterruptedAudio;

  bool _handlerInstalled = false;

  /// Whether this platform has something to arrange before the microphone
  /// will work.
  ///
  /// iOS has a session to configure. Android has a permission to ask for, which
  /// the manifest alone never grants — recording without it returns silence
  /// rather than an error, so the meter sat at zero on every device and nothing
  /// said why. Desktop has neither.
  bool get isNeeded {
    if (kIsWeb) return false;
    try {
      return Platform.isIOS || Platform.isAndroid;
    } catch (_) {
      // Platform is unavailable under some test harnesses.
      return false;
    }
  }

  /// Called when another app takes the microphone, and again when it gives it
  /// back.
  ///
  /// **Android hands the loser of a contest for the microphone digital silence,
  /// not an error.** Two apps may capture at once from Android 10 and only one
  /// gets real audio; a navigation app listening for voice commands is the
  /// common case. Nothing in the stream distinguishes that from a quiet room,
  /// so without this the report that arrives is "nobody can hear me" and every
  /// stage of the chain is working perfectly on the silence it was given.
  void Function(bool silenced)? onMicSilenced;

  /// Called when the platform moves the microphone to a different device.
  ///
  /// **This used to be sent and silently dropped.** iOS has always invoked
  /// `routeChanged`, and the handler below only knew `resumed` and
  /// `micSilenced` — so a headset reconnecting mid-ride left the route the
  /// engine was told about frozen at whatever it was during the last
  /// [activate]. Every recording made afterwards carried the wrong route code,
  /// which is the one column that exists because audio does not say what
  /// captured it.
  ///
  /// The route is [AudioSessionState.route]; see `Recorded::route` in
  /// `record.rs` for the table.
  void Function(AudioSessionState state)? onRouteChanged;

  /// What the platform's audio session just decided, as a line for the log.
  ///
  /// **Because none of it was visible.** The iOS side logs with `NSLog`, which
  /// reaches a Mac's console and nothing a rider can read or send — so every
  /// fault in capture-on-demand was diagnosed from a recording and a guess
  /// about what the session had done, three times in a row, and twice the
  /// guess was right about a real bug and wrong about the one being reported.
  void Function(String line)? onSessionEvent;

  void _ensureHandler() {
    if (_handlerInstalled) return;
    _handlerInstalled = true;
    _channel.setMethodCallHandler((call) async {
      if (call.method == 'interruptionBegan') {
        onInterruptionBegan?.call();
        return null;
      }
      if (call.method == 'shouldResumeInterruptedAudio') {
        return shouldResumeInterruptedAudio?.call() ?? false;
      }
      if (call.method == 'resumed') {
        final args = call.arguments;
        final sessionRebuilt = args is Map && args['sessionRebuilt'] == true;
        onResumed?.call(sessionRebuilt);
      }
      if (call.method == 'micSilenced') {
        onMicSilenced?.call(call.arguments == true);
      }
      // The platform session saying what it just did and why. Forwarded to a
      // sink the app can show and a rider can send; see `onSessionEvent`.
      if (call.method == 'sessionEvent') {
        final text = call.arguments;
        if (text is String) onSessionEvent?.call(text);
      }
      if (call.method == 'routeChanged') {
        final a = call.arguments;
        final m = a is Map ? a : const <Object?, Object?>{};
        onRouteChanged?.call(
          AudioSessionState(
            granted: true,
            inputChannels: (m['inputChannels'] as num?)?.toInt() ?? -1,
            sampleRate: (m['sampleRate'] as num?)?.toDouble() ?? 0,
            route: (m['route'] as num?)?.toInt() ?? 0,
            headset: m['headset'] == true,
            sessionRebuilt: m['sessionRebuilt'] == true,
          ),
        );
      }
      return null;
    });
  }

  /// Takes the platform's audio session live for a call.
  ///
  /// Separate from [prepare] because the two answer different questions at
  /// different times. Permission is asked for once, at startup, and is a
  /// property of the install; the session is live only while there is a
  /// conversation, and holding it the rest of the time lights the recording
  /// indicator and drags a Bluetooth headset onto the hands-free profile,
  /// where everything else the rider listens to sounds like a telephone.
  ///
  /// Called while a connection is being set up rather than when the first word
  /// is spoken. Activation is not instant and can be refused outright by a
  /// phone call holding a session that will not mix, and neither is worth
  /// discovering half-way through a sentence.
  /// **This always starts capturing**, and the flag that used to decide
  /// otherwise is gone.
  ///
  /// It took a `captureOnDemand` which stopped at the listening state, and the
  /// tap mode passed it at connect time — so connecting was the moment that
  /// decided whether the microphone opened, and getting it wrong produced a
  /// rider who was listening when they meant to talk. Pocket mode closes the
  /// microphone *afterwards*, through [stopCapture], on an act the rider
  /// performs deliberately. One path through activation, and the only thing
  /// that can close a microphone is the thing whose name says so.
  Future<AudioSessionState> activate({bool voiceProcessing = false}) async {
    if (!isNeeded) return AudioSessionState.notNeeded;
    _ensureHandler();
    try {
      // Passed with the call because iOS can only choose a session mode while
      // it is configuring one, and Android reads it when the capture stream is
      // built. Neither can be told later and act on it now.
      final r = await _channel.invokeMapMethod<String, dynamic>('activate', {
        'voiceProcessing': voiceProcessing,
      });
      return AudioSessionState(
        granted: true,
        inputChannels: r?['ok'] == true
            ? (r?['inputChannels'] as num?)?.toInt() ?? 0
            : 0,
        sampleRate: (r?['sampleRate'] as num?)?.toDouble() ?? 0,
        route: (r?['route'] as num?)?.toInt() ?? 0,
        headset: r?['headset'] == true,
        error: r?['error'] as String?,
        capturing: true,
      );
    } on MissingPluginException {
      // An older platform side. Let the engine try rather than refusing: it
      // either works or produces the error this exists to explain.
      return AudioSessionState.notNeeded;
    } on PlatformException catch (e) {
      return AudioSessionState(
        granted: true,
        inputChannels: 0,
        sampleRate: 0,
        error: e.message,
      );
    }
  }

  /// Takes the hands-free profile, so there is a microphone.
  ///
  /// Asynchronous because an SCO link has to be negotiated and the answer is
  /// what the cue depends on: telling a rider they may speak is only honest
  /// once input is genuinely live. Returns the route it ended up on, which is
  /// the value a transition is *asserted* against — the audio chain is never
  /// told whether capture is on, so it will transmit whatever it is handed.
  Future<AudioSessionState> startCapture() async {
    if (!isNeeded) return AudioSessionState.notNeeded;
    _ensureHandler();
    try {
      final r = await _channel.invokeMapMethod<String, dynamic>('startCapture');
      return AudioSessionState(
        granted: true,
        inputChannels: r?['ok'] == true
            ? (r?['inputChannels'] as num?)?.toInt() ?? 0
            : 0,
        sampleRate: (r?['sampleRate'] as num?)?.toDouble() ?? 0,
        route: (r?['route'] as num?)?.toInt() ?? 0,
        headset: r?['headset'] == true,
        error: r?['error'] as String?,
        capturing: true,
        sessionRebuilt: r?['sessionRebuilt'] == true,
      );
    } on MissingPluginException {
      return AudioSessionState.notNeeded;
    } on PlatformException catch (e) {
      return AudioSessionState(
        granted: true,
        inputChannels: 0,
        sampleRate: 0,
        error: e.message,
        capturing: true,
      );
    }
  }

  // **No "others are talking" signal, on either platform.** Ducking is
  // withdrawn: on iOS it could not be withdrawn mid-session without dropping
  // another app's output route, and on Android it worked but was dropped with
  // it so there is one behaviour rather than two. `AudioSession.swift`'s
  // `setCapturingCategory` and `AudioRouting.kt` carry the measurements.

  /// Gives the profile back and keeps the session.
  ///
  /// Best effort, like [deactivate]: output carries on either way, and the
  /// worst case is music that stays narrowband until the next transition —
  /// which is where the app already was before any of this.
  Future<AudioSessionState> stopCapture() async {
    if (!isNeeded) return AudioSessionState.notNeeded;
    try {
      final r = await _channel.invokeMapMethod<String, dynamic>('stopCapture');
      return AudioSessionState(
        granted: true,
        inputChannels: 0,
        sampleRate: (r?['sampleRate'] as num?)?.toDouble() ?? 0,
        route: (r?['route'] as num?)?.toInt() ?? 0,
        headset: r?['headset'] == true,
        error: r?['error'] as String?,
        sessionRebuilt: r?['sessionRebuilt'] == true,
      );
    } catch (_) {
      // An older platform side, or a profile that was not ours to release.
      return AudioSessionState.notNeeded;
    }
  }

  /// Hands the session back when the last call ends.
  ///
  /// Best effort on purpose: failing to put the session down costs battery,
  /// not function, and there is nothing the rider could do about it. The next
  /// [activate] takes it back regardless.
  Future<void> deactivate() async {
    if (!isNeeded) return;
    try {
      await _channel.invokeMethod<bool>('deactivate');
    } catch (_) {
      // Older platform side, or a session that was not ours to release.
    }
  }

  /// Asks for the microphone.
  ///
  /// Must complete before the engine starts. Everywhere else this is a no-op
  /// that reports success, so the caller has one code path.
  Future<AudioSessionState> prepare() async {
    if (!isNeeded) return AudioSessionState.notNeeded;
    _ensureHandler();
    try {
      final r = await _channel.invokeMapMethod<String, dynamic>('prepare');
      return AudioSessionState(
        granted: r?['granted'] == true,
        inputChannels: (r?['inputChannels'] as num?)?.toInt() ?? 0,
        sampleRate: (r?['sampleRate'] as num?)?.toDouble() ?? 0,
      );
    } on MissingPluginException {
      // An older build of the native side. Let the engine try: it either works
      // or produces the error this exists to explain, and refusing to start
      // would be worse than either.
      return AudioSessionState.notNeeded;
    } on PlatformException catch (e) {
      return AudioSessionState(
        granted: true,
        inputChannels: 0,
        sampleRate: 0,
        error: e.message,
      );
    }
  }
}
