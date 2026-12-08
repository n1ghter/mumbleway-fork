import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:mumbleway/l10n/app_localizations.dart';
import 'package:mumbleway/screens/settings_screen.dart';
import 'package:mumbleway/services/button_controller.dart';
import 'package:mumbleway/state/app_state.dart';
import 'package:shared_preferences/shared_preferences.dart';

/// Learning a button lives on the singleton controller, so leaving Settings
/// mid-Learn must end it: otherwise the learner stays armed and Android keeps
/// the media session that takes play/pause away from the music player.
void main() {
  final buttons = ButtonController.instance;

  setUp(() {
    SharedPreferences.setMockInitialValues({});
    buttons.cancelLearning();
    buttons.setBindings(const []);
  });

  tearDown(() {
    buttons.onAndroidLearningForTest = null;
    buttons.cancelLearning();
  });

  testWidgets('closing Settings during Learn ends learning', (t) async {
    final state = AppState();
    addTearDown(state.dispose);
    state.markReadyForTesting();

    final nav = GlobalKey<NavigatorState>();
    await t.pumpWidget(
      AppStateScope(
        state: state,
        child: MaterialApp(
          navigatorKey: nav,
          localizationsDelegates: L.localizationsDelegates,
          supportedLocales: L.supportedLocales,
          home: const Scaffold(body: SizedBox()),
        ),
      ),
    );

    nav.currentState!.push(
      MaterialPageRoute<void>(builder: (_) => const SettingsScreen()),
    );
    await t.pump();
    await t.pump(const Duration(milliseconds: 400));

    final sent = <bool>[];
    buttons.onAndroidLearningForTest = sent.add;
    buttons.learnNext((_, _) {});
    expect(buttons.isLearning, isTrue);
    expect(sent.last, isTrue);

    nav.currentState!.pop();
    // Let the pop transition finish and the route be disposed.
    for (var i = 0; i < 10; i++) {
      await t.pump(const Duration(milliseconds: 100));
    }
    expect(find.byType(SettingsScreen), findsNothing);

    expect(buttons.isLearning, isFalse, reason: 'learner left armed');
    expect(sent.last, isFalse, reason: 'learnMediaButtons(false) not sent');
  });
}
