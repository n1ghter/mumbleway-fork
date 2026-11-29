import 'dart:async';
import 'dart:convert';
import 'dart:io' show File, Platform;

import 'package:file_selector/file_selector.dart';
import 'package:flutter/foundation.dart'
    show kIsWeb, listEquals, visibleForTesting;
import 'dart:typed_data' show Uint8List, Uint32List;
import 'package:flutter/services.dart' show Clipboard, ClipboardData;
import 'package:flutter/widgets.dart';
import 'package:package_info_plus/package_info_plus.dart';
import 'package:path_provider/path_provider.dart';
import 'package:share_plus/share_plus.dart';
import 'package:shared_preferences/shared_preferences.dart';

import '../l10n/app_localizations.dart';
import '../services/server_refusal.dart';
import '../services/remote_mute_notice.dart';
import '../services/audio_session.dart';
import '../services/avatar.dart';
import '../services/button_controller.dart';
import '../services/cloud_sync.dart';
import '../services/device_identity.dart';
import '../services/engine_log.dart';
import '../services/overlay.dart';
import '../services/power.dart';
import '../services/proxy.dart';
import '../services/secret_store.dart';
import '../services/server_proxy.dart';
import '../services/store_links.dart';
import '../src/rust/api/mumbleway.dart';
import 'capture_machine.dart';
import 'server_sync.dart';
import '../widgets/voice_meter.dart';

/// A server the user saved, persisted between launches.
class SavedServer {
  SavedServer({
    required this.name,
    required this.host,
    required this.port,
    required this.username,
    this.password,
    this.certFingerprint,
    this.defaultChannel,
    this.lastChannel,
    this.accessTokens = const [],
    this.note = '',
    this.proxyMode = ServerProxyMode.useDefault,
    this.proxy,
    String? localId,
    this.updatedAt = 0,
  }) : localId = localId ?? '$host:$port';

  final String name;
  final String host;
  final int port;
  final String username;
  final String? password;
  final String? certFingerprint;

  /// Channel joined automatically on every connect, if the rider set one.
  final String? defaultChannel;

  /// How this server is reached: directly, by whatever the app is set to, or
  /// through a proxy of its own.
  ///
  /// **The default is the app's setting, not "direct".** A rider on a network
  /// that needs a proxy sets it once; a server that genuinely must not use one
  /// says so for itself.
  final ServerProxyMode proxyMode;

  /// The proxy this entry names, when [proxyMode] is
  /// [ServerProxyMode.custom]. Its credentials are not in here — see
  /// `services/server_proxy.dart` for where they live and why.
  final ServerProxy? proxy;

  /// Access tokens to present to this server.
  ///
  /// **A token is a password spelled as a group name.** A Mumble channel has
  /// no password of its own — it has a rule granting entry to a group, written
  /// `#name`, and anybody presenting a token `name` counts as a member. So the
  /// thing a rider is handed as "the password for the clubhouse" goes here.
  ///
  /// Kept with the server because that is the only way it is any use: a token
  /// typed afresh at every connect is one a rider does not have at a junction.
  final List<String> accessTokens;

  /// The channel this rider was last in on this server.
  ///
  /// **Remembered so a reconnect puts them back.** A dropped link on a bike is
  /// ordinary — a tunnel, a bridge, a dead spot — and coming back into the root
  /// channel while the group carries on talking in theirs is the same as being
  /// dropped, only quieter. Matched by name on the way back in, because a
  /// server may renumber its channels between connections.
  ///
  /// Beaten by [defaultChannel] only before the rider has gone anywhere: once
  /// they move, where they are is what they meant.
  final String? lastChannel;

  /// The note to show beside our own name on this server.
  ///
  /// **Kept here because the server does not keep it.** A Mumble server stores
  /// a comment only for *registered* users; for everybody else it lives as long
  /// as the session and is gone on the next connect — and reconnecting is
  /// ordinary on a bike. So this is the copy that lasts, and it is sent again
  /// every time the session comes up.
  ///
  /// Per server rather than per app: "back in ten" is true on the ride you are
  /// on, not on the club server you join tonight.
  final String note;

  /// Unique key for this entry.
  ///
  /// Defaults to `host:port`, which is what the Rust core derives, but is
  /// stored explicitly so the same server can be kept more than once — under a
  /// different username or channel, say. Duplicates get a suffix.
  final String localId;

  /// When this entry was last edited, in milliseconds since the epoch.
  ///
  /// Only sync reads it, to settle which of two devices' versions of the same
  /// entry is the current one. Entries saved before sync existed carry 0 and
  /// so lose every such contest, which is right: anything with a real
  /// timestamp has been touched since, and this one has not.
  final int updatedAt;

  String get id => localId;

  /// A copy marked as changed just now.
  ///
  /// Called at the few points where the user actually alters the list, rather
  /// than inside [copyWith], which is also used for edits that are nobody
  /// else's business — and stamping those would have this device win conflicts
  /// it took no part in.
  SavedServer stamped() =>
      copyWith(updatedAt: DateTime.now().millisecondsSinceEpoch);

  /// Whether two versions differ in anything the live session is built from.
  ///
  /// A renamed server does not need its connection torn down and rebuilt; a
  /// re-hosted one does.
  bool sameConnection(SavedServer o) =>
      listEquals(accessTokens, o.accessTokens) &&
      // How a server is reached is part of reaching it: a proxy that arrives
      // by sync has to rebuild the session, or it takes effect at some
      // unrelated moment later.
      proxyMode == o.proxyMode &&
      proxy == o.proxy &&
      host == o.host &&
      port == o.port &&
      username == o.username &&
      password == o.password &&
      certFingerprint == o.certFingerprint &&
      defaultChannel == o.defaultChannel;

  /// **Everything not named is kept.** That is the point of it: the add and
  /// edit form can change five of these fields and knows nothing about the
  /// rest — the tokens, the note, the channel to come back to — and a draft
  /// built from the constructor instead silently dropped every one of them,
  /// which is a rider losing the word that lets them into their club's channel
  /// because they corrected a typo in the server's name.
  SavedServer copyWith({
    String? name,
    String? host,
    int? port,
    String? username,
    String? password,
    String? certFingerprint,
    String? defaultChannel,
    String? lastChannel,
    List<String>? accessTokens,
    String? note,
    ServerProxyMode? proxyMode,
    ServerProxy? proxy,
    String? localId,
    int? updatedAt,
    bool clearDefaultChannel = false,
    bool clearPassword = false,
    bool clearProxy = false,
  }) => SavedServer(
    updatedAt: updatedAt ?? this.updatedAt,
    name: name ?? this.name,
    host: host ?? this.host,
    port: port ?? this.port,
    username: username ?? this.username,
    // An empty password field means the rider took it off, which `??` cannot
    // say — so it is said with a flag, the way the default channel is.
    password: clearPassword ? null : (password ?? this.password),
    certFingerprint: certFingerprint ?? this.certFingerprint,
    defaultChannel: clearDefaultChannel
        ? null
        : (defaultChannel ?? this.defaultChannel),
    lastChannel: lastChannel ?? this.lastChannel,
    accessTokens: accessTokens ?? this.accessTokens,
    // An empty note is a real value — it is how a rider clears one — so this
    // takes whatever it is given rather than treating empty as "unchanged".
    note: note ?? this.note,
    proxyMode: proxyMode ?? this.proxyMode,
    // Choosing Direct or Global has to be able to *remove* the named proxy,
    // which `??` cannot say — the same reason the password has a flag.
    proxy: clearProxy ? null : (proxy ?? this.proxy),
    localId: localId ?? this.localId,
  );

  Map<String, dynamic> toJson() => {
    'localId': localId,
    'name': name,
    'host': host,
    'port': port,
    'username': username,
    'password': password,
    'certFingerprint': certFingerprint,
    'defaultChannel': defaultChannel,
    'lastChannel': lastChannel,
    'accessTokens': accessTokens,
    'proxyMode': proxyMode.name,
    'proxy': proxy == null ? null : encodeProxy(proxy!),
    'note': note,
    'updatedAt': updatedAt,
  };

  static SavedServer fromJson(Map<String, dynamic> j) => SavedServer(
    // Entries saved before duplicates existed have no localId; falling back
    // to host:port keeps them working and matches their old key exactly.
    localId: j['localId'] as String?,
    name: j['name'] as String? ?? '',
    host: j['host'] as String? ?? '',
    port: j['port'] as int? ?? 64738,
    username: j['username'] as String? ?? '',
    password: j['password'] as String?,
    certFingerprint: j['certFingerprint'] as String?,
    defaultChannel: j['defaultChannel'] as String?,
    lastChannel: j['lastChannel'] as String?,
    accessTokens: [
      for (final t in (j['accessTokens'] as List<dynamic>? ?? const []))
        if (t is String && t.isNotEmpty) t,
    ],
    note: j['note'] as String? ?? '',
    // An entry saved before proxies existed defers to the app's setting, which
    // is what every entry does until somebody says otherwise.
    proxyMode: switch (j['proxyMode'] as String?) {
      'direct' => ServerProxyMode.direct,
      'custom' => ServerProxyMode.custom,
      _ => ServerProxyMode.useDefault,
    },
    proxy: decodeProxy(j['proxy'] as String?),
    updatedAt: (j['updatedAt'] as num?)?.toInt() ?? 0,
  );

  /// The engine's view of this entry.
  ///
  /// [proxyChain] is passed in rather than read off the entry: resolving
  /// "use the app's default" needs the app's settings, which a saved server
  /// knows nothing about and should not.
  ServerConfig toConfig({List<ServerProxy> proxyChain = const []}) =>
      ServerConfig(
    accessTokens: accessTokens,
    proxyChain: proxyChain,
    id: id,
    name: name,
    host: host,
    port: port,
    username: username,
    password: password,
    certFingerprint: certFingerprint,
    defaultChannel: defaultChannel,
  );

  /// A draft entry from what the core parsed out of a link or a profile file.
  ///
  /// **Everything the parser found, or the carrier was pointless.** A proxy
  /// travels in an invitation only when the sharer set one explicitly — which
  /// they do because it is how that server is reached at all — so dropping it
  /// here hands the receiver an entry that cannot connect and no hint why.
  /// Access tokens were being lost the same way, and they are what opens the
  /// channel the invitation names.
  ///
  /// An empty chain means "use the app's setting" rather than "direct": the
  /// link has no way to say Direct, because a sharer's Direct is a fact about
  /// their network and not advice about the receiver's.
  factory SavedServer.fromConfig(ServerConfig c) => SavedServer(
    name: c.name,
    host: c.host,
    port: c.port,
    username: c.username,
    password: c.password,
    certFingerprint: c.certFingerprint,
    defaultChannel: c.defaultChannel,
    accessTokens: c.accessTokens,
    proxyMode: c.proxyChain.isEmpty
        ? ServerProxyMode.useDefault
        : ServerProxyMode.custom,
    proxy: c.proxyChain.isEmpty ? null : c.proxyChain.first,
  );
}

/// An entry from the public server directory.
class PublicServer {
  const PublicServer({
    required this.name,
    required this.host,
    required this.port,
    this.country = '',
  });

  final String name;
  final String host;
  final int port;
  final String country;
}

/// Live state for one server connection.
class ServerRuntime {
  ConnStatus status = ConnStatus.idle;
  String detail = '';
  int attempt = 0;
  int retryInMs = 0;

  /// When the next attempt is due, so the notice can count down in real time.
  DateTime? retryDeadline;

  /// Whole seconds left before the next attempt, floored at zero.
  int get retrySecondsLeft {
    final deadline = retryDeadline;
    if (deadline == null) return 0;
    final left = deadline.difference(DateTime.now()).inMilliseconds;
    return left <= 0 ? 0 : (left / 1000).ceil();
  }

  List<UiUser> users = const [];
  List<UiChannel> channels = const [];

  /// What this server allows each client, in bits per second; 0 if it has not
  /// said. Enforced by the server, not advice — see `audio::bandwidth`.
  int bandwidthCapBps = 0;

  /// Longest text and largest picture this server takes, in bytes; 0 means it
  /// set no limit.
  int messageLengthLimit = 0;
  int imageLengthLimit = 0;

  /// Whether this server is discarding our voice because we lack Speak
  /// permission in the channel we are in.
  ///
  /// **Lasts until the rider moves**, unlike every other way of being
  /// silenced, which is why it is a state here rather than a passing notice:
  /// the interface has to keep saying so.
  bool suppressed = false;

  /// Menu entries this server has registered — see `trigger_context_action`.
  ///
  /// Usually empty: they come from bots and server plugins, and most servers
  /// run neither.
  List<UiContextAction> contextActions = const [];

  /// Channels this rider is hearing without having joined them.
  ///
  /// The server's word rather than this app's intention: a listen it refused
  /// never appears here, which is what keeps the headphone in the channel list
  /// from claiming something that did not happen.
  List<int> listening = const [];

  /// Access lists, by channel, as the server last stated them.
  ///
  /// Kept rather than fetched per screen: the editor reads one back after
  /// every write, and what it shows must be what the server kept rather than
  /// what was sent.
  final Map<int, UiChannelAcl> acls = {};

  /// Names behind registered user ids, which is what an access list names
  /// people by.
  final Map<int, String> userNames = {};

  /// Everybody this server has an account for, once an admin has asked.
  List<UiRegisteredUser> registered = const [];

  /// What the server will say about one rider, keyed by session. Only an
  /// admin ever fills this: the interesting half is withheld from everybody
  /// else.
  final Map<int, UiUserDetails> userDetails = {};

  /// The server's ban list, once it has been asked for.
  ///
  /// Only an admin ever sees this: reading the list needs the same permission
  /// as changing it.
  List<UiBan> bans = const [];

  /// Riders' pictures on this server, by session.
  ///
  /// Kept here rather than on the roster entry because they arrive separately
  /// and rarely, while the roster itself is replaced many times a second. A
  /// session that leaves takes its picture with it — the number goes back to
  /// the server and may return attached to somebody else.
  final Map<int, Uint8List> avatars = {};

  /// What this rider may do on this server, once the server has said.
  ///
  /// **Everything is false until it answers**, which is why `known` is carried
  /// with it: an interface that greys out every moderation action for the
  /// second before the first reply looks broken. Ask `known` before reading the
  /// rest.
  /// What the rider may do **in each channel**, by channel id.
  ///
  /// Separate from the one below, which is about the channel they are standing
  /// in. A list of channels needs an answer per row: a rider with Write in one
  /// and not in another was shown the management menu on every row or on none,
  /// according to where they happened to be standing.
  ///
  /// Empty until something asks. A missing entry means "not asked yet", which
  /// the interface treats the way it treats every unanswered permission —
  /// offer it, and let the server refuse.
  Map<int, UiRights> channelRights = {};

  /// Channels an answer has already been asked for, so a rebuild does not ask
  /// again. A rebuilt row is not new information.
  final Set<int> channelRightsAsked = {};

  UiRights rights = const UiRights(
    known: false,
    speak: false,
    muteDeafen: false,
    moveUsers: false,
    text: false,
    whisper: false,
    makeChannel: false,
    write: false,
    kick: false,
    ban: false,
    registerOthers: false,
    selfRegister: false,
  );

  double tcpPingMs = 0;
  double udpPingMs = 0;
  String transport = 'tcp';
  String? pendingFingerprint;
  bool certificateChanged = false;
  String welcome = '';
  final List<String> messages = [];

  /// Our own session id, once the server assigns it.
  int? selfSession;

  /// Result of the most recent unauthenticated status probe.
  UiServerStatus? probe;

  /// Set when the probe was not even attempted, because it could not have
  /// worked: it is a bare UDP datagram, and no proxy here carries one.
  bool probeSkipped = false;

  bool get isLive => status == ConnStatus.connected;
  bool get isBusy =>
      status == ConnStatus.connecting ||
      status == ConnStatus.handshaking ||
      status == ConnStatus.reconnecting;

  /// The name this server knows us by.
  ///
  /// Read from the roster rather than from the saved entry, because the two can
  /// disagree: a server that already has a "Ilya" connected hands the second
  /// one "Ilya1", and the saved name would then be a quiet lie about who the
  /// other riders are hearing. Null until the roster arrives.
  String? get selfName {
    final me = selfSession;
    if (me == null) return null;
    for (final u in users) {
      if (u.session == me) return u.name;
    }
    return null;
  }

  /// Whether the saved entry behind this session may be edited or removed.
  ///
  /// Only when genuinely disconnected: never started, stopped, or given up.
  /// Anything else has a session either running or trying to, and both editing
  /// and removing pull that session out from under itself.
  bool get isModifiable => !isLive && !isBusy;

  /// Whether an admin has silenced us here, which no button of ours undoes.
  ///
  /// Read off our own roster entry rather than from the event that announced
  /// it: a rider who reconnects while muted is told by nobody — the mute
  /// arrives in the first roster with no actor against it — so an interface
  /// built on the announcement alone comes back up claiming to be fine.
  bool get mutedByAdmin => me?.muted ?? false;

  /// The same for our ears.
  bool get deafenedByAdmin => me?.deafened ?? false;

  /// Our own row in this server's roster, once it has arrived.
  ///
  /// The roster is the only place that holds what the *server* says about us —
  /// the account it gave us, a mute it imposed, the priority speaker flag it
  /// granted — as opposed to what this app did to itself.
  UiUser? get me {
    final session = selfSession;
    if (session == null) return null;
    for (final u in users) {
      if (u.session == session) return u;
    }
    return null;
  }

  /// The channel we are currently in, if known.
  int? get currentChannelId {
    final me = selfSession;
    if (me == null) return null;
    for (final u in users) {
      if (u.session == me) return u.channelId;
    }
    return null;
  }

  UiChannel? get currentChannel {
    final id = currentChannelId;
    if (id == null) return null;
    for (final c in channels) {
      if (c.id == id) return c;
    }
    return null;
  }

  /// Everyone in our channel except us.
  List<UiUser> get channelPeers {
    final id = currentChannelId;
    if (id == null) return const [];
    return users
        .where((u) => u.channelId == id && u.session != selfSession)
        .toList();
  }

  /// Current loudness per speaker session, in dBFS.
  ///
  /// Comes from the decoded audio: the server never says who is talking, so
  /// the roster cannot know it.
  final Map<int, double> speakerLevels = {};

  /// Sessions seen in our own channel at the last roster update.
  ///
  /// Null until the first roster for a given channel arrives: joining a busy
  /// channel would otherwise announce everybody already sitting in it, which
  /// is noise rather than news.
  Set<int>? knownPeers;

  /// When a join or leave was last announced, so a roster that flaps cannot
  /// turn into a repeating tone.
  DateTime? lastCueAt;

  /// The channel [knownPeers] was collected for, so moving channels starts a
  /// fresh comparison rather than reporting the whole new room as arrivals.
  int? knownPeersChannel;

  /// Names of everyone currently talking, for the floating island.
  /// Above this a speaker counts as talking, and the meter lights up.
  static const speakingFloorDb = -55.0;

  bool isSpeaking(int session) =>
      (speakerLevels[session] ?? _silentDb) > speakingFloorDb;

  static const _silentDb = VoiceMeter.silentDb;

  /// Records a level, rising at once and falling no faster than the limit.
  void noteSpeakerLevel(int session, double levelDb) {
    speakerLevels[session] = VoiceMeter.follow(
      speakerLevels[session] ?? _silentDb,
      levelDb,
    );
  }

  /// Lets everyone absent from a report fall towards silence.
  void decayUnreported(Set<int> reported) {
    for (final session in speakerLevels.keys.toList()) {
      if (reported.contains(session)) continue;
      final current = speakerLevels[session]!;
      if (current <= _silentDb) {
        speakerLevels.remove(session);
      } else {
        speakerLevels[session] = VoiceMeter.follow(current, _silentDb);
      }
    }
  }

  List<String> get speakingNames =>
      users.where((u) => isSpeaking(u.session)).map((u) => u.name).toList();
}

/// Notifier for the values that move at the audio frame rate.
///
/// The level meters change ten times a second for as long as the microphone is
/// open, and they are the only part of the interface that does. Driving them
/// from [AppState]'s own notifier meant the roster, the server cards, the
/// buttons and the title bar were all rebuilt twenty times a second to redraw
/// two bars — everything else in the frame being identical to the one before.
///
/// The precedent is [EngineLog], which was split out for the same reason: a
/// burst of log lines should not rebuild an app that is not showing the log.
class _MeterNotifier extends ChangeNotifier {
  /// [ChangeNotifier.notifyListeners] is protected, and this class exists to
  /// widen exactly that one call to the state object next door.
  void moved() => notifyListeners();
}

/// Central application state.
class AppState extends ChangeNotifier {
  static const _prefsKey = 'mumbleway.servers';
  static const _prefsNoise = 'mumbleway.noise';
  static const _prefsMic = 'mumbleway.micMode';
  static const _prefsPocketMode = 'mumbleway.pocketMode';
  static const _prefsPocketTutorial = 'mumbleway.pocketTutorialSeen';
  static const _prefsPocketCollapsed = 'mumbleway.pocketPanelCollapsed';
  static const _prefsCaptureIdle = 'mumbleway.captureIdleSeconds';
  static const _prefsInputDevice = 'mumbleway.inputDevice';
  static const _prefsOutputDevice = 'mumbleway.outputDevice';
  static const _prefsInputGain = 'mumbleway.inputGain';
  static const _prefsOutputVolume = 'mumbleway.outputVolume';
  static const _prefsEchoCancellation = 'mumbleway.echoCancellation';
  static const _prefsNormaliseLevels = 'mumbleway.normaliseLevels';
  static const _prefsJitterBuffer = 'mumbleway.jitterBufferMs';
  static const _prefsVoiceBitrate = 'mumbleway.voiceBitrateBps';
  static const _prefsNamesRepaired = 'mumbleway.namesRepaired';
  static const _prefsReverb = 'mumbleway.reverb';
  static const _prefsVoiceCommunication = 'mumbleway.voiceCommunication';
  static const _prefsAllowRemoteUnmute = 'mumbleway.allowRemoteUnmute';

  /// Counters behind the request for a store review, and the fact of having
  /// asked. All three are local and never leave the device; the privacy policy
  /// says nothing is collected and this must not become the exception.
  static const _prefsLaunches = 'mumbleway.usesLaunches';
  static const _prefsCalls = 'mumbleway.usesCalls';
  static const _prefsReviewDone = 'mumbleway.reviewDone';

  /// When the call currently in progress began, if one is.
  ///
  /// **Persisted, and that is what makes "or closes the app" work.** A phone
  /// kills a backgrounded app without ceremony and without running anything on
  /// the way out, so a call that ends because the process ended cannot be
  /// counted at the time. It is counted at the next start instead: a marker
  /// still sitting here means the last run had a call open when it stopped.
  static const _prefsCallOpenSince = 'mumbleway.callOpenSince';
  static const _prefsSimpleModel = 'mumbleway.simpleModel';
  static const _prefsFeedbackGuard = 'mumbleway.feedbackGuard';
  static const _prefsDehiss = 'mumbleway.dehiss';
  static const _prefsSettingStamps = 'mumbleway.settingStamps';
  static const _prefsProxyEnabled = 'mumbleway.proxyEnabled';
  static const _prefsProxyManual = 'mumbleway.proxyManual';
  static const _prefsLocale = 'mumbleway.locale';
  static const _prefsButtons = 'mumbleway.buttonBindings';
  static const _prefsCloudSync = 'mumbleway.cloudSync';
  static const _prefsFloatingWindow = 'mumbleway.floatingWindow';
  static const _prefsOverlayAsked = 'mumbleway.floatingWindowAsked';
  static const _prefsDeleted = 'mumbleway.deletedServers';
  static const _prefsSuggestedName = 'mumbleway.suggestedName';
  static const _prefsSuggestedNameGenerated = 'mumbleway.suggestedNameGenerated';
  static const _secretServerPrefix = 'server:';

  /// Languages the interface is available in.
  static const supportedLocales = [Locale('en'), Locale('ru')];

  /// How often saved servers are re-probed for ping and occupancy.
  static const _pingInterval = Duration(seconds: 15);

  final List<SavedServer> servers = [];
  final Map<String, ServerRuntime> runtimes = {};
  final Map<String, String> _storedServerSecrets = {};
  final Set<String> _pendingSecretDeletes = {};

  /// Passwords found in preferences at load that have not reached the store
  /// yet — from before migration, or from a platform run with no store. Only
  /// these may stay in preferences while a store exists; see [_persist].
  final Map<String, String> _legacyPlaintext = {};
  static const _prefsPendingSecretDeletes = 'mumbleway.pendingSecretDeletes';
  bool _secretsLoaded = false;
  bool _probedSecrets = false;

  StreamSubscription<AppEvent>? _events;
  Timer? _pingTimer;

  bool _ready = false;
  String? _startupError;
  bool _muted = false;
  bool _deafened = false;
  bool _transmitting = false;
  double _inputLevelDb = -120;
  double _thresholdDb = -120;
  double _noiseFloorDb = -120;
  bool _speaking = false;

  /// Most recent moderation applied to us by someone else, for a banner.
  String? lastModerationMessage;

  /// Refusals from the server, as they arrive.
  ///
  /// A stream rather than a field, and deliberately: two refusals in a row are
  /// two things the user needs told, and a field would silently keep only the
  /// second. Broadcast because the listener is whatever screen is on top, and
  /// that changes.
  Stream<ServerRefusal> get refusals => _refusals.stream;
  final StreamController<ServerRefusal> _refusals =
      StreamController<ServerRefusal>.broadcast();

  /// Our own voice being silenced by a server, or allowed again.
  ///
  /// Not deduplicated, unlike the server's suggestions: this is not advice a
  /// rider can act on once and forget, it is the reason nobody can hear them.
  Stream<bool> get suppressions => _suppressions.stream;
  final StreamController<bool> _suppressions =
      StreamController<bool>.broadcast();

  /// What a server's administrator asks riders to do, when it is worth saying.
  ///
  /// Filtered before it gets here: a suggestion the rider is already following
  /// is not news, and the same server is not allowed to ask twice in one run of
  /// the app — a notice that returns on every reconnect is a notice people
  /// learn to dismiss without reading.
  Stream<String> get serverSuggestions => _suggestions.stream;
  final StreamController<String> _suggestions =
      StreamController<String>.broadcast();
  final Set<String> _suggestedAlready = {};

  /// Another MumbleWay rider having turned our microphone off or on.
  ///
  /// A stream for the same reasons as [refusals]: each one is something the
  /// rider needs told, and whatever screen is on top is the one to tell them.
  Stream<RemoteMuteNotice> get remoteMuteNotices => _remoteMutes.stream;
  final StreamController<RemoteMuteNotice> _remoteMutes =
      StreamController<RemoteMuteNotice>.broadcast();

  /// Server shown in the detail pane on wide layouts. Narrow layouts ignore it
  /// and expand cards inline instead.
  String? _selectedServerId;

  String? get selectedServerId {
    // Fall back to something sensible rather than an empty pane: whatever is
    // connected, else the first saved server.
    if (_selectedServerId != null &&
        servers.any((s) => s.id == _selectedServerId)) {
      return _selectedServerId;
    }
    for (final s in servers) {
      if (runtimeFor(s.id).isLive) return s.id;
    }
    return servers.isEmpty ? null : servers.first.id;
  }

  SavedServer? get selectedServer {
    final id = selectedServerId;
    if (id == null) return null;
    for (final s in servers) {
      if (s.id == id) return s;
    }
    return null;
  }

  void selectServer(String id) {
    _selectedServerId = id;
    notifyListeners();
  }

  /// `Automatic`, because it is now the option that decides best.
  ///
  /// It was `Helmet` on the reasoning that this is an app for riding and
  /// over-suppression is the safer error. That reasoning is now out of date:
  /// `Automatic` reaches `Helmet` within a second of hearing an engine, holds
  /// it for fifteen seconds after the engine stops, and takes a minute of
  /// quiet before it will go anywhere near the lightest profile — so a rider
  /// who never opens Settings gets `Helmet` when it matters and something
  /// kinder at the coffee stop.
  ///
  /// Only affects a fresh install. Anyone who has already chosen keeps their
  /// choice, which is the whole point of storing it.
  NoiseSetting noise = NoiseSetting.auto;

  /// Voice activation, because a rider has no free hand.
  ///
  /// Push-to-talk is the safer option in the narrow sense — a button cannot be
  /// tripped by a gust — but it asks for a hand on a handlebar at speed, and a
  /// default nobody can reach is not a safe default. It is also the only mode
  /// the onset look-ahead runs in, so this is what puts the first consonant of
  /// a sentence on the wire rather than the second.
  ///
  /// Only affects a fresh install. Anyone who has already chosen a mode has it
  /// in preferences and keeps it.
  MicMode micMode = MicMode.voiceActivity;

  /// Whether pocket mode is offered at all.
  ///
  /// **Off by default, because the feature is experimental.** This used to
  /// default to on, and the argument for it was that the switch on its own
  /// changes nothing: it decides whether the slider appears at the bottom of
  /// the screen, and the microphone is held exactly as it always was until
  /// somebody slides it. That much is still true and it is still not the whole
  /// cost. Two things it left out:
  ///
  /// - **The number that decides whether this is trustworthy does not exist.**
  ///   False arms per hour has never been measured on a ride — it is step 6 of
  ///   `.claude/plans/typed-tinkering-fairy.md` and still open. A default is a
  ///   recommendation, and recommending a gesture whose error rate is unknown
  ///   to a rider at speed is not something this can claim yet.
  /// - **The slider is the bottom of the main screen for everybody.** Shipping
  ///   it on spends that space on a feature most riders have not asked for, and
  ///   a rider who never opens Settings never finds out what it is.
  ///
  /// So it is opted into, and `_PocketExperimental` in `settings_screen.dart`
  /// says why at the point of opting in. Flip this back when there is a measured
  /// false-arm rate to put beside it, not before.
  ///
  /// The setting it replaces was `tapToCapture`, and it is a **new preferences
  /// key** rather than a rename — which now matters in the other direction:
  /// anyone who turned pocket mode on while it defaulted to on has `true`
  /// stored and keeps it. Only riders who never touched the switch move.
  bool pocketMode = false;

  /// Whether the rider has armed pocket mode with the slider.
  ///
  /// **Not persisted, deliberately.** It is a per-ride act, like putting the
  /// phone away, and an app that came back from a restart already locked with
  /// its microphone closed would be indistinguishable from a broken one.
  bool get pocketActive => _pocketActive;
  bool _pocketActive = false;

  /// Whether the pocket-mode panel is on screen at all.
  ///
  /// The slider needs somewhere for the audio to go: arming it with nothing
  /// connected would close a microphone nobody is listening to and lock the
  /// screen a rider needs in order to connect.
  bool get pocketPanelVisible => pocketAvailable && anyLive;

  /// Whether pocket mode is holding the rest of the screen shut.
  ///
  /// **Derived from the panel's own visibility, so the lock cannot outlive
  /// it.** It used to be [pocketActive] alone, written out in the screen while
  /// the panel decided its own visibility in another file — two conditions for
  /// one fact, which is the shape of nearly every fault this feature has had.
  ///
  /// A rider found the trap: a server connection dropped while pocket mode was
  /// armed, `anyLive` went false, the panel disappeared — and every other
  /// control stayed dead, with the one control that could unlock them gone
  /// from the screen. There was no way out but to kill the app.
  ///
  /// Written this way round rather than fixed by adding `anyLive` to the
  /// screen's condition, because that would leave the same two conditions to
  /// drift apart again on the next reason a panel might not be drawn. **If the
  /// panel is not there, nothing is locked**, whatever the reason.
  bool get pocketLocked => pocketPanelVisible && pocketActive;

  /// Whether pocket mode can be armed: the setting is on and the mic mode
  /// allows it.
  ///
  /// Push-to-talk is excluded because that mode promises immediacy — the button
  /// exists to put the microphone on the wire the instant it goes down, and in
  /// pocket mode it would do nothing until a gesture had been performed first.
  /// Open mic and voice activity are both coherent with it.
  bool get pocketAvailable => pocketMode && micMode != MicMode.pushToTalk;

  /// Whether pocket mode can actually do anything right now.
  ///
  /// **A headset is the whole premise.** Pocket mode closes the microphone
  /// while nobody is talking so that a Bluetooth headset can give the
  /// hands-free profile back, which is what costs a rider their music and
  /// their bandwidth. With no headset there is no profile to give back and
  /// nothing to gain: closing the phone's own microphone would buy nothing and
  /// cost the rider three taps to undo. So the panel says why instead, and
  /// capture simply stays open.
  bool get pocketReady => pocketAvailable && _headsetPresent;

  /// Whether the rider has ever armed it, so the explanation is shown once.
  bool pocketTutorialSeen = false;

  /// Whether the panel is pulled down to its handle.
  ///
  /// **Remembered between rides**, at a rider's request: it is a decision about
  /// how much of the screen this feature may have, which does not change
  /// because an app restarted.
  bool pocketPanelCollapsed = false;

  /// Pulls the panel down to its handle, or back up.
  Future<void> setPocketPanelCollapsed(bool collapsed) async {
    if (pocketPanelCollapsed == collapsed) return;
    pocketPanelCollapsed = collapsed;
    notifyListeners();
    await _persist();
  }

  // **No ducking, on either platform, and no setting for it.** It shipped as
  // a standing `.duckOthers` / audio-focus lease, which quietened a rider's
  // music for the whole of a ride rather than while anybody talked. The
  // speech-gated replacement worked on Android and could not be made to work
  // on iOS at all: changing a live session's category to apply the duck makes
  // the system decide the route again, which on a Bluetooth headset dropped
  // the A2DP output the music was playing on and stopped it for good.
  //
  // So it is gone from both, on the rider's call, and the fifteen-second
  // cooldown that lived here went with it. The evidence for the feature was
  // never better than the evidence against: the rider who heard every version
  // of it said the mix is fine without any, because incoming speech is
  // normalised and carries over music. `docs/CAPTURE_ON_DEMAND.md` has the
  // measurements and the one thing not ruled out.

  /// How long the rider has to not be talking before capture gives itself
  /// back, in seconds.
  ///
  /// **This is now the only way out of capture besides the slider, and that
  /// is why it is not a switch any more.** It used to be one, off by default,
  /// and the way out of capture was three taps on the helmet. Tapping a
  /// helmet never worked: a hands-free link's own AGC and codec smear the
  /// transient that distinguishes a strike from a sound, which four builds of
  /// tuning could not get round. So the rider asked for the inverse —
  ///
  /// > lets remove "tapping on helmet" detection, and introduce a "cooldown
  /// > period of not talking" which will switch back into "tap-to-talk" mode
  /// > in pocket mode
  ///
  /// — and thirty seconds is their figure. The loop is now: three taps on the
  /// phone open the microphone, the helmet carries the conversation, and half
  /// a minute of not talking hands it back to the phone, where tapping works.
  int captureIdleSeconds = 30;
  int maxServers = 2;

  /// Chosen interface language. Null follows the system.
  Locale? _locale;
  Locale? get locale => _locale;

  /// The app's strings, without a widget to ask.
  ///
  /// The floating window draws its own text and lives outside the widget tree
  /// entirely, so the phrases have to be looked up from the locale rather than
  /// from a context. Falls back to the first supported language when the
  /// system is set to one this app does not speak.
  L get _strings {
    final code = (_locale ?? WidgetsBinding.instance.platformDispatcher.locale)
        .languageCode;
    final known = supportedLocales.any((l) => l.languageCode == code);
    return lookupL(Locale(known ? code : supportedLocales.first.languageCode));
  }

  /// Every phrase the floating window paints for itself.
  Map<String, String> _overlayPhrases() {
    final l = _strings;
    return {
      'pipOnAir': l.pipOnAir,
      'pipTalking': l.pipTalking,
      'pipDeafened': l.pipDeafened,
      'pipMuted': l.pipMuted,
      'pipListening': l.pipListening,
      'pipBadgeMuted': l.pipBadgeMuted,
      'pipBadgeDeafened': l.pipBadgeDeafened,
      'pipNoise': l.pipNoise,
      'pipOpen': l.pipOpen,
      'pipTalk': l.pipTalk,
      'pipClose': l.pipClose,
      'pipHandsFreeVoice': l.pipHandsFreeVoice,
      'pipHandsFreeAlways': l.pipHandsFreeAlways,
      'pipSpeaking': l.pipSpeaking,
      'pipNobodySpeaks': l.pipNobodySpeaks,
      'pipNotConnected': l.pipNotConnected,
    };
  }

  /// Cycles to the next available language. Bound to the flag in the title bar,
  /// which is a one-tap toggle rather than a menu because there are only two.
  Future<void> cycleLocale() async {
    final current =
        _locale?.languageCode ?? supportedLocales.first.languageCode;
    final index = supportedLocales.indexWhere((l) => l.languageCode == current);
    _locale = supportedLocales[(index + 1) % supportedLocales.length];
    notifyListeners();
    // The window keeps its own copy of the wording, so it has to be told.
    unawaited(overlay.setPhrases(_overlayPhrases()));
    _lastOverlaySignature = '';
    _pushOverlay();
    final prefs = await SharedPreferences.getInstance();
    await prefs.setString(_prefsLocale, _locale!.languageCode);
  }

  // --- audio devices ----------------------------------------------------
  List<String> inputDevices = const [];
  List<String> outputDevices = const [];
  String? selectedInput;
  String? selectedOutput;
  double inputGainDbValue = 0;
  double outputVolumeDbValue = 0;
  bool monitoring = false;

  /// `[minInputGain, maxInputGain, minOutputVolume, maxOutputVolume]`.
  List<double> gainRange = const [-20, 30, -40, 10];

  bool get ready => _ready;

  /// Marks the state as started up, without an engine behind it.
  ///
  /// Only the screenshot harness uses this. Every screen is behind
  /// [ready] — a state that has not started shows a spinner and nothing else —
  /// so without it a rendered screenshot is a picture of a loading indicator.
  @visibleForTesting
  void markReadyForTesting() {
    _ready = true;
    // The toolbar spins until the device has been measured, and nothing here
    // ever measures it — so without this the diagnostics icon in every store
    // screenshot is a progress indicator. Same reasoning as `_ready` above.
    _probeAnswered = true;
  }

  /// Pretends the devices opened, without an engine to open them.
  ///
  /// Runs the real [_syncReliefWatch], rather than reaching past it to the
  /// field it sets: the thing worth protecting is that opening the devices
  /// stops the toolbar spinner, and a test that set the flag itself would
  /// still pass with that wiring deleted.
  ///
  /// Cancel it with [dispose] — this starts the relief poll timer.
  @visibleForTesting
  void markAudioActiveForTesting() {
    _audioActive = true;
    _syncReliefWatch();
  }

  String? get startupError => _startupError;
  bool get muted => _muted;

  /// Whether the microphone is silent, for any reason this rider owns.
  ///
  /// **Capture being closed is a mute for every practical purpose**, so it is
  /// shown as one and sent as one — the interface drew an open microphone while
  /// the listening state could not transmit a word, which is the worst kind of
  /// wrong a microphone indicator can be.
  ///
  /// Composed rather than merged, which is the bug this avoids by
  /// construction: taking capture clears only the capture half, so a rider who
  /// muted themselves deliberately and then taps is not silently unmuted.
  bool get effectivelyMuted => _muted || !_capturing;
  bool get deafened => _deafened;
  bool get transmitting => _transmitting;
  /// The microphone's level, or the floor when there is no microphone.
  ///
  /// **A frozen meter is indistinguishable from a broken one.** With capture
  /// off no blocks arrive, so the last value simply stayed on screen — a
  /// needle resting mid-scale while nothing was being heard, which is the
  /// exact confusion a meter exists to prevent.
  ///
  /// The tempting repair is to feed the chain silence, or very quiet noise, so
  /// the meter keeps moving. Both are worse than the freeze:
  ///
  /// - `run_worker` counts **bit-exact zero** blocks and warns after two
  ///   seconds, because that is how Android hands a backgrounded app a dead
  ///   microphone. Silence would trip it on every listening stretch; noise
  ///   would make sure it could never trip at all.
  /// - The recorder would write the invention to the `.s16`, and audio carries
  ///   no record of what captured it. A ride whose quiet stretches are
  ///   fabricated is a corpus nobody can trust.
  /// - The chain would spend a ride's worth of battery processing it, and it
  ///   is deliberately not told whether capture is on, so it would process and
  ///   could transmit whatever it was handed.
  ///
  /// So the meter reads the floor and the interface says the microphone is
  /// closed, which is true and costs nothing.
  double get inputLevelDb => _capturing ? _inputLevelDb : -120;

  /// Level voice activation opens at. Tracks the background noise, so it rises
  /// with engine and wind — which is what makes it worth showing.
  double get activationThresholdDb => _thresholdDb;

  /// Tracked background noise. The gap up to [activationThresholdDb] is the
  /// margin voice activation needs to clear.
  double get noiseFloorDb => _noiseFloorDb;
  bool get speaking => _speaking;

  /// Whether the talk button is relevant. In the automatic modes it is not,
  /// and the vertical space is better spent on the server list.
  bool get showTalkButton => micMode == MicMode.pushToTalk;

  int get activeCount => runtimes.length;

  /// Servers that hold a live session in the engine.
  ///
  /// Deliberately not `runtimes.length`. [runtimeFor] creates an entry on
  /// demand, and the server list builds one card per saved server, so merely
  /// drawing the screen used to make the engine look full: with three saved
  /// servers the count read three however many were registered, the limit
  /// checks below all failed, and nothing added or synced afterwards was ever
  /// registered at all. `runtimes` holds display state for every saved server;
  /// this holds the ones the engine knows about, which is what the limit is
  /// about.
  final Set<String> _registered = {};

  bool get canAddMore => _registered.length < maxServers;

  ServerRuntime runtimeFor(String id) =>
      runtimes.putIfAbsent(id, () => ServerRuntime());

  /// Collapses a burst of per-channel permission answers into one rebuild.
  Timer? _channelRightsSettle;

  final _MeterNotifier _meters = _MeterNotifier();

  /// Fires when a level has moved and nothing else has.
  ///
  /// Anything that draws a meter, or is styled by whether somebody is
  /// currently speaking, should listen to this instead of to the state object
  /// as a whole — and should wrap only the part that actually changes, since
  /// this fires ten times a second whenever the microphone is open.
  ///
  /// Everything reachable from here still lives on [AppState]; this says when
  /// to look, not what to look at. A widget that reads a level without
  /// listening to this is not wrong, only slow to notice.
  Listenable get meters => _meters;

  /// Whether somebody else is stopping us being heard, anywhere we are.
  ///
  /// **Not the same as [muted], and it must not be drawn as if it were.** The
  /// microphone button is ours and red is the colour of our own decision; an
  /// admin's mute and a channel that will not carry a voice are decisions made
  /// for us, and the button cannot undo either. So they are shown in the
  /// colour the roster uses for exactly that, and the tooltip says which it is.
  bool get silencedByServer => runtimes.values.any(
    (rt) => rt.isLive && (rt.mutedByAdmin || rt.suppressed),
  );

  /// The same for being deafened by an admin.
  bool get deafenedByServer =>
      runtimes.values.any((rt) => rt.isLive && rt.deafenedByAdmin);

  /// Whether **no** connected server can hear us, because every one of them
  /// has silenced us one way or another.
  ///
  /// Distinct from [silencedByServer], which is true when *any* of them has.
  /// The difference matters in both directions and the wrong one is dangerous:
  /// a rider connected to two servers and muted on one is still being heard on
  /// the other, and an interface that said "not on air" there would invite
  /// them to say something they believed was going nowhere.
  bool get silencedEverywhere {
    final live = runtimes.values.where((rt) => rt.isLive);
    return live.isNotEmpty &&
        live.every((rt) => rt.mutedByAdmin || rt.suppressed);
  }

  /// Whether what is stopping us is the channel rather than a person.
  bool get suppressedSomewhere =>
      runtimes.values.any((rt) => rt.isLive && rt.suppressed);

  /// Every user currently talking across all connected servers.
  List<String> get allSpeakingNames => [
    for (final rt in runtimes.values)
      if (rt.isLive) ...rt.speakingNames,
  ];

  Future<void> start() async {
    try {
      final prefs = await SharedPreferences.getInstance();
      _loadSettings(prefs);

      // Permission only. The session is taken live per call, not here — see
      // [_acquireAudio] — so that the recording indicator and the hands-free
      // Bluetooth profile belong to a conversation rather than to having the
      // app installed. A refusal is still worth catching now, because it is
      // the one answer that makes everything downstream pointless.
      final session = await AudioSessionBridge.instance.prepare();
      if (!session.granted) {
        _startupError =
            'MumbleWay needs permission to use the microphone. '
            'Allow it in Settings, then reopen the app.';
        notifyListeners();
        return;
      }
      if (session.inputChannels == 0) {
        _startupError =
            session.error ??
            'This device is not offering any audio input right now. '
                'If a headset is connected, try reconnecting it.';
        notifyListeners();
        return;
      }
      // A call or a Siri request takes the session away and does not give it
      // back. The platform side reactivates it; the engine reopens streams
      // stopped during the interruption when the session was rebuilt, and the
      // meters need to know the levels they are showing went stale in the
      // meantime.
      AudioSessionBridge.instance.onResumed = (sessionRebuilt) {
        if (sessionRebuilt) {
          try {
            audioSessionRebuilt();
          } catch (_) {}
        }
        for (final rt in runtimes.values) {
          rt.speakerLevels.clear();
        }
        notifyListeners();
      };
      AudioSessionBridge.instance.onMicSilenced = (silenced) {
        if (_micSilenced == silenced) return;
        _micSilenced = silenced;
        notifyListeners();
      };
      // Nothing to push at startup any more: what the platform side holds is
      // "somebody is talking", which is false on every launch and false here
      // too. The setting is consulted when a voice arrives.

      // Into the engine's log, where the panel already draws every other
      // line and a shared recording already carries them.
      AudioSessionBridge.instance.onSessionEvent = (line) {
        try {
          noteSessionEvent(message: line);
        } catch (_) {
          // No engine yet; the session can be configured before it starts.
        }
      };

      AudioSessionBridge.instance.onRouteChanged = (session) {
        // **Ahead of the early return below**, which only cares about the
        // input route: a headset plugged in or dropped while the phone's own
        // microphone is the live one changes nothing about the route and
        // everything about whether pocket mode can work.
        _noteHeadset(session.headset);
        // **Also ahead of it.** The platform moved the call back onto a
        // returning headset, and the engine's streams are still bound to the
        // device and rate they were built with — so the microphone would stay
        // on the phone however the route reads. Commanded, like the same flag
        // on `startCapture`'s reply.
        if (session.sessionRebuilt && _audioActive) {
          try {
            audioSessionRebuilt();
          } catch (_) {}
        }
        if (_audioRoute == session.route) return;
        _audioRoute = session.route;
        try {
          setAudioRoute(code: session.route);
        } catch (_) {
          // No engine behind it yet. `_acquireAudio` carries the route when one
          // opens, so a label is late rather than wrong.
        }
        notifyListeners();
      };

      final dir = await getApplicationSupportDirectory();
      await startEngine(
        options: StartupOptions(
          storageDir: dir.path,
          noise: noise,
          micMode: micMode,
          appVersion: await _appVersion(),
          micModeHint: _micModeHint,
        ),
      );

      // **After the engine, and that is the whole of it.** This used to run
      // before `startEngine`, where `setTapDetection` has no engine to reach:
      // the call threw, the `catch` swallowed it, and `tap_enabled` stayed
      // false for the rest of the session. The sensors started anyway, because
      // those are a platform channel and need no engine — so samples arrived,
      // the detector ran, gestures *completed*, and every one was thrown away
      // on the way out because the flag that lets them act was never set.
      //
      // Which is why the diagnostics panel counts gestures separately from
      // acting on them: that combination — samples arriving, gestures
      // completing, nothing happening — is this bug and nothing else.
      _syncTapDetection();

      maxServers = maxConcurrentServers();
      gainRange = gainLimits();

      _events = appEvents().listen(
        onEvent,
        onError: (Object e) {
          _startupError = e.toString();
          notifyListeners();
        },
      );

      // Resolve the proxy once at startup; createClient() uses the cached
      // result, so no request pays for a subprocess.
      await SystemProxy.instance.refresh();
      // And the one that dials servers, which is a different setting with a
      // different answer — read before any server is registered, since
      // registration is what resolves each entry's chain.
      await ServerProxies.instance.load();

      _setUpButtons(prefs);

      await _applyAudioSettings();
      await refreshDevices();
      await _loadServers(prefs);

      // After the local list is up, so the first merge has something to merge
      // against, and not awaited, so a slow or absent iCloud cannot hold up
      // startup. The app is usable from its own copy either way.
      CloudSync.instance.onRemoteChange = () => unawaited(syncNow());
      unawaited(syncNow());

      // Coming back to the app is the moment a stale list is most visible: the
      // other device was edited while this one sat in a pocket, and the first
      // thing anyone does is look at the list they expect to have changed.
      //
      // A suspended app receives no iCloud notification, and the one the system
      // posts on wake is not something to rely on — it does not arrive when the
      // store already held the value, and it has a reputation for not arriving
      // at all. Asking directly costs one read of a few hundred bytes.
      _lifecycle = AppLifecycleListener(
        onResume: () {
          unawaited(syncNow());
          // Belt and braces with [onShow]. Visibility is the signal that
          // matters here, but a platform that reports only resume must not be
          // left with a list that never refreshes again.
          _resumeProbing();
        },
        onShow: _resumeProbing,
        onHide: _pauseProbing,
      );

      // Not awaited: the window is worth having but nothing else waits on it,
      // and on Android it can fail for want of a permission the user has to
      // grant in system settings. A failure there leaves the setting off
      // without an alarm rather than blocking a startup that is otherwise fine.
      if (_wantOverlay && overlay.isSupported) {
        unawaited(_restoreOverlay());
      }

      _resumeProbing();

      _ready = true;
      // Last, and then only once the app has gone quiet — see [_probeWhenIdle].
      _probeWhenIdle();
    } catch (e) {
      _startupError = e.toString();
      // `_probeWhenIdle` is the last line of the `try` and a throw above it
      // skips the arming entirely, so nothing would ever resolve the spinner.
      // There is no chain to measure on this path and the screen already says
      // why, which makes the plain icon the honest one.
      _settleProbeUnmeasured();
    } finally {
      // Collect what the engine said while starting, on every path out of here.
      //
      // In a `finally` rather than after a successful start, because startup is
      // the case this log exists for and the one where it was unreachable: an
      // engine that fails to start emits the lines explaining why and then
      // throws, and fetching them only on the happy path threw away the
      // evidence at precisely the moment it mattered. The fetch does not need
      // a running engine, which is what makes this work.
      EngineLog.instance.backfill();
    }
    notifyListeners();
  }

  void _loadSettings(SharedPreferences prefs) {
    final n = prefs.getInt(_prefsNoise);
    if (n != null && n >= 0 && n < NoiseSetting.values.length) {
      noise = NoiseSetting.values[n];
    }
    final m = prefs.getInt(_prefsMic);
    if (m != null && m >= 0 && m < MicMode.values.length) {
      micMode = MicMode.values[m];
    }
    pocketMode = prefs.getBool(_prefsPocketMode) ?? false;
    pocketTutorialSeen = prefs.getBool(_prefsPocketTutorial) ?? false;
    pocketPanelCollapsed = prefs.getBool(_prefsPocketCollapsed) ?? false;
    captureIdleSeconds = (prefs.getInt(_prefsCaptureIdle) ?? 30).clamp(10, 300);
    selectedInput = prefs.getString(_prefsInputDevice);
    selectedOutput = prefs.getString(_prefsOutputDevice);
    inputGainDbValue = prefs.getDouble(_prefsInputGain) ?? 0;
    outputVolumeDbValue = prefs.getDouble(_prefsOutputVolume) ?? 0;

    // Proxy use defaults to on: a machine behind one usually cannot reach
    // anything without it, and detection reports "direct" when there is none.
    SystemProxy.instance.enabled = prefs.getBool(_prefsProxyEnabled) ?? true;
    // Read here, pushed to the engine in _applyAudioSettings. This runs before
    // the engine is started, and anything that reaches across before then
    // throws.
    echoCancellation = prefs.getBool(_prefsEchoCancellation) ?? true;
    normaliseLevels = prefs.getBool(_prefsNormaliseLevels) ?? true;
    if (prefs.getInt(_prefsJitterBuffer) case final v?) {
      jitterBufferMs = _clampJitter(v);
    }
    if (prefs.getInt(_prefsVoiceBitrate) case final v?) {
      voiceBitrateBps = _clampBitrate(v);
    }
    reverb = prefs.getBool(_prefsReverb) ?? true;
    // On by default; see the field. A rider who has already chosen keeps
    // their choice — this only decides what a fresh install starts with.
    voiceCommunication = prefs.getBool(_prefsVoiceCommunication) ?? true;
    allowRemoteUnmute = prefs.getBool(_prefsAllowRemoteUnmute) ?? true;
    _loadReviewCounters(prefs);
    // The rider's own picture, from this device. Read off the disk rather
    // than out of preferences, so this settles a moment later and does not
    // hold up a startup behind a file read; it is sent to each server as that
    // server connects, which is later still.
    unawaited(
      Avatar.load().then((image) {
        if (image == null) return;
        myAvatar = image;
        notifyListeners();
      }),
    );
    simpleModel = prefs.getBool(_prefsSimpleModel) ?? false;
    // Into the core immediately, and before the probe: it decides which model
    // every enhancer built afterwards loads, and the probe has to time the
    // arrangement that will really run rather than one the rider declined.
    setSimpleModel(on_: simpleModel);
    final guard = prefs.getInt(_prefsFeedbackGuard);
    if (guard != null &&
        guard >= 0 &&
        guard < FeedbackGuardMode.values.length) {
      feedbackGuard = FeedbackGuardMode.values[guard];
    }
    final hiss = prefs.getInt(_prefsDehiss);
    if (hiss != null && hiss >= 0 && hiss < DehissOption.values.length) {
      dehiss = DehissOption.values[hiss];
    }
    // On by default: a user with two devices almost always wants the same
    // servers on both, and there is nothing to configure for it to work.
    cloudSync = prefs.getBool(_prefsCloudSync) ?? true;
    _wantOverlay = prefs.getBool(_prefsFloatingWindow) ?? true;
    SystemProxy.instance.manualProxy = prefs.getString(_prefsProxyManual);

    final code = prefs.getString(_prefsLocale);
    if (code != null && supportedLocales.any((l) => l.languageCode == code)) {
      _locale = Locale(code);
    }
  }

  /// The installed version, as the stores know it — `1.0.1`, not a build number.
  ///
  /// Other MumbleWay clients are told this in the handshake, and servers show it
  /// in their user information. An empty string if the platform will not say,
  /// which still identifies the app as MumbleWay; it just cannot say which one.
  Future<String> _appVersion() async {
    try {
      return (await PackageInfo.fromPlatform()).version;
    } catch (_) {
      return '';
    }
  }

  Future<void> _applyAudioSettings() async {
    setInputGainDb(db: inputGainDbValue);
    setOutputVolumeDb(db: outputVolumeDbValue);
    setEchoCancellation(on_: echoCancellation);
    setLevelNormalisation(on_: normaliseLevels);
    setJitterBufferMs(ms: jitterBufferMs);
    setVoiceBitrate(bps: voiceBitrateBps);
    setReverb(on_: reverb);
    setFeedbackGuard(mode: feedbackGuard);
    setDehiss(mode: dehiss);
    setAllowRemoteUnmute(allow: allowRemoteUnmute);
    if (selectedInput != null || selectedOutput != null) {
      await setAudioDevices(input: selectedInput, output: selectedOutput);
    }
  }

  /// Reads saved servers and migrates any legacy plaintext passwords into
  /// [SecretStore], without registering them in the Rust engine.
  @visibleForTesting
  Future<void> loadServersForTesting() async {
    await _loadServers(await SharedPreferences.getInstance(), register: false);
  }

  Future<void> _loadServers(
    SharedPreferences prefs, {
    bool register = true,
  }) async {
    _deleted
      ..clear()
      ..addAll(_decodeTombstones(prefs.getString(_prefsDeleted)));
    _settingStamps
      ..clear()
      ..addAll(_decodeTombstones(prefs.getString(_prefsSettingStamps)));
    _publishedSettings = _syncedSettings();

    final secrets = await SecretStore.instance.readAll();
    final secretAvailable =
        SecretStore.instance.isAvailable && !SecretStore.instance.lastReadFailed;
    _storedServerSecrets.clear();
    _pendingSecretDeletes
      ..clear()
      // Clears that could not reach the store survive a restart, so a
      // password the rider removed cannot come back from the store.
      ..addAll(prefs.getStringList(_prefsPendingSecretDeletes) ?? const []);
    _probedSecrets = true;
    _secretsLoaded = secretAvailable;
    if (secretAvailable) {
      for (final e in secrets.entries) {
        if (e.key.startsWith(_secretServerPrefix)) {
          _storedServerSecrets[e.key.substring(_secretServerPrefix.length)] =
              e.value;
        }
      }
    }

    final raw = prefs.getStringList(_prefsKey) ?? const [];
    _legacyPlaintext.clear();
    final toMigrate = <String, String>{};
    var stripLegacyPasswords = false;
    servers.clear();
    for (final item in raw) {
      final json = jsonDecode(item) as Map<String, dynamic>;
      var s = SavedServer.fromJson(json);
      if ((s.password ?? '').isNotEmpty) _legacyPlaintext[s.localId] = s.password!;
      if (secretAvailable) {
        if (json.containsKey('password')) {
          stripLegacyPasswords = true;
        }
        final storedPw = _storedServerSecrets[s.localId];
        if ((s.password ?? '').isNotEmpty) {
          // A password still in preferences is the newest one: a successful
          // write to the store strips it, so it is only here when that write
          // failed (or before migration). It wins over the store's copy.
          if (storedPw != s.password) toMigrate[s.localId] = s.password!;
        } else if (storedPw != null &&
            storedPw.isNotEmpty &&
            // Cleared, but the store's copy could not be deleted yet.
            !_pendingSecretDeletes.contains(s.localId)) {
          s = s.copyWith(password: storedPw);
        }
      }
      servers.add(s);
    }

    if (secretAvailable && toMigrate.isNotEmpty) {
      final ok = await SecretStore.instance.writeAll({
        for (final e in toMigrate.entries) '$_secretServerPrefix${e.key}': e.value,
      });
      if (ok) {
        _storedServerSecrets.addAll(toMigrate);
        _pendingSecretDeletes.removeAll(toMigrate.keys);
      } else {
        stripLegacyPasswords = false;
      }
    }

    final namesChanged = await _repairEscapedNames(prefs);
    final retryDeletes = secretAvailable && _pendingSecretDeletes.isNotEmpty;
    if ((secretAvailable && stripLegacyPasswords) ||
        namesChanged ||
        retryDeletes) {
      await _persist(publish: false);
    }

    if (register) {
      for (final s in servers.take(maxServers)) {
        await _register(s);
      }
    }
  }

  /// Decodes XML escapes left in names saved before the directory parser did.
  ///
  /// The parser is right and has been for a while — see [parsePublicList] —
  /// but a name it decoded is only decoded at the moment it is read. Entries
  /// added before that still hold what the directory sent, so a server called
  /// "Dordogne & Suisse" sits in the list as `Dordogne &amp; Suisse` and stays
  /// there. Worse now than it was: that name goes into the invite links and QR
  /// codes this device hands out, so one stale entry spreads.
  ///
  /// Once, guarded by a flag, rather than on every load. A rider who genuinely
  /// wants `&amp;` in a name they typed themselves is entitled to keep it, and
  /// a repair that ran forever would take it away every time.
  Future<bool> _repairEscapedNames(SharedPreferences prefs) async {
    if (prefs.getBool(_prefsNamesRepaired) ?? false) return false;

    var changed = false;
    for (var i = 0; i < servers.length; i++) {
      final name = servers[i].name;
      final decoded = _unescapeXml(name);
      if (decoded == name) continue;
      // Not stamped: this corrects how the name was always meant to read
      // rather than changing it, and stamping would have this device win a
      // sync against another that has the same entry spelled correctly.
      servers[i] = servers[i].copyWith(name: decoded);
      changed = true;
    }

    await prefs.setBool(_prefsNamesRepaired, true);
    return changed;
  }

  /// Saves to disk and, unless told otherwise, queues an upload.
  ///
  /// [publish] is false only when the write is itself the result of a sync:
  /// storing what the merge produced and immediately offering it back as news
  /// would have two devices talking past each other indefinitely.
  Future<void> _persist({bool publish = true}) async {
    _stampChangedSettings();
    final prefs = await SharedPreferences.getInstance();

    if (!_secretsLoaded && !_probedSecrets) {
      _probedSecrets = true;
      final existing = await SecretStore.instance.readAll();
      if (SecretStore.instance.isAvailable &&
          !SecretStore.instance.lastReadFailed) {
        _secretsLoaded = true;
        for (final e in existing.entries) {
          if (e.key.startsWith(_secretServerPrefix)) {
            _storedServerSecrets[e.key.substring(_secretServerPrefix.length)] =
                e.value;
          }
        }
      }
    }

    final readFailed = !_secretsLoaded && SecretStore.instance.lastReadFailed;
    var writeOk = SecretStore.instance.isAvailable && !readFailed;
    var deleteOk = writeOk;
    if (!readFailed) {
      final toWrite = <String, String>{};
      final toDelete = <String>{};
      for (final s in servers) {
        final pw = s.password;
        if (pw != null && pw.isNotEmpty) {
          if (!_secretsLoaded || _storedServerSecrets[s.localId] != pw) {
            toWrite['$_secretServerPrefix${s.localId}'] = pw;
          }
        } else if (_storedServerSecrets.containsKey(s.localId) ||
            _pendingSecretDeletes.contains(s.localId)) {
          toDelete.add('$_secretServerPrefix${s.localId}');
        }
      }
      for (final id in _storedServerSecrets.keys) {
        if (!servers.any((s) => s.localId == id)) {
          toDelete.add('$_secretServerPrefix$id');
        }
      }
      for (final id in _pendingSecretDeletes) {
        if (!servers.any(
          (s) => s.localId == id && (s.password ?? '').isNotEmpty,
        )) {
          toDelete.add('$_secretServerPrefix$id');
        }
      }

      if (toWrite.isNotEmpty) {
        writeOk = await SecretStore.instance.writeAll(toWrite);
      }
      if (writeOk) {
        for (final e in toWrite.entries) {
          final id = e.key.substring(_secretServerPrefix.length);
          _storedServerSecrets[id] = e.value;
          // A new password replaces the clear that was waiting to happen.
          _pendingSecretDeletes.remove(id);
        }
      }
      deleteOk = writeOk;
      if (toDelete.isNotEmpty && (writeOk || !_secretsLoaded)) {
        deleteOk = await SecretStore.instance.deleteKeys(toDelete.toList());
        if (deleteOk) {
          for (final k in toDelete) {
            final id = k.substring(_secretServerPrefix.length);
            _storedServerSecrets.remove(id);
            _pendingSecretDeletes.remove(id);
          }
        }
      }
      if (toDelete.isNotEmpty && !deleteOk) {
        writeOk = false;
      }
    }
    // Per entry: which passwords may stay in preferences.
    //
    // * In the store already — never in preferences.
    // * No store on this platform — preferences are the only place there is.
    // * A store that refused, or could not be read — only a password that was
    //   already in preferences from before migration stays there. A password
    //   the rider has just entered is **not** written to backup-eligible
    //   preferences in the clear: it is kept in memory for this run, retried
    //   on the next save, and reported. Its older copy in the store is marked
    //   for deletion, so a restart cannot quietly bring back the password the
    //   rider replaced.
    final storeAbsent = !SecretStore.instance.isAvailable;
    final keepInPrefs = <String>{};
    for (final s in servers) {
      final pw = s.password;
      if (pw == null || pw.isEmpty) continue;
      if (_secretsLoaded && _storedServerSecrets[s.localId] == pw) {
        _legacyPlaintext.remove(s.localId);
        continue;
      }
      if (storeAbsent || _legacyPlaintext[s.localId] == pw) {
        keepInPrefs.add(s.localId);
        continue;
      }
      _pendingSecretDeletes.add(s.localId);
      SecretStore.instance.noteUnsaved();
    }
    if (_pendingSecretDeletes.isEmpty) {
      await prefs.remove(_prefsPendingSecretDeletes);
    } else {
      await prefs.setStringList(
        _prefsPendingSecretDeletes,
        _pendingSecretDeletes.toList(),
      );
    }

    await prefs.setString(_prefsDeleted, jsonEncode(_deleted));
    await prefs.setString(_prefsSettingStamps, jsonEncode(_settingStamps));
    await prefs.setStringList(
      _prefsKey,
      servers.map((s) {
        final json = s.toJson();
        if (!keepInPrefs.contains(s.localId)) json.remove('password');
        return jsonEncode(json);
      }).toList(),
    );
    await prefs.setInt(_prefsNoise, noise.index);
    await prefs.setInt(_prefsMic, micMode.index);
    await prefs.setBool(_prefsPocketMode, pocketMode);
    await prefs.setBool(_prefsPocketTutorial, pocketTutorialSeen);
    await prefs.setBool(_prefsPocketCollapsed, pocketPanelCollapsed);
    await prefs.setInt(_prefsCaptureIdle, captureIdleSeconds);
    await prefs.setDouble(_prefsInputGain, inputGainDbValue);
    await prefs.setDouble(_prefsOutputVolume, outputVolumeDbValue);
    if (selectedInput == null) {
      await prefs.remove(_prefsInputDevice);
    } else {
      await prefs.setString(_prefsInputDevice, selectedInput!);
    }
    if (selectedOutput == null) {
      await prefs.remove(_prefsOutputDevice);
    } else {
      await prefs.setString(_prefsOutputDevice, selectedOutput!);
    }
    if (publish) _scheduleSync();
  }

  /// Drops a server's display state and its claim on an engine slot together.
  ///
  /// The two were separate and went out of step: the runtime was removed and
  /// the slot stayed taken, so a server swapped out never gave its place back.
  void _deregister(String id) {
    runtimes.remove(id);
    _registered.remove(id);
  }

  Future<void> _register(SavedServer s) async {
    try {
      await addServer(
        config: s.toConfig(
          proxyChain: ServerProxies.instance.chainFor(
            mode: s.proxyMode,
            own: s.proxy,
          ),
        ),
      );
      _registered.add(s.id);
      runtimeFor(s.id);
      // Where to land: where they were, or the channel they chose as a
      // starting point before they had been anywhere.
      final target = s.lastChannel ?? s.defaultChannel;
      if (target != null) {
        await setDefaultChannel(serverId: s.id, channel: target);
      }
    } catch (e) {
      runtimeFor(s.id)
        ..status = ConnStatus.failed
        ..detail = e.toString();
    }
  }

  // --- servers ----------------------------------------------------------

  Future<String?> addNewServer(SavedServer s) async {
    // The same host is a legitimate second entry: a different username, a
    // different default channel, or simply a spare. Only the key has to be
    // unique, so a colliding one is renamed rather than refused.
    final entry =
        (servers.any((e) => e.id == s.id)
                ? s.copyWith(localId: _uniqueId(s.host, s.port))
                : s)
            .stamped();
    servers.add(entry);
    // Only the first `maxServers` get a live session; the rest stay as saved
    // entries the user can swap in.
    if (_registered.length < maxServers) {
      await _register(entry);
    }
    await _persist();
    notifyListeners();
    unawaited(refreshPings());
    return null;
  }

  /// Whether a saved server may be edited or removed.
  ///
  /// Only while it is genuinely disconnected — idle, stopped, or given up.
  /// Connection details are baked into a session when it is registered, so
  /// changing them means tearing the session down and building another, which
  /// from the rider's side is an unannounced drop in the middle of a
  /// conversation. Removing one is worse: the session keeps running with
  /// nothing in the list pointing at it. Both are avoided by declining until
  /// the user has hung up, which is one deliberate tap away.
  bool canModifyServer(String id) => runtimeFor(id).isModifiable;

  /// What a shared copy of this server should say about its route.
  ///
  /// **Only a proxy the rider chose for this server travels.** "Global
  /// settings" is a fact about *their* network rather than about the server,
  /// and leaking the app-wide default into every invitation would hand
  /// strangers a route through a machine nobody volunteered.
  static List<ServerProxy> sharedProxy(SavedServer s) =>
      s.proxyMode == ServerProxyMode.custom && s.proxy != null
      ? [s.proxy!]
      : const [];

  /// Rebuilds the sessions of servers that follow the app-wide proxy setting,
  /// after that setting has changed.
  ///
  /// **Only the idle ones.** Connection details are baked in when a session is
  /// registered, so a server that defers to the app has to be rebuilt for a new
  /// default to mean anything — but tearing down a live session from a settings
  /// screen would drop a rider out of a conversation they are having, with the
  /// settings screen in front of them and no idea why. Those keep their current
  /// route until they reconnect, which the tile says.
  Future<void> reregisterIdleServers() async {
    for (final s in servers) {
      if (s.proxyMode == ServerProxyMode.direct) continue;
      if (!canModifyServer(s.id)) continue;
      if (!_registered.contains(s.id)) continue;
      try {
        await removeServer(serverId: s.id);
      } catch (_) {
        // Never registered after all; _register puts it back either way.
      }
      _deregister(s.id);
      await _register(s);
    }
    notifyListeners();
  }

  /// Replaces a saved server in place, keeping its key so the live session and
  /// anything pointing at it stay attached to the same entry.
  Future<String?> updateServer(SavedServer updated) async {
    final index = servers.indexWhere((e) => e.id == updated.id);
    if (index < 0) return 'That server is no longer in your list.';
    // Checked here as well as in the UI: the editor can be left open across a
    // reconnect, so the state that allowed it to open may be gone by the time
    // it is saved.
    if (!canModifyServer(updated.id)) return _strings.serverBusyChange;

    if ((servers[index].password ?? '').isNotEmpty &&
        (updated.password ?? '').isEmpty) {
      _pendingSecretDeletes.add(updated.localId);
    }
    servers[index] = updated.stamped();
    await _persist();

    // Connection details are baked into the session when it is registered, so
    // a changed host or username needs the session rebuilt rather than nudged.
    try {
      await removeServer(serverId: updated.id);
    } catch (_) {
      // Never registered, which is fine — _register puts it back either way.
    }
    _deregister(updated.id);
    await _register(updated);

    notifyListeners();
    unawaited(refreshPings());
    return null;
  }

  /// Imports servers from a `mumble://` link or JSON profile text.
  Future<String?> importFromText(
    String text, {
    String? fallbackUsername,
  }) async {
    try {
      final configs = await importServers(
        text: text,
        fallbackUsername: fallbackUsername ?? await suggestedUsername(),
      );
      var added = 0;
      for (final c in configs) {
        final s = SavedServer.fromConfig(c);
        if (servers.any((e) => e.id == s.id)) continue;
        servers.add(s.stamped());
        if (_registered.length < maxServers) await _register(s);
        added++;
      }
      await _persist();
      notifyListeners();
      unawaited(refreshPings());
      if (added == 0) return 'Those servers are already in your list.';
      return null;
    } catch (e) {
      return e.toString().replaceFirst('Exception: ', '');
    }
  }

  /// Downloads a profile file and imports whatever it contains.
  Future<String?> importFromUrl(String url) async {
    final client = SystemProxy.instance.createClient();
    try {
      final uri = Uri.parse(url.trim());
      final res = await client.get(uri).timeout(const Duration(seconds: 20));
      if (res.statusCode != 200) {
        return 'Download failed (HTTP ${res.statusCode}).';
      }
      return importFromText(res.body);
    } catch (e) {
      return 'Could not download that file: $e';
    } finally {
      client.close();
    }
  }

  /// The name to use when an invitation carries none — which is now all of
  /// them, since a shared code no longer names the rider who shared it.
  ///
  /// A name already in use on this device wins, so a second server joins under
  /// the same name as the first and the rider is one person everywhere. Only a
  /// device with no servers at all asks the platform, and the answer is kept:
  /// when it falls through to a random pair, "amber-otter" must still be
  /// "amber-otter" tomorrow.
  Future<String> suggestedUsername() async {
    if (servers.isNotEmpty) return servers.first.username;

    final prefs = await SharedPreferences.getInstance();
    final kept = prefs.getString(_prefsSuggestedName);
    if (kept != null && kept.isNotEmpty) return kept;

    final suggestion = await DeviceIdentity.instance.suggestWithSource();
    await prefs.setString(_prefsSuggestedName, suggestion.name);
    await prefs.setBool(_prefsSuggestedNameGenerated, suggestion.generated);
    return suggestion.name;
  }

  /// The username this app made up for the rider, or null if it never had to.
  ///
  /// Read from where the suggestion came from, not from what it looks like:
  /// a real login or a typed name can be a dictionary pair too, and must not
  /// be described as invented. A suggestion kept by an older version, which
  /// did not record its source, falls back to the shape test.
  Future<String?> madeUpUsername() async {
    final prefs = await SharedPreferences.getInstance();
    final kept = prefs.getString(_prefsSuggestedName);
    if (kept == null || kept.isEmpty) return null;
    final generated =
        prefs.getBool(_prefsSuggestedNameGenerated) ??
        DeviceIdentity.isGenerated(kept);
    return generated ? kept : null;
  }

  /// Picks an unused local id for a new entry.
  String _uniqueId(String host, int port) {
    final base = '$host:$port';
    if (!servers.any((s) => s.localId == base)) return base;
    var n = 2;
    while (servers.any((s) => s.localId == '$base#$n')) {
      n++;
    }
    return '$base#$n';
  }

  /// Copies a saved server, so the same host can be kept under a different
  /// username or default channel.
  Future<String?> duplicateServer(SavedServer s) async {
    final copy = s
        .copyWith(name: '${s.name} (copy)', localId: _uniqueId(s.host, s.port))
        .stamped();
    servers.add(copy);
    if (_registered.length < maxServers) await _register(copy);
    await _persist();
    notifyListeners();
    unawaited(refreshPings());
    return null;
  }

  // --- syncing between the user's devices -----------------------------------

  /// Whether to use the platform's sync facility, where there is one.
  bool cloudSync = true;

  /// Whether that facility is actually usable — signed in, and switched on for
  /// this app. Distinct from [cloudSync]: the user can want this and still not
  /// have it, and being told which is which is the difference between a
  /// setting that looks broken and one that explains itself.
  bool cloudReady = false;

  /// What went wrong last time, if anything.
  String? cloudError;

  /// Deletions, kept so they can outlive the entry and reach other devices.
  final Map<String, int> _deleted = {};

  Timer? _syncTimer;

  /// Re-reads iCloud when the app is brought back to the front. See where it
  /// is created for why the system's own notification is not enough.
  AppLifecycleListener? _lifecycle;
  bool _syncing = false;

  /// Servers whose details changed under a session that was in use, so the
  /// rebuild was deferred until it is not.
  final Set<String> _pendingRegistration = {};

  CloudKind get cloudKind => CloudSync.instance.kind;

  /// Whether a Bluetooth remote's media buttons arrive as taps rather than as
  /// a press and a release.
  ///
  /// True only on iOS, where those buttons are not key events at all and reach
  /// the app through the remote command centre, which reports that a button
  /// was used and never that it is still down.
  bool get remoteButtonsAreTapsOnly {
    if (kIsWeb) return false;
    try {
      return Platform.isIOS;
    } catch (_) {
      return false;
    }
  }

  /// Whether this platform lets the user pick an audio device at all.
  ///
  /// Phones and tablets expose one logical route and switch it themselves as
  /// headsets come and go, so there is nothing to enumerate and nothing a
  /// re-check could turn up. A desktop with a single device is a different
  /// case that looks identical from a device count: there the list really can
  /// change, and asking again is the way to find out.
  bool get canPickAudioDevices {
    if (kIsWeb) return false;
    try {
      return !(Platform.isIOS || Platform.isAndroid);
    } catch (_) {
      return true;
    }
  }

  Future<void> setCloudSync(bool on) async {
    cloudSync = on;
    notifyListeners();
    final prefs = await SharedPreferences.getInstance();
    await prefs.setBool(_prefsCloudSync, on);
    if (on) await syncNow();
  }

  static Map<String, int> _decodeTombstones(String? raw) {
    if (raw == null || raw.isEmpty) return const {};
    try {
      final j = jsonDecode(raw);
      if (j is! Map) return const {};
      return {
        for (final e in j.entries)
          if (e.value is num) '${e.key}': (e.value as num).toInt(),
      };
    } catch (_) {
      return const {};
    }
  }

  /// Publishes shortly, rather than at once.
  ///
  /// Editing a server saves on every keystroke, and each save would otherwise
  /// be a round trip to iCloud carrying a half-typed hostname. Waiting for the
  /// typing to stop sends one copy of the finished thing.
  void _scheduleSync() {
    if (!cloudSync || !CloudSync.instance.isLive) return;
    _syncTimer?.cancel();
    _syncTimer = Timer(const Duration(seconds: 2), () => unawaited(syncNow()));
  }

  /// Reconciles this device's list with the cloud's, both ways.
  ///
  /// Deliberately one path for both directions. Reading and writing are the
  /// same operation seen from either end — merge, keep what came of it, and
  /// publish it if it differs from what was there — and splitting them into a
  /// download and an upload invites the two to disagree about what a merge
  /// means.
  Future<bool> syncNow() async {
    if (!cloudSync || !CloudSync.instance.isLive) return false;
    // Reads are cheap but applying one is not, and a burst of remote-change
    // notifications during the initial pull would otherwise have several
    // merges rebuilding the same sessions underneath each other.
    if (_syncing) return false;
    _syncing = true;
    try {
      final blob = await CloudSync.instance.read();
      cloudReady = await CloudSync.instance.isReady();

      final mine = _localSnapshot();
      final theirs = _withPasswords(
        SyncSnapshot.decode(blob?.payload) ?? const SyncSnapshot(),
        blob?.secrets ?? const {},
      );
      final merged = mergeSnapshots(
        mine,
        theirs,
        nowMs: DateTime.now().millisecondsSinceEpoch,
      );

      if (!sameSnapshot(merged, mine)) await _applyMerged(merged);
      await _applySyncedSettings(merged.settings);
      if (!sameSnapshot(merged, theirs)) {
        final (payload, secrets) = _withoutPasswords(merged);
        cloudError = await CloudSync.instance.write(
          CloudBlob(payload: payload.encode(), secrets: secrets),
          liveIds: [for (final s in merged.servers) syncIdOf(s)],
        );
      } else {
        cloudError = null;
      }
      notifyListeners();
      return true;
    } catch (e) {
      cloudError = e.toString();
      notifyListeners();
      return false;
    } finally {
      _syncing = false;
    }
  }

  SyncSnapshot _localSnapshot() => SyncSnapshot(
    servers: [for (final s in servers) s.toJson()],
    deleted: Map.of(_deleted),
    settings: {
      for (final e in _syncedSettings().entries)
        e.key: {'v': e.value, 'at': _settingStamps[e.key] ?? 0},
    },
  );

  /// When each setting was last changed here.
  final Map<String, int> _settingStamps = {};

  /// The values as they were at the last save, so a change can be spotted
  /// without every setter having to remember to say so.
  Map<String, Object?> _publishedSettings = const {};

  /// The settings worth carrying between a rider's devices.
  ///
  /// Deliberately not everything. The chosen input and output devices are
  /// named after hardware that exists on one machine and not another, so
  /// syncing them would have a laptop pointing at a microphone it does not
  /// have. Nor the sync switch itself: turning it off on one device would
  /// otherwise turn it off everywhere, which is the one thing that cannot be
  /// undone remotely.
  Map<String, Object?> _syncedSettings() => {
    'noise': noise.index,
    'micMode': micMode.index,
    'inputGain': inputGainDbValue,
    'outputVolume': outputVolumeDbValue,
    'echoCancellation': echoCancellation,
    'normaliseLevels': normaliseLevels,
    'jitterBufferMs': jitterBufferMs,
    'voiceBitrateBps': voiceBitrateBps,
    'reverb': reverb,
    'feedbackGuard': feedbackGuard.index,
    'dehiss': dehiss.index,
    'floatingWindow': _wantOverlay,
    'locale': _locale?.languageCode,
    'proxyEnabled': SystemProxy.instance.enabled,
    'proxyManual': SystemProxy.instance.manualProxy,
    'buttons': jsonEncode([for (final b in buttons.bindings) b.toJson()]),
  };

  /// Stamps whatever has changed since the last save.
  ///
  /// Done by comparing values rather than by every setter announcing itself:
  /// there are a dozen of them, and the one that forgets is the one that
  /// silently stops syncing.
  void _stampChangedSettings() {
    final now = DateTime.now().millisecondsSinceEpoch;
    final current = _syncedSettings();
    for (final e in current.entries) {
      if (_publishedSettings[e.key] != e.value) {
        _settingStamps[e.key] = now;
      }
    }
    _publishedSettings = current;
  }

  /// Adopts settings that arrived from another device.
  ///
  /// Only what actually differs, and without stamping: applying a change is
  /// not making one, and treating it as one would have two devices handing the
  /// same value back and forth with a fresh timestamp every round.
  Future<void> _applySyncedSettings(Map<String, dynamic> merged) async {
    final prefs = await SharedPreferences.getInstance();
    var audioChanged = false;
    var changed = false;

    T? read<T>(String key) {
      final entry = merged[key];
      if (entry is! Map) return null;
      final value = entry['v'];
      return value is T ? value : null;
    }

    if (read<int>('noise') case final v?
        when v >= 0 &&
            v < NoiseSetting.values.length &&
            NoiseSetting.values[v] != noise) {
      noise = NoiseSetting.values[v];
      await prefs.setInt(_prefsNoise, v);
      setNoise(noise: noise);
      changed = true;
    }
    // **Deferred while connected, not applied.** `micMode` is synced, so
    // another device can change it mid-call — and the mode is advertised in a
    // connect-time hello, so applying it here would leave every remote roster
    // describing something this rider is no longer doing, with nothing visible
    // to explain it. The value stays in the sync payload and arrives on the
    // next pass, which is the same shape as `canModifyServer` deferring an
    // edit for a live session.
    if (read<int>('micMode') case final v?
        when canChangeMicMode &&
            v >= 0 &&
            v < MicMode.values.length &&
            MicMode.values[v] != micMode) {
      micMode = MicMode.values[v];
      await prefs.setInt(_prefsMic, v);
      setMicMode(mode: micMode);
      try {
        await setMicModeHint(mode: _micModeHint);
      } catch (_) {}
      changed = true;
    }
    if (read<double>('inputGain') case final v? when v != inputGainDbValue) {
      inputGainDbValue = v;
      await prefs.setDouble(_prefsInputGain, v);
      audioChanged = true;
    }
    if (read<double>('outputVolume') case final v?
        when v != outputVolumeDbValue) {
      outputVolumeDbValue = v;
      await prefs.setDouble(_prefsOutputVolume, v);
      audioChanged = true;
    }
    if (read<bool>('echoCancellation') case final v?
        when v != echoCancellation) {
      echoCancellation = v;
      await prefs.setBool(_prefsEchoCancellation, v);
      audioChanged = true;
    }
    if (read<bool>('normaliseLevels') case final v? when v != normaliseLevels) {
      normaliseLevels = v;
      await prefs.setBool(_prefsNormaliseLevels, v);
      audioChanged = true;
    }
    if (read<int>('jitterBufferMs') case final v?
        when _clampJitter(v) != jitterBufferMs) {
      jitterBufferMs = _clampJitter(v);
      await prefs.setInt(_prefsJitterBuffer, jitterBufferMs);
      audioChanged = true;
    }
    if (read<int>('voiceBitrateBps') case final v?
        when _clampBitrate(v) != voiceBitrateBps) {
      voiceBitrateBps = _clampBitrate(v);
      await prefs.setInt(_prefsVoiceBitrate, voiceBitrateBps);
      audioChanged = true;
    }
    if (read<bool>('reverb') case final v? when v != reverb) {
      reverb = v;
      await prefs.setBool(_prefsReverb, v);
      audioChanged = true;
    }
    if (read<int>('feedbackGuard') case final v?
        when v >= 0 &&
            v < FeedbackGuardMode.values.length &&
            FeedbackGuardMode.values[v] != feedbackGuard) {
      feedbackGuard = FeedbackGuardMode.values[v];
      await prefs.setInt(_prefsFeedbackGuard, v);
      audioChanged = true;
    }
    if (read<int>('dehiss') case final v?
        when v >= 0 &&
            v < DehissOption.values.length &&
            DehissOption.values[v] != dehiss) {
      dehiss = DehissOption.values[v];
      await prefs.setInt(_prefsDehiss, v);
      setDehiss(mode: dehiss);
      changed = true;
    }
    if (read<String>('locale') case final v?
        when v != _locale?.languageCode &&
            supportedLocales.any((l) => l.languageCode == v)) {
      _locale = Locale(v);
      await prefs.setString(_prefsLocale, v);
      changed = true;
    }
    if (read<bool>('proxyEnabled') case final v?
        when v != SystemProxy.instance.enabled) {
      SystemProxy.instance.enabled = v;
      await prefs.setBool(_prefsProxyEnabled, v);
      changed = true;
    }
    if (read<String>('buttons') case final v?
        when v != jsonEncode([for (final b in buttons.bindings) b.toJson()])) {
      try {
        buttons.setBindings([
          for (final j in jsonDecode(v) as List)
            ?ButtonBinding.fromJson(j as Map<String, dynamic>),
        ]);
        await prefs.setString(_prefsButtons, v);
        changed = true;
      } catch (_) {
        // Bindings from a build that wrote them differently. Keeping ours is
        // better than losing them to a parse error.
      }
    }

    if (audioChanged) {
      await _applyAudioSettings();
      changed = true;
    }
    // Recorded as published so the next save does not read these back as local
    // edits and stamp them all over again.
    _publishedSettings = _syncedSettings();
    if (changed) notifyListeners();
  }

  /// Lifts passwords out of the list, to be stored somewhere better protected.
  ///
  /// Which store that is, and why it is a different one, is the platform's
  /// business — see `shared/CloudStore.swift`. All that matters here is that a
  /// password never goes into the payload.
  static (SyncSnapshot, Map<String, String>) _withoutPasswords(SyncSnapshot s) {
    final secrets = <String, String>{};
    final servers = <Map<String, dynamic>>[];
    for (final e in s.servers) {
      final copy = Map<String, dynamic>.of(e);
      final password = copy.remove('password');
      if (password is String && password.isNotEmpty) {
        secrets[syncIdOf(e)] = password;
      }
      servers.add(copy);
    }
    return (SyncSnapshot(servers: servers, deleted: s.deleted), secrets);
  }

  /// Puts them back, before the merge rather than after.
  ///
  /// A remote entry has to arrive whole for the comparison to be fair: reunite
  /// it afterwards and an incoming entry that wins on recency wins as a server
  /// with no password, silently discarding one that was never lost.
  static SyncSnapshot _withPasswords(
    SyncSnapshot s,
    Map<String, String> secrets,
  ) => SyncSnapshot(
    deleted: s.deleted,
    servers: [
      for (final e in s.servers)
        if (secrets[syncIdOf(e)] case final password?)
          {...e, 'password': password}
        else
          e,
    ],
  );

  /// Adopts a merged list, rebuilding only the sessions that need it.
  Future<void> _applyMerged(SyncSnapshot merged) async {
    final before = {for (final s in servers) s.id: s};
    final next = [for (final j in merged.servers) SavedServer.fromJson(j)];

    servers
      ..clear()
      ..addAll(next);
    _deleted
      ..clear()
      ..addAll(merged.deleted);
    await _persist(publish: false);

    for (final id in before.keys) {
      if (next.any((s) => s.id == id)) continue;
      _deregister(id);
      try {
        await removeServer(serverId: id);
      } catch (_) {
        // Never registered — only the first few entries ever are.
      }
    }

    for (final s in next.take(maxServers)) {
      final old = before[s.id];
      if (old == null) {
        if (_registered.length < maxServers) await _register(s);
        continue;
      }
      // A renamed server keeps talking. Connection details are baked into the
      // session when it is registered, so only those warrant a rebuild.
      if (old.sameConnection(s)) continue;

      // But never mid-call. A conversation is not worth interrupting for a
      // detail somebody altered on a laptop, and the change is not urgent —
      // it applies at the next connect, which is when it first matters.
      //
      // This is also the backstop against a merge that keeps changing its
      // mind. One did: a stale field kept winning, the entry looked different
      // every round, and each round tore down the connection and rebuilt it,
      // about once a second, until the server started refusing us. Whatever
      // decides the merge, it cannot reach through this.
      final rt = runtimeFor(s.id);
      if (rt.isLive || rt.isBusy) {
        _pendingRegistration.add(s.id);
        continue;
      }
      try {
        await removeServer(serverId: s.id);
      } catch (_) {}
      _deregister(s.id);
      await _register(s);
    }

    notifyListeners();
    unawaited(refreshPings());
  }

  // --- export and import --------------------------------------------------

  /// Writes every saved server to a JSON file.
  ///
  /// Desktop gets a save dialog; mobile has no user-visible filesystem, so the
  /// file goes to a temporary path and straight into the share sheet.
  Future<String?> exportServersToFile() async {
    if (servers.isEmpty) return 'There are no servers to export.';
    try {
      final json = await exportServers(
        // An export is the rider's own list coming back to them on another
        // device, so it carries what they chose for each server.
        configs: servers
            .map((s) => s.toConfig(proxyChain: sharedProxy(s)))
            .toList(),
      );
      const fileName = 'mumbleway-servers.json';

      if (Platform.isAndroid || Platform.isIOS) {
        final dir = await getTemporaryDirectory();
        final file = File('${dir.path}/$fileName');
        await file.writeAsString(json);
        await SharePlus.instance.share(
          ShareParams(files: [XFile(file.path)], subject: 'MumbleWay servers'),
        );
        return null;
      }

      final location = await getSaveLocation(
        suggestedName: fileName,
        acceptedTypeGroups: const [
          XTypeGroup(label: 'JSON', extensions: ['json']),
        ],
      );
      if (location == null) return null; // cancelled
      await File(location.path).writeAsString(json);
      return null;
    } catch (e) {
      return 'Export failed: $e';
    }
  }

  /// Reads a profile file chosen by the user and adds what it contains.
  Future<String?> importServersFromFile() async {
    try {
      final file = await openFile(
        acceptedTypeGroups: const [
          XTypeGroup(label: 'Server profiles', extensions: ['json', 'mumble']),
        ],
      );
      if (file == null) return null; // cancelled
      final text = await file.readAsString();
      return importFromText(text);
    } catch (e) {
      return 'Import failed: $e';
    }
  }

  // --- sharing ------------------------------------------------------------

  /// Shares an invite for [s] as a link, optionally with the password baked in.
  Future<String?> shareInviteLink(
    SavedServer s, {
    String? channel,
    bool includePassword = false,
  }) async {
    try {
      // **The https form, not `mumble://`, because this one goes into a
      // messaging app.** Measured on a device: Telegram is inconsistent about
      // making a `mumble://` URL tappable at all, and when it does, tapping
      // opens its in-app browser, which tries to load the scheme as a web
      // address and fails. Nothing in this app can change what another app
      // does with the text of a message; an https link is the only shape that
      // survives the trip, and Android hands a verified one straight to us.
      //
      // The server, channel and password ride in the fragment, which a browser
      // never sends to a server, so sharing this does not put the invitation
      // in anybody's access log. `buildInviteLink` is still there for the QR
      // code and for anything expecting what the official client registers.
      final link = await _inviteWebLink(
        s,
        channel: channel,
        includePassword: includePassword,
      );
      await SharePlus.instance.share(
        ShareParams(text: link, subject: 'Join me on ${s.name}'),
      );
      return null;
    } catch (e) {
      return 'Could not share: $e';
    }
  }

  /// Puts the same invitation [shareInviteLink] would send on the clipboard.
  ///
  /// For a desktop, where the system share sheet is the least reliable way to
  /// get text into another window: on Windows it lists only the apps that have
  /// registered as share targets, has no "copy" of its own, and can fail to
  /// open at all — and it reports nothing back, so the app cannot tell that it
  /// did. Pasting is what somebody at a keyboard was going to do anyway.
  Future<String?> copyInviteLink(
    SavedServer s, {
    String? channel,
    bool includePassword = false,
  }) async {
    try {
      final link = await _inviteWebLink(
        s,
        channel: channel,
        includePassword: includePassword,
      );
      await Clipboard.setData(ClipboardData(text: link));
      return null;
    } catch (e) {
      return 'Could not copy: $e';
    }
  }

  /// The https invitation both of the above hand out.
  Future<String> _inviteWebLink(
    SavedServer s, {
    String? channel,
    required bool includePassword,
  }) => buildInviteWebLink(
    config: s.toConfig(proxyChain: sharedProxy(s)),
    channel: channel,
    includePassword: includePassword,
  );

  /// Shares an invite for [s] as a profile file.
  Future<String?> shareInviteFile(
    SavedServer s, {
    String? channel,
    bool includePassword = false,
  }) async {
    try {
      final json = await buildInviteFile(
        config: s.toConfig(proxyChain: sharedProxy(s)),
        channel: channel,
        includePassword: includePassword,
      );
      final dir = await getTemporaryDirectory();
      final safe = s.name.replaceAll(RegExp(r'[^A-Za-z0-9_-]'), '_');
      final file = File('${dir.path}/$safe.json');
      await file.writeAsString(json);
      await SharePlus.instance.share(
        ShareParams(files: [XFile(file.path)], subject: 'Join me on ${s.name}'),
      );
      return null;
    } catch (e) {
      return 'Could not share: $e';
    }
  }

  /// Removes a server from the list. Returns why not, when it declines.
  Future<String?> forgetServer(String id) async {
    if (!canModifyServer(id)) return _strings.serverBusyChange;

    // Recorded before the entry goes, so the other devices are told it was
    // deleted rather than left to notice it missing and put it back.
    _deleted[id] = DateTime.now().millisecondsSinceEpoch;
    _pendingSecretDeletes.add(id);
    servers.removeWhere((s) => s.id == id);
    _deregister(id);
    try {
      await removeServer(serverId: id);
    } catch (_) {}
    await _persist();
    notifyListeners();
    return null;
  }

  // --- microphone and speaker -------------------------------------------

  /// How long the devices stay open after the last call ends.
  ///
  /// Long enough that leaving one server and joining another, or a reconnect
  /// landing, does not close and reopen them. On Bluetooth that matters more
  /// than the battery it costs: each reopen renegotiates an SCO link, which
  /// takes a second or two and is audible in the helmet.
  static const _audioIdleGrace = Duration(seconds: 10);

  Timer? _audioRelease;
  bool _audioActive = false;

  /// Whether the microphone and speaker are open.
  ///
  /// The interface asks so it can say what is going on rather than drawing a
  /// dead level meter, which reads as a microphone that has broken.
  bool get audioActive => _audioActive;

  /// Opens the devices for a call. Returns why it could not, or null.
  ///
  /// Awaited from [connect] rather than deferred to the first press of the
  /// talk button. Opening a Bluetooth headset means negotiating an SCO link:
  /// one to two seconds, audible, and impossible to hide — so it goes where
  /// there is already a wait, behind a connect that takes about as long. A
  /// rider who presses talk and loses the first half of their sentence would
  /// have no idea why.
  /// Everyone currently asking for the devices, as tags rather than flags.
  ///
  /// **One derivation, where there were four.** `_audioNeeded` and
  /// `_captureRequiredByHold` used to be independent expressions over
  /// `_audioHolds`, `monitoring` and `_callInProgress`, and
  /// `_captureForcedByHold` was a fifth flag trying to answer a question
  /// neither of them asked: who is this microphone *for*, and do they get it
  /// back? Nearly every defect in this feature was two such expressions
  /// disagreeing.
  ///
  /// They are all views of this set now, and the policy that reads it lives in
  /// [CaptureMachine], which is exhaustively tested.
  Set<CaptureClaim> get _claims => {
    if (_callInProgress) CaptureClaim.call,
    if (_audioHolds > 0) CaptureClaim.meter,
    if (monitoring) CaptureClaim.monitor,
    if (_diagnosticRecording) CaptureClaim.recorder,
  };

  CaptureInputs get _captureInputs =>
      CaptureInputs(claims: _claims, tapMode: _captureOnDemand);

  /// Whether something on screen needs a microphone regardless of the mode.
  ///
  /// A level meter or a diagnostic recording exists to show what the microphone
  /// is doing, and one that gets no blocks looks exactly like a broken one.
  bool get _captureRequiredByHold => _captureInputs.holdWantsMic;

  /// Whether the rider has asked for the microphone with the gesture.
  ///
  /// **The only memory in the decision**, and it replaces
  /// `_captureForcedByHold`, which held the same fact inverted and lost it in
  /// one direction. Ownership is now a question the claim set answers: a
  /// meter closing removes the meter's claim and cannot touch this.
  bool _riderWantsMic = false;

  /// Whether the microphone should be open, from the facts and nothing else.
  bool get _micWanted =>
      CaptureMachine.micWanted(_captureInputs, riderWantsMic: _riderWantsMic);

  /// What the diagnostics panel shows: desired against actual, and who is
  /// asking. **Every defect in this feature was found by a rider noticing a
  /// sound**, because a disagreement between these two was invisible.
  bool get captureDesired => _micWanted;
  bool get riderWantsMic => _riderWantsMic;
  Set<CaptureClaim> get captureClaims => _claims;

  /// Brings capture to what the facts say it should be.
  ///
  /// **Called from every door, and it reconciles in both directions** — which
  /// is the whole fix. `_acquireAudio`'s early return used to hand-write the
  /// forward case and not the reverse, so connecting while a meter held the
  /// microphone came up live with the gesture on.
  /// A reconcile arrived while a transition was in flight, and has to be run
  /// again when it ends.
  ///
  /// **Dropping it was a lost update with teeth.** A transition here is long —
  /// an SCO negotiation is a second or two, and up to four on Android — and
  /// the events that matter arrive exactly during one: a headset connecting, a
  /// tap completing, a hold being given back. Each of those called
  /// `_reconcileCapture`, found `_captureChanging` true, returned, and nothing
  /// ever reconsidered. The microphone then stayed in the state the transition
  /// was already heading for, with the facts saying otherwise, until some
  /// unrelated event happened to reconcile again.
  bool _reconcileWanted = false;

  Future<void> _reconcileCapture() async {
    // **The silence counter follows the claim, from every door.** Arming it
    // only where capture goes live left it unarmed whenever the devices were
    // slow or refused, and the claim is the thing that expires — see
    // [_armCaptureIdle]. Idempotent, and a no-op whenever the rider is not
    // holding the microphone open.
    _armCaptureIdle();
    if (!_audioActive) return;
    if (_captureChanging) {
      _reconcileWanted = true;
      return;
    }
    if (_micWanted == _capturing) return;
    if (_micWanted) {
      await requestCapture();
    } else {
      await releaseCapture();
    }
  }

  /// Ends a capture transition, and picks up anything that arrived during it.
  ///
  /// Deferred to a microtask rather than called straight through, so a
  /// transition's tail never starts the next one inside its own stack.
  void _endCaptureTransition() {
    _captureChanging = false;
    if (!_reconcileWanted) return;
    _reconcileWanted = false;
    scheduleMicrotask(() => unawaited(_reconcileCapture()));
  }

  Future<String?> _acquireAudio() async {
    _audioRelease?.cancel();
    _audioRelease = null;
    if (_audioActive) {
      // **Already live, and possibly in the wrong state for what is asking.**
      //
      // This early return used to end the matter, so starting a recording
      // while connected in the listening state produced a file of nothing —
      // no capture stream, no blocks, zero duration — and nothing anywhere
      // said why. That is the first branch below.
      //
      // **It still ended the matter in the other direction, and that was the
      // second half of the same bug.** Audio can already be live *with capture
      // on* when a call begins: a screen that holds the devices for a meter
      // forces capture while it is open, and the ten-second idle grace keeps
      // the session alive after it closes. Connecting in that window inherited
      // the hold's capture and never reconsidered it, so a rider with the
      // gesture on came up live — exactly what tap-to-capture exists to
      // prevent, and the rider reported it as capture being on at the start.
      //
      // So reconcile both ways, against the same `onDemand` the full path
      // below computes.
      final wasCapturing = _capturing;
      await _reconcileCapture();
      if (wasCapturing && !_capturing && _captureOnDemand) {
        // The cue the connect path plays, for the same reason: capture is off
        // and without it the first thing a rider does is talk into nothing.
        try {
          playTapArmedCue(taps: 3);
        } catch (_) {}
      }
      return null;
    }

    // The platform session first: on iOS there is nothing for the engine to
    // open until the category is live, and the failure it produces otherwise
    // is CoreAudio's, which describes a channel count rather than the phone
    // call that is holding the microphone.
    // **Only the connect path may stop at listening.** The screens that take
    // an audio hold do it to show a live meter, and a meter reading nothing is
    // indistinguishable from a broken one — so they get capture immediately
    // whatever mode the rider is in.
    //
    // **This used to also test `_callInProgress`, and that was the bug behind
    // "the microphone still starts capturing".** `connect` acquires audio
    // *before* the handshake — deliberately, so a refused microphone is
    // reported before joining a channel nobody can speak on — and
    // `_callInProgress` is derived from a runtime being live or busy. So at the
    // moment this ran it was always false on the one path that was supposed to
    // defer, capture was taken immediately, and the listening state was
    // unreachable for the whole of a call.
    //
    // The hold test alone is what the condition actually needed, and it does
    // not depend on when anything else happens: audio is only wanted at all
    // when there is a call, a meter or a hold, so "not for a hold" means "for
    // a call".
    // **Always capturing.** Pocket mode closes the microphone afterwards,
    // through `stopCapture`, on an act the rider performs — so connecting is
    // no longer the moment that decides it. See `AudioSessionBridge.activate`.
    final onDemand = _captureOnDemand && !_captureRequiredByHold;
    final session = await AudioSessionBridge.instance.activate(
      voiceProcessing: voiceCommunication,
    );
    if (!session.usable) {
      // The platform's own wording when there is one — it names the app that
      // has the microphone, which is the only version anybody can act on —
      // and ours, translated, when there is not.
      return session.error ?? _strings.micUnavailable;
    }

    // **Pushed on every acquisition, not only when the switch is touched.**
    // It is read when the capture stream is built, and the stream is built
    // here — so a setting restored from disk at launch would otherwise sit in
    // the interface saying "on" while the engine ran without it, which is a
    // switch that lies rather than one that does nothing.
    try {
      setVoiceCommunication(on_: voiceCommunication);
    } catch (_) {
      // No engine yet; the next acquisition carries it.
    }

    // Before the engine opens, so the first block the recorder sees is already
    // labelled with the microphone it came from.
    _audioRoute = session.route;
    _headsetPresent = session.headset;
    try {
      setAudioRoute(code: session.route);
    } catch (_) {
      // An engine that is not up yet has nothing to tell. The route is set
      // again on the next activation, and a missing label is a zero rather
      // than a wrong answer.
    }

    // **One call, because two of them had an order and the order was wrong.**
    //
    // This was `setCaptureWanted` followed by `setAudioActive`, and in a
    // shipped build it was the other way round: the devices opened while
    // `capture_wanted` was still at its default of true, iOS was in
    // `.playback` with zero input channels, and cpal rejected the input
    // stream with "channel count must be at least 1". `startAudio` takes the
    // intent as an argument, so there is no longer a sequence to get wrong —
    // see its own notes in `app/rust/src/api/mumbleway.rs`.
    _capturing = !onDemand;

    try {
      await startAudio(capture: _capturing);
    } catch (e) {
      // Never leave the session live with no engine behind it: that is the
      // recording indicator on, for nothing.
      await AudioSessionBridge.instance.deactivate();
      return e.toString();
    }

    _audioActive = true;
    if (onDemand) {
      // Required, not decorative: capture starts off, so without this the first
      // thing a rider does is talk into a microphone that is not there. It
      // counts out the configured taps, which also says what the gesture is.
      try {
        playTapArmedCue(taps: 3);
      } catch (_) {}
    }
    // **The initial state has to be published too.** Without this the app
    // connects in the listening state and draws an open microphone — which is
    // what a rider reported first: unable to transmit, with nothing saying so.
    _publishMute();
    _syncReliefWatch();
    notifyListeners();
    return null;
  }

  /// Closes the devices once nothing has wanted them for a while.
  void _releaseAudioSoon() {
    if (!_audioActive || _audioRelease != null) return;
    _audioRelease = Timer(_audioIdleGrace, () async {
      _audioRelease = null;
      // Re-checked rather than assumed: ten seconds is long enough for a
      // reconnect to land, and closing the devices under a live call would be
      // a conversation going silent for no reason anybody could see.
      if (_audioNeeded || !_audioActive) return;
      try {
        await stopAudio();
      } catch (_) {
        // Already shut, or the engine has gone. Either way there is nothing
        // holding the devices that matters.
      }
      await AudioSessionBridge.instance.deactivate();
      _audioActive = false;
      // Back to the default so the next session starts from capture-on, and
      // no timer survives a session it belonged to.
      _capturing = true;
      _endCaptureTransition();
      // The gesture's latch belongs to the session it was performed in.
      _riderWantsMic = false;
      _captureBeat?.cancel();
      _captureBeat = null;
      _captureIdle?.cancel();
      _captureIdle = null;
      _syncReliefWatch();
      notifyListeners();
    });
  }

  /// Screens that want the devices open for as long as they are on show.
  ///
  /// A count rather than a flag: the audio settings can be reached from more
  /// than one route, and two screens releasing a single flag would shut the
  /// microphone under whichever was still open.
  int _audioHolds = 0;

  /// Opens the devices and keeps them open until [releaseAudio].
  ///
  /// For the audio settings, where every control is about a signal the user
  /// needs to hear or see the effect of. Waiting for them to switch on the
  /// microphone test first would mean the meter above the gain slider — the
  /// one thing that says whether a change helped — is dead at the moment it
  /// matters most.
  Future<String?> holdAudio() async {
    _audioHolds++;
    final error = await _acquireAudio();
    if (error != null) {
      // Given back through the same door it was taken from, rather than by
      // decrementing here. A screen closed while the microphone was still
      // answering has already released this hold, and a second bare `--`
      // would take the count below zero — where the next screen to ask for
      // audio would raise it only to nought and be quietly ignored.
      releaseAudio();
    }
    return error;
  }

  /// Returns capture to the listening state if a hold was the only reason for
  /// it.
  ///
  /// Only when the rider did not ask: a tap during a recording is a decision,
  /// and ending the recording must not undo it. That is no longer a special
  /// case — [_micWanted] keeps the rider's claim and the hold's apart, so this
  /// is the ordinary reconcile.
  void _releaseCaptureIfForced() {
    unawaited(_reconcileCapture());
  }

  void releaseAudio() {
    if (_audioHolds > 0) _audioHolds--;
    _releaseCaptureIfForced();
    _syncAudioToUse();
  }

  /// How many things are currently keeping the devices open.
  ///
  /// Exposed for tests because both ways of getting this wrong are silent. A
  /// hold taken and never returned leaves the microphone open for the rest of
  /// the session — the recording indicator lit, the battery going, and nothing
  /// on screen to say why. A hold returned twice drops somebody else's, and the
  /// microphone shuts under a screen that is still using it.
  @visibleForTesting
  int get audioHolds => _audioHolds;

  /// Everything that needs the devices open, which is not only calls.
  ///
  /// The microphone test in settings is a rider holding a headset and
  /// listening to themselves through it. That needs the devices exactly as
  /// much as a conversation does, and leaving it out would have turned a
  /// switch that works into one that silently does nothing.
  bool get _audioNeeded => _captureInputs.audioWanted;

  /// Whether another app has taken the microphone and left us silence.
  ///
  /// **Android only, and it is the platform's own word rather than a guess.**
  /// From Android 10 two apps may capture at once and the loser is handed
  /// digital silence with no error — a navigation app listening for voice
  /// commands is the usual culprit. Every stage of the chain then behaves
  /// perfectly on the silence it was given, which looks exactly like a broken
  /// chain and has cost this project an investigation before.
  bool get micSilenced => _micSilenced;
  bool _micSilenced = false;

  /// Which microphone the platform currently has us on.
  ///
  /// `Recorded::route`'s code — see `core/src/audio/record.rs` for the table,
  /// whose numbers are a wire format. Kept here as well as pushed to the engine
  /// so the diagnostics panel can show it without asking the platform again,
  /// and so a transition can be *asserted* rather than assumed: the chain is
  /// never told whether capture is on, so it will process and transmit whatever
  /// it is handed, and this is the only value that says what that was.
  int get audioRoute => _audioRoute;
  int _audioRoute = 0;

  /// Whether a headset is attached at all, whichever microphone is live.
  ///
  /// **The route cannot answer this**, which is why the platform sides report
  /// it separately: the listening session prefers the phone's own microphone
  /// deliberately, so a rider in pocket mode with a helmet on their head is on
  /// route 1. See `AudioSessionState.headset`.
  bool get headsetPresent => _headsetPresent;
  bool _headsetPresent = false;

  /// Says a headset is or is not there, for tests.
  ///
  /// There is no platform under a test to report one, and without a headset
  /// pocket mode deliberately does nothing — so every test of it has to say.
  @visibleForTesting
  void noteHeadsetForTest({required bool present}) => _noteHeadset(present);

  /// Takes a platform reply's word for whether a headset is there.
  void _noteHeadset(bool present) {
    if (_headsetPresent == present) return;
    _headsetPresent = present;
    // **Capture follows it**, because pocket mode is only meaningful with a
    // headset: without one the on-demand release is turned off and the
    // microphone simply stays open. A headset dropping mid-ride therefore has
    // to reconcile, or a rider is left listening with nothing able to open the
    // microphone again — tapping a phone is how pocket mode opens it, and the
    // panel has stopped offering that.
    unawaited(_reconcileCapture());
    _syncTapDetection();
    notifyListeners();
  }

  /// Whether the hands-free profile is held and there is a microphone.
  ///
  /// False is the listening state: the group and whatever music is playing come
  /// through at full bandwidth, and nothing can be transmitted. Always true
  /// unless pocket mode is armed.
  bool get capturing => _capturing;
  bool _capturing = true;

  /// Whether a transition is in flight, so the interface can say "wait".
  bool get captureChanging => _captureChanging;
  bool _captureChanging = false;

  Timer? _captureBeat;
  Timer? _captureIdle;

  /// Whether the session should stop at listening and wait to be asked.
  ///
  /// **This now means "armed", not "enabled"**, which is the change the slider
  /// brought: the setting only decides whether the slider is offered, and the
  /// session behaves exactly as it always did until a rider slides it. Before,
  /// switching the setting on in settings silently changed what connecting did,
  /// which is how a rider came to be listening when they expected to talk.
  bool get _captureOnDemand => pocketReady && _pocketActive;

  /// What other MumbleWay clients are told about how this rider transmits.
  ///
  /// So a remote roster can say *why* somebody is quiet and what to expect from
  /// them — silence from a rider holding a button means nothing is wrong, and
  /// knowing that saves repeating a question. The strings are the wire format
  /// and live in `core/src/session/peers.rs`.
  String get _micModeHint {
    if (_captureOnDemand) return 'tap';
    return switch (micMode) {
      MicMode.pushToTalk => 'ptt',
      MicMode.voiceActivity => 'vox',
      MicMode.continuous => 'open',
    };
  }

  /// Whether the transmission mode may be changed right now.
  ///
  /// **Locked while anything is connected**, because the mode is advertised in
  /// a connect-time hello and is only authoritative if it cannot change under
  /// it. Letting it change would leave a remote roster stale with no visible
  /// cause, which is worse than not showing the mode at all.
  ///
  /// The settings screen disables the control and says why, rather than
  /// accepting a change that quietly does nothing until the next connect.
  bool get canChangeMicMode => !_callInProgress;

  /// Asks for the microphone.
  ///
  /// The order matters and is the part most easily assembled wrong: take the
  /// profile, **assert** the route it landed on, tell the engine, wait for the
  /// streams, and only then say so. Nothing here is told to the audio chain,
  /// which never learns whether capture is on — so it will process and transmit
  /// whatever it is handed, and the assertion is the only guard that exists.
  Future<String?> requestCapture() async {
    if (!_audioActive || _capturing || _captureChanging) return null;
    _captureChanging = true;
    notifyListeners();

    // The countdown, beaten out for as long as the negotiation takes. An SCO
    // link has no fixed duration, so this cannot be one rendered pattern — and
    // a silence of a second or two reads as a fault where a metronome reads as
    // a wait with an end.
    //
    // **Only the waiting, though.** This used to fire one beat immediately as
    // well, which on a route that needs no negotiation — the phone's own
    // speaker — was a single bop that `CaptureLive` then truncated, because
    // `play_cue` replaces the queue. The countdown now lives inside
    // `CaptureLive` itself, so a fast route plays it whole and a slow one
    // gets these beats first, at the same pitch, reading as a longer
    // countdown into the same resolution.
    _captureBeat = Timer.periodic(const Duration(milliseconds: 370), (_) {
      try {
        playCaptureWaitingCue();
      } catch (_) {}
    });

    try {
      final s = await AudioSessionBridge.instance.startCapture();
      _captureBeat?.cancel();
      _captureBeat = null;

      if (!s.usable) {
        // **No cue at all.** Telling a rider they may speak when they may not
        // costs them a sentence they believe was heard.
        _endCaptureTransition();
        notifyListeners();
        return s.error ?? _strings.micUnavailable;
      }

      _audioRoute = s.route;
      _headsetPresent = s.headset;
      setAudioRoute(code: s.route);
      await setCaptureWanted(on_: true);

      // **Taking the hands-free profile moves the input device**, from the
      // phone's own microphone to the helmet's, and the engine's stream is
      // bound to a device with the rate it resamples from read when that
      // stream was built. A rider disarmed pocket mode and reported the
      // microphone not going back to the helmet: the session had moved and
      // nothing told the engine to follow.
      if (s.sessionRebuilt) {
        try {
          audioSessionRebuilt();
        } catch (_) {}
      }

      _capturing = true;
      _endCaptureTransition();
      try {
        playCaptureLiveCue();
      } catch (_) {}
      _armCaptureIdle();
      // The microphone is live now, so say so — to the indicator and to every
      // server. Clears only the capture half of the mute, leaving a deliberate
      // one alone.
      _publishMute();
      return null;
    } catch (e) {
      _captureBeat?.cancel();
      _captureBeat = null;
      _endCaptureTransition();
      notifyListeners();
      return e.toString();
    }
  }

  /// Gives the microphone back.
  ///
  /// The stop cue fires only once the profile is confirmed released, never on
  /// the request. The two failure modes are not symmetric: an early live cue
  /// costs a sentence, an early stop cue puts a curse on the channel.
  Future<void> releaseCapture() async {
    if (!_capturing || _captureChanging) return;
    _captureIdle?.cancel();
    _captureIdle = null;
    _captureChanging = true;
    notifyListeners();
    try {
      final s = await AudioSessionBridge.instance.stopCapture();
      await setCaptureWanted(on_: false);
      _capturing = false;
      _audioRoute = s.route;
      _headsetPresent = s.headset;
      try {
        setAudioRoute(code: s.route);
      } catch (_) {}
      // **Before the cue, because the cue needs a speaker.** Handing the
      // hands-free profile back on a Bluetooth route deactivates the platform
      // session, which stops the audio unit and takes both of the engine's
      // streams with it. Without this the microphone and the speaker were both
      // dead from here on: a rider armed pocket mode, capture stopped, and
      // then nothing happened at all — no cue to say so, and no taps heard on
      // either microphone.
      if (s.sessionRebuilt) {
        try {
          audioSessionRebuilt();
        } catch (_) {}
      }
      try {
        playCaptureStoppedCue();
      } catch (_) {}
      _publishMute();
    } catch (_) {
      // Left as capturing rather than claimed released: the worst case is
      // music that stays narrowband until the next transition, which is where
      // the app already was. Claiming otherwise would be the one lie that
      // matters.
    }
    _endCaptureTransition();
    notifyListeners();
  }

  /// Flips capture, which is what a tap does.
  ///
  /// **The latch moves first and the action follows from it.** Flipping the
  /// action directly meant a tap arriving mid-transition was dropped on
  /// `_captureChanging` and simply lost — the same family as the gestures that
  /// completed and were thrown away. The intent is recorded whatever the
  /// machinery is doing, and the reconcile honours it when it can.
  Future<String?> toggleCapture() async {
    _riderWantsMic = !_riderWantsMic;
    await _reconcileCapture();
    return null;
  }

  /// Whether the rider's voice has been heard since the last quiet tick.
  ///
  /// **The gate's verdict, not what was transmitted.** `AppEvent_InputLevel`
  /// carries `speaking` ten times a second for as long as the microphone is
  /// open, and it is the chain's own answer to "would voice activation open
  /// right now, whatever mode is set" — so it holds the microphone open for a
  /// rider who is muted, or in open mic, or talking to somebody beside the
  /// bike, all of which are talking. Watching the *transmission* instead would
  /// close the microphone under a muted rider mid-sentence, and in open mic it
  /// would never close at all.
  ///
  /// Sticky rather than sampled: a word is a few hundred milliseconds and the
  /// tick below is a second, so sampling `speaking` directly would miss "yes".
  bool _voiceSinceTick = false;

  /// How many consecutive seconds the rider has not spoken for.
  int _quietSeconds = 0;

  /// How many seconds of silence are left before the microphone closes.
  ///
  /// The panel counts this down, which is the one part of pocket mode a rider
  /// cannot hear: the two falling tones say it *has* closed, and this says it
  /// is about to. Full again whenever anybody speaks, which is what makes the
  /// bar refill rather than drift.
  int get captureIdleLeft =>
      (captureIdleSeconds - _quietSeconds).clamp(0, captureIdleSeconds);

  /// Whether a silence is actually being counted right now.
  ///
  /// **The panel must ask this before drawing a countdown.** The microphone
  /// can be open with no cooldown behind it at all — with no headset, or while
  /// a meter or a recording holds it — and a bar emptying in that state is an
  /// instrument reporting on a mechanism that is not running. A rider saw
  /// exactly that: a countdown that reached zero while nothing was counting.
  bool get captureIdleRunning => _captureIdle != null;

  /// Notes a voice, for tests. The real path is the level event.
  @visibleForTesting
  void noteRiderVoiceForTest() => _voiceSinceTick = true;

  /// Starts the silence counter that hands capture back.
  ///
  /// **A second at a time, counting, rather than one long timer measured
  /// against the clock.** The first version of this took `DateTime.now()`
  /// differences, and that is not testable — `FakeAsync` fakes timers and not
  /// the wall clock, so the release could not be exercised at all — and not
  /// robust either: a phone that corrects its clock mid-ride would shift or
  /// skip the release. A count of quiet ticks needs no clock, is exact to the
  /// second, and the test for it runs in milliseconds.
  void _armCaptureIdle() {
    _captureIdle?.cancel();
    _captureIdle = null;
    _quietSeconds = 0;
    _voiceSinceTick = false;
    // **Only while the rider is holding the microphone open.** Not
    // `_capturing`: the claim is what expires, and it is held from the third
    // tap — through the second or two an SCO negotiation takes, and through a
    // negotiation that never finishes. A ticking counter in the listening
    // state would be a wake-up a second for the whole of a ride, to count
    // towards releasing something nobody is holding.
    if (!_captureOnDemand || !_riderWantsMic) return;
    _captureIdle = Timer.periodic(
      const Duration(seconds: 1),
      (_) => _captureIdleTick(),
    );
  }

  /// One second gone. Count it, or start the count again.
  void _captureIdleTick() {
    // Reluctant on purpose. Each transition renegotiates an SCO link, which
    // is a second or two and audible in the helmet, so flapping through a
    // conversation would be worse than staying narrowband for all of it —
    // which is also why somebody else talking holds it open. A rider
    // listening to an answer is in the middle of a conversation.
    if (_voiceSinceTick || _transmitting || _anyoneSpeaking) {
      _voiceSinceTick = false;
      _quietSeconds = 0;
      return;
    }
    _quietSeconds++;
    if (_quietSeconds < captureIdleSeconds) return;
    _captureIdle?.cancel();
    _captureIdle = null;
    // Through the latch, like the gesture. Calling `releaseCapture` directly
    // closed the microphone while the rider's claim still said they wanted
    // it, so the next reconcile from any other door would open it again.
    _riderWantsMic = false;
    unawaited(_reconcileCapture());
  }

  /// Whether anybody is being heard right now, on any server.
  bool get _anyoneSpeaking =>
      runtimes.values.any((rt) => rt.speakerLevels.isNotEmpty);

  /// Whether a diagnostic recording is running.
  ///
  /// Held here rather than read from the engine because it owns an audio hold,
  /// and a hold has to be given back exactly once by whoever took it.
  bool get diagnosticRecording => _diagnosticRecording;
  bool _diagnosticRecording = false;

  /// Starts a diagnostic recording, with the devices open behind it.
  ///
  /// **The hold is the point of this method.** The recorder is fed by the
  /// capture worker, and the worker does not run until the engine has opened
  /// the devices. Calling the engine's recorder without one produces a file
  /// that is empty, valid, and indistinguishable from a ride nobody spoke on —
  /// which is precisely the class of silent failure this whole feature exists
  /// to remove.
  ///
  /// Taking the hold is also what puts the platform in the right state, and
  /// that matters twice over on Android: without `MODE_IN_COMMUNICATION` the
  /// hands-free link is never established and the recording is made from the
  /// *phone's* microphone. That is the exact confusion that invalidated every
  /// measurement made before this existed, so a recorder that could reproduce
  /// it would be worse than none.
  ///
  /// Returns null on success, or something to show the rider. Muting does not
  /// stop it: mute is applied at the transmit decision, well after the block is
  /// handed to the recorder, so a rider can record a ride without sending any
  /// of it — which is usually what they want.
  Future<String?> beginDiagnosticRecording(String directory, String tag) async {
    if (_diagnosticRecording) return null;

    // Awaited before the recorder is told anything. If the microphone cannot
    // be had — refused, or held by another app — the honest outcome is a
    // switch that refuses to move and says why, not a file of silence.
    final error = await holdAudio();
    if (error != null) return error;

    try {
      startDiagnosticRecording(directory: directory, tag: tag);
    } catch (e) {
      releaseAudio();
      return e.toString();
    }
    _diagnosticRecording = true;
    notifyListeners();
    return null;
  }

  /// Stops the recording, closes the files and gives the devices back.
  ///
  /// Returns the blocks storage could not keep up with. Safe to call when
  /// nothing is recording, which is what teardown does.
  int endDiagnosticRecording() {
    if (!_diagnosticRecording) return 0;
    _diagnosticRecording = false;
    int dropped = 0;
    try {
      dropped = stopDiagnosticRecording().toInt();
    } catch (_) {
      // The engine has gone. The hold below still has to be returned.
    }
    // Stopped unless the tap detector still wants them. Left running, they are
    // a wake-up a few hundred times a second for the rest of the ride.
    releaseAudio();
    notifyListeners();
    return dropped;
  }

  /// Keeps the devices following whatever is using them.
  ///
  /// Only ever releases. Acquiring is done by the things that need them —
  /// [connect], [toggleMonitoring], [testOutput] — because each has somewhere
  /// to report a refusal to and something to abandon if the microphone cannot
  /// be had. This runs from an event handler, where both would be lost.
  void _syncAudioToUse() {
    if (_audioNeeded) {
      _audioRelease?.cancel();
      _audioRelease = null;
      return;
    }
    _releaseAudioSoon();
  }

  /// Moves the server the rider just chose up the list, under any that are
  /// already live.
  ///
  /// **Not simply "newest to the top".** This app holds more than one server
  /// at a time, and a plain most-recently-used list would push a live
  /// conversation down a place every time a second one was joined — the list
  /// reordering under a thumb that is reaching for it. So a server that is
  /// already connected keeps its place, and the one being connected lands
  /// directly beneath it.
  ///
  /// Pure, and taking the liveness test as an argument, so the ordering can be
  /// tested without an engine behind it.
  @visibleForTesting
  static void promoteOnConnect(
    List<SavedServer> servers,
    String id,
    bool Function(String id) isLive,
  ) {
    final from = servers.indexWhere((s) => s.id == id);
    if (from < 0) return;
    final entry = servers.removeAt(from);
    // The run of already-live servers at the top, counted after the removal so
    // reconnecting the one already at the front is a no-op rather than a
    // shuffle.
    var to = 0;
    while (to < servers.length && isLive(servers[to].id)) {
      to++;
    }
    servers.insert(to, entry);
  }

  Future<void> connect(String id) async {
    // Ordered on the rider's choice rather than on the handshake succeeding.
    // A server that fails to answer is still the one they reached for, and a
    // list that reorders only on success would leave the entry they just
    // tapped somewhere below the one they did not.
    final before = [for (final s in servers) s.id];
    promoteOnConnect(servers, id, (i) => runtimes[i]?.isLive ?? false);
    if (!listEquals(before, [for (final s in servers) s.id])) {
      unawaited(_persist());
      notifyListeners();
    }

    // Details that arrived from another device while this session was in use
    // are applied now, on the way in, rather than having interrupted it then.
    if (_pendingRegistration.remove(id)) {
      final i = servers.indexWhere((s) => s.id == id);
      if (i >= 0) {
        try {
          await removeServer(serverId: id);
        } catch (_) {}
        _deregister(id);
        await _register(servers[i]);
      }
    }
    // A server past the limit holds no engine slot until somebody wants it.
    // Slots are surrendered by whichever registered server is not in a call,
    // so the ceiling applies to conversations rather than to position in the
    // list — without this the third entry could never be reached however idle
    // the first two were, which is exactly how it read: a note about servers
    // "connected at once" on a screen where nothing was connected at all.
    if (!_registered.contains(id)) {
      final error = await _claimSlotFor(id);
      if (error != null) {
        runtimeFor(id)
          ..status = ConnStatus.failed
          ..detail = error;
        notifyListeners();
        return;
      }
    }

    // Before the handshake, and awaited. There is no point joining a channel
    // this device cannot speak or listen on, and the reason a microphone
    // could not be opened — another app holding it, a headset that has gone
    // — is something the rider can act on only if they are told.
    final audioError = await _acquireAudio();
    if (audioError != null) {
      runtimeFor(id)
        ..status = ConnStatus.failed
        ..detail = audioError;
      notifyListeners();
      return;
    }

    try {
      await connectServer(serverId: id);
    } catch (e) {
      runtimeFor(id)
        ..status = ConnStatus.failed
        ..detail = e.toString();
      notifyListeners();
      // Nothing came of it, so the devices go back unless something else is
      // using them.
      _syncAudioToUse();
    }
  }

  /// Registers [id] with the engine, freeing a slot first if they are all
  /// taken. Returns why it could not be done, or null.
  ///
  /// Only a genuinely disconnected server is ever displaced — the same test
  /// that decides whether one may be edited. Evicting a server mid-call to
  /// make room for another would be an unannounced drop in a conversation,
  /// which is the one thing this must not do to a rider.
  Future<String?> _claimSlotFor(String id) async {
    final index = servers.indexWhere((s) => s.id == id);
    if (index < 0) return 'That server is no longer in your list.';

    if (_registered.length >= maxServers) {
      final spare = _registered
          .where((other) => runtimeFor(other).isModifiable)
          .firstOrNull;
      if (spare == null) return _strings.allSlotsInUse(maxServers);

      try {
        await removeServer(serverId: spare);
      } catch (_) {
        // Already gone as far as the engine is concerned; the slot is still
        // ours to reclaim either way.
      }
      _deregister(spare);
    }

    await _register(servers[index]);
    if (_registered.contains(id)) return null;
    // _register swallows the failure into the runtime's detail, which is where
    // the reason actually is.
    final detail = runtimeFor(id).detail;
    return detail.isEmpty ? 'That server could not be prepared.' : detail;
  }

  /// Puts down one connection, because somebody asked.
  ///
  /// Every deliberate route out arrives here — the button on the card, the
  /// floating window's hang-up, [hangupAll], and [disconnectAll] on the way
  /// out — and nothing automatic does. That is what lets [_endCallIfOver]
  /// tell "the rider is finished" from "the road went quiet for a moment".
  Future<void> disconnect(String id) async {
    try {
      await disconnectServer(serverId: id);
    } catch (_) {}
    await _endCallIfOver();
  }

  /// Closes every live connection, for an app that is going away.
  ///
  /// Mumble has no goodbye message: a client leaves by closing its socket, and
  /// the other riders find out because the server notices. Left to itself that
  /// happens whenever the process finally dies, which on a phone can be minutes
  /// after the rider thinks they have closed the app — and for all of those
  /// minutes they are on everyone else's list, present and silent.
  ///
  /// Best effort by nature. It runs on the way out, when there may be very
  /// little time left, so every connection is asked at once rather than in
  /// turn and none of them is waited on for long.
  Future<void> disconnectAll() async {
    final ids = _registered.toList();
    if (ids.isEmpty) return;
    await Future.wait(ids.map(disconnect)).timeout(
      const Duration(seconds: 2),
      // A socket that will not close politely still closes when the process
      // goes. Waiting longer for it only delays that.
      onTimeout: () => const [],
    );
  }

  Future<void> trustChangedCertificate(String id) async {
    final rt = runtimeFor(id);
    final fp = rt.pendingFingerprint;
    if (fp == null) return;
    final i = servers.indexWhere((s) => s.id == id);
    if (i >= 0) {
      // Stamped, because this is a change to the entry like any other. Without
      // it the edit carries the old timestamp, ties with the copy in the cloud
      // that predates it, and loses to whatever the tie-break happens to
      // prefer — so the trust the user just granted gets rolled back.
      servers[i] = servers[i].copyWith(certFingerprint: fp).stamped();
      await _persist();
    }
    rt.certificateChanged = false;
    notifyListeners();
    try {
      await acceptCertificate(serverId: id);
    } catch (_) {}
  }

  // --- ping -------------------------------------------------------------

  /// Starts re-probing saved servers, and probes once straight away.
  ///
  /// Idempotent: [AppLifecycleListener] reports both showing and resuming on
  /// the way back, and doing this twice would fire two rounds of probes at the
  /// exact moment the interface is being rebuilt.
  void _resumeProbing() {
    if (_pingTimer != null) return;
    _pingTimer = Timer.periodic(_pingInterval, (_) => refreshPings());
    // Immediately, not in fifteen seconds. Coming back to the app is when a
    // stale reading is most visible, and the timer's first tick is a whole
    // interval away.
    unawaited(refreshPings());
  }

  /// Stops probing while the app is not on screen.
  ///
  /// Each round opens a UDP socket per saved server and waits up to three
  /// seconds for a reply. On a phone the packet is not the cost — waking the
  /// radio is, every fifteen seconds, for a list nobody is looking at. On a
  /// bike that is the normal state: the app is behind a map for the whole ride.
  ///
  /// This cannot affect a live connection. The probe is an anonymous status
  /// query on its own socket ([`ping_server`]); a session's keepalive and the
  /// silence timeout that detects a dropped link both run inside the engine,
  /// on their own timers, and never consult this. What stops here is the
  /// reachability line on the server cards, which is a thing you read, and
  /// there is nobody reading it.
  void _pauseProbing() {
    _pingTimer?.cancel();
    _pingTimer = null;
  }

  /// Re-probes every saved server. Offline servers simply report unreachable.
  ///
  /// Connected servers are probed too. The reachability line is shown on every
  /// card whether or not it is joined, and the occupancy in it — how many
  /// people are on the server, as against in your channel — has no other
  /// source. Skipping them would save one packet per server and freeze a line
  /// the rider can see.
  Future<void> refreshPings() async {
    final snapshot = List<SavedServer>.from(servers);
    await Future.wait(
      snapshot.map((s) async {
        // **The probe follows the voice path.** It is a bare UDP datagram, so
        // a server whose *voice* goes through a proxy cannot be probed at all,
        // and probing it anyway puts the server's name and a packet on a
        // network the rider is deliberately proxying — then reads "not
        // responding" beside a card that connects perfectly. Where voice goes
        // direct, the probe goes with it, and a failure is informative: UDP
        // voice would have failed too.
        final chain = ServerProxies.instance.chainFor(
          mode: s.proxyMode,
          own: s.proxy,
        );
        final tunnelled = chain.any((p) => p.tunnelVoice);
        runtimeFor(s.id).probeSkipped = tunnelled;
        if (tunnelled) return;
        try {
          final status = await pingServer(
            serverId: s.id,
            host: s.host,
            port: s.port,
          );
          runtimeFor(s.id).probe = status;
        } catch (_) {
          // Probing is best-effort; a failure just leaves the previous reading.
        }
      }),
    );
    notifyListeners();
  }

  // --- channels and users ------------------------------------------------

  /// Moves to another channel. Returns why not, when it fails.
  ///
  /// The failure used to be swallowed whole, which made a refused join
  /// indistinguishable from a dead button: the tap did nothing, said nothing,
  /// and left no trace anywhere. A server can decline for reasons the app
  /// cannot see — a full channel, one that needs a password, or a permission
  /// the account does not have — so the reason has to come back out.
  /// Asks the server what this rider may do in [channelId], once.
  ///
  /// Called from the row that wants to know, the first time it is drawn. The
  /// alternative — asking about every channel at connect — is fifty queries on
  /// a big server for answers about rows nobody will look at, and the server
  /// rate-limits what it will answer.
  void askChannelRights(String serverId, int channelId) {
    final runtime = runtimeFor(serverId);
    if (runtime.status != ConnStatus.connected) return;
    if (!runtime.channelRightsAsked.add(channelId)) return;
    unawaited(
      Future(() async {
        try {
          await askChannelPermissions(serverId: serverId, channelId: channelId);
        } catch (_) {
          // The session went away between the build and the call. Forgotten
          // rather than left remembered as asked, so the answer is wanted
          // again next time; meanwhile the row keeps offering the menu, which
          // is what an unanswered permission does everywhere here.
          runtime.channelRightsAsked.remove(channelId);
        }
      }),
    );
  }

  Future<String?> joinChannelOn(String id, int channelId) async {
    try {
      await joinChannel(serverId: id, channelId: channelId);
      return null;
    } catch (e) {
      return e.toString();
    }
  }

  /// Sets (or clears) the channel joined automatically on connect.
  Future<void> setDefaultChannelFor(String id, String? channelName) async {
    final i = servers.indexWhere((s) => s.id == id);
    if (i >= 0) {
      servers[i] = servers[i].copyWith(
        defaultChannel: channelName,
        clearDefaultChannel: channelName == null,
      );
      await _persist();
    }
    try {
      await setDefaultChannel(serverId: id, channel: channelName);
    } catch (_) {}
    notifyListeners();
  }

  /// Remembers where this rider is, so a reconnect puts them back there.
  ///
  /// **By name, not by id.** A server may renumber its channels between
  /// connections, and the core matches the remembered channel by name for the
  /// same reason.
  ///
  /// Pushed into the session as well as saved: the core rejoins it after every
  /// reconnect of its own, without the app having to notice the drop — which it
  /// may not, if the drop and the recovery both happen while the phone is in a
  /// pocket.
  void _rememberChannel(String id, ServerRuntime rt) {
    final name = rt.currentChannel?.name;
    if (name == null || name.isEmpty) return;
    final i = servers.indexWhere((s) => s.id == id);
    if (i < 0 || servers[i].lastChannel == name) return;

    // Not stamped: moving channel is not an edit to the server entry, and
    // stamping it would have this device win sync conflicts it took no part
    // in. See `stamped`.
    servers[i] = servers[i].copyWith(lastChannel: name);
    // Saved locally without scheduling a sync: a rider hopping between
    // channels would otherwise push the whole server list to the cloud every
    // time they moved. It rides along with the next real change.
    unawaited(_persist(publish: false));
    try {
      unawaited(setDefaultChannel(serverId: id, channel: name));
    } catch (_) {}
  }

  /// Sets the note shown beside our own name on this server, or clears it.
  ///
  /// **Saved with the server entry, and sent again on every connect.** A Mumble
  /// server keeps a comment only for registered users, so for everybody else
  /// the note would be gone the first time the link dropped — which on a bike
  /// is not an edge case.
  ///
  /// Editable while disconnected for the same reason: there is somewhere to
  /// put it, and the session will carry it when there is one.
  ///
  /// Returns what went wrong, or null. The server may still refuse the change
  /// itself, and that refusal arrives on the session rather than here, the same
  /// way registering does.
  Future<String?> setNoteOn(String id, String text) async {
    final note = text.trim();
    final i = servers.indexWhere((s) => s.id == id);
    if (i >= 0 && servers[i].note != note) {
      // Stamped: a rider typing a note is a deliberate edit, and it should win
      // against an older copy of this entry on another device.
      servers[i] = servers[i].copyWith(note: note).stamped();
      await _persist();
      notifyListeners();
    }
    if (!runtimeFor(id).isLive) return null;
    try {
      await setComment(serverId: id, text: note);
      return null;
    } catch (e) {
      return '$e';
    }
  }

  /// Puts the rider's picture on a session that has just come up.
  ///
  /// Every server keeps its own copy, so every connection needs telling. Silent
  /// and best-effort: a server that refuses the picture — too large for its
  /// limit, or no permission — must not produce an error a rider did not ask
  /// for while they are riding.
  void _restoreAvatar(String id) {
    unawaited(_publishAvatar(id));
  }

  /// Sends what this rider should appear as on one server.
  ///
  /// Their own picture when they have chosen one, and the app's mark when they
  /// have not: Mumble has no default, so the alternative is no texture at all
  /// and a rider who looks like nobody in every client that draws one.
  Future<void> _publishAvatar(String id) async {
    final image = myAvatar ?? await Avatar.mark();
    if (image == null || image.isEmpty) return;
    try {
      await setAvatar(serverId: id, image: image);
    } catch (_) {
      // Silent and best-effort: a server that refuses the picture — too large
      // for its limit, or no permission — must not produce an error a rider
      // did not ask for while they are riding.
    }
  }

  /// Chooses a new picture for the rider, from a file on this device.
  ///
  /// Returns what went wrong, or null. The file is squared and scaled before
  /// it goes anywhere — see [Avatar] — so what reaches a server is a few
  /// kilobytes whatever was picked.
  Future<String?> pickAvatar() async {
    try {
      final file = await openFile(
        acceptedTypeGroups: const [
          XTypeGroup(
            label: 'Images',
            extensions: ['png', 'jpg', 'jpeg', 'gif', 'webp', 'bmp'],
          ),
        ],
      );
      if (file == null) return null;
      final prepared = Avatar.prepare(await file.readAsBytes());
      if (prepared == null) return 'unreadable';
      await Avatar.save(prepared);
      myAvatar = prepared;
      _pushAvatarEverywhere();
      notifyListeners();
      return null;
    } catch (e) {
      return '$e';
    }
  }

  /// Takes the rider's picture down, here and on every server they are on.
  ///
  /// "Down" means back to the app's mark rather than to nothing: that is what
  /// a rider without a picture of their own is published as, so removing one
  /// has to leave the same thing behind as never having set one.
  Future<void> clearAvatar() async {
    await Avatar.save(Uint8List(0));
    myAvatar = null;
    _pushAvatarEverywhere();
    notifyListeners();
  }

  /// Pictures already handed to the floating window, by key.
  ///
  /// Keyed by content, so a rider changing their picture makes a new key and
  /// the window is told again; an entry is dropped once nobody in earshot
  /// wants it, because a window holding every picture of everybody who has
  /// spoken on a long ride is a leak.
  final Map<String, Uint8List> _overlayAvatars = {};

  /// The key the floating window should draw for this rider, or '' for none.
  String _overlayAvatarKey(ServerRuntime rt, int session) {
    final image = rt.avatars[session];
    if (image == null || image.isEmpty) return '';
    // Length and a sample rather than a digest: this runs for every speaker
    // ten times a second, and all it has to do is change when the bytes do.
    var sum = image.length;
    for (var i = 0; i < image.length; i += 37) {
      sum = (sum * 31 + image[i]) & 0x7FFFFFFF;
    }
    return '$session-${image.length}-$sum';
  }

  /// Hands the window any picture it has not been given yet.
  void _sendOverlayAvatars() {
    final wanted = <String, Uint8List>{};
    for (final rt in runtimes.values) {
      if (!rt.isLive) continue;
      for (final u in rt.channelPeers) {
        final image = rt.avatars[u.session];
        if (image == null || image.isEmpty) continue;
        wanted[_overlayAvatarKey(rt, u.session)] = image;
      }
    }
    // The whole set when it changes, rather than the new ones alone: the
    // window then holds exactly what is in earshot and nothing else, with no
    // pruning rule of its own to get wrong. It changes when somebody joins,
    // leaves or picks a new picture — not ten times a second.
    if (wanted.length == _overlayAvatars.length &&
        wanted.keys.every(_overlayAvatars.containsKey)) {
      return;
    }
    _overlayAvatars
      ..clear()
      ..addAll(wanted);
    unawaited(overlay.setAvatars(wanted));
  }

  void _pushAvatarEverywhere() {
    for (final entry in runtimes.entries) {
      if (entry.value.isLive) _restoreAvatar(entry.key);
    }
  }

  /// Puts this server's saved note back on the session that has just come up.
  ///
  /// Best-effort and silent: the rider did not ask for anything here, so a
  /// server that refuses a comment should not produce an error out of nowhere.
  /// An empty note sends nothing at all — clearing somebody's server-side
  /// comment on every connect is not the same as having none saved.
  void _restoreNote(String id) {
    final note = servers.where((s) => s.id == id).firstOrNull?.note ?? '';
    if (note.isEmpty) return;
    try {
      unawaited(setComment(serverId: id, text: note).catchError((_) {}));
    } catch (_) {}
  }

  Future<void> toggleUserLocalMute(String id, UiUser user) async {
    try {
      await setUserLocalMute(
        serverId: id,
        session: user.session,
        muted: !user.localMute,
      );
    } catch (_) {}
  }

  Future<void> toggleUserServerMute(String id, UiUser user) async {
    try {
      await setUserServerMute(
        serverId: id,
        session: user.session,
        muted: !user.muted,
      );
    } catch (_) {}
  }

  Future<void> toggleUserServerDeaf(String id, UiUser user) async {
    try {
      await setUserServerDeaf(
        serverId: id,
        session: user.session,
        deaf: !user.deafened,
      );
    } catch (_) {}
  }

  /// Picks one of the entries this server put in our menus.
  ///
  /// Nothing comes back: the server may act, may refuse, may do nothing at
  /// all, and says nothing either way. So this reports only whether the
  /// message went.
  Future<String?> runContextAction(
    String id,
    UiContextAction action, {
    int? session,
    int? channelId,
  }) async {
    try {
      await triggerContextAction(
        serverId: id,
        action: action.action,
        session: session,
        channelId: channelId,
      );
      return null;
    } catch (e) {
      return '$e';
    }
  }

  /// Makes a channel under `parent`.
  Future<String?> createChannelOn(
    String id, {
    required int parent,
    required String name,
    required String description,
    required bool temporary,
  }) async {
    try {
      await createChannel(
        serverId: id,
        parent: parent,
        name: name,
        description: description,
        temporary: temporary,
      );
      return null;
    } catch (e) {
      return '$e';
    }
  }

  /// Renames a channel, re-describes it, or both.
  ///
  /// What is left null is left alone — an empty description is a real value
  /// and is how a rider clears one.
  Future<String?> editChannelOn(
    String id,
    int channelId, {
    String? name,
    String? description,
  }) async {
    try {
      await editChannel(
        serverId: id,
        channelId: channelId,
        name: name,
        description: description,
      );
      return null;
    } catch (e) {
      return '$e';
    }
  }

  Future<String?> removeChannelOn(String id, int channelId) async {
    try {
      await removeChannel(serverId: id, channelId: channelId);
      return null;
    } catch (e) {
      return '$e';
    }
  }

  /// Replaces this server's access tokens, and tells the session at once.
  ///
  /// Saved first: the tokens have to be there for the *next* handshake too, or
  /// a reconnect puts the rider back outside the channel they were let into.
  Future<String?> setAccessTokensFor(String id, List<String> tokens) async {
    final cleaned = [
      for (final t in tokens.map((t) => t.trim()))
        if (t.isNotEmpty) t,
    ];
    final i = servers.indexWhere((s) => s.id == id);
    if (i >= 0) {
      servers[i] = servers[i].copyWith(accessTokens: cleaned).stamped();
      await _persist();
      notifyListeners();
    }
    if (!runtimeFor(id).isLive) return null;
    try {
      await setAccessTokens(serverId: id, tokens: cleaned);
      return null;
    } catch (e) {
      return '$e';
    }
  }

  /// Starts or stops hearing a channel without joining it.
  ///
  /// Nothing is assumed: the headphone follows the server's answer, which
  /// arrives as an event, because a listen can be refused for want of the
  /// Listen permission or because a limit has been reached.
  Future<String?> toggleListening(String id, int channelId) async {
    final listening = runtimeFor(id).listening.contains(channelId);
    try {
      await setListening(
        serverId: id,
        add: listening ? Uint32List(0) : Uint32List.fromList([channelId]),
        remove: listening ? Uint32List.fromList([channelId]) : Uint32List(0),
      );
      return null;
    } catch (e) {
      return '$e';
    }
  }

  /// Asks for one channel's access list.
  Future<String?> loadAcl(String id, int channelId) async {
    try {
      await requestAcl(serverId: id, channelId: channelId);
      return null;
    } catch (e) {
      return '$e';
    }
  }

  /// Writes a channel's access list back, whole.
  ///
  /// The core re-reads it afterwards, so the screen ends up showing what the
  /// server kept rather than what this app sent.
  Future<String?> saveAcl(String id, UiChannelAcl acl) async {
    try {
      await setAcl(serverId: id, acl: acl);
      return null;
    } catch (e) {
      return '$e';
    }
  }

  /// Asks for the registered users; the answer arrives as an event.
  Future<String?> loadRegistered(String id) async {
    try {
      await requestRegistered(serverId: id);
      return null;
    } catch (e) {
      return '$e';
    }
  }

  /// Takes somebody's account away, then re-reads the list so the screen shows
  /// what the server now holds rather than what this app assumed.
  Future<String?> unregister(String id, int userId) async {
    try {
      await unregisterUsers(serverId: id, userIds: [userId]);
      await requestRegistered(serverId: id);
      return null;
    } catch (e) {
      return '$e';
    }
  }

  /// Gives a connected rider an account on this server.
  Future<String?> registerRider(String id, UiUser user) async {
    try {
      await registerUser(serverId: id, session: user.session);
      return null;
    } catch (e) {
      return '$e';
    }
  }

  /// Grants or withdraws priority speaker.
  Future<String?> setPriority(String id, UiUser user, {required bool on}) async {
    try {
      await setPrioritySpeaker(serverId: id, session: user.session, priority: on);
      return null;
    } catch (e) {
      return '$e';
    }
  }

  /// Clears somebody's note and picture, which an admin may do when what they
  /// hung there is not fit for the channel.
  Future<String?> clearUserContent(String id, UiUser user) async {
    try {
      await resetUserContent(
        serverId: id,
        session: user.session,
        comment: true,
        texture: true,
      );
      return null;
    } catch (e) {
      return '$e';
    }
  }

  /// Asks for everything the server will say about one rider.
  Future<String?> loadUserDetails(String id, UiUser user) async {
    try {
      await requestUserDetails(serverId: id, session: user.session);
      return null;
    } catch (e) {
      return '$e';
    }
  }

  /// Asks the server for its ban list. The answer arrives as an event.
  Future<String?> loadBans(String id) async {
    try {
      await requestBans(serverId: id);
      return null;
    } catch (e) {
      return '$e';
    }
  }

  /// Lifts one ban by sending back every other one.
  ///
  /// **The protocol has no way to remove a single ban**, so this writes the
  /// whole list. Anything missing from what is sent is lifted, which is why the
  /// entries travel as the opaque strings the core produced rather than being
  /// rebuilt here from what the screen happened to show.
  Future<String?> liftBan(String id, UiBan ban) async {
    final rt = runtimeFor(id);
    final keep = [
      for (final b in rt.bans)
        if (b.raw != ban.raw) b.raw,
    ];
    try {
      await setBans(serverId: id, bans: keep);
      return null;
    } catch (e) {
      return '$e';
    }
  }

  /// Bars somebody from the server. Requires Ban on the root channel.
  Future<String?> banUserFrom(String id, UiUser user, String reason) async {
    try {
      await banUser(serverId: id, session: user.session, reason: reason.trim());
      return null;
    } catch (e) {
      return '$e';
    }
  }

  /// Moves somebody else into a channel. Requires Move.
  Future<String?> moveUserTo(String id, UiUser user, int channelId) async {
    try {
      await moveUser(serverId: id, session: user.session, channelId: channelId);
      return null;
    } catch (e) {
      return '$e';
    }
  }

  /// Removes a user from the server. Requires the Kick permission; the server
  /// replies with a permission-denied message if we lack it, which arrives in
  /// the message log rather than as a thrown error.
  Future<String?> kickUserFrom(String id, UiUser user, String reason) async {
    try {
      await kickUser(serverId: id, session: user.session, reason: reason);
      return null;
    } catch (e) {
      return e.toString();
    }
  }

  /// Asks the server to register this account permanently.
  ///
  /// **Returning null means the request went out, not that it worked.** Most
  /// servers gate registration behind a permission, and a server that refuses
  /// says so in a `PermissionDenied` that arrives through the same path as a
  /// refused kick — see [RefusalListener] — rather than as an error here. The
  /// same contract as every other permission-gated action on this class.
  Future<String?> registerOnServer(String id) async {
    try {
      await registerSelf(serverId: id);
      return null;
    } catch (e) {
      return e.toString();
    }
  }

  // --- audio -------------------------------------------------------------

  Future<void> refreshDevices() async {
    try {
      inputDevices = await audioInputDevices();
      outputDevices = await audioOutputDevices();
      notifyListeners();
    } catch (_) {}
  }

  Future<void> chooseInputDevice(String? name) async {
    selectedInput = name;
    await setAudioDevices(input: selectedInput, output: selectedOutput);
    await _persist();
    notifyListeners();
  }

  Future<void> chooseOutputDevice(String? name) async {
    selectedOutput = name;
    await setAudioDevices(input: selectedInput, output: selectedOutput);
    await _persist();
    notifyListeners();
  }

  Future<void> updateInputGain(double db) async {
    inputGainDbValue = db;
    setInputGainDb(db: db);
    notifyListeners();
    await _persist();
  }

  Future<void> updateOutputVolume(double db) async {
    outputVolumeDbValue = db;
    setOutputVolumeDb(db: db);
    notifyListeners();
    await _persist();
  }

  /// Loopback: hear your own microphone. Returns why it could not start.
  ///
  /// Opens the devices first, and holds them for as long as it is on. This is
  /// the one place in the app where somebody wants the microphone without
  /// wanting a conversation, and the whole point of the test is hearing
  /// something — a switch that turned itself on over a shut microphone would
  /// be a worse answer than the refusal.
  Future<String?> toggleMonitoring() async {
    if (!monitoring) {
      final error = await _acquireAudio();
      if (error != null) return error;
    }
    monitoring = !monitoring;
    setMonitoring(on_: monitoring);
    notifyListeners();
    // Hands the devices back when it is switched off, unless a call has them.
    _syncAudioToUse();
    return null;
  }

  /// Acoustic echo cancellation. On by default, because a speaker in the same
  /// room as the microphone is the common case.
  bool echoCancellation = true;

  /// A short room tail under incoming voices. On by default: a gated voice
  /// cutting off mid-breath is the unnatural option, not this.
  bool reverb = true;

  /// Asks Android for the telephony capture preset.
  ///
  /// **On by default**, which is a judgement about which failure is worse
  /// rather than a claim that the preset is free.
  ///
  /// It stops another app capturing alongside us. From Android 10 two apps may
  /// record at once and the loser is handed digital silence, and only this
  /// preset is treated as privacy sensitive — which is the fault a rider
  /// reported as a navigation app making them inaudible. That failure is
  /// silent, total, and gives the rider nothing to act on: the app looks
  /// connected and nobody hears them.
  ///
  /// The cost is that the same preset switches on the device's own echo
  /// cancellation, noise suppression and gain control on most phones, and this
  /// chain runs all three itself. Two cancellers on one echo is a known hazard
  /// here, not a hypothetical. But it degrades audio that is still getting
  /// through, and a rider can hear it happening and switch this off — which is
  /// everything the other failure denies them.
  ///
  /// The diagnostics panel's echo-returned figure is how to tell which is
  /// happening: play the test tone, stay quiet, and read it under each setting.
  /// **Read it as a comparison, not against a threshold** — the figure depends
  /// on the output volume, which nothing here knows.
  bool voiceCommunication = true;

  /// The rider's own picture, kept on this device and sent to every server
  /// they connect to. Null when they have none.
  ///
  /// One for the rider rather than one per server: Mumble stores it per
  /// account, but a rider has one face.
  Uint8List? myAvatar;

  /// What the voice encoder is aiming for, in bits per second; 0 until the
  /// engine has said.
  ///
  /// One encoder feeds every connection, so this is one figure for the app and
  /// not one per server: the tightest allowance among the servers decides it.
  int audioBitrateBps = 0;

  /// Whether a server's bandwidth allowance, rather than this app's own
  /// choice, is deciding [audioBitrateBps].
  bool audioCapped = false;

  /// Whether the allowance is too low for usable voice at all, in which case
  /// the server will drop some of what the rider says and nothing here can
  /// prevent it.
  bool audioBelowFloor = false;

  /// Whether another MumbleWay rider may turn our microphone back on.
  ///
  /// On by default, and only unmuting is governed by it: being muted by
  /// somebody costs a rider nothing their own button cannot undo, while being
  /// unmuted puts them on air. The reason it is on is the rider who muted to
  /// take a call and forgot, and is now talking to a channel that hears
  /// nothing. The core holds the live copy; see `set_allow_remote_unmute`.
  bool allowRemoteUnmute = true;

  /// Launches and completed calls since the last time we asked for a review.
  ///
  /// Two counters rather than one because they answer different questions. A
  /// launch says somebody opened the app; a call that ran says the app did the
  /// thing it exists for. Whichever reaches its threshold first triggers the
  /// ask, so a rider who talks every weekend and one who fiddles with settings
  /// on the sofa both get asked eventually.
  int _launchesSinceAsk = 0;
  int _callsSinceAsk = 0;

  /// True once the rider has actually gone to the store. Then we stop, for
  /// good: they have done the thing being asked for, and asking again is how
  /// an app earns the review it did not want.
  bool _reviewDone = false;

  /// Whether we have asked before, which decides which pair of thresholds
  /// applies — the first ask comes sooner than the ones after it.
  bool _askedBefore = false;

  /// When the current call went live, so a connection that dropped in seconds
  /// is not counted as a use. Mirrored into storage; see
  /// [_prefsCallOpenSince].
  DateTime? _callStartedAt;

  /// First ask: three calls, or ten launches.
  static const _firstCalls = 3;
  static const _firstLaunches = 10;

  /// After a "not now": seven more calls, or twenty more launches.
  static const _againCalls = 7;
  static const _againLaunches = 20;

  /// How long a call has to last to count as one.
  ///
  /// **Not a detail.** A connection that failed after four seconds is the
  /// worst possible moment to ask somebody what they think of the app, and
  /// without this it would be the moment most likely to trigger it.
  static const _callCounts = Duration(seconds: 60);

  /// Whether to show the review request right now.
  ///
  /// Deliberately conservative about *when*. Never while anything is
  /// connected: this app is used at speed with the phone in a cradle, and a
  /// card appearing over a live call is a distraction at best. The home screen
  /// with nothing running is the only place it is safe to ask.
  bool get shouldAskForReview {
    if (_reviewDone || !_ready) return false;
    if (_anyServerLive || _callInProgress || _audioActive) return false;
    final calls = _askedBefore ? _againCalls : _firstCalls;
    final launches = _askedBefore ? _againLaunches : _firstLaunches;
    return _callsSinceAsk >= calls || _launchesSinceAsk >= launches;
  }

  /// Applied on the next device open, so the devices are closed and reopened.
  ///
  /// The preset is read when the input stream is built. Setting it without the
  /// restart would leave a toggle that appears to work, changes nothing, and
  /// takes effect at some unrelated moment later.
  Future<void> setAllowRemoteUnmuteEnabled({required bool value}) async {
    allowRemoteUnmute = value;
    try {
      setAllowRemoteUnmute(allow: value);
    } catch (_) {}
    notifyListeners();
    final prefs = await SharedPreferences.getInstance();
    await prefs.setBool(_prefsAllowRemoteUnmute, value);
  }

  Future<void> setVoiceCommunicationEnabled({required bool value}) async {
    voiceCommunication = value;
    setVoiceCommunication(on_: value);
    notifyListeners();
    final prefs = await SharedPreferences.getInstance();
    await prefs.setBool(_prefsVoiceCommunication, value);
    if (_audioActive) {
      await stopAudio();
      _audioActive = false;
      await _acquireAudio();
    }
  }

  Future<void> setReverbEnabled({required bool value}) async {
    reverb = value;
    setReverb(on_: value);
    notifyListeners();
    final prefs = await SharedPreferences.getInstance();
    await prefs.setBool(_prefsReverb, value);
  }

  /// Runs the light speech-enhancement model instead of the full one.
  ///
  /// Off by default: on a rider talking normally in still air the full model
  /// is the better of the two, and the light one takes 4 to 6 dB more out of
  /// the speech. It is here for phones that cannot afford the full one, where
  /// the alternative is the performance ladder taking the rest of the chain
  /// apart instead — see `core/src/audio/deepfilter.rs`.
  bool simpleModel = false;

  Future<void> setSimpleModelEnabled({required bool value}) async {
    simpleModel = value;
    // Takes effect on the running chain within a block, and on every enhancer
    // built afterwards. Changing it mid-call rebuilds the model once, which is
    // the cost of a deliberate action rather than something happening to a
    // rider unasked.
    setSimpleModel(on_: value);
    notifyListeners();
    final prefs = await SharedPreferences.getInstance();
    await prefs.setBool(_prefsSimpleModel, value);
  }

  Timer? _reliefTimer;
  bool _chainDegraded = false;
  bool _probed = false;
  bool _probeAnswered = false;
  Timer? _probeTimer;

  /// Whether the toolbar still has nothing true to say about this device.
  ///
  /// The toolbar shows a spinner in place of the diagnostics icon while this
  /// is true: that icon is about to claim either "fine" or "degraded", and
  /// neither has been decided yet.
  ///
  /// **From launch, not from the start of the measurement.** This used to be
  /// "is the probe running", which left the plain icon on screen for the whole
  /// of startup and the five-second settle after it — several seconds of
  /// claiming the chain was fine, before anything had looked. That is the
  /// state the spinner exists to avoid, and it was the longer half of it.
  ///
  /// It resolves on every path that can produce an answer, which is what makes
  /// it safe to start true:
  ///
  ///   * the probe finishes, or fails, or finds no engine — [_probeChain];
  ///   * the devices open before it ever ran, so the ladder is now measuring
  ///     the real chain every block and is the better authority anyway —
  ///     [_syncReliefWatch];
  ///   * startup failed, so there is no chain to measure and the screen has an
  ///     error on it — [_init].
  ///
  /// A spinner that never stops is worse than an icon that is briefly wrong,
  /// so a path that resolves this must not be removed without another taking
  /// its place. `probe_spinner_test.dart` holds each of them.
  bool get probing => !_probeAnswered;

  /// How long the app is left alone before it is measured.
  ///
  /// **The probe competes with whatever else is running, and it cannot tell the
  /// difference.** It times the chain against a wall clock, so any CPU the app
  /// is still spending on its own startup — the engine opening, the server list
  /// loading, iCloud syncing, the first frames rasterising — is charged to the
  /// chain and dials the rider down a rung they did not need to lose. Startup
  /// is exactly when a phone is busiest, which makes the obvious moment to
  /// measure the worst one.
  static const Duration _probeSettle = Duration(seconds: 5);

  /// Measures once the app has finished opening and nothing else is running.
  ///
  /// Two conditions, and the second one is why this is a method rather than a
  /// delay: the devices must be shut. A call in progress means the real capture
  /// chain is already running every 10 ms, and measuring a second copy of it
  /// against a wall clock would report roughly double. So a probe that arrives
  /// during a call is dropped and retried when the devices close — see
  /// [_syncReliefWatch], which is called on both transitions.
  void _probeWhenIdle() {
    if (_probed || _probeTimer != null) return;
    _probeTimer = Timer(_probeSettle, () {
      _probeTimer = null;
      unawaited(_probeChain());
    });
  }

  /// Measures the chain against the block deadline and dials the ladder.
  ///
  /// **Off the platform thread**, which is what the non-`sync` bridge call
  /// buys: it loads the model and runs several hundred blocks, and doing that
  /// on the UI thread would freeze the app.
  ///
  /// Failure is not an error worth showing. A device that cannot even be
  /// measured gets the behaviour it had before this existed: the ladder starts
  /// at the top and steps down if it has to.
  ///
  /// The numbers behind the decision are not kept here — the Rust side writes
  /// them into the app's own log as it finishes, which is where a rider can
  /// read them back and quote them. Holding a second copy in the state would be
  /// a field with no reader.
  Future<void> _probeChain() async {
    if (_probed) return;
    if (_audioActive) {
      // Not now, and not never: the devices closing re-arms this.
      return;
    }
    _probed = true;
    notifyListeners();
    try {
      if ((await audioProbeChain()).relief > 0) {
        // The warning icon, before the first call rather than during it.
        _chainDegraded = true;
      }
    } catch (_) {
      // No measurement. The runtime ladder is unaffected and still authoritative.
    } finally {
      // On every path out, or the toolbar spins for the rest of the session
      // over a measurement that already failed.
      _probeAnswered = true;
      notifyListeners();
    }
  }

  /// Stops the spinner without an answer from the probe.
  ///
  /// Used where waiting longer cannot produce one: the devices opened first,
  /// or startup failed outright. Named rather than inlined because the count
  /// of these paths is the thing that keeps the spinner from being permanent.
  void _settleProbeUnmeasured() {
    if (_probeAnswered) return;
    _probeAnswered = true;
    notifyListeners();
  }

  /// Whether the performance ladder has switched any capture stage off.
  ///
  /// **Watched outside the diagnostics panel on purpose.** The panel is where
  /// the detail lives, and a rider whose voice has quietly got worse has no
  /// reason to open it — so the toolbar icon has to be able to say that
  /// something is wrong before anyone goes looking. It is a `#[frb(sync)]`
  /// read of state the worker publishes every block anyway, so watching it
  /// costs a comparison every two seconds.
  bool get chainDegraded => _chainDegraded;

  /// Polls only while the devices are open, because the ladder can only step
  /// while blocks are being processed.
  void _syncReliefWatch() {
    if (_audioActive) {
      _reliefTimer ??= Timer.periodic(
        const Duration(seconds: 2),
        (_) => _pollRelief(),
      );
      _pollRelief();
      // A call beat the probe to it. The real chain is now being measured
      // every block by the ladder itself, which is a better authority than a
      // synthetic run — and a probe deferred until the devices shut could be
      // twenty minutes away. Spinning for the length of a ride would read as
      // broken, so the icon starts speaking for the ladder here.
      _settleProbeUnmeasured();
      return;
    }
    _reliefTimer?.cancel();
    _reliefTimer = null;
    // The devices just closed, which is the condition the probe was waiting
    // for if a call beat it to the start. Costs nothing when it has already
    // run — see [_probeWhenIdle].
    _probeWhenIdle();
    // Deliberately **not** clearing the flag. What was given up is a fact
    // about this device for the rest of the session — the ladder never climbs
    // back — so clearing it when a call ends would hide the warning at exactly
    // the moment a rider stops talking and goes looking for why they sounded
    // wrong.
  }

  /// Whether the ladder has given up the per-participant volume meters.
  ///
  /// Read by the channel list rather than by the diagnostics panel, because
  /// this is the one rung a rider sees without opening that panel. Polled on
  /// the same two-second timer as [chainDegraded]; a meter that keeps moving
  /// for two more seconds after the rung goes costs nothing, and polling it
  /// per frame would be the thing this rung exists to avoid.
  bool get participantMetersDisabled => _participantMetersDisabled;
  bool _participantMetersDisabled = false;

  void _pollRelief() {
    final bool degraded;
    try {
      final status = audioChainStatus();
      degraded = status.relief > 0;
      // Set and cleared, unlike the warning flag below: this one describes
      // what is running *now* rather than what this device turned out to be,
      // and a meter that never came back after a rebuilt engine would look
      // like a bug in the channel list.
      if (status.participantMetersDisabled != _participantMetersDisabled) {
        _participantMetersDisabled = status.participantMetersDisabled;
        notifyListeners();
      }
    } catch (_) {
      // No engine. Nothing has been given up that this can know about.
      return;
    }
    // **Only ever set, never cleared.** The ladder does not climb back, and
    // the startup probe can raise this before an engine exists at all — so a
    // poll that found a fresh engine at rung 0 would otherwise wipe a warning
    // that is still true. The same reasoning as `_syncReliefWatch`, which is
    // why the flag survives a call ending.
    if (!degraded || _chainDegraded) return;
    _chainDegraded = true;
    notifyListeners();
  }

  /// Levels incoming speakers towards a common loudness.
  bool normaliseLevels = true;

  Future<void> setNormaliseLevels({required bool value}) async {
    normaliseLevels = value;
    setLevelNormalisation(on_: value);
    notifyListeners();
    final prefs = await SharedPreferences.getInstance();
    await prefs.setBool(_prefsNormaliseLevels, value);
  }

  /// The bounds the engine will actually honour, in milliseconds, as
  /// `(minimum, maximum, step)`.
  ///
  /// Asked of the engine rather than repeated here. Voice arrives in 20 ms
  /// packets and the buffer counts in whole ones, so a slider free to pick 95
  /// would be showing a number the engine had already rounded away.
  /// The fallback is the same arithmetic, for a widget test that never brought
  /// the engine up: the bounds are constants either side of the bridge, and a
  /// settings screen that cannot be built without a running audio engine would
  /// be untestable for no gain.
  static final (int, int, int) jitterBounds = () {
    try {
      return jitterBufferBoundsMs();
    } catch (_) {
      return (40, 500, 20);
    }
  }();

  /// How much incoming audio is held back before it is played, in ms.
  ///
  /// The floor, not the whole story: the engine still deepens the buffer by
  /// itself when a link starts losing packets, and comes back down to this.
  int jitterBufferMs = 200;

  static int _clampJitter(int ms) {
    final (lo, hi, step) = jitterBounds;
    final snapped = ((ms + step ~/ 2) ~/ step) * step;
    return snapped.clamp(lo, hi);
  }

  Future<void> setJitterBuffer({required int ms}) async {
    final value = _clampJitter(ms);
    if (value == jitterBufferMs) return;
    jitterBufferMs = value;
    setJitterBufferMs(ms: value);
    notifyListeners();
    final prefs = await SharedPreferences.getInstance();
    await prefs.setInt(_prefsJitterBuffer, value);
  }

  /// The range a fixed voice bitrate may take, in bit/s, as
  /// `(minimum, maximum, step)`. Asked of the engine, with the same constants
  /// as a fallback for widget tests that never start it — see [jitterBounds].
  static final (int, int, int) bitrateBounds = () {
    try {
      return voiceBitrateBoundsBps();
    } catch (_) {
      return (8000, 128000, 4000);
    }
  }();

  /// The voice bitrate setting: `0` for "Auto", which follows how the server
  /// measures our own link, otherwise a fixed rate in bit/s. The server's
  /// bandwidth allowance applies on top of either.
  ///
  /// A fresh install keeps the Balanced rate the app always sent. "Auto" is
  /// opt-in until it has been measured on real rides.
  int voiceBitrateBps = defaultVoiceBitrateBps;

  /// Balanced quality's rate (`Quality::Balanced` in the core).
  static const int defaultVoiceBitrateBps = 24000;

  /// What a fixed setting starts from when a rider leaves "Auto".
  static const int defaultFixedBitrateBps = 32000;

  static int _clampBitrate(int bps) {
    if (bps <= 0) return 0;
    final (lo, hi, step) = bitrateBounds;
    final clamped = bps.clamp(lo, hi);
    return lo + ((clamped - lo + step ~/ 2) ~/ step) * step;
  }

  Future<void> setVoiceBitrateSetting({required int bps}) async {
    final value = _clampBitrate(bps);
    if (value == voiceBitrateBps) return;
    voiceBitrateBps = value;
    try {
      setVoiceBitrate(bps: value);
    } catch (_) {
      // No engine yet: the value is saved and _applyAudioSettings sends it.
    }
    notifyListeners();
    final prefs = await SharedPreferences.getInstance();
    await prefs.setInt(_prefsVoiceBitrate, value);
  }

  Future<void> setEchoCancellationEnabled({required bool value}) async {
    echoCancellation = value;
    setEchoCancellation(on_: value);
    notifyListeners();
    final prefs = await SharedPreferences.getInstance();
    await prefs.setBool(_prefsEchoCancellation, value);
  }

  /// Which guard is applied to what the echo canceller could not remove.
  ///
  /// Off by default: cancellation alone is enough on most headsets, and every
  /// one of these costs something — half duplex, a hard cut, or a quieter
  /// talker — which is not worth paying until there is a fault to fix.
  FeedbackGuardMode feedbackGuard = FeedbackGuardMode.off;

  /// Whether the microphone is actually reaching a server right now.
  ///
  /// Not the same as the talk button being held. In the hands-free modes
  /// nobody holds anything and the microphone opens by itself, and in every
  /// mode a muted microphone or no connection means nothing leaves this device
  /// however hard the button is pressed. One definition, because the floating
  /// window's on-air light and the meter on the main screen disagreeing about
  /// whether a rider is being heard would be worse than either being wrong.
  bool get isOnAir {
    final connected = runtimes.values.any((r) => r.isLive);
    // **An imposed silence is still a silence.** This counted our own mute and
    // not an admin's, so a rider muted by the server saw a meter in the colour
    // that means "somebody is hearing this" and an on-air light to match,
    // while nothing they said left the device. `silencedEverywhere` rather
    // than `silencedByServer`, because one server muting us does not stop the
    // other one hearing every word.
    if (silencedEverywhere) return false;
    return switch (micMode) {
      MicMode.pushToTalk => _transmitting,
      MicMode.voiceActivity => connected && !_muted && _speaking,
      MicMode.continuous => connected && !_muted,
    };
  }

  /// How to deal with the steady hiss a microphone adds under speech.
  ///
  /// Off by default. Both of the others discard something real, and a link that
  /// is already carrying a voice is not worth degrading until there is a fault
  /// to fix.
  DehissOption dehiss = DehissOption.off;

  Future<void> updateDehiss(DehissOption mode) async {
    dehiss = mode;
    setDehiss(mode: mode);
    notifyListeners();
    final prefs = await SharedPreferences.getInstance();
    await prefs.setInt(_prefsDehiss, mode.index);
  }

  Future<void> updateFeedbackGuard(FeedbackGuardMode mode) async {
    feedbackGuard = mode;
    setFeedbackGuard(mode: mode);
    notifyListeners();
    final prefs = await SharedPreferences.getInstance();
    await prefs.setInt(_prefsFeedbackGuard, mode.index);
  }

  /// Plays a short tone through the speaker. Returns why it could not.
  ///
  /// Needs the devices as much as a call does — this is somebody checking
  /// which end of a headset is which — so it opens them and lets the idle
  /// timer hand them back. The grace period outlasts the tone by some way,
  /// which also means pressing the button twice does not close and reopen a
  /// Bluetooth link in between.
  Future<String?> testOutput() async {
    final error = await _acquireAudio();
    if (error != null) return error;
    playTestTone(millis: 700);
    _syncAudioToUse();
    return null;
  }

  void setTransmit(bool on) {
    if (_transmitting == on) return;
    _transmitting = on;
    setTransmitting(on_: on);
    notifyListeners();
    _pushOverlay();
  }

  // --- hardware and Bluetooth buttons -------------------------------------

  final ButtonController buttons = ButtonController.instance;

  List<ButtonBinding> get buttonBindings => buttons.bindings;

  void _setUpButtons(SharedPreferences prefs) {
    buttons.onCaptureChanged = notifyListeners;
    buttons.onTransmit = setTransmit;
    buttons.onToggleMute = toggleMute;
    buttons.onToggleDeafen = toggleDeafen;

    final raw = prefs.getStringList(_prefsButtons) ?? const [];
    final loaded = <ButtonBinding>[];
    for (final s in raw) {
      final b = ButtonBinding.fromJson(jsonDecode(s) as Map<String, dynamic>);
      if (b != null) loaded.add(b);
    }
    buttons.setBindings(loaded);
    buttons.install();
  }

  Future<void> _persistBindings() async {
    final prefs = await SharedPreferences.getInstance();
    await prefs.setStringList(
      _prefsButtons,
      buttons.bindings.map((b) => jsonEncode(b.toJson())).toList(),
    );
  }

  /// Waits for the next button press and binds it to [action].
  void learnButton(ButtonAction action, void Function(ButtonBinding) onBound) {
    buttons.learnNext((keyId, label) async {
      final binding = ButtonBinding(keyId: keyId, action: action, label: label);
      buttons.addBinding(binding);
      await _persistBindings();
      notifyListeners();
      onBound(binding);
    });
    notifyListeners();
  }

  void cancelLearningButton() {
    buttons.cancelLearning();
    notifyListeners();
  }

  Future<void> removeButtonBinding(int keyId) async {
    buttons.removeBinding(keyId);
    await _persistBindings();
    notifyListeners();
  }

  // --- floating island ---------------------------------------------------

  final OverlayBridge overlay = OverlayBridge.instance;

  /// Whether the floating call window should be showing.
  ///
  /// On by default and remembered between launches. It is the control a rider
  /// on a bike depends on and the one they are least able to go and switch on
  /// again, so it defaults to present rather than to absent — and having to
  /// turn it on after every launch made it look as though it kept failing.
  bool overlayEnabled = false;
  String _lastOverlaySignature = '';

  bool get overlaySupported => overlay.isSupported;
  FloatingKind get overlayKind => overlay.kind;

  /// Binds the floating window's control callbacks and localized phrases.
  ///
  /// Kept separate from [enableOverlay] so launch can wire the bridge up even
  /// when the permission prompt is skipped — if the rider later grants "display
  /// over other apps" in system settings and starts a call, [_syncOverlayToCalls]
  /// shows the window without going through [enableOverlay] again.
  Future<void> _bindOverlayCallbacks() async {
    // The window is another view onto the same state, not a second source of
    // truth: every control routes back through here and waits to be told the
    // result, so the two can never drift apart.
    overlay.onTransmit = setTransmit;
    overlay.onToggleMute = toggleMute;
    overlay.onToggleDeafen = toggleDeafen;
    overlay.onHangup = hangupAll;
    overlay.onDismissed = () {
      // Deliberately does not turn the setting off. The window closes whenever
      // the app comes back to the front, which is not the user saying they no
      // longer want it — and having the switch flip itself off every time they
      // looked at the app made it read as broken.
      notifyListeners();
    };
    overlay.onStatus = (message) {
      overlayStatus = message;
      notifyListeners();
    };
    await overlay.setPhrases(_overlayPhrases());
  }

  /// Shows the floating window. Returns an error message, or null on success.
  Future<String?> enableOverlay() async {
    if (!overlay.isSupported) {
      return 'Floating windows are not available on this platform.';
    }
    if (!await overlay.hasPermission()) {
      // Android only grants this from its own settings screen.
      await overlay.requestPermission();
      if (!await overlay.hasPermission()) {
        return 'Allow "display over other apps" for MumbleWay, then try again.';
      }
    }

    await _bindOverlayCallbacks();

    overlayStatus = null;
    await _rememberOverlayChoice(true);

    // Turning the setting on is not the same as putting a window on screen.
    // With nothing connected there is no call for it to be about, so it stays
    // armed and invisible until one starts. See [_syncOverlayToCalls].
    if (!_anyServerLive) {
      overlayEnabled = false;
      notifyListeners();
      return null;
    }

    final error = await overlay.show();
    overlayEnabled = error == null;
    notifyListeners();
    _lastOverlaySignature = '';
    _pushOverlay();
    return error;
  }

  bool get _anyServerLive => runtimes.values.any((r) => r.isLive);

  /// Whether the engine is holding a conversation, or chasing one.
  ///
  /// Wider than [_anyServerLive] on purpose. A session being dialled or fought
  /// back through a reconnect needs the processor exactly as much as a
  /// connected one — more, since it is doing the work — and it is precisely
  /// during a reconnect, with the phone in a pocket and the screen off, that
  /// letting the device suspend turns a recoverable drop into a lost call.
  bool get _callInProgress => runtimes.values.any((r) => r.isLive || r.isBusy);

  /// Whether anything said right now would actually reach somebody.
  ///
  /// Stricter than [_callInProgress], which counts a reconnect as a call worth
  /// staying awake for. Nothing leaves the phone during a reconnect, so for the
  /// question "did that go out" only a live session counts.
  bool get anyLive => runtimes.values.any((r) => r.isLive);

  bool? _lastCallActive;

  /// Tells the platform whether there is a call worth staying awake for.
  ///
  /// Only on transitions. This is reached from [_pushOverlay], which runs on
  /// every roster and level update, and a method channel hop ten times a
  /// second to repeat an unchanged answer would be its own small drain.
  void _syncKeepAliveToCalls() {
    final active = _callInProgress;
    if (active == _lastCallActive) return;
    _lastCallActive = active;
    unawaited(PowerBridge.instance.setCallActive(active));
  }

  /// Guards the show/hide calls below. [_pushOverlay] runs on every roster and
  /// level update — ten times a second during a call — and each transition
  /// must be requested once rather than on every frame until it completes.
  bool _overlayBusy = false;

  /// Keeps the floating window following the call rather than the app.
  ///
  /// The window's whole purpose is to keep a conversation reachable while the
  /// rider is looking at something else. With nothing connected there is no
  /// conversation, and what is left is a control panel for a call that is not
  /// happening — sitting over the map, on a motorcycle, where it is least
  /// welcome and hardest to dismiss.
  ///
  /// So it is driven by whether any server is live, not by the setting alone.
  /// The setting still decides whether it may appear at all; this decides
  /// when. It arms itself again by itself the moment a server connects, which
  /// is why turning it off here does not touch the stored preference.
  /// Notes that a call is open, the first time anything goes live.
  ///
  /// **It does not close one.** A link that drops on a bad stretch of road is
  /// not the end of a call — the app is already chasing it, the rider has not
  /// decided anything, and the conversation resumes when the signal does.
  /// Counting that as a completed call would count one ride through patchy
  /// coverage as four or five of them, and would let the review card appear
  /// during the very ride it is meant to stay out of.
  ///
  /// A call ends when the rider ends it, or when the app stops. Nothing else.
  /// See [_endCallIfOver] and [_prefsCallOpenSince].
  void _syncUseCounter() {
    if (!_anyServerLive || _callStartedAt != null) return;
    final now = DateTime.now();
    _callStartedAt = now;
    unawaited(
      SharedPreferences.getInstance().then(
        (prefs) =>
            prefs.setInt(_prefsCallOpenSince, now.millisecondsSinceEpoch),
      ),
    );
  }

  /// Counts the call, if the rider has just put down the last connection.
  ///
  /// Called after a deliberate disconnect and nowhere else, so a drop the app
  /// is still fighting cannot reach it. Checks *every* server rather than the
  /// one just closed: on two servers at once, hanging up one is not the end of
  /// the conversation.
  Future<void> _endCallIfOver() async {
    if (_callStartedAt == null) return;
    if (_anyServerLive || _callInProgress) return;

    final ran = DateTime.now().difference(_callStartedAt!);
    _callStartedAt = null;
    final prefs = await SharedPreferences.getInstance();
    await prefs.remove(_prefsCallOpenSince);
    if (_reviewDone || ran < _callCounts) return;

    _callsSinceAsk += 1;
    await prefs.setInt(_prefsCalls, _callsSinceAsk);
    // The card is on the home screen, which is already listening.
    notifyListeners();
  }

  /// Counts a call the last run had open when the process stopped.
  ///
  /// The rider closed the app, or the system took it — either way the call is
  /// over and it is over because of them, which is the rule. The length comes
  /// from the marker's own timestamp, so a call that ran twenty seconds before
  /// the app was swiped away still does not count.
  void _countCallInterruptedByClosing(SharedPreferences prefs) {
    final since = prefs.getInt(_prefsCallOpenSince);
    if (since == null) return;
    unawaited(prefs.remove(_prefsCallOpenSince));
    if (_reviewDone) return;
    final ran = DateTime.now().difference(
      DateTime.fromMillisecondsSinceEpoch(since),
    );
    // Measured to *now* rather than to when the app actually stopped, which
    // nothing recorded. It can only overstate, and only for a call that was
    // short and a gap before restarting that was long.
    if (ran < _callCounts) return;
    _callsSinceAsk += 1;
    unawaited(prefs.setInt(_prefsCalls, _callsSinceAsk));
  }

  /// Reads the review counters and records that this is another launch.
  ///
  /// Separate from `_loadSettings` because that one reaches across to the Rust
  /// engine on its way through, and these three numbers have nothing to do
  /// with audio — which is what lets a test exercise the rule without an
  /// engine to start.
  void _loadReviewCounters(SharedPreferences prefs) {
    _reviewDone = prefs.getBool(_prefsReviewDone) ?? false;
    _callsSinceAsk = prefs.getInt(_prefsCalls) ?? 0;
    // Counted here rather than at first frame: this runs once per start of the
    // process, which is what a launch is. Written back immediately, because a
    // count kept only in memory is a count that never survives the thing it is
    // measuring.
    _launchesSinceAsk = (prefs.getInt(_prefsLaunches) ?? 0) + 1;
    if (!_reviewDone) {
      // The caller is synchronous and the write is not worth waiting for: if
      // the process dies before it lands, one launch goes uncounted.
      unawaited(prefs.setInt(_prefsLaunches, _launchesSinceAsk));
    }
    _countCallInterruptedByClosing(prefs);
  }

  /// Reads just those counters, for a test with no engine behind it.
  @visibleForTesting
  Future<void> debugLoadForTesting() async {
    _loadReviewCounters(await SharedPreferences.getInstance());
  }

  /// Adds completed calls without having to hold one for a minute each.
  @visibleForTesting
  void debugAddCallsForTesting(int n) {
    _callsSinceAsk += n;
    notifyListeners();
  }

  /// "Not now". Both counters go back to zero and the later, longer thresholds
  /// apply from here on.
  Future<void> dismissReviewRequest() async {
    _askedBefore = true;
    _launchesSinceAsk = 0;
    _callsSinceAsk = 0;
    notifyListeners();
    final prefs = await SharedPreferences.getInstance();
    await prefs.setInt(_prefsLaunches, 0);
    await prefs.setInt(_prefsCalls, 0);
  }

  /// "Rate it": opens this platform's own listing and never asks again.
  ///
  /// Marked done before the store opens rather than after. Whether the rider
  /// then writes anything is not knowable from here — no store reports it —
  /// and an app that keeps asking because it cannot tell is the failure mode
  /// worth avoiding. Having been taken to the page is enough.
  Future<Uri?> openStoreForReview() async {
    _reviewDone = true;
    notifyListeners();
    final prefs = await SharedPreferences.getInstance();
    await prefs.setBool(_prefsReviewDone, true);
    return StoreLinks.review();
  }

  /// Puts the floating window back at launch, asking for its permission at
  /// most once in the app's life.
  ///
  /// Android grants "display over other apps" only on its own settings page,
  /// so asking means throwing the rider out of the app. Doing that on every
  /// launch until they gave in was the single most complained-about thing in
  /// the app: a rider who does not want the window was sent to Settings each
  /// time they opened it. So launch asks once (and only once a server is
  /// saved, so first-run onboarding is never hijacked); after that, a missing
  /// permission just leaves the window off, and the switch in Settings —
  /// which calls [enableOverlay] directly — is where it gets asked for again.
  ///
  /// Callbacks and phrases are wired up unconditionally whenever the platform
  /// supports an overlay, so granting the permission later in system settings
  /// still produces working window controls without needing another restart.
  Future<void> _restoreOverlay() async {
    if (!overlay.isSupported) return;
    await _bindOverlayCallbacks();
    final prefs = await SharedPreferences.getInstance();
    if (!await mayAskForOverlayAtLaunch(
      prefs,
      overlay.hasPermission,
      hasServers: servers.isNotEmpty,
    )) {
      return;
    }
    await enableOverlay();
  }

  /// Exposes [_restoreOverlay] for tests without a live audio engine.
  @visibleForTesting
  Future<void> restoreOverlayForTesting() => _restoreOverlay();

  /// Whether this launch may go on to [enableOverlay], which opens the
  /// system settings page when the permission is missing.
  ///
  /// Requires [hasServers] so a brand-new rider is not thrown out into system
  /// settings before seeing the home screen or adding any server (without
  /// spending the one-time prompt). True when [hasServers] holds and the
  /// permission is already there, since nothing is asked then; otherwise true
  /// only the first time, and the asking is recorded before it happens: a
  /// launch that dies on the settings page must not ask again.
  @visibleForTesting
  static Future<bool> mayAskForOverlayAtLaunch(
    SharedPreferences prefs,
    Future<bool> Function() hasPermission, {
    bool hasServers = true,
  }) async {
    if (!hasServers) return false;
    if (await hasPermission()) return true;
    if (prefs.getBool(_prefsOverlayAsked) ?? false) return false;
    await prefs.setBool(_prefsOverlayAsked, true);
    return true;
  }

  void _syncOverlayToCalls() {
    if (!_wantOverlay || !overlay.isSupported || _overlayBusy) return;
    final wanted = _anyServerLive;
    if (wanted == overlayEnabled) return;

    _overlayBusy = true;
    unawaited(() async {
      try {
        if (wanted) {
          final error = await overlay.show();
          overlayEnabled = error == null;
          _lastOverlaySignature = '';
        } else {
          await overlay.hide();
          overlayEnabled = false;
        }
      } catch (_) {
        // A window that will not open is reported through onStatus already;
        // failing here must not stop the call state being pushed.
      } finally {
        _overlayBusy = false;
      }
      notifyListeners();
    }());
  }

  /// Why the floating window did not appear, or null.
  ///
  /// Separate from the error [enableOverlay] returns, because the interesting
  /// failures happen after it has already reported success — the window is
  /// requested, the system declines, and nothing was ever going to be thrown.
  String? overlayStatus;

  /// What the user asked for, as opposed to what is currently showing.
  ///
  /// The two differ while the window is closed but the setting is still on,
  /// which is the normal state whenever the app is in the foreground.
  bool _wantOverlay = true;

  /// Whether the rider wants the floating call window when a call is live.
  bool get wantOverlay => _wantOverlay;

  Future<void> _rememberOverlayChoice(bool want) async {
    _wantOverlay = want;
    final prefs = await SharedPreferences.getInstance();
    await prefs.setBool(_prefsFloatingWindow, want);
  }

  Future<void> disableOverlay() async {
    await _rememberOverlayChoice(false);
    overlayStatus = null;
    await overlay.hide();
    overlayEnabled = false;
    notifyListeners();
  }

  /// Leaves every connected server. The floating window's hang-up is not tied
  /// to one slot, because from the window there is no way to say which.
  Future<void> hangupAll() async {
    for (final server in servers.toList()) {
      if (runtimeFor(server.id).isLive) {
        await disconnect(server.id);
      }
    }
  }

  /// Pushes the call state onto the floating window, skipping the call when
  /// nothing visible has changed — this runs on every roster update.
  void _pushOverlay() {
    // Both before the early return: the window has to be taken down when the
    // last server drops, and at that moment overlayEnabled is still true —
    // and the wake lock has to be released whether or not there was ever a
    // window, which for a rider who turned the island off there was not.
    _syncOverlayToCalls();
    _syncKeepAliveToCalls();
    _syncAudioToUse();
    _syncUseCounter();
    if (!overlayEnabled) return;
    final names = allSpeakingNames;
    final speakers = [
      for (final rt in runtimes.values)
        if (rt.isLive)
          for (final u in rt.channelPeers)
            if (rt.speakerLevels[u.session] case final db?)
              (
                name: u.name,
                levelDb: db,
                note: u.comment,
                avatar: _overlayAvatarKey(rt, u.session),
              ),
    ];
    _sendOverlayAvatars();
    final connectedCount = runtimes.values.where((r) => r.isLive).length;
    final reconnectingCount = runtimes.values
        .where((r) => r.status == ConnStatus.reconnecting || r.isBusy)
        .length;
    final failedCount = runtimes.values
        .where((r) => r.status == ConnStatus.failed)
        .length;
    final connected = connectedCount > 0;

    final l = _strings;
    // Assembled here rather than in the drawing code, because a sentence with
    // a number in it has to agree with itself, and the rules for that belong
    // with the language.
    final String connectionText;
    final int connectionLevel;
    if (reconnectingCount > 0) {
      connectionLevel = 2;
      connectionText = connectedCount > 0
          ? l.pipUpAndReconnecting(connectedCount, reconnectingCount)
          : l.pipReconnecting;
    } else if (connectedCount > 0) {
      connectionLevel = 1;
      connectionText = connectedCount == 1
          ? l.pipConnected
          : l.pipConnectedCount(connectedCount);
    } else if (failedCount > 0) {
      connectionLevel = 3;
      connectionText = l.pipNoConnection;
    } else {
      connectionLevel = 0;
      connectionText = l.pipNotConnected;
    }

    // Spelled out rather than taken from the enum's index: the Rust order is
    // voice-activity, push-to-talk, continuous, so an index would tell the
    // window that push-to-talk was hands-free and hand it the opposite
    // behaviour of the one chosen.
    final micModeCode = switch (micMode) {
      MicMode.pushToTalk => 0,
      MicMode.voiceActivity => 1,
      MicMode.continuous => 2,
    };

    // Whether the microphone is actually open, by whatever route. In the
    // hands-free modes nobody is holding anything and it opens anyway, so the
    // on-air light cannot be driven from the talk button.
    final live = isOnAir;
    // How many other people are within earshot, across every server at once.
    //
    // Silence on the right half is ambiguous: nobody is talking, but the rider
    // cannot tell whether that means the channel is quiet or that they are on
    // their own — and those call for quite different reactions at 100 km/h.
    // Summed across servers because from the rider's side it is one
    // conversation, however many connections carry it.
    final otherCount = connected
        ? runtimes.values
              .where((r) => r.isLive)
              .fold(0, (sum, r) => sum + r.channelPeers.length)
        : 0;
    final othersOnline = !connected
        ? ''
        : otherCount > 0
        ? l.pipOthersOnline(otherCount)
        : l.pipNobodyElse;

    // The level arrives ten times a second and never repeats exactly, so it is
    // rounded to whole decibels before being compared. Without that the
    // signature always differs and the check stops filtering anything.
    final signature =
        '${speakers.map((s) => '${s.name}:${s.levelDb.round()}:${s.note}:${s.avatar}').join(',')}'
        '|$connectionText|$othersOnline|$_transmitting|$live|$micModeCode|$connectedCount|$reconnectingCount|$failedCount|$_muted'
        '|$_deafened|$_speaking|${_inputLevelDb.round()}'
        '|${_thresholdDb.round()}|${_noiseFloorDb.round()}';
    if (signature == _lastOverlaySignature) return;
    _lastOverlaySignature = signature;
    unawaited(
      overlay.update(
        names: names,
        speakers: speakers,
        transmitting: _transmitting,
        micMode: micModeCode,
        live: live,
        connected: connected,
        connectionText: connectionText,
        connectionLevel: connectionLevel,
        moreSpeakers: speakers.length > 4
            ? l.pipMoreSpeakers(speakers.length - 4)
            : '',
        othersOnline: othersOnline,
        connectedCount: connectedCount,
        reconnectingCount: reconnectingCount,
        failedCount: failedCount,
        muted: _muted,
        deafened: _deafened,
        levelDb: _inputLevelDb,
        thresholdDb: _thresholdDb,
        noiseFloorDb: _noiseFloorDb,
        speaking: _speaking,
      ),
    );
  }

  /// Whether the diagnostics panel is showing.
  ///
  /// Deliberately not persisted: it is a thing you open while chasing a
  /// problem, not a preference, and finding it still up next launch would be
  /// a small puzzle every time.
  bool diagnosticsOpen = false;

  void toggleDiagnostics() {
    diagnosticsOpen = !diagnosticsOpen;
    notifyListeners();
  }

  /// Sounds a cue for anyone who has joined or left our channel.
  ///
  /// Compared here rather than in the core because this is the only place that
  /// knows which channel we are in and who was in it a moment ago; the server
  /// sends a whole roster and leaves the difference to the reader.
  void _announceChannelChanges(ServerRuntime rt) {
    final channel = rt.currentChannelId;
    if (channel == null) {
      // Not in a channel yet; nothing to compare against.
      rt.knownPeers = null;
      rt.knownPeersChannel = null;
      return;
    }

    // Only compare against a roster that includes us. The server sends state
    // for individual users as well as whole rosters, and both arrive as the
    // same event — so a partial one replaced the list with a single person,
    // making everybody else appear to leave and then arrive again a moment
    // later. With three devices on one server that produced a cue every few
    // seconds, which is the opposite of the point.
    if (!rt.users.any((u) => u.session == rt.selfSession)) return;

    final now = rt.channelPeers.map((u) => u.session).toSet();
    final before = rt.knownPeersChannel == channel ? rt.knownPeers : null;
    rt.knownPeers = now;
    rt.knownPeersChannel = channel;
    if (before == null) return;

    // And never more than one cue a second, whatever the rosters say. A cue
    // that can repeat is a cue that can become a metronome, and a rider cannot
    // reach the phone to stop it.
    final now_ = DateTime.now();
    if (rt.lastCueAt != null &&
        now_.difference(rt.lastCueAt!) < const Duration(seconds: 1)) {
      return;
    }
    rt.lastCueAt = now_;

    // One cue per event, not per person: three people leaving at once is one
    // thing happening, and three overlapping tones is just a noise.
    if (now.difference(before).isNotEmpty) {
      playParticipantCue(joined: true);
    }
    if (before.difference(now).isNotEmpty) {
      playParticipantCue(joined: false);
    }
  }

  void toggleMute() => _applyMute(!_muted);

  /// The one way the microphone's mute changes, whoever asked.
  ///
  /// **Also told to every server, as Mumble's `self_mute`.** It never used to
  /// be: the mute was ours alone and the channel simply heard nothing, which
  /// left the other riders unable to tell a muted rider from a silent one —
  /// and left a MumbleWay rider unable to offer "Unmute on server" to somebody
  /// who muted themselves and forgot, because nothing said they had.
  void _applyMute(bool muted) {
    _muted = muted;
    _publishMute();
  }

  /// Pushes [effectivelyMuted] to the engine and to every live server.
  ///
  /// Called by the mute control *and* by a capture transition, because both
  /// change the same visible fact. Sending `_muted` alone left a rider in the
  /// listening state advertised as unmuted while unable to transmit.
  void _publishMute() {
    final muted = effectivelyMuted;
    try {
      setMicrophoneMuted(muted: muted);
    } catch (_) {}
    for (final entry in runtimes.entries) {
      if (entry.value.isLive) _mirrorSelfMute(entry.key, muted);
    }
    _pushOverlay();
    notifyListeners();
  }

  /// Best-effort, and deliberately so: the server is being told what the
  /// microphone is doing, not asked for permission. A server that has gone
  /// away is told again when it comes back; see the `AppEvent_Status` case.
  void _mirrorSelfMute(String serverId, bool muted) {
    try {
      unawaited(
        setSelfMute(serverId: serverId, muted: muted).catchError((_) {}),
      );
    } catch (_) {}
  }

  void toggleDeafen() => _applyDeafen(!_deafened);

  /// The one way hearing is turned off, whoever asked.
  ///
  /// **Also told to every server, as Mumble's `self_deaf`.** Deafening is
  /// local — the decoder stops and the speaker goes quiet — so without telling
  /// anybody, the channel carries on talking to somebody who cannot hear a
  /// word of it. That is the one thing worth saying about a rider who is not
  /// listening, and the roster has a glyph for it.
  void _applyDeafen(bool deafened) {
    _deafened = deafened;
    try {
      setDeafened(deafened: deafened);
    } catch (_) {}
    for (final entry in runtimes.entries) {
      if (entry.value.isLive) _mirrorSelfDeaf(entry.key, deafened);
    }
    // **Deafening mutes, because the server does it anyway.** Sending only
    // `self_deaf` and watching from another client, Murmur reports the rider
    // back as `self_mute` too — measured against 1.5.915 rather than read off
    // a document. Leaving our own microphone open on screen would be showing a
    // rider a microphone the server has already closed, and the first they
    // would hear of it is nobody answering.
    //
    // Their own mute is remembered and handed back when they listen again, so
    // deafening for a minute does not quietly unmute somebody who was muted
    // before it.
    if (deafened) {
      _muteBeforeDeafen = _muted;
      if (!_muted) _applyMute(true);
    } else if (!_muteBeforeDeafen && _muted) {
      _applyMute(false);
    }
    _pushOverlay();
    notifyListeners();
  }

  /// Whether the microphone was already closed when hearing was turned off.
  bool _muteBeforeDeafen = false;

  /// Best-effort, like the mute: the server is being told, not asked.
  void _mirrorSelfDeaf(String serverId, bool deafened) {
    try {
      unawaited(
        setSelfDeaf(serverId: serverId, deaf: deafened).catchError((_) {}),
      );
    } catch (_) {}
  }

  Future<void> updateNoise(NoiseSetting v) async {
    noise = v;
    setNoise(noise: v);
    // The classifier exists to inform `Auto` and has no say under the other
    // four, so it stops running the moment one of them is chosen. Not merely
    // ignored -- stopped, because an inference every two seconds is a real
    // cost and nobody should pay it for an answer that will not be read.
    _syncReliefWatch();
    await _persist();
    notifyListeners();
  }

  Future<void> updateMicMode(MicMode v) async {
    // Refused rather than deferred while connected. The mode is advertised in a
    // connect-time hello, so accepting a change here would leave every remote
    // roster describing something the rider is no longer doing — and the
    // interface disables the control and says so, so this is a guard rather
    // than the explanation.
    if (!canChangeMicMode) return;
    micMode = v;
    setMicMode(mode: v);
    if (v != MicMode.pushToTalk && _transmitting) setTransmit(false);
    // Push-to-talk turns the gesture off by itself, so the detector and the
    // sensors have to follow the mode as well as the switch.
    _syncTapDetection();
    // Takes effect on the next connect, which is exactly what the lock above
    // guarantees is the only time it can matter.
    try {
      await setMicModeHint(mode: _micModeHint);
    } catch (_) {
      // No engine yet; `startEngine` carries the hint when one comes up.
    }
    await _persist();
    notifyListeners();
  }

  /// Turns the offer of pocket mode on or off.
  ///
  /// Shares [canChangeMicMode]'s lock, and for the same reason: it changes what
  /// the hello says. Switching it off while pocket mode is armed disarms it
  /// first, so the microphone cannot be left closed by a setting the rider has
  /// just withdrawn.
  Future<void> updatePocketMode(bool on) async {
    if (!canChangeMicMode) return;
    if (on && micMode == MicMode.pushToTalk) return;
    pocketMode = on;
    if (!on && _pocketActive) {
      await setPocketActive(false);
    }
    _syncTapDetection();
    try {
      await setMicModeHint(mode: _micModeHint);
    } catch (_) {}
    await _persist();
    notifyListeners();
  }

  /// Arms or disarms pocket mode — what the slider does.
  ///
  /// **The two halves of the rider's rule fall out of one fact changing**,
  /// which is the point of reconciling rather than commanding: arming makes
  /// `_captureOnDemand` true with no rider claim behind it, so the reconcile
  /// closes the microphone; disarming makes it false, which `micWanted` reads
  /// as "the microphone is simply on", so the same reconcile opens it. Neither
  /// `startCapture` nor `stopCapture` is called from here, and that is why
  /// they cannot be called in the wrong order or twice.
  Future<void> setPocketActive(bool on) async {
    if (on == _pocketActive) return;
    if (on && !pocketAvailable) return;
    _pocketActive = on;
    // Armed means the rider is not asking for the microphone yet, and
    // disarming must not leave a stale claim that survives into the next arm.
    _riderWantsMic = false;
    _syncTapDetection();
    if (!on) {
      _captureIdle?.cancel();
      _captureIdle = null;
    }
    notifyListeners();
    await _reconcileCapture();
    if (on) {
      // Counts the gesture out, so the first thing a rider learns is what to
      // do rather than that nothing happened.
      try {
        playTapArmedCue(taps: 3);
      } catch (_) {}
      _armCaptureIdle();
    }
    try {
      await setMicModeHint(mode: _micModeHint);
    } catch (_) {}
    notifyListeners();
  }

  /// Remembers that the explanation has been shown.
  Future<void> markPocketTutorialSeen() async {
    if (pocketTutorialSeen) return;
    pocketTutorialSeen = true;
    await _persist();
    notifyListeners();
  }

  /// Keeps the detector and the sensors following the setting.
  ///
  /// The sensors are started for the gesture *or* for a recording, and stopped
  /// only when neither wants them — left running they are a wake-up a few
  /// hundred times a second for the rest of a ride.
  void _syncTapDetection() {
    final want = _captureOnDemand;
    try {
      setTapDetection(enabled: want);
    } catch (_) {
      // No engine yet; `startEngine` is followed by a sync of this.
    }
  }

  /// Whether capture releases itself after a stretch of silence.
  /// Changes how long the silence has to be.
  ///
  /// Re-armed at once, so a rider who shortens it mid-ride is not held by a
  /// timer set to the old figure.
  Future<void> updateCaptureIdleSeconds(int seconds) async {
    captureIdleSeconds = seconds.clamp(10, 300);
    if (_captureIdle != null) _armCaptureIdle();
    await _persist();
    notifyListeners();
  }

  // --- public server directory -------------------------------------------

  /// Fetches the public server directory (around 260 servers).
  ///
  /// Two things this request must get right, both learned the hard way:
  ///
  /// * **`Accept-Encoding: gzip` is mandatory.** The endpoint answers
  ///   `501 Not Implemented` with an empty body to any client that does not
  ///   advertise gzip — which looks exactly like the service being down. Dart's
  ///   `HttpClient` sends it by default, and it is requested explicitly here so
  ///   that stays true if the client is ever swapped out.
  /// * **`version` is required** — without it the endpoint also returns 501.
  ///
  /// [usedFallback] reports whether the network request failed and a small
  /// built-in list was substituted.
  Future<(List<PublicServer>, bool usedFallback)> fetchPublicServers() async {
    // Through the system proxy where one is configured: on a machine behind a
    // proxy the direct route usually fails outright.
    final client = SystemProxy.instance.createClient();
    try {
      final uri = Uri.parse(
        'https://publist.mumble.info/v1/list?version=1.5.735',
      );
      final res = await client
          .get(uri, headers: {'Accept-Encoding': 'gzip', 'Accept': '*/*'})
          .timeout(const Duration(seconds: 20));

      if (res.statusCode == 200 && res.body.contains('<server')) {
        final parsed = parsePublicList(res.body);
        if (parsed.isNotEmpty) return (parsed, false);
      }
    } catch (_) {
      // Network trouble; fall through to the built-in list.
    } finally {
      client.close();
    }
    return (_knownPublicServers, true);
  }

  // --- proxy --------------------------------------------------------------

  /// Whether outbound HTTP goes through the OS proxy. On by default.
  bool get proxyEnabled => SystemProxy.instance.enabled;

  /// Human-readable description of what is currently in effect.
  /// English, for logs and the engine log view. Not for the interface — see
  /// [proxyConfig], which lets the caller build a translated line instead.
  String get proxyDescription => SystemProxy.instance.config.description;

  /// The resolved configuration, so a screen can describe it in the rider's
  /// language. `ProxyConfig.description` is a plain service class with no
  /// `BuildContext`, so its four strings were English wherever they were shown
  /// — which on the settings screen was under the proxy switch, in Russian.
  ProxyConfig get proxyConfig => SystemProxy.instance.config;

  Future<void> setProxyEnabled(bool on) async {
    SystemProxy.instance.enabled = on;
    await SystemProxy.instance.refresh();
    final prefs = await SharedPreferences.getInstance();
    await prefs.setBool(_prefsProxyEnabled, on);
    notifyListeners();
  }

  Future<void> setManualProxy(String? hostPort) async {
    SystemProxy.instance.manualProxy = hostPort;
    await SystemProxy.instance.refresh();
    final prefs = await SharedPreferences.getInstance();
    if (hostPort == null || hostPort.trim().isEmpty) {
      await prefs.remove(_prefsProxyManual);
    } else {
      await prefs.setString(_prefsProxyManual, hostPort.trim());
    }
    notifyListeners();
  }

  String? get manualProxy => SystemProxy.instance.manualProxy;

  /// Parses the directory's XML without pulling in an XML package: the schema
  /// is a flat list of self-closing `<server .../>` elements.
  @visibleForTesting
  static List<PublicServer> parsePublicList(String xml) {
    final out = <PublicServer>[];
    final re = RegExp(r'<server\b([^>]*)/?>', caseSensitive: false);
    final attr = RegExp('([a-zA-Z_]+)\\s*=\\s*"([^"]*)"');

    for (final m in re.allMatches(xml)) {
      final attrs = <String, String>{};
      for (final a in attr.allMatches(m.group(1) ?? '')) {
        // Decoded here rather than at the point of display, so every attribute
        // is unescaped exactly once no matter which of them gets used later.
        attrs[a.group(1)!.toLowerCase()] = _unescapeXml(a.group(2)!);
      }
      final host = attrs['ip'] ?? '';
      final port = int.tryParse(attrs['port'] ?? '') ?? 64738;
      if (host.isEmpty) continue;
      out.add(
        PublicServer(
          name: attrs['name'] ?? host,
          host: host,
          port: port,
          country: attrs['country'] ?? '',
        ),
      );
    }
    return out;
  }

  static final RegExp _xmlEntity = RegExp(
    r'&(?:#(\d+)|#[xX]([0-9a-fA-F]+)|(amp|lt|gt|quot|apos));',
  );

  static const Map<String, String> _namedEntities = {
    'amp': '&',
    'lt': '<',
    'gt': '>',
    'quot': '"',
    'apos': "'",
  };

  /// Decodes the character references an XML attribute value can hold.
  ///
  /// The directory is XML, so a server called `Dordogne & Suisse` arrives as
  /// `Dordogne &amp; Suisse` — correctly encoded, and displayed verbatim by
  /// anything that forgets to decode it.
  ///
  /// One pass over the string, not a chain of `replaceAll` calls. Decoding
  /// `&amp;` first and the others afterwards would turn the literal text
  /// `&amp;lt;` into `<`, which is a different name than the one the server
  /// published. A single pass cannot rewrite its own output, so the ordering
  /// problem does not arise.
  static String _unescapeXml(String value) {
    if (!value.contains('&')) return value;
    return value.replaceAllMapped(_xmlEntity, (m) {
      final named = m[3];
      if (named != null) return _namedEntities[named]!;

      final digits = m[1] ?? m[2]!;
      final code = int.tryParse(digits, radix: m[1] != null ? 10 : 16);
      // Unrepresentable, or half a surrogate pair: leave the reference as
      // written. One malformed name should cost that name its ampersands, not
      // throw and take the whole directory listing down with it.
      if (code == null ||
          code < 0x20 ||
          code > 0x10FFFF ||
          (code >= 0xD800 && code <= 0xDFFF)) {
        return m[0]!;
      }
      return String.fromCharCode(code);
    });
  }

  static const List<PublicServer> _knownPublicServers = [
    PublicServer(
      name: 'Mumble.info (official test)',
      host: 'mumble.info',
      port: 64738,
    ),
    PublicServer(name: 'GetMumble EU', host: 'eu.getmumble.com', port: 64738),
    PublicServer(name: 'GetMumble US', host: 'us.getmumble.com', port: 64738),
  ];

  // --- event handling ---------------------------------------------------

  /// Applies one event from the engine.
  ///
  /// Exposed for tests because which events notify whom is a decision that has
  /// to keep holding: routing a level report through the main notifier costs
  /// nothing visible and rebuilds the whole interface twenty times a second.
  @visibleForTesting
  void onEvent(AppEvent event) {
    switch (event) {
      // **The gesture, heard rather than felt.**
      //
      // Detected in the engine from whichever microphone is open — the
      // helmet's while capturing, the phone's own while listening — and
      // reported as an event because nothing on this side is driving the
      // audio thread that heard it. The accelerometer path still fills the
      // recorder's motion track and no longer decides anything.
      case AppEvent_TapGesture():
        // **Not while a transition is in flight.** The state is already
        // moving, and a gesture landing in the middle of it acts on what is
        // about to be false — and the artefacts that produce a false gesture
        // arrive precisely then, because opening or rebuilding a stream is
        // what makes them. The detector's own settling window is the other
        // half of this; see `SETTLE_MS` in `tap_phone.rs`.
        if (_captureOnDemand && !_captureChanging) unawaited(toggleCapture());

      case AppEvent_Status(:final field0):
        final rt = runtimeFor(field0.serverId);
        final wasLive = rt.isLive;
        rt
          ..status = field0.status
          ..detail = field0.detail
          ..attempt = field0.attempt
          ..retryInMs = field0.retryInMs.toInt();
        // The core reports the wait once, when it starts. Turning it into a
        // deadline is what lets the UI count down instead of showing the same
        // number until the next event arrives.
        rt.retryDeadline = field0.retryInMs > BigInt.zero
            ? DateTime.now().add(Duration(milliseconds: rt.retryInMs))
            : null;
        // A fresh session starts unmuted as far as the server knows, and with
        // no note. Both are ours to re-assert, and for the same reason: the
        // rider set them, and a dropped link did not unset them. Only the
        // muted case needs saying; unmuted is what a new session already is.
        if (!wasLive && rt.isLive) {
          if (_muted) _mirrorSelfMute(field0.serverId, true);
          if (_deafened) _mirrorSelfDeaf(field0.serverId, true);
          _restoreNote(field0.serverId);
          _restoreAvatar(field0.serverId);
        }
      case AppEvent_Rights(:final serverId, :final rights):
        runtimeFor(serverId).rights = rights;
      case AppEvent_ChannelRights(:final serverId, :final channels):
        // The whole set each time, so a server saying "forget everything I
        // told you" is honoured by replacement rather than by bookkeeping.
        runtimeFor(serverId).channelRights = {
          for (final c in channels) c.channelId: c.rights,
        };
        // **Coalesced, because these arrive in a burst.** Opening the channel
        // panel asks about every channel it draws, and each answer is its own
        // message: on a fifty-channel server that is fifty replies in a moment,
        // and a rebuild each would be most of a second of jank. Nothing waits
        // on it — an unanswered row already shows its menu — so collapsing a
        // burst into one rebuild costs nothing visible.
        _channelRightsSettle?.cancel();
        _channelRightsSettle = Timer(const Duration(milliseconds: 120), () {
          _channelRightsSettle = null;
          notifyListeners();
        });
      case AppEvent_ServerSuggests(
        :final serverId,
        :final pushToTalk,
        :final positional,
      ):
        // Only push-to-talk is actionable, and only when the rider is not
        // already using it. Positional audio this app does not do at all, so
        // saying so once is the whole of what can honestly be offered.
        final asks = <String>[
          if (pushToTalk == true && micMode != MicMode.pushToTalk) 'ptt',
          if (positional == true) 'positional',
        ];
        for (final ask in asks) {
          if (_suggestedAlready.add('$serverId/$ask')) _suggestions.add(ask);
        }
      case AppEvent_Bans(:final serverId, :final bans):
        runtimeFor(serverId).bans = bans;
      case AppEvent_Registered(:final serverId, :final users):
        final rt = runtimeFor(serverId);
        rt.registered = users;
        // The names arrive here as well, and an access list needs them.
        for (final u in users) {
          rt.userNames[u.userId] = u.name;
        }
      case AppEvent_Listening(:final serverId, :final channels):
        runtimeFor(serverId).listening = channels;
      case AppEvent_Acl(:final serverId, :final acl):
        final rt = runtimeFor(serverId);
        rt.acls[acl.channelId] = acl;
        // Rules name people by number. Ask who they are, once per batch of
        // numbers nobody has a name for yet.
        // Groups name them by number too — their members, the ones a parent
        // handed down, and the ones this channel takes back out — and a chip
        // reading "#7" is a rider nobody can identify.
        final unknown = <int>{
          for (final r in acl.rules)
            if (r.userId case final id?)
              if (!rt.userNames.containsKey(id)) id,
          for (final g in acl.groups)
            for (final id in [...g.add, ...g.remove, ...g.inheritedMembers])
              if (!rt.userNames.containsKey(id)) id,
        };
        if (unknown.isNotEmpty) {
          try {
            unawaited(
              queryUserNames(
                serverId: serverId,
                ids: Uint32List.fromList(unknown.toList()),
              ).catchError((_) {}),
            );
          } catch (_) {}
        }
      case AppEvent_UserNames(:final serverId, :final names):
        final rt = runtimeFor(serverId);
        for (final n in names) {
          rt.userNames[n.userId] = n.name;
        }
      case AppEvent_UserDetails(:final serverId, :final details):
        runtimeFor(serverId).userDetails[details.session] = details;
      case AppEvent_ContextActions(:final serverId, :final actions):
        runtimeFor(serverId).contextActions = actions;
      case AppEvent_Limits(
        :final serverId,
        :final messageLength,
        :final imageMessageLength,
      ):
        runtimeFor(serverId)
          ..messageLengthLimit = messageLength
          ..imageLengthLimit = imageMessageLength;
      case AppEvent_Suppressed(:final serverId, :final suppressed):
        runtimeFor(serverId).suppressed = suppressed;
        // Said out loud as well as shown: the cue has played, and this is the
        // sentence that explains it. Repeated per server rather than once per
        // run — being unable to speak is not a thing to mention once.
        _suppressions.add(suppressed);
      case AppEvent_Bandwidth(
        :final serverId,
        :final capBps,
        :final bitrateBps,
        :final capped,
        :final belowFloor,
      ):
        runtimeFor(serverId).bandwidthCapBps = capBps;
        audioBitrateBps = bitrateBps;
        audioCapped = capped;
        audioBelowFloor = belowFloor;
        // Told once per server: a rider whose quality has been reduced by
        // somebody else's setting should know, and a rider whose allowance
        // cannot carry voice at all needs to know. An allowance we fit inside
        // is not news and says nothing.
        if (capped) {
          final kind = belowFloor ? 'bitrate-floor' : 'bitrate';
          if (_suggestedAlready.add('$serverId/$kind')) _suggestions.add(kind);
        }
      case AppEvent_Avatar(:final serverId, :final session, :final image):
        final rt = runtimeFor(serverId);
        if (image.isEmpty) {
          rt.avatars.remove(session);
        } else {
          rt.avatars[session] = image;
        }
      case AppEvent_Users(:final serverId, :final users):
        final rt = runtimeFor(serverId);
        rt.users = users;
        _announceChannelChanges(rt);
        _rememberChannel(serverId, rt);
      case AppEvent_Channels(:final serverId, :final channels):
        final rt = runtimeFor(serverId);
        rt.channels = channels;
        // The roster may have said which channel we are in before the channel
        // list arrived to give it a name, and a name is what survives a
        // reconnect.
        _rememberChannel(serverId, rt);
      case AppEvent_SelfSession(:final serverId, :final session):
        runtimeFor(serverId).selfSession = session;
      case AppEvent_Text(:final serverId, :final from, :final message):
        final rt = runtimeFor(serverId);
        rt.messages.add('$from: $message');
        if (rt.messages.length > 200) rt.messages.removeAt(0);
      case AppEvent_Stats(:final field0):
        final rt = runtimeFor(field0.serverId);
        rt
          ..tcpPingMs = field0.tcpPingMs
          ..udpPingMs = field0.udpPingMs
          ..transport = field0.transport;
      case AppEvent_InputLevel(
        :final levelDb,
        :final speaking,
        :final thresholdDb,
        :final noiseFloorDb,
      ):
        // Paced exactly like every other meter, so the microphone and the
        // participants fade at the same rate rather than one snapping while
        // the others slide.
        _inputLevelDb = VoiceMeter.follow(_inputLevelDb, levelDb);
        _speaking = speaking;
        // The cooldown's whole input. Ten times a second, for as long as the
        // microphone is open; see [_voiceSinceTick].
        if (speaking) _voiceSinceTick = true;
        _thresholdDb = thresholdDb;
        _noiseFloorDb = noiseFloorDb;
        // Returns rather than falling through to [notifyListeners]: see
        // [meters]. Nothing outside a meter has changed, and this arrives ten
        // times a second for as long as the microphone is open.
        _meters.moved();
        _pushOverlay();
        return;
      case AppEvent_SpeakerLevels(:final levels):
        final reported = <String, Set<int>>{};
        for (final entry in levels) {
          runtimeFor(
            entry.serverId,
          ).noteSpeakerLevel(entry.session, entry.levelDb);
          (reported[entry.serverId] ??= <int>{}).add(entry.session);
        }
        // A speaker who stops is reaped from the mixer and simply stops being
        // reported, so without this their meter freezes at whatever it last
        // showed — a full bar for someone who went quiet a minute ago.
        for (final entry in runtimes.entries) {
          entry.value.decayUnreported(reported[entry.key] ?? const <int>{});
        }
        _meters.moved();
        _pushOverlay();
        return;
      case AppEvent_Moderated(:final muted, :final deafened, :final by):
        // The cue already played in the core; this is the visible half.
        final what = deafened != null
            ? (deafened ? 'deafened you' : 'undeafened you')
            : (muted == true ? 'muted you' : 'unmuted you');
        lastModerationMessage = '$by $what';
      case AppEvent_RemoteMuted(:final serverId, :final muted, :final by):
        // The core has already changed the microphone and played the cue;
        // this catches the interface up, and tells every server, so the
        // button reads true and the rider can undo it the way they would
        // undo their own.
        _applyMute(muted);
        _remoteMutes.add(
          RemoteMuteNotice(serverId: serverId, muted: muted, by: by),
        );
        return;
      case AppEvent_Certificate(
        :final serverId,
        :final fingerprint,
        :final changed,
      ):
        final rt = runtimeFor(serverId);
        rt
          ..pendingFingerprint = fingerprint
          ..certificateChanged = changed;
        if (!changed) {
          final i = servers.indexWhere((s) => s.id == serverId);
          if (i >= 0 && servers[i].certFingerprint == null) {
            servers[i] = servers[i]
                .copyWith(certFingerprint: fingerprint)
                .stamped();
            unawaited(_persist());
          }
        }
      case AppEvent_Refused(:final serverId, :final reason, :final kind):
        // Straight out again, without touching the roster or the chat log --
        // nothing here changed, which is the whole point of a refusal.
        _refusals.add(
          ServerRefusal(serverId: serverId, reason: reason, kind: kind),
        );
        return;
      case AppEvent_Welcome(:final serverId, :final text):
        runtimeFor(serverId).welcome = text;
      case AppEvent_Log(:final entries):
        // Its own notifier, so a burst of log lines does not rebuild the whole
        // app: only the panel drawing them is listening.
        EngineLog.instance.add(entries);
        return;
    }
    notifyListeners();
    // Keep the island's speaker list in step with the roster.
    _pushOverlay();
  }

  @override
  void dispose() {
    // Before anything else: this flushes and closes the recording. A file left
    // open by a process going away is a truncated file, and the rider finds out
    // when they try to share it.
    endDiagnosticRecording();
    _syncTimer?.cancel();
    _pingTimer?.cancel();
    _reliefTimer?.cancel();
    _probeTimer?.cancel();
    _channelRightsSettle?.cancel();
    _audioRelease?.cancel();
    _lifecycle?.dispose();
    _events?.cancel();
    _meters.dispose();
    _remoteMutes.close();
    _suggestions.close();
    _suppressions.close();
    super.dispose();
  }
}

/// Makes [AppState] available to the widget tree.
class AppStateScope extends InheritedNotifier<AppState> {
  const AppStateScope({
    super.key,
    required AppState state,
    required super.child,
  }) : super(notifier: state);

  /// The state, **and a subscription to every change of it**.
  ///
  /// This is an `InheritedNotifier`, so a widget that calls this rebuilds on
  /// every `notifyListeners()` — of which there are dozens of callers and one
  /// two-second poll that runs for the whole of a ride. Read it as low in the
  /// tree as the value is used: a call in a screen's own `build` subscribes
  /// that screen's entire subtree.
  static AppState of(BuildContext context) {
    final scope = context.dependOnInheritedWidgetOfExactType<AppStateScope>();
    assert(scope != null, 'No AppStateScope found in context');
    return scope!.notifier!;
  }

  /// The state **without** subscribing to it.
  ///
  /// For values that cannot change while the app is running — which platform
  /// this is, whether it can show an overlay, which cloud the device has.
  /// Subscribing to those costs a rebuild every time something unrelated moves
  /// and buys an update that can never arrive.
  ///
  /// Measured: the settings screen read the state in its own `build` for three
  /// such values, and one notification therefore rebuilt all 875 widgets on it.
  ///
  /// Wrong for anything a user can change. There is no subscription, so a value
  /// read here will not refresh on its own, and the failure looks like a stale
  /// screen rather than an error — which is why the two names differ by more
  /// than a word.
  static AppState read(BuildContext context) {
    final scope = context
        .getElementForInheritedWidgetOfExactType<AppStateScope>()
        ?.widget;
    assert(scope != null, 'No AppStateScope found in context');
    return (scope! as AppStateScope).notifier!;
  }
}
