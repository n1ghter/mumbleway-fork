import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:mumbleway/services/button_controller.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  const channel = MethodChannel('mumbleway/buttons');
  final messenger =
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
  final buttons = ButtonController.instance;
  const playPause = 85;

  Future<void> sendNative(String method, Object arguments) async {
    final data = const StandardMethodCodec().encodeMethodCall(
      MethodCall(method, arguments),
    );
    await messenger.handlePlatformMessage(channel.name, data, (_) {});
  }

  Future<void> mediaKey(bool pressed) =>
      sendNative('mediaButton', {'keyCode': playPause, 'pressed': pressed});

  setUp(() {
    debugDefaultTargetPlatformOverride = TargetPlatform.android;
    messenger.setMockMethodCallHandler(channel, (_) async => null);
    buttons.onTransmit = null;
    buttons.dispose();
    buttons.setAndroidCallActive(false);
    buttons.cancelLearning();
    buttons.setBindings([
      ButtonBinding(
        keyId: ButtonController.mediaKeyId(playPause),
        action: ButtonAction.pushToTalk,
      ),
    ]);
    buttons.install();
  });

  tearDown(() {
    buttons.onTransmit = null;
    buttons.setAndroidCallActive(false);
    buttons.cancelLearning();
    buttons.setBindings(const []);
    buttons.dispose();
    debugDefaultTargetPlatformOverride = null;
    messenger.setMockMethodCallHandler(channel, null);
  });

  test('the last call clears held PTT even without a key-up', () async {
    final transmit = <bool>[];
    buttons.onTransmit = transmit.add;
    buttons.setAndroidCallActive(true);
    await mediaKey(true);
    expect(transmit, [true]);

    buttons.setAndroidCallActive(false);
    expect(transmit, [true, false]);
    // A queued key-down must not re-key after teardown. No release delivery
    // is assumed while Android has handed media keys back to another app.
    await mediaKey(true);
    expect(transmit, [true, false]);

    buttons.setAndroidCallActive(true);
    await mediaKey(true);
    await mediaKey(false);
    expect(transmit, [true, false, true, false]);
  });

  test(
    'the media toggle cannot carry transmission into the next call',
    () async {
      buttons.setBindings([
        ButtonBinding(
          keyId: ButtonController.mediaKeyId(playPause),
          action: ButtonAction.toggleTransmit,
        ),
      ]);
      final transmit = <bool>[];
      buttons.onTransmit = transmit.add;
      Future<void> click() async {
        await mediaKey(true);
        await mediaKey(false);
      }

      buttons.setAndroidCallActive(true);
      await click();
      expect(transmit, [true]);

      buttons.setAndroidCallActive(false);
      expect(transmit, [true, false]);
      await click(); // Late callback or an idle media session used for Learn.
      buttons.setAndroidCallActive(true);
      expect(transmit, [true, false], reason: 'the new call starts idle');

      await click();
      await click();
      expect(transmit, [true, false, true, false]);
    },
  );

  test('after Learn misses a release, a fresh press still unkeys', () async {
    final transmit = <bool>[];
    buttons.onTransmit = transmit.add;
    buttons.learnNext((_, _) {});
    await mediaKey(true);
    expect(buttons.isLearning, isFalse);
    expect(transmit, isEmpty);

    buttons.setAndroidCallActive(true);
    await mediaKey(true);
    await mediaKey(false);
    expect(transmit, [true, false]);
  });

  test('actual native capture overrides a stale query reply', () async {
    final oldReply = Completer<String>();
    messenger.setMockMethodCallHandler(channel, (call) async {
      if (call.method == 'captureMediaButtons') return oldReply.future;
      return null;
    });
    buttons.setBindings(buttons.bindings);
    await sendNative('mediaCaptureChanged', false);
    oldReply.complete('listening');
    await Future<void>.delayed(Duration.zero);
    expect(buttons.captureState, 'idle');
    await sendNative('mediaCaptureChanged', true);
    expect(buttons.captureState, 'listening');
  });
}
