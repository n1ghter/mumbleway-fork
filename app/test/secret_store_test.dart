import 'dart:convert';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:mumbleway/services/secret_store.dart';
import 'package:mumbleway/services/server_proxy.dart';
import 'package:mumbleway/src/rust/api/mumbleway.dart';
import 'package:mumbleway/state/app_state.dart';
import 'package:shared_preferences/shared_preferences.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  const secretsChannel = MethodChannel('mumbleway/secrets');

  late Map<String, String> backing;
  late bool failReads;
  late bool failWrites;
  late bool failDeletes;
  late List<String> channelCalls;

  void installMockChannel() {
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(secretsChannel, (MethodCall call) async {
          channelCalls.add(call.method);
          switch (call.method) {
            case 'readAll':
              if (failReads) {
                throw PlatformException(
                  code: 'keystore-unreadable',
                  message: 'decrypt failed',
                );
              }
              return Map<String, String>.from(backing);
            case 'writeAll':
              if (failWrites) {
                throw PlatformException(code: 'write-failed', message: 'denied');
              }
              final args = Map<String, dynamic>.from(call.arguments as Map);
              for (final entry in args.entries) {
                if (entry.value is String) {
                  backing[entry.key] = entry.value as String;
                }
              }
              return null;
            case 'deleteKeys':
              if (failDeletes) {
                throw PlatformException(code: 'delete-failed', message: 'denied');
              }
              final keys = List<String>.from(call.arguments as List);
              for (final key in keys) {
                backing.remove(key);
              }
              return null;
            default:
              throw MissingPluginException();
          }
        });
  }

  setUp(() async {
    backing = <String, String>{};
    failReads = false;
    failWrites = false;
    failDeletes = false;
    channelCalls = <String>[];
    SecretStore.instance.resetForTesting();
    SharedPreferences.setMockInitialValues({});
    installMockChannel();
    await ServerProxies.instance.load();
    channelCalls.clear();
  });

  tearDown(() async {
    // Allow unawaited refreshPings() calls from AppState mutations to settle
    // before any state is disposed.
    await Future<void>.delayed(Duration.zero);
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(secretsChannel, null);
    SecretStore.instance.resetForTesting();
  });

  group('SecretStore channel wrapper', () {
    test('degrades cleanly when the native channel is absent', () async {
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
          .setMockMethodCallHandler(secretsChannel, null);
      SecretStore.instance.resetForTesting();

      expect(await SecretStore.instance.readAll(), isEmpty);
      expect(SecretStore.instance.isAvailable, isFalse);
      expect(SecretStore.instance.lastReadFailed, isFalse);
      expect(
        await SecretStore.instance.writeAll({'server:a': 'pw'}),
        isFalse,
      );
      expect(SecretStore.instance.isAvailable, isFalse);
      expect(await SecretStore.instance.deleteKeys(['server:a']), isFalse);
      expect(SecretStore.instance.isAvailable, isFalse);
    });

    test('tracks PlatformException read failures without marking store absent', () async {
      failReads = true;
      expect(await SecretStore.instance.readAll(), isEmpty);
      expect(SecretStore.instance.isAvailable, isTrue);
      expect(SecretStore.instance.lastReadFailed, isTrue);

      failReads = false;
      backing['server:one'] = 'pw1';
      expect(await SecretStore.instance.readAll(), {'server:one': 'pw1'});
      expect(SecretStore.instance.isAvailable, isTrue);
      expect(SecretStore.instance.lastReadFailed, isFalse);
    });

    test('round-trips writeAll, readAll and deleteKeys', () async {
      expect(
        await SecretStore.instance.writeAll({
          'server:one': 'pw1',
          'server:two': 'pw2',
        }),
        isTrue,
      );
      expect(SecretStore.instance.isAvailable, isTrue);
      expect(await SecretStore.instance.readAll(), {
        'server:one': 'pw1',
        'server:two': 'pw2',
      });

      expect(await SecretStore.instance.deleteKeys(['server:one']), isTrue);
      expect(await SecretStore.instance.readAll(), {'server:two': 'pw2'});
    });
  });

  group('server passwords', () {
    test('plaintext passwords are NOT stored in SharedPreferences', () async {
      final state = AppState();
      addTearDown(state.dispose);

      await state.addNewServer(
        SavedServer(
          name: 'Clubhouse',
          host: 'voice.example',
          port: 64738,
          username: 'rider',
          password: 'super-secret-password',
        ),
      );

      expect(backing['server:voice.example:64738'], 'super-secret-password');

      final prefs = await SharedPreferences.getInstance();
      final rawList = prefs.getStringList('mumbleway.servers')!;
      expect(rawList, hasLength(1));
      expect(rawList.single, isNot(contains('super-secret-password')));
      final decoded = jsonDecode(rawList.single) as Map<String, dynamic>;
      expect(decoded.containsKey('password'), isFalse);

      // Updating the password updates SecretStore while keeping prefs clean.
      await state.updateServer(
        state.servers.single.copyWith(password: 'rotated-secret'),
      );
      expect(backing['server:voice.example:64738'], 'rotated-secret');
      final updatedList = prefs.getStringList('mumbleway.servers')!;
      expect(updatedList.single, isNot(contains('rotated-secret')));
      expect(
        (jsonDecode(updatedList.single) as Map<String, dynamic>).containsKey(
          'password',
        ),
        isFalse,
      );

      // A fresh AppState restores the password from SecretStore on startup load.
      final reloaded = AppState();
      addTearDown(reloaded.dispose);
      await reloaded.loadServersForTesting();
      expect(reloaded.servers.single.password, 'rotated-secret');

      // Clearing the password removes it from SecretStore too.
      await reloaded.updateServer(
        reloaded.servers.single.copyWith(clearPassword: true),
      );
      expect(backing.containsKey('server:voice.example:64738'), isFalse);

      await Future<void>.delayed(Duration.zero);
    });

    test(
        'an update the store refuses is reported, kept out of preferences, '
        'and does not bring back the old password', () async {
      final state = AppState();
      addTearDown(state.dispose);
      await state.addNewServer(
        SavedServer(
          name: 'Club',
          host: 'voice.example',
          port: 64738,
          username: 'rider',
          password: 'first',
        ),
      );
      expect(backing['server:voice.example:64738'], 'first');

      expect(SecretStore.instance.takeUnsaved(), isFalse);

      failWrites = true;
      await state.updateServer(
        state.servers.single.copyWith(password: 'second'),
      );
      expect(backing['server:voice.example:64738'], 'first');
      // Reported once, and still usable for this run.
      expect(SecretStore.instance.takeUnsaved(), isTrue);
      expect(SecretStore.instance.takeUnsaved(), isFalse);
      expect(state.servers.single.password, 'second');
      final prefs = await SharedPreferences.getInstance();
      for (final key in prefs.getKeys()) {
        expect('${prefs.get(key)}', isNot(contains('second')), reason: key);
      }

      // Restart with the store healthy again: neither the unsaved edit nor
      // the password it replaced comes back, and the stale copy is deleted.
      failWrites = false;
      final reloaded = AppState();
      addTearDown(reloaded.dispose);
      await reloaded.loadServersForTesting();
      expect(reloaded.servers.single.password, isNull);
      expect(backing.containsKey('server:voice.example:64738'), isFalse);
      expect(prefs.getStringList('mumbleway.pendingSecretDeletes'), isNull);

      await Future<void>.delayed(Duration.zero);
    });

    test('an unsaved password is stored by the next save that succeeds', () async {
      final state = AppState();
      addTearDown(state.dispose);
      failWrites = true;
      await state.addNewServer(
        SavedServer(
          name: 'Club',
          host: 'voice.example',
          port: 64738,
          username: 'rider',
          password: 'typed',
        ),
      );
      expect(SecretStore.instance.takeUnsaved(), isTrue);
      expect(backing, isEmpty);

      failWrites = false;
      await state.updateServer(state.servers.single.copyWith(name: 'Club 2'));
      expect(SecretStore.instance.takeUnsaved(), isFalse);
      expect(backing['server:voice.example:64738'], 'typed');

      final reloaded = AppState();
      addTearDown(reloaded.dispose);
      await reloaded.loadServersForTesting();
      expect(reloaded.servers.single.password, 'typed');
      final prefs = await SharedPreferences.getInstance();
      expect(prefs.getStringList('mumbleway.pendingSecretDeletes'), isNull);

      await Future<void>.delayed(Duration.zero);
    });

    test('with no native store, passwords stay in preferences', () async {
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
          .setMockMethodCallHandler(secretsChannel, null);
      SecretStore.instance.resetForTesting();
      final state = AppState();
      addTearDown(state.dispose);
      await state.addNewServer(
        SavedServer(
          name: 'Club',
          host: 'voice.example',
          port: 64738,
          username: 'rider',
          password: 'only-here',
        ),
      );
      expect(SecretStore.instance.isAvailable, isFalse);
      expect(SecretStore.instance.takeUnsaved(), isFalse);

      final reloaded = AppState();
      addTearDown(reloaded.dispose);
      await reloaded.loadServersForTesting();
      expect(reloaded.servers.single.password, 'only-here');

      await Future<void>.delayed(Duration.zero);
    });

    test('a clear that fails to reach the store survives a restart', () async {
      final state = AppState();
      addTearDown(state.dispose);
      await state.addNewServer(
        SavedServer(
          name: 'Club',
          host: 'voice.example',
          port: 64738,
          username: 'rider',
          password: 'first',
        ),
      );

      failDeletes = true;
      await state.updateServer(
        state.servers.single.copyWith(clearPassword: true),
      );
      expect(backing['server:voice.example:64738'], 'first');

      // Restart: the cleared password must not come back from the store, and
      // the delete is retried now that the store accepts it.
      failDeletes = false;
      final reloaded = AppState();
      addTearDown(reloaded.dispose);
      await reloaded.loadServersForTesting();
      expect(reloaded.servers.single.password, isNull);
      expect(backing.containsKey('server:voice.example:64738'), isFalse);
      final prefs = await SharedPreferences.getInstance();
      expect(prefs.getStringList('mumbleway.pendingSecretDeletes'), isNull);

      await Future<void>.delayed(Duration.zero);
    });

    test('forgetting a server deletes its password from SecretStore', () async {
      final state = AppState();
      addTearDown(state.dispose);

      await state.addNewServer(
        SavedServer(
          name: 'Temp',
          host: 'temp.example',
          port: 64738,
          username: 'rider',
          password: 'temp-password',
        ),
      );
      expect(backing['server:temp.example:64738'], 'temp-password');

      await state.forgetServer('temp.example:64738');
      expect(backing.containsKey('server:temp.example:64738'), isFalse);

      await Future<void>.delayed(Duration.zero);
    });

    test(
      'legacy plaintext passwords are migrated to SecretStore and stripped from SharedPreferences',
      () async {
        SharedPreferences.setMockInitialValues({
          'mumbleway.servers': [
            jsonEncode({
              'localId': 'legacy.example:64738',
              'name': 'Legacy',
              'host': 'legacy.example',
              'port': 64738,
              'username': 'anna',
              'password': 'legacy-password',
            }),
            jsonEncode({
              'localId': 'open.example:64738',
              'name': 'Open',
              'host': 'open.example',
              'port': 64738,
              'username': 'anna',
              'password': null,
            }),
          ],
        });

        final state = AppState();
        addTearDown(state.dispose);
        await state.loadServersForTesting();

        expect(backing['server:legacy.example:64738'], 'legacy-password');
        expect(backing.containsKey('server:open.example:64738'), isFalse);
        expect(state.servers[0].password, 'legacy-password');
        expect(state.servers[1].password, isNull);

        final prefs = await SharedPreferences.getInstance();
        final stored = prefs.getStringList('mumbleway.servers')!;
        expect(stored, hasLength(2));
        for (final entry in stored) {
          expect(entry, isNot(contains('legacy-password')));
          final json = jsonDecode(entry) as Map<String, dynamic>;
          expect(json.containsKey('password'), isFalse);
        }
      },
    );

    test(
      'keeps legacy SharedPreferences passwords if SecretStore migration fails',
      () async {
        failWrites = true;
        SharedPreferences.setMockInitialValues({
          'mumbleway.servers': [
            jsonEncode({
              'localId': 'legacy.example:64738',
              'name': 'Legacy',
              'host': 'legacy.example',
              'port': 64738,
              'username': 'anna',
              'password': 'must-not-lose',
            }),
          ],
        });

        final state = AppState();
        addTearDown(state.dispose);
        await state.loadServersForTesting();

        expect(backing, isEmpty);
        expect(state.servers.single.password, 'must-not-lose');

        final prefs = await SharedPreferences.getInstance();
        final stored = prefs.getStringList('mumbleway.servers')!;
        final json = jsonDecode(stored.single) as Map<String, dynamic>;
        expect(json['password'], 'must-not-lose');
      },
    );

    test(
      'unreadable SecretStore preserves legacy passwords and avoids writeAll or deleteKeys',
      () async {
        backing['server:protected.example:64738'] = 'still-in-native-store';
        failReads = true;
        SecretStore.instance.resetForTesting();
        SharedPreferences.setMockInitialValues({
          'mumbleway.servers': [
            jsonEncode({
              'localId': 'legacy.example:64738',
              'name': 'Legacy &amp; Riders',
              'host': 'legacy.example',
              'port': 64738,
              'username': 'anna',
              'password': 'must-keep-in-prefs',
            }),
          ],
        });

        final state = AppState();
        addTearDown(state.dispose);
        await state.loadServersForTesting();

        expect(SecretStore.instance.isAvailable, isTrue);
        expect(SecretStore.instance.lastReadFailed, isTrue);
        expect(state.servers.single.password, 'must-keep-in-prefs');
        expect(channelCalls, ['readAll']);

        // Subsequent mutations via _persist() must not overwrite or wipe the
        // unreadable native store or strip passwords from SharedPreferences.
        await state.addNewServer(
          SavedServer(
            name: 'Second',
            host: 'second.example',
            port: 64738,
            username: 'rider',
            password: 'second-password',
          ),
        );
        expect(channelCalls, isNot(contains('writeAll')));
        expect(channelCalls, isNot(contains('deleteKeys')));

        await state.forgetServer('legacy.example:64738');
        expect(channelCalls, isNot(contains('writeAll')));
        expect(channelCalls, isNot(contains('deleteKeys')));
        expect(backing, {'server:protected.example:64738': 'still-in-native-store'});

        // The new password is not written to preferences in the clear; it is
        // kept for this run and reported.
        expect(SecretStore.instance.takeUnsaved(), isTrue);
        expect(state.servers.single.password, 'second-password');
        final prefs = await SharedPreferences.getInstance();
        final stored = prefs.getStringList('mumbleway.servers')!;
        expect(stored, hasLength(1));
        final json = jsonDecode(stored.single) as Map<String, dynamic>;
        expect(json.containsKey('password'), isFalse);

        await Future<void>.delayed(Duration.zero);
      },
    );
  });

  group('proxy credentials', () {
    const proxyA = ServerProxy(
      scheme: ProxyScheme.socks5,
      host: '10.0.0.10',
      port: 1080,
      username: 'user-a',
      password: 'pass-a',
      tunnelVoice: false,
    );
    const proxyB = ServerProxy(
      scheme: ProxyScheme.socks5,
      host: '10.0.0.11',
      port: 1080,
      username: 'user-b',
      password: 'pass-b',
      tunnelVoice: false,
    );
    ServerProxy bare(ServerProxy p) => ServerProxy(
      scheme: p.scheme,
      host: p.host,
      port: p.port,
      username: null,
      password: null,
      tunnelVoice: false,
    );

    test('A refused, then B succeeding: A is reported and B keeps A\'s mark',
        () async {
      failWrites = true;
      await ServerProxies.instance.rememberCredentials(proxyA);
      expect(SecretStore.instance.takeUnsaved(), isTrue);
      expect(ServerProxies.instance.withCredentials(bare(proxyA)).password,
          'pass-a', reason: 'kept in memory for this run');
      failWrites = false;
      await ServerProxies.instance.rememberCredentials(proxyB);
      expect(SecretStore.instance.takeUnsaved(), isFalse);

      final prefs = await SharedPreferences.getInstance();
      final fallback = prefs.getString('mumbleway.proxyAuth');
      expect(fallback, contains('10.0.0.10'), reason: "B's success dropped A");
      expect(fallback, isNot(contains('pass-a')));
      expect(fallback, isNot(contains('pass-b')));

      // Restart: A was never stored, B was.
      await ServerProxies.instance.load();
      expect(ServerProxies.instance.withCredentials(bare(proxyA)).password,
          isNull);
      expect(ServerProxies.instance.withCredentials(bare(proxyB)).password,
          'pass-b');
      expect(backing.keys.where((k) => k.startsWith('proxy:')), hasLength(1));
      expect(prefs.containsKey('mumbleway.proxyAuth'), isFalse);
    });

    test('a refused edit does not bring back the old login on restart',
        () async {
      await ServerProxies.instance.rememberCredentials(proxyA);
      failWrites = true;
      await ServerProxies.instance.rememberCredentials(
        const ServerProxy(
          scheme: ProxyScheme.socks5,
          host: '10.0.0.10',
          port: 1080,
          username: 'user-a',
          password: 'pass-a2',
          tunnelVoice: false,
        ),
      );
      failWrites = false;
      expect(SecretStore.instance.takeUnsaved(), isTrue);
      final prefs = await SharedPreferences.getInstance();
      expect(prefs.getString('mumbleway.proxyAuth'), isNot(contains('pass-a')));

      await ServerProxies.instance.load();
      expect(ServerProxies.instance.withCredentials(bare(proxyA)).password,
          isNull);
      expect(backing.keys.where((k) => k.startsWith('proxy:')), isEmpty);
    });

    test('a legacy login is kept when re-saving it is refused', () async {
      SharedPreferences.setMockInitialValues({
        'mumbleway.proxyAuth': jsonEncode({
          'socks5://10.0.0.10:1080': {'u': 'user-a', 'p': 'pass-a'},
        }),
      });
      failWrites = true;
      await ServerProxies.instance.load();
      await ServerProxies.instance.rememberCredentials(proxyA);
      expect(SecretStore.instance.takeUnsaved(), isFalse);
      final prefs = await SharedPreferences.getInstance();
      expect(prefs.getString('mumbleway.proxyAuth'), contains('pass-a'));
    });

    test('a clear that fails to reach the store survives a restart', () async {
      await ServerProxies.instance.rememberCredentials(proxyA);
      failDeletes = true;
      await ServerProxies.instance.rememberCredentials(bare(proxyA));
      failDeletes = false;

      await ServerProxies.instance.load();
      expect(ServerProxies.instance.withCredentials(bare(proxyA)).password,
          isNull);
      expect(backing.keys.where((k) => k.startsWith('proxy:')), isEmpty);
    });

    test('proxy credentials are kept out of SharedPreferences', () async {
      const proxyWithLogin = ServerProxy(
        scheme: ProxyScheme.socks5,
        host: '10.0.0.1',
        port: 1080,
        username: 'proxy-user',
        password: 'proxy-password',
        tunnelVoice: false,
      );

      await ServerProxies.instance.setDefault(
        mode: DefaultProxyMode.custom,
        proxy: proxyWithLogin,
      );

      final secretRaw = backing['proxy:socks5://10.0.0.1:1080'];
      expect(secretRaw, isNotNull);
      expect(secretRaw, contains('proxy-password'));

      final prefs = await SharedPreferences.getInstance();
      expect(prefs.getString('mumbleway.proxyAuth'), isNull);
      for (final key in prefs.getKeys()) {
        final value = '${prefs.get(key)}';
        expect(value, isNot(contains('proxy-password')));
        expect(value, isNot(contains('proxy-user')));
      }

      // Reloading restores credentials from SecretStore.
      await ServerProxies.instance.load();
      final resolved = ServerProxies.instance
          .chainFor(mode: ServerProxyMode.useDefault)
          .single;
      expect(resolved.username, 'proxy-user');
      expect(resolved.password, 'proxy-password');

      // Clearing credentials removes them from SecretStore.
      await ServerProxies.instance.rememberCredentials(
        const ServerProxy(
          scheme: ProxyScheme.socks5,
          host: '10.0.0.1',
          port: 1080,
          username: null,
          password: null,
          tunnelVoice: false,
        ),
      );
      expect(backing.containsKey('proxy:socks5://10.0.0.1:1080'), isFalse);
      expect(prefs.getString('mumbleway.proxyAuth'), isNull);
    });

    test(
      'migrates legacy mumbleway.proxyAuth into SecretStore and removes it from SharedPreferences',
      () async {
        SharedPreferences.setMockInitialValues({
          'mumbleway.proxyAuth': jsonEncode({
            'httpConnect://proxy.example:8000': {
              'u': 'legacy-proxy-user',
              'p': 'legacy-proxy-password',
            },
          }),
        });

        await ServerProxies.instance.load();

        expect(
          backing.containsKey('proxy:httpConnect://proxy.example:8000'),
          isTrue,
        );
        final prefs = await SharedPreferences.getInstance();
        expect(prefs.containsKey('mumbleway.proxyAuth'), isFalse);

        final resolved = ServerProxies.instance.withCredentials(
          const ServerProxy(
            scheme: ProxyScheme.httpConnect,
            host: 'proxy.example',
            port: 8000,
            username: null,
            password: null,
            tunnelVoice: false,
          ),
        );
        expect(resolved.username, 'legacy-proxy-user');
        expect(resolved.password, 'legacy-proxy-password');
      },
    );

    test(
      'unreadable SecretStore preserves legacy mumbleway.proxyAuth without migrating or deleting',
      () async {
        backing['proxy:httpConnect://existing.example:8080'] =
            jsonEncode({'u': 'keep', 'p': 'secret'});
        failReads = true;
        SecretStore.instance.resetForTesting();
        SharedPreferences.setMockInitialValues({
          'mumbleway.proxyAuth': jsonEncode({
            'httpConnect://proxy.example:8000': {
              'u': 'legacy-proxy-user',
              'p': 'legacy-proxy-password',
            },
          }),
        });

        await ServerProxies.instance.load();

        expect(SecretStore.instance.isAvailable, isTrue);
        expect(SecretStore.instance.lastReadFailed, isTrue);
        expect(channelCalls, ['readAll']);
        expect(backing, {
          'proxy:httpConnect://existing.example:8080':
              jsonEncode({'u': 'keep', 'p': 'secret'}),
        });

        final prefs = await SharedPreferences.getInstance();
        expect(prefs.containsKey('mumbleway.proxyAuth'), isTrue);
        expect(
          prefs.getString('mumbleway.proxyAuth'),
          contains('legacy-proxy-password'),
        );

        final resolved = ServerProxies.instance.withCredentials(
          const ServerProxy(
            scheme: ProxyScheme.httpConnect,
            host: 'proxy.example',
            port: 8000,
            username: null,
            password: null,
            tunnelVoice: false,
          ),
        );
        expect(resolved.username, 'legacy-proxy-user');
        expect(resolved.password, 'legacy-proxy-password');

        // Editing proxy credentials while the store is unreadable neither
        // clobbers the store nor writes the new login in the clear.
        await ServerProxies.instance.rememberCredentials(
          const ServerProxy(
            scheme: ProxyScheme.socks5,
            host: '10.0.0.2',
            port: 1080,
            username: 'new-user',
            password: 'new-password',
            tunnelVoice: false,
          ),
        );
        expect(channelCalls, ['readAll']);
        expect(SecretStore.instance.takeUnsaved(), isTrue);
        expect(
          prefs.getString('mumbleway.proxyAuth'),
          contains('legacy-proxy-password'),
        );
        expect(
          prefs.getString('mumbleway.proxyAuth'),
          isNot(contains('new-password')),
        );
      },
    );
  });
}
