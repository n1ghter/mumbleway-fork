import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import '../l10n/app_localizations.dart';
import '../services/secret_store.dart';
import '../services/server_proxy.dart';
import '../src/rust/api/mumbleway.dart';
import '../state/app_state.dart';
import '../widgets/app_bar_title.dart';
import '../widgets/proxy_editor.dart';
import '../widgets/error_snack.dart';
import '../widgets/language_button.dart';
import 'import_screen.dart';
import '../widgets/qr_intake_button.dart';
import 'public_servers_screen.dart';

/// Form for adding a server, or editing one already saved.
///
/// One screen for both because the fields are identical and the difference is
/// entirely in what happens on save. Two screens would be two places to keep a
/// validation rule in step.
/// A button that moves its icon above the label when the two will not fit
/// beside each other.
///
/// **The icon keeps its job and the label gets the width.** Beside the text a
/// glyph and its gap cost about a third of what one of these buttons has on a
/// narrow phone, which was enough to break «Публичные» in half — a word split
/// down the middle reads as a rendering fault rather than as a long label.
/// Above the text it costs a line of height, which the row has to give: it is
/// already sized to its tallest member, and height is the one dimension not in
/// short supply here.
///
/// So the glyph sits beside the label if and only if what remains beside it is
/// at least as wide as the label's longest single word, which is exactly the
/// condition for never having to break inside one. Otherwise it goes above and
/// the label gets the whole width.
///
/// Measured against the real style rather than assumed: the same two words are
/// 84.6 px in one language and 126.9 in the other, and a rule written for
/// either would be wrong for the rest. It measures the longest *word*, not the
/// whole label — wrapping between words is fine and expected on a narrow
/// phone, so a rule keyed on the label fitting whole would move the glyph on
/// screens where it was doing no harm.
class _LabelFirstButton extends StatelessWidget {
  const _LabelFirstButton({
    required this.label,
    required this.icon,
    required this.width,
    required this.onPressed,
  });

  final String label;
  final IconData icon;

  /// What this button will be laid out at. Passed in rather than measured,
  /// because the decision has to be made while building the child and a widget
  /// cannot see its own size until after that.
  final double width;

  final VoidCallback onPressed;

  /// Width of the glyph and the gap `OutlinedButton.icon` puts after it.
  static const double _glyph = 18 + 8;

  @override
  Widget build(BuildContext context) {
    final style = Theme.of(context).textTheme.labelLarge;
    final scale = MediaQuery.textScalerOf(context);
    var longestWord = 0.0;
    for (final word in label.split(RegExp(r'\s+'))) {
      final painter = TextPainter(
        text: TextSpan(text: word, style: style),
        textDirection: Directionality.of(context),
        textScaler: scale,
      )..layout();
      longestWord = longestWord > painter.width ? longestWord : painter.width;
    }

    // The inset below, both sides, plus the glyph if it is drawn.
    const inset = 6.0 * 2;
    final room = width - inset;
    final text = Text(label, textAlign: TextAlign.center);
    if (room - _glyph >= longestWord) {
      return OutlinedButton.icon(
        style: _roomForWords,
        onPressed: onPressed,
        icon: Icon(icon, size: 18),
        label: text,
      );
    }
    return OutlinedButton(
      style: _roomForWords,
      onPressed: onPressed,
      child: Column(
        mainAxisSize: MainAxisSize.min,
        children: [Icon(icon, size: 18), const SizedBox(height: 4), text],
      ),
    );
  }
}

/// What a button looks like when the label needs the room more than the frame
/// does.
///
/// **Measured, because the default is more generous than it looks.**
/// `OutlinedButton` reserves 24 device pixels either side, and on a 360 dp
/// phone these two share a row with the QR glyph — so a 114 px button was
/// handing its label 66. That is narrower than the single word «Публичные»,
/// which is 127, so Russian had no choice but to break inside it.
///
/// Dropping the icons came first and was not enough on its own; this is the
/// other half. Eight pixels is still a visible inset and it is the difference
/// between a label that wraps between words and one that wraps through them.
final ButtonStyle _roomForWords = OutlinedButton.styleFrom(
  padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 12),
);

/// Below this many device pixels of available width, the two word buttons
/// stop sharing a row.
///
/// Derived rather than picked: the longest single word in either language is
/// «Публичные» at 127 px, "Импорт" needs 85, the glyph button takes 48 and the
/// two gaps 20 — which is 280 before either button's own inset. 340 leaves that
/// enough slack to survive a font that renders a little wider, and puts a
/// 360 dp phone on the two-row side, which is where it belongs.
const double _oneRowNeeds = 340;

class AddServerScreen extends StatefulWidget {
  const AddServerScreen({super.key, this.existing, this.prefill});

  /// The server being edited, or null when adding a new one.
  final SavedServer? existing;

  /// Details to start a *new* entry from, rather than one to edit.
  ///
  /// What arrives from a scanned code or a `mumble://` link followed from
  /// outside the app. Deliberately not [existing]: nothing has been saved yet,
  /// the form is still a draft, and the rider can change any of it — or back
  /// out — before anything is written. A link is a suggestion, not an
  /// instruction.
  final SavedServer? prefill;

  @override
  State<AddServerScreen> createState() => _AddServerScreenState();
}

class _AddServerScreenState extends State<AddServerScreen> {
  final _form = GlobalKey<FormState>();
  final _name = TextEditingController();
  final _host = TextEditingController();
  final _port = TextEditingController();
  final _user = TextEditingController();
  final _password = TextEditingController();
  bool _saving = false;
  bool _suggested = false;

  /// The name this app made up when the device gave none, if it did. The
  /// hint shows only while the field still holds exactly that.
  String? _madeUpName;

  bool get _editing => widget.existing != null;

  /// How this server is reached, which is not a text field and so is held
  /// here rather than in a controller.
  ServerProxyMode _proxyMode = ServerProxyMode.useDefault;
  ServerProxy? _proxy;

  /// Sets the route without opening the sheet, for tests.
  ///
  /// The sheet is a modal with its own sheet-sized assumptions; what the tests
  /// are about is whether a choice survives the save, which is this state and
  /// the two branches of `_submit`.
  @visibleForTesting
  void setProxyForTesting(ServerProxyMode mode, ServerProxy? proxy) {
    setState(() {
      _proxyMode = mode;
      _proxy = proxy;
    });
  }

  /// Where the form's contents came from.
  ///
  /// Kept because the entry carries things this form has no field for — the
  /// default channel, the pinned certificate — and they have to survive a save.
  /// It is not simply `widget.prefill`: a code scanned from the shortcuts row
  /// refills the form in place, and the channel from *that* invitation is the
  /// one that should be saved.
  SavedServer? _source;

  @override
  void initState() {
    super.initState();
    final source = widget.existing ?? widget.prefill;
    _source = source;
    if (source == null) {
      // 64738 is Mumble's registered port and the answer the engine gives.
      // Falling back to it rather than letting this throw: the engine may not
      // be up — startup failed, or this is a test — and a screen that cannot
      // draw at all is a worse failure than a port field the user can edit.
      var port = 64738;
      try {
        port = defaultPort();
      } catch (_) {}
      _port.text = port.toString();
      return;
    }
    _name.text = source.name;
    _host.text = source.host;
    _port.text = source.port.toString();
    _user.text = source.username;
    _password.text = source.password ?? '';
    _proxyMode = source.proxyMode;
    _proxy = source.proxy;
  }

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    if (_suggested || widget.existing != null) return;
    _suggested = true;
    if (widget.prefill != null) {
      // An invitation without a name is filled with our own suggestion,
      // which may be one we made up.
      unawaited(_loadMadeUpName());
      return;
    }
    // Not initState: reading an InheritedWidget is only legal once
    // dependencies are established, and `_suggestUsername` reads AppStateScope.
    // A name to connect under, so the field is not simply blank and in the
    // way. Derived from the device rather than shared or invented, and only
    // a suggestion — it is an ordinary editable field.
    unawaited(_suggestUsername());
  }

  /// Fills the username field with the device's own suggestion.
  ///
  /// Asynchronous because the answer comes from the platform, so the field is
  /// briefly empty. Only filled if it still is: a rider who types faster than
  /// a method channel answers should not have their name replaced.
  Future<void> _suggestUsername() async {
    // A suggestion, and only that. If the platform cannot answer — no engine,
    // an older host, a test — the field stays empty and the rider types a
    // name, which is what the field is for. Failing to guess is not a reason
    // to fail to draw the form.
    final String name;
    try {
      name = await AppStateScope.read(context).suggestedUsername();
    } catch (_) {
      return;
    }
    if (!mounted || _user.text.isNotEmpty) return;
    _user.text = name;
    // The suggestion may have just been made up; learn that from its source.
    await _loadMadeUpName();
  }

  Future<void> _loadMadeUpName() async {
    String? made;
    try {
      made = await AppStateScope.read(context).madeUpUsername();
    } catch (_) {
      return;
    }
    if (!mounted || made == _madeUpName) return;
    setState(() => _madeUpName = made);
  }

  /// Refills the form from a scanned invitation.
  ///
  /// In place rather than on a new screen. This form is where the scan was
  /// started from, so a second copy of it stacked on top is one the rider has
  /// to save and then back out of — and saving popped them onto the empty
  /// first copy rather than onto their server list.
  void _fillFrom(SavedServer server) {
    setState(() {
      _source = server;
      _name.text = server.name;
      _host.text = server.host;
      _port.text = server.port.toString();
      _user.text = server.username;
      _password.text = server.password ?? '';
    });
  }

  @override
  void dispose() {
    for (final c in [_name, _host, _port, _user, _password]) {
      c.dispose();
    }
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final l = L.of(context);
    return Scaffold(
      appBar: AppBar(
        title: AppBarTitle(
          _editing ? l.editServer : l.addServer,
          showIcon: false,
        ),
        actions: const [LanguageButton()],
      ),
      body: Form(
        key: _form,
        child: ListView(
          padding: const EdgeInsets.all(16),
          children: [
            // Only useful when starting from nothing; while editing they would
            // navigate away from unsaved changes.
            if (!_editing) ...[
              _Shortcuts(onInvitation: _fillFrom),
              const SizedBox(height: 8),
            ],
            TextFormField(
              controller: _name,
              textInputAction: TextInputAction.next,
              decoration: InputDecoration(
                labelText: l.displayName,
                hintText: l.displayNameHint,
                prefixIcon: const Icon(Icons.label_outline),
              ),
              validator: (v) =>
                  (v == null || v.trim().isEmpty) ? l.displayNameMissing : null,
            ),
            const SizedBox(height: 12),
            TextFormField(
              controller: _host,
              textInputAction: TextInputAction.next,
              autocorrect: false,
              keyboardType: TextInputType.url,
              decoration: InputDecoration(
                labelText: l.serverAddress,
                hintText: l.serverAddressHint,
                prefixIcon: const Icon(Icons.dns_outlined),
              ),
              validator: (v) => (v == null || v.trim().isEmpty)
                  ? l.serverAddressMissing
                  : null,
            ),
            const SizedBox(height: 12),
            TextFormField(
              controller: _port,
              textInputAction: TextInputAction.next,
              keyboardType: TextInputType.number,
              inputFormatters: [FilteringTextInputFormatter.digitsOnly],
              decoration: InputDecoration(
                labelText: l.port,
                prefixIcon: const Icon(Icons.numbers),
              ),
              validator: (v) {
                final p = int.tryParse(v ?? '');
                if (p == null || p < 1 || p > 65535) return l.portOutOfRange;
                return null;
              },
            ),
            const SizedBox(height: 12),
            TextFormField(
              controller: _user,
              textInputAction: TextInputAction.next,
              autocorrect: false,
              decoration: InputDecoration(
                labelText: l.username,
                prefixIcon: const Icon(Icons.person_outline),
              ),
              validator: (v) =>
                  (v == null || v.trim().isEmpty) ? l.usernameMissing : null,
            ),
            // Said under the field rather than in it: when adding a server and
            // the device had no usable name (a Windows login of "User", an
            // iPhone called "iPhone"), this one is made up and the rider should
            // know to replace it. Decided by where the name came from, not by
            // its shape: a typed or real name can be a word pair too. Not shown
            // when editing a saved server, where whatever name is in the field
            // was already saved.
            if (!_editing)
              ValueListenableBuilder<TextEditingValue>(
                valueListenable: _user,
                builder: (context, value, _) =>
                    _madeUpName != null && value.text.trim() == _madeUpName
                    ? Padding(
                        padding: const EdgeInsets.fromLTRB(12, 6, 12, 0),
                        child: Text(
                          l.usernameGenerated,
                          style: Theme.of(context).textTheme.bodySmall?.copyWith(
                            color: Theme.of(context).colorScheme.tertiary,
                          ),
                        ),
                      )
                    : const SizedBox.shrink(),
              ),
            const SizedBox(height: 12),
            TextFormField(
              controller: _password,
              obscureText: true,
              decoration: InputDecoration(
                labelText: l.passwordOptional,
                helperText: l.passwordHelp,
                prefixIcon: const Icon(Icons.lock_outline),
              ),
            ),
            const SizedBox(height: 12),
            // **A sixth field, and the one that decides whether any of the
            // others can be reached.** Under the password because that is
            // where the connection details end and the route begins.
            ListTile(
              contentPadding: EdgeInsets.zero,
              leading: const Icon(Icons.swap_horiz),
              title: Text(l.proxyForThisServer),
              subtitle: Text(proxySummary(l, _proxyMode, _proxy)),
              trailing: const Icon(Icons.chevron_right),
              onTap: () async {
                final choice = await showProxyEditor(
                  context,
                  mode: _proxyMode,
                  proxy: _proxy,
                );
                if (choice?.mode == null) return;
                setState(() {
                  _proxyMode = choice!.mode!;
                  _proxy = choice.proxy;
                });
                // Not remembered here: saving does it, which is the one route
                // both a typed proxy and one that arrived in an invitation
                // pass through. Doing it here covered only the first, and a
                // shared proxy with a login reached the engine without it.
              },
            ),
            const SizedBox(height: 24),
            FilledButton.icon(
              onPressed: _saving ? null : _submit,
              icon: _saving
                  ? const SizedBox(
                      width: 18,
                      height: 18,
                      child: CircularProgressIndicator(strokeWidth: 2),
                    )
                  : const Icon(Icons.check),
              label: Text(_label(l)),
            ),
          ],
        ),
      ),
    );
  }

  String _label(L l) {
    if (_saving) return _editing ? l.savingChanges : l.addingServer;
    return _editing ? l.saveChanges : l.addServer;
  }

  Future<void> _submit() async {
    if (!_form.currentState!.validate()) return;
    setState(() => _saving = true);

    // **Against the proxy's address, not this entry**, so a second server
    // behind the same proxy finds them — and because the entry itself must
    // not hold them: it is synced, and a proxy login works for anything at
    // all, not only for MumbleWay.
    //
    // Here rather than in the editor sheet, because a proxy can also arrive
    // already filled in, from an invitation that carried one. Remembering it
    // only when somebody typed it meant a shared proxy was dialled with no
    // credentials and the rider was told the proxy refused them.
    // Taken before the await below: reading an inherited widget off a context
    // after one is reading a tree that may have moved on.
    final state = AppStateScope.of(context);

    if (_proxyMode == ServerProxyMode.custom) {
      if (_proxy case final p? when (p.username ?? '').isNotEmpty) {
        await ServerProxies.instance.rememberCredentials(p);
      }
    }

    final existing = widget.existing;
    // **An edit changes the five fields on this form and nothing else.** Built
    // from the saved entry rather than from the constructor, because an entry
    // carries more than this screen shows — access tokens, the rider's note,
    // the channel to return to — and a fresh `SavedServer` quietly dropped
    // every field nobody remembered to list here. Tokens went that way: a
    // rider who edited the server's name came back unable to enter the channel
    // the token was for, with the token gone and nothing having said so.
    final draft =
        existing?.copyWith(
          name: _name.text.trim(),
          host: _host.text.trim(),
          port: int.parse(_port.text),
          username: _user.text.trim(),
          password: _password.text.isEmpty ? null : _password.text,
          clearPassword: _password.text.isEmpty,
          proxyMode: _proxyMode,
          proxy: _proxy,
          // Direct and Global carry no address, and `??` cannot say "drop the
          // one that is there" — the same flag the password needs.
          clearProxy: _proxyMode != ServerProxyMode.custom,
        ) ??
        SavedServer(
          name: _name.text.trim(),
          host: _host.text.trim(),
          port: int.parse(_port.text),
          username: _user.text.trim(),
          password: _password.text.isEmpty ? null : _password.text,
          // Neither the channel nor the access tokens have a field on this
          // form, so they ride along from the invitation that filled it in.
          // The tokens are what open the channel it names, so an invitation
          // that carries both and keeps only one is an invitation to a door
          // the rider cannot pass.
          defaultChannel: _source?.defaultChannel,
          accessTokens: _source?.accessTokens ?? const [],
          proxyMode: _proxyMode,
          proxy: _proxyMode == ServerProxyMode.custom ? _proxy : null,
        );

    final error = existing == null
        ? await state.addNewServer(draft)
        : await state.updateServer(draft);

    if (!mounted) return;
    setState(() => _saving = false);

    if (error != null) {
      showError(ScaffoldMessenger.of(context), error);
      return;
    }
    // Everything else was saved, so the screen still closes; the password
    // lives for this run and the rider is told to save it again. Staying open
    // would invite a second Save, which for a new entry adds a duplicate.
    if (SecretStore.instance.takeUnsaved()) {
      showError(ScaffoldMessenger.of(context), L.of(context).secretNotSaved);
    }
    Navigator.pop(context);
  }
}

/// Faster routes than typing an address by hand.
class _Shortcuts extends StatelessWidget {
  const _Shortcuts({required this.onInvitation});

  /// Called with the server a scanned code described, to fill the form this
  /// row sits on.
  final ValueChanged<SavedServer> onInvitation;

  @override
  Widget build(BuildContext context) {
    final l = L.of(context);
    return Card(
      margin: EdgeInsets.zero,
      child: Padding(
        padding: const EdgeInsets.all(14),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Text(
              l.quickerWays,
              style: const TextStyle(fontWeight: FontWeight.w700),
            ),
            const SizedBox(height: 10),
            // Sized to the tallest of the three rather than each to its own
            // content. Whether a label wraps depends on the width left over
            // and on the language — "Browse public" takes two lines on a
            // narrow phone and one on a wide one — and a row where one button
            // is visibly shorter than its neighbours reads as a mistake, not
            // as a smaller control.
            //
            // **Neither of the two word buttons carries an icon, and that is
            // the rule rather than an oversight.** An icon and its gap cost
            // about 34 of the ~130 device pixels one of these gets on a narrow
            // phone, and Russian needs every one of them: «Публичные серверы»
            // broke *inside* a word, which reads as a rendering fault rather
            // than as a long label. Where a label and a glyph compete for a
            // width this tight, the label wins — it is the thing being read,
            // and `Icons.public` and `Icons.download` add nothing a reader of
            // either language could not get from the words.
            //
            // The QR button beside them stays a glyph, because it has no label
            // to lose.
            // **One row where it fits, two where it does not.**
            //
            // Three controls, two of them carrying words, do not fit across a
            // 360 dp phone. Measured there: the long button had 66 device
            // pixels of text width against a first word of 127, so Russian
            // broke «Публичные» in half — which reads as a rendering fault
            // rather than as a long label.
            //
            // Dropping the icons and reclaiming the button padding took the
            // text width from 66 to 98, and weighting the split three-to-two
            // took it to 127.2 against a need of 126.9. That is a margin of
            // three tenths of a pixel, which is not a fix — the next font
            // metric change on somebody's phone takes it back.
            //
            // So below [`_oneRowNeeds`] the long label gets a row to itself and
            // the short one shares with the glyph. Both then have more room
            // than either language can use, in any font.
            LayoutBuilder(
              builder: (context, constraints) {
                final qr = QrIntakeButton(onInvitation: onInvitation);
                // **Scaled with the text, because that is what it is about.**
                // The threshold asks whether two labels and a glyph fit
                // across, and a rider on a large accessibility setting has
                // labels half again as wide on the same screen. Left in fixed
                // device pixels it put a 420 dp phone into one row at 1.3x and
                // broke «Публичные» there — passing at 320 and 360, which
                // stack anyway, and at 900, which has room to spare.
                final stacked =
                    constraints.maxWidth <
                    _oneRowNeeds * MediaQuery.textScalerOf(context).scale(1);

                // What each will actually be laid out at, so the buttons can
                // decide about their own icons. Stacked, the long one has the
                // width to itself and the short one shares with the glyph;
                // side by side they split three to two after the gaps.
                const gap = 10.0;
                const glyphButton = 48.0;
                final shared = constraints.maxWidth - gap * 2 - glyphButton;
                final browse = _LabelFirstButton(
                  label: l.browsePublic,
                  icon: Icons.public,
                  width: stacked ? constraints.maxWidth : shared * 3 / 5,
                  onPressed: () => Navigator.push(
                    context,
                    MaterialPageRoute(
                      builder: (_) => const PublicServersScreen(),
                    ),
                  ),
                );
                final import = _LabelFirstButton(
                  label: l.importLabel,
                  icon: Icons.download,
                  width: stacked
                      ? constraints.maxWidth - gap - glyphButton
                      : shared * 2 / 5,
                  onPressed: () => Navigator.push(
                    context,
                    MaterialPageRoute(builder: (_) => const ImportScreen()),
                  ),
                );

                if (stacked) {
                  return Column(
                    crossAxisAlignment: CrossAxisAlignment.stretch,
                    children: [
                      browse,
                      const SizedBox(height: 10),
                      IntrinsicHeight(
                        child: Row(
                          crossAxisAlignment: CrossAxisAlignment.stretch,
                          children: [
                            Expanded(child: import),
                            const SizedBox(width: 10),
                            qr,
                          ],
                        ),
                      ),
                    ],
                  );
                }

                // Sized to the tallest of the three rather than each to its own
                // content: a row where one button is visibly shorter than its
                // neighbours reads as a mistake, not as a smaller control.
                return IntrinsicHeight(
                  child: Row(
                    crossAxisAlignment: CrossAxisAlignment.stretch,
                    children: [
                      // Not an equal share. "Browse public" is two words and
                      // "Import" is one, in both languages.
                      Expanded(flex: 3, child: browse),
                      const SizedBox(width: 10),
                      Expanded(flex: 2, child: import),
                      const SizedBox(width: 10),
                      // Not Expanded: the other two carry words and need the
                      // room, and a third equal share would squeeze all three.
                      // This one is a glyph and asks for only what a glyph
                      // needs.
                      qr,
                    ],
                  ),
                );
              },
            ),
          ],
        ),
      ),
    );
  }
}
