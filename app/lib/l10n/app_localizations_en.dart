// ignore: unused_import
import 'package:intl/intl.dart' as intl;
import 'app_localizations.dart';

// ignore_for_file: type=lint

/// The translations for English (`en`).
class LEn extends L {
  LEn([String locale = 'en']) : super(locale);

  @override
  String get appTitle => 'MumbleWay';

  @override
  String get cancel => 'Cancel';

  @override
  String get save => 'Save';

  @override
  String get add => 'Add';

  @override
  String get remove => 'Remove';

  @override
  String get delete => 'Delete';

  @override
  String get settings => 'Settings';

  @override
  String get language => 'Language';

  @override
  String get deafen => 'Deafen';

  @override
  String get undeafen => 'Undeafen';

  @override
  String get muteMicrophone => 'Mute microphone';

  @override
  String get unmuteMicrophone => 'Unmute microphone';

  @override
  String get exportServers => 'Export servers…';

  @override
  String get importFromFile => 'Import from file…';

  @override
  String get noServersTitle => 'No servers yet';

  @override
  String get noServersBody =>
      'Add a Mumble server to start talking. You can stay connected to two at once.';

  @override
  String get addServer => 'Add server';

  @override
  String get addAnotherServer => 'Add another server';

  @override
  String maxServersNote(int count) {
    return 'Up to $count servers can be connected at once; the rest stay saved.';
  }

  @override
  String allSlotsInUse(int count) {
    return 'Already talking on $count servers. Leave one first.';
  }

  @override
  String get micIdleWithTalkButton =>
      'The talk button and microphone meter appear here once you connect to a server.';

  @override
  String get micIdleMeterOnly =>
      'The microphone meter appears here once you connect to a server.';

  @override
  String get micIdleWhy =>
      'The microphone stays closed until then, so nothing is recorded and your headset keeps its sound quality for other apps.';

  @override
  String get micTakenByAnotherApp =>
      'Another app is using the microphone, so nothing is being heard. Navigation apps that listen for voice commands are the usual cause — close it or turn its voice control off.';

  @override
  String get micUnavailable =>
      'The microphone could not be opened. Another app may be using it.';

  @override
  String get notConnectedAny => 'Not connected to any server';

  @override
  String get talkingOnOne => 'Talking on 1 server';

  @override
  String talkingOnMany(int count) {
    return 'Talking on $count servers simultaneously';
  }

  @override
  String get audioFailedTitle => 'Audio could not start';

  @override
  String get audioFailedBody =>
      'MumbleWay needs a microphone. Check that one is connected and that permission is granted, then restart the app.';

  @override
  String get statusTheirMicOff => 'Their microphone is off';

  @override
  String get statusMicOpen => 'Their microphone is open';

  @override
  String get statusTheyCanHear => 'They can hear the channel';

  @override
  String get youWereMuted => 'An admin has muted you';

  @override
  String get youWereDeafened => 'An admin has turned your sound off';

  @override
  String get statusMutedByAdmin => 'Muted by an admin';

  @override
  String get statusTheyHearNothing =>
      'Their sound is off — they cannot hear you';

  @override
  String get statusDeafenedByAdmin => 'Deafened by an admin';

  @override
  String get statusTheyMutedYou => 'They have muted you for themselves';

  @override
  String get statusMutedForYou => 'Muted for you only';

  @override
  String get statusSuppressedHere => 'This channel will not carry their voice';

  @override
  String get statusConnected => 'Connected';

  @override
  String get statusConnecting => 'Connecting';

  @override
  String get statusAuthenticating => 'Authenticating';

  @override
  String get statusReconnecting => 'Reconnecting';

  @override
  String get statusError => 'Error';

  @override
  String get statusDisconnected => 'Disconnected';

  @override
  String get statusNotConnected => 'Not connected';

  @override
  String get pttHoldToTalk => 'HOLD TO TALK';

  @override
  String get pttTransmitting => 'TRANSMITTING';

  @override
  String get pttMicrophoneMuted => 'MICROPHONE MUTED';

  @override
  String get pttVoiceActivated => 'VOICE ACTIVATED';

  @override
  String get pttOpenMic => 'OPEN MIC';

  @override
  String get probeChecking => 'Checking…';

  @override
  String get probeThroughProxy => 'Reached through a proxy';

  @override
  String get probeNotResponding => 'Not responding';

  @override
  String get connect => 'Connect';

  @override
  String get disconnect => 'Disconnect';

  @override
  String get joining => 'joining…';

  @override
  String get shareInviteLink => 'Share invite link';

  @override
  String get shareProfileFile => 'Share profile file';

  @override
  String get duplicate => 'Duplicate';

  @override
  String get registerUser => 'Register on this server';

  @override
  String get registerUserSent => 'Asked the server to register you.';

  @override
  String get connectFirst => 'Connect first';

  @override
  String peerUsesMumbleway(String version) {
    return 'Uses MumbleWay $version';
  }

  @override
  String get removeServerTitle => 'Remove server?';

  @override
  String removeServerBody(String name) {
    return '$name will be removed from your list.';
  }

  @override
  String get includePasswordTitle => 'Include the password?';

  @override
  String get includePasswordBody =>
      'Anyone who receives this can join without being asked for a password. It stays valid for as long as the password does, wherever the message ends up.';

  @override
  String get withoutPassword => 'Without password';

  @override
  String get includeIt => 'Include it';

  @override
  String get certChangedTitle => 'Server certificate changed';

  @override
  String get certChangedBody =>
      'This can mean the server was reinstalled — or that someone is impersonating it. Only continue if you expected this.';

  @override
  String get trustNewCertificate => 'Trust the new certificate';

  @override
  String reconnectingIn(int seconds, int attempt) {
    return 'Connection lost. Retrying in ${seconds}s (attempt $attempt).';
  }

  @override
  String get connectionLost => 'Connection lost.';

  @override
  String retryingInSeconds(int seconds, int attempt) {
    return 'Retrying in ${seconds}s (attempt $attempt).';
  }

  @override
  String retryingNow(int attempt) {
    return 'Retrying now (attempt $attempt)…';
  }

  @override
  String switchToLanguage(String name) {
    return 'Tap to switch to $name';
  }

  @override
  String get more => 'More';

  @override
  String get edit => 'Edit';

  @override
  String get editServer => 'Edit server';

  @override
  String get saveChanges => 'Save changes';

  @override
  String get savingChanges => 'Saving…';

  @override
  String get displayName => 'Display name';

  @override
  String get displayNameHint => 'Sunday ride';

  @override
  String get displayNameMissing => 'Give it a name';

  @override
  String get serverAddress => 'Server address';

  @override
  String get serverAddressHint => 'mumble.example.com';

  @override
  String get serverAddressMissing => 'Enter an address';

  @override
  String get port => 'Port';

  @override
  String get portOutOfRange => 'Port 1-65535';

  @override
  String get username => 'Username';

  @override
  String get usernameMissing => 'Enter a username';

  @override
  String get passwordOptional => 'Password (optional)';

  @override
  String get passwordHelp => 'Only if the server requires one';

  @override
  String get usernameGenerated =>
      'Made-up name: this device did not offer a usable one. Change it to your own so others know who you are.';

  @override
  String get addingServer => 'Adding…';

  @override
  String get quickerWays => 'Quicker ways to add a server';

  @override
  String get browsePublic => 'Browse public';

  @override
  String get importLabel => 'Import';

  @override
  String get publicServers => 'Public servers';

  @override
  String get search => 'Search';

  @override
  String get reload => 'Reload';

  @override
  String get addToMyServers => 'Add to my servers';

  @override
  String get noServersMatchSearch => 'No servers match that search.';

  @override
  String get importServers => 'Import servers';

  @override
  String get addFromText => 'Add from text';

  @override
  String get profileFileFormat => 'Profile file format';

  @override
  String get serversAdded => 'Servers added';

  @override
  String get audioDevices => 'Audio devices';

  @override
  String get levels => 'Levels';

  @override
  String get network => 'Network';

  @override
  String get microphone => 'Microphone';

  @override
  String get speakers => 'Speakers';

  @override
  String get systemDefault => 'System default';

  @override
  String get detectedAutomatically => 'Detected automatically';

  @override
  String get recheckDevices => 'Re-check devices';

  @override
  String get testSpeakers => 'Test speakers';

  @override
  String get play => 'Play';

  @override
  String get stop => 'Stop';

  @override
  String get speakerVolume => 'Speaker volume';

  @override
  String get inputGain => 'Input gain';

  @override
  String get hearMyself => 'Hear myself';

  @override
  String get hearMyselfHelp =>
      'Plays your processed voice back. Use headphones — on speakers it will feed back.';

  @override
  String get useSystemProxy => 'Use the system proxy';

  @override
  String get overrideProxy => 'Override proxy';

  @override
  String get proxyShare => 'Share this proxy';

  @override
  String proxyShareWarning(String address) {
    return 'Anyone who receives this could use the proxy at $address for anything, not only for MumbleWay.';
  }

  @override
  String get proxyLinkTitle => 'A proxy was shared with you';

  @override
  String proxyLinkBody(String address) {
    return 'Every connection set to use the app\'s proxy would go through $address, a machine somebody else controls. It can see which servers you connect to and when.';
  }

  @override
  String get proxyLinkUse => 'Use it';

  @override
  String get proxyLinkAdded => 'Saved as the proxy for servers';

  @override
  String get proxyForServers => 'Proxy for servers';

  @override
  String get proxyForThisServer => 'Proxy for this server';

  @override
  String get proxyNone => 'Direct';

  @override
  String get proxyUseGlobal => 'Global settings';

  @override
  String get proxyUseSystem => 'System proxy settings';

  @override
  String get proxySchemeHttp => 'HTTP(S) proxy';

  @override
  String get proxySchemeSocks5 => 'SOCKS5 proxy';

  @override
  String get proxyUsernameOptional => 'Username (optional)';

  @override
  String get proxyPasswordOptional => 'Password (optional)';

  @override
  String get proxyCredentialsStayHere =>
      'Kept on this device only, and never synced.';

  @override
  String get proxyAddressNeeded =>
      'Type an address and a port, like 10.0.0.1:1080';

  @override
  String get proxyTunnelVoice => 'Send voice through the proxy as well';

  @override
  String get proxyTunnelVoiceHelp =>
      'Off, voice goes straight to the server and only the connection to it is proxied. On for a network that blocks it too — it costs some delay.';

  @override
  String get proxyVoiceThroughIt => 'voice too';

  @override
  String get proxyChainServers =>
      'Always reach a server\'s own proxy through this one';

  @override
  String get proxyChainServersHelp =>
      'For a network where nothing gets out directly. Servers set to Direct stay direct.';

  @override
  String get proxyServersHelp =>
      'For the connection to a Mumble server itself. Off unless you set it, and never found automatically: a proxy your browser uses will often refuse a Mumble port.';

  @override
  String get proxyTakesEffectNextConnect =>
      'Servers already connected keep their current route until they reconnect.';

  @override
  String get proxyOverride => 'Proxy override';

  @override
  String get proxyHostPort => 'host:port';

  @override
  String get proxyHostPortHint => '127.0.0.1:8080';

  @override
  String get proxyAutoDetect => 'Leave empty to detect automatically';

  @override
  String get copy => 'Copy';

  @override
  String get copied => 'Copied';

  @override
  String get noiseSuppression => 'Noise suppression';

  @override
  String get noiseOff => 'Off';

  @override
  String get noiseLight => 'Light';

  @override
  String get noiseStandard => 'Standard';

  @override
  String get noiseHelmet => 'Helmet / motorcycle';

  @override
  String get noiseAuto => 'Automatic';

  @override
  String get micMode => 'Microphone mode';

  @override
  String get micPushToTalk => 'Push to talk';

  @override
  String get micVoiceActivated => 'Voice activated';

  @override
  String get micContinuous => 'Open mic';

  @override
  String get buttons => 'Buttons';

  @override
  String get addBinding => 'Add a button…';

  @override
  String get removeBinding => 'Remove binding';

  @override
  String get action => 'Action';

  @override
  String get pressAButton => 'Press the button you want to use';

  @override
  String get waitingForButton => 'Waiting…';

  @override
  String get buttonActionTalk => 'Hold to talk';

  @override
  String get buttonActionToggleTalk => 'Toggle transmit';

  @override
  String get buttonActionToggleMute => 'Toggle mute';

  @override
  String get buttonActionToggleDeafen => 'Toggle deafen';

  @override
  String get floatingWindow => 'Show floating call window';

  @override
  String get floatingPermissionMissing =>
      'Display over other apps is not allowed, so the window cannot appear.';

  @override
  String get floatingPermissionGrant => 'Allow';

  @override
  String get identityFingerprint => 'Your certificate fingerprint';

  @override
  String get voiceCommunication => 'Claim the microphone';

  @override
  String get voiceCommunicationBody =>
      'Hands the microphone to the phone\'s own call processing. On Android this also stops other apps recording at the same time — a navigation app listening for voice commands can otherwise leave you inaudible. On both, the phone may then apply its own echo cancelling, noise suppression and volume levelling, which MumbleWay already does itself. Try it and listen: on one iPhone it made speech loud and harsh.';

  @override
  String get reverb => 'Room tone';

  @override
  String get reverbBody =>
      'Adds a short tail under incoming voices, so a talker who is cut off by voice activation does not stop mid-breath.';

  @override
  String get simpleModel => 'Light noise model';

  @override
  String get simpleModelBody =>
      'Runs a smaller speech cleaner that costs a third as much to run. On a slow phone this keeps the rest of the noise chain working instead of it being switched off piece by piece. It is a little harsher on quiet speech, and adds 20 ms of delay.';

  @override
  String get echoCancellation => 'Echo cancellation';

  @override
  String get echoCancellationBody =>
      'Removes what the speakers play back out of the microphone. Leave it on when using speakers; on a headset there is no echo to cancel and it can only take away.';

  @override
  String get noiseCancellation => 'Noise cancellation';

  @override
  String get noiseCancellationBody =>
      'Filters wind, engine and road noise out of your microphone. Changes take effect next time the app starts.';

  @override
  String get micModeBody =>
      'Push-to-talk is the safest choice at speed: nothing you hit on the road opens the channel by accident.';

  @override
  String get floatingCallWindow => 'Floating call window';

  @override
  String get floatingCallWindowBody =>
      'Keeps the call visible over whatever else is on screen, with the controls in reach without going back to the app.';

  @override
  String get buttonsBody =>
      'Bind a handlebar Bluetooth remote, headset button or keyboard key. On Android these keep working with the app in the background while riding.';

  @override
  String get networkBody =>
      'Downloads — the public server directory and profile files — go through the proxy configured here.';

  @override
  String get identity => 'Identity';

  @override
  String get identityBody =>
      'Mumble servers recognise you by a certificate this app generated. Give this fingerprint to a server admin to register your account.';

  @override
  String get noiseOffBody => 'No suppression, only a gentle rumble filter.';

  @override
  String get noiseLightBody =>
      'Quiet indoor use; keeps the most natural sound.';

  @override
  String get noiseStandardBody => 'General purpose, for most environments.';

  @override
  String get noiseHelmetBody =>
      'Steep wind-noise filter, full suppression and an assertive gate. Built for a microphone inside a helmet at speed.';

  @override
  String get noiseAutoBody =>
      'Listens to the background and picks one of the settings above, from how far your voice stands above it in the first second of a phrase. Going back down is slower — fifteen seconds of quiet to leave the helmet setting, and a minute more to reach the lightest. Useful when one ride covers a quiet car park and a motorway.';

  @override
  String get micAlwaysOn => 'Always on';

  @override
  String get micPushToTalkBody =>
      'Transmit only while holding the talk button.';

  @override
  String get micVoiceActivatedBody => 'Transmit automatically when you speak.';

  @override
  String get micAlwaysOnBody => 'Transmit constantly. Uses the most data.';

  @override
  String get platformRoutesAudio =>
      'This platform routes audio automatically — connecting a headset switches to it.';

  @override
  String get recheckDevicesBody => 'After plugging in or pairing a headset';

  @override
  String get testMicrophone => 'Test microphone (hear yourself)';

  @override
  String get testMicrophoneBody =>
      'Plays your processed voice back, exactly as the far end hears it. Use headphones: through speakers it becomes a feedback loop.';

  @override
  String get testSpeakersBody => 'Plays a short tone on the selected output';

  @override
  String get microphoneGain => 'Microphone gain';

  @override
  String get levelsHint =>
      'Aim for the meter to peak around three quarters while speaking normally.';

  @override
  String get noButtonsBound => 'No buttons bound yet.';

  @override
  String boundButton(String name) {
    return 'Bound $name';
  }

  @override
  String get learn => 'Learn';

  @override
  String get pressButtonNow => 'Press the button on your remote now…';

  @override
  String get proxyOffDirect => 'Off — connecting directly';

  @override
  String get proxyDirect => 'Direct connection';

  @override
  String proxySystemAt(String proxy) {
    return 'System proxy · $proxy';
  }

  @override
  String proxyEnvironmentAt(String proxy) {
    return 'Environment proxy · $proxy';
  }

  @override
  String proxyManualAt(String proxy) {
    return 'Manual proxy · $proxy';
  }

  @override
  String get certificateFingerprint => 'Certificate fingerprint';

  @override
  String inThisChannel(int count) {
    return 'In this channel ($count)';
  }

  @override
  String channelsHeading(int count) {
    return 'Channels ($count)';
  }

  @override
  String get channelsPlain => 'Channels';

  @override
  String get noChannelsYet => 'No channels yet.';

  @override
  String get nobodyElseHere => 'Nobody else is in this channel.';

  @override
  String get joinAutomatically => 'Join this channel automatically';

  @override
  String get stopJoiningAutomatically =>
      'Stop joining this channel automatically';

  @override
  String get muteForMe => 'Mute for me';

  @override
  String get unmuteForMe => 'Unmute for me';

  @override
  String get muteOnServer => 'Mute on server (for everyone)';

  @override
  String get unmuteOnServer => 'Unmute on server';

  @override
  String get deafenOnServer => 'Deafen on server';

  @override
  String get undeafenOnServer => 'Undeafen on server';

  @override
  String get kickFromServer => 'Kick from server…';

  @override
  String kickTitle(String name) {
    return 'Kick $name?';
  }

  @override
  String get kickBody =>
      'They will be disconnected from the server. This is not a ban — they can reconnect straight away.';

  @override
  String get kickReasonLabel => 'Reason (optional)';

  @override
  String get kickReasonHint => 'Shown to them as they are removed';

  @override
  String get kick => 'Kick';

  @override
  String get kickSent =>
      'Kick sent. If nothing happens, you lack the Kick permission.';

  @override
  String get userStatusTalking => 'talking';

  @override
  String get userStatusSilent => 'silent';

  @override
  String get userStatusMuted => 'muted';

  @override
  String get userStatusDeafened => 'deafened';

  @override
  String get userStatusMutedForYou => 'muted for you';

  @override
  String get noServerSelected => 'No server selected';

  @override
  String get noServerSelectedBody =>
      'Add a server to see its channels and who is on it.';

  @override
  String get connectToSeeChannels =>
      'Connect to see the channel list and who is here.';

  @override
  String get welcomeMessage => 'Welcome message';

  @override
  String get messages => 'Messages';

  @override
  String get syncTitle => 'Sync';

  @override
  String get syncServers => 'Sync servers and settings across devices';

  @override
  String get syncBodyICloud =>
      'Your server list and your settings travel through iCloud to every device signed in to your Apple Account. Passwords go separately, through iCloud Keychain, which is end-to-end encrypted.';

  @override
  String get syncSignedOut => 'Sign in to iCloud on this device to use this.';

  @override
  String get syncNow => 'Sync now';

  @override
  String syncFailed(String error) {
    return 'Last sync failed: $error';
  }

  @override
  String get transmissionIndicator => 'Transmission indicator';

  @override
  String get diagnostics => 'Diagnostics';

  @override
  String get fingerprintCopied => 'Fingerprint copied';

  @override
  String get evenOutLoudness => 'Even out speaker loudness';

  @override
  String get evenOutLoudnessBody =>
      'Brings everyone to a similar level. Adapts on what it hears, so if a hiss rises between sentences, turn this off to check.';

  @override
  String get qrCodeTitle => 'QR code';

  @override
  String get shareQrCode => 'Share QR code';

  @override
  String get qrCarriesPassword =>
      'This code contains the password. Anyone who can see it — including over your shoulder, or in a photograph — can connect as you.';

  @override
  String get shareQrImage => 'Share the code';

  @override
  String get qrCouldNotRender => 'The code could not be drawn.';

  @override
  String get saveQrImage => 'Save as…';

  @override
  String get copyInviteLink => 'Copy invite link';

  @override
  String get inviteLinkCopied => 'Invite link copied to the clipboard.';

  @override
  String qrSavedTo(String path) {
    return 'Code saved: $path';
  }

  @override
  String get showInFolder => 'Show';

  @override
  String joinMeOn(String name) {
    return 'Join me on $name';
  }

  @override
  String get scanQrCode => 'Scan a QR code';

  @override
  String get importQrImage => 'Import a QR code image';

  @override
  String get qrNoCodeFound => 'No QR code was found in that image.';

  @override
  String get qrNotAnInvite => 'That code is not a MumbleWay invitation.';

  @override
  String get qrCameraFailed =>
      'MumbleWay could not start the camera. Another app may be using it, or this device may not support the preview MumbleWay asks for. You can import a picture of the code instead.';

  @override
  String get qrCameraDenied =>
      'MumbleWay needs the camera to scan a code. Grant it in system settings and try again.';

  @override
  String get qrPointAtCode => 'Point the camera at the code';

  @override
  String get jitterBuffer => 'Incoming audio buffer';

  @override
  String get jitterBufferBody =>
      'How much of what others say is held back before it is played. More buffer rides out a patchy signal without gaps; less means you hear them sooner. MumbleWay adds to it by itself when a link starts losing packets, and comes back down to this. Raise it if the playback gaps counter in Diagnostics keeps climbing.';

  @override
  String get voiceBitrate => 'Voice bitrate';

  @override
  String get voiceBitrateAuto => 'Choose automatically';

  @override
  String voiceBitrateAutoNow(int kbps) {
    return 'Auto, now $kbps kbit/s';
  }

  @override
  String get voiceBitrateBody =>
      'How many bits a second your voice is sent with. Automatic starts at 32 kbit/s, climbs to 48 on a clean link and steps down when the server reports your packets going missing, the round trip growing, or voice falling back to TCP. A higher bitrate is a clearer voice and more mobile data: about 17 MB per hour of talking at 24 kbit/s, 27 MB at 48. The server\'s own limit always applies on top.';

  @override
  String milliseconds(int ms) {
    return '$ms ms';
  }

  @override
  String get notAvailableHere => 'Not available on this platform.';

  @override
  String get pasteLinkOrProfile => 'Paste a link or profile';

  @override
  String get downloadProfileFile => 'Download a profile file';

  @override
  String get downloadAndAdd => 'Download and add';

  @override
  String get chooseUsername => 'Choose a username';

  @override
  String get chooseUsernameHelp => 'How others on the server will see you';

  @override
  String get directConnection => 'Direct connection';

  @override
  String get tunnelledOverTcp => 'Tunnelled over TCP because UDP is blocked';

  @override
  String get floatingNotAvailable => 'Floating windows are not available here.';

  @override
  String get floatingCouldNotShow => 'Could not show the floating window.';

  @override
  String get allowOverlayFirst => 'Allow \"display over other apps\" first.';

  @override
  String get microphonePermissionNeeded =>
      'MumbleWay needs permission to use the microphone. Allow it in Settings, then reopen the app.';

  @override
  String get noAudioInput =>
      'This device is not offering any audio input right now. If a headset is connected, try reconnecting it.';

  @override
  String get serverNoLongerInList => 'That server is no longer in your list.';

  @override
  String get serversAlreadyAdded => 'Those servers are already in your list.';

  @override
  String get noServersToExport => 'There are no servers to export.';

  @override
  String get serverProfilesFileType => 'Server profiles';

  @override
  String get diagIncomingAudio => 'Incoming audio';

  @override
  String get diagInvented => 'Invented to cover gaps';

  @override
  String get diagGapsConcealed => 'Gaps concealed';

  @override
  String get diagSpeakersTracked => 'Speakers tracked';

  @override
  String get diagMicrophoneDropped => 'Microphone dropped';

  @override
  String get diagInputRate => 'Microphone the engine opened';

  @override
  String get diagInputSilent => 'Digital silence from the microphone';

  @override
  String get diagInputPeak => 'Microphone peak';

  @override
  String get diagInputClipped => 'Microphone clipped';

  @override
  String get diagInputTrim => 'Gain backed off';

  @override
  String get diagGaugeSnr => 'SNR';

  @override
  String get diagGaugeAuto => 'Auto';

  @override
  String get diagGaugePitch => 'Pitch';

  @override
  String get diagFloorHeld => 'Floor held';

  @override
  String get diagFloorWatchdog => 'Freeze overruled';

  @override
  String get diagMicrophoneLevel => 'After suppression';

  @override
  String get diagReconnectAttempts => 'Reconnect attempts';

  @override
  String get diagReset => 'Reset';

  @override
  String get diagClose => 'Close';

  @override
  String get diagDecoded => 'Decoded';

  @override
  String get diagJitterBuffer => 'Jitter buffer';

  @override
  String get diagThisDevice => 'This device';

  @override
  String get diagLast30Seconds => 'Last 30 seconds';

  @override
  String get diagPlaybackGaps => 'Playback gaps';

  @override
  String get diagNoiseFloor => 'Noise floor';

  @override
  String get diagOpensAt => 'Opens at';

  @override
  String get diagEchoGroup => 'Echo cancellation';

  @override
  String get diagEchoRemoved => 'Echo removed';

  @override
  String get diagEchoOff => 'Switched off';

  @override
  String get diagEchoDelay => 'Echo found at';

  @override
  String get diagEchoNotFound => 'Not found';

  @override
  String get diagEchoConfidence => 'Confidence';

  @override
  String get diagEchoCanceller => 'Canceller';

  @override
  String get diagEchoCancellerAec3 => 'AEC3';

  @override
  String get diagEchoCancellerFilter => 'Adaptive filter';

  @override
  String get diagEchoShortened => 'Filter shortened to fit';

  @override
  String get diagEchoSecondPath => 'Second path, beyond reach';

  @override
  String get diagPlotFloor => 'floor';

  @override
  String get diagPlotOpensAt => 'opens at';

  @override
  String get diagNetwork => 'Network';

  @override
  String get diagVoicePackets => 'Voice packets';

  @override
  String get diagMemory => 'Memory';

  @override
  String get diagVoicePath => 'Voice path';

  @override
  String get diagUdpDirect => 'UDP direct';

  @override
  String get diagTcpTunnelled => 'TCP tunnelled';

  @override
  String get diagPing => 'Ping';

  @override
  String get diagInChannel => 'In channel';

  @override
  String get diagParticipants => 'Participants';

  @override
  String get diagRecording => 'Record for diagnosis';

  @override
  String get diagRecordingBody => 'Saves your microphone to this device.';

  @override
  String diagRecordingShared(int count, int archives) {
    String _temp0 = intl.Intl.pluralLogic(
      archives,
      locale: localeName,
      other: '$archives archives',
      one: 'one archive',
    );
    return 'Shared $count files in $_temp0.';
  }

  @override
  String get diagAnalyserGivenUp =>
      'The analyser is switched off. This device could not process audio fast enough, and drawing it was costing more than the voice could spare.';

  @override
  String get diagChainReduced =>
      'This device could not process audio fast enough, so the noise chain is doing less work than it would otherwise. Your voice still goes out, but it will sound worse than it would on a faster phone.';

  @override
  String get diagChainDegradedShort =>
      'Parts of the noise chain are switched off';

  @override
  String get diagProbing => 'Checking what this device can run';

  @override
  String get diagChainDegraded =>
      'This device could not process audio fast enough, so parts of the noise chain have been switched off — they are crossed out above. Your voice still goes out, but it will sound worse than it would on a faster phone. A more powerful device would run the whole chain.';

  @override
  String get diagEnhancerEffort => 'Enhancer';

  @override
  String get diagPerCoreUnavailable =>
      'Per-core figures are not available on this device: the system will not report them to an app.';

  @override
  String get diagEnhancerModel => 'Model';

  @override
  String get diagEnhancerModelFull => 'Low latency';

  @override
  String get diagEnhancerModelSimple => 'Light';

  @override
  String get diagEnhancerRungFull => 'Full';

  @override
  String get diagEnhancerRungReduced => 'Reduced';

  @override
  String get diagEnhancerRungLight => 'Light';

  @override
  String get diagEnhancerRungOff => 'Off';

  @override
  String get diagEnhancerReduced =>
      'This device could not keep up, so the enhancer stepped down. It still runs, with the deepest filtering only on the frames that most need it.';

  @override
  String get diagEnhancerErbOnly =>
      'This device could not keep up, so the enhancer is running its light stage only. Speech still comes through; the deepest filtering does not run.';

  @override
  String get diagEnhancerBypassed =>
      'This device could not keep up even at the lightest setting, so the enhancer is switched off for this session.';

  @override
  String get diagPreviewTitle => 'Listen back';

  @override
  String get diagPreviewBody =>
      'It is a recording of your own microphone. Hear what is in it before you send it anywhere.';

  @override
  String get diagPreviewPlay => 'Play';

  @override
  String get diagPreviewPause => 'Pause';

  @override
  String get diagPreviewDelete => 'Delete this recording';

  @override
  String get diagPreviewSentOnly => 'Play only what was transmitted';

  @override
  String get diagPreviewSentOnlyOff => 'Play the whole recording';

  @override
  String get tapStages => 'Stages a tap passes';

  @override
  String get tapStageInput => 'in';

  @override
  String get tapStageBand => 'band';

  @override
  String get tapStageHearing => 'hear';

  @override
  String get tapStageFloor => 'floor';

  @override
  String get tapStageMargin => 'marg';

  @override
  String get tapStageAttack => 'atk';

  @override
  String get tapStageArmed => 'arm';

  @override
  String get tapStageFellBack => 'fall';

  @override
  String get tapStageTail => 'tail';

  @override
  String get tapStageBanked => 'tap';

  @override
  String get diagTapReach => 'Best recent';

  @override
  String get diagTapDetector => 'Listening for taps';

  @override
  String get diagTapFrames => 'Milliseconds examined';

  @override
  String get diagTapLevel => 'Level / trailing average';

  @override
  String get diagTapLastImpulse => 'Last sharp sound: rise · height';

  @override
  String get diagTapDecay => 'Last sharp sound: tail drop';

  @override
  String get diagTapSpeechBlocks => 'Blocks skipped for speech';

  @override
  String get diagTapCandidates => 'Sounds shaped like a tap';

  @override
  String get diagTapDiscardedLong => 'Too long to be a tap';

  @override
  String get diagTapBanked => 'Taps counted';

  @override
  String get diagTapRun => 'in progress';

  @override
  String get diagTapGestures => 'Complete gestures';

  @override
  String get diagBlockCost => 'Where a block\'s 10 ms goes';

  @override
  String get diagCostInput => 'Input and taps';

  @override
  String get diagCostEnhancer => 'Speech enhancer';

  @override
  String get diagCostEcho => 'Echo cancellation';

  @override
  String get diagCostSuppression => 'Suppression';

  @override
  String get diagCostFeedback => 'Feedback guard';

  @override
  String get diagCostDehiss => 'De-hiss';

  @override
  String get diagCostTransmit => 'Transmit decision';

  @override
  String get diagCostEncode => 'Encode';

  @override
  String get diagBlockUnattributed => 'Not in any stage';

  @override
  String get diagBlockTotal => 'Whole block, mean / worst';

  @override
  String get diagBlockBacklog => 'Waiting to be processed, mean / worst';

  @override
  String get diagPreviewSentOnlyNone =>
      'Nothing in this recording was transmitted';

  @override
  String get diagPreviewChain =>
      'Play through the noise chain, to hear what the others hear';

  @override
  String get diagPreviewChainOff => 'Play the microphone as it was recorded';

  @override
  String get diagPreviewNoneMuted =>
      'None of this went out: the microphone was muted.';

  @override
  String get diagPreviewNonePushToTalk =>
      'None of this went out: push-to-talk was set, and the button was not pressed.';

  @override
  String get diagPreviewNoneUnexplained =>
      'None of this went out. The recording is still worth sending — the log says why.';

  @override
  String get diagPreviewShare => 'Share this recording';

  @override
  String get diagPreviewDeleteTitle => 'Delete this recording?';

  @override
  String diagPreviewDeleteBody(String name) {
    return '$name and its decision log go from this device. A ride cannot be recorded again.';
  }

  @override
  String get diagPreviewDeleteFailed =>
      'That recording is still in use and was not deleted. Try again in a moment.';

  @override
  String get diagRecordingListen => 'Listen to recordings';

  @override
  String get diagRecordingDiscardTitle => 'Delete recordings?';

  @override
  String diagRecordingDiscardBody(int count) {
    String _temp0 = intl.Intl.pluralLogic(
      count,
      locale: localeName,
      other:
          '$count files go from this device, and a ride cannot be recorded again.',
      one:
          'One file goes from this device, and a ride cannot be recorded again.',
    );
    return '$_temp0';
  }

  @override
  String get diagRecordingActive => 'Recording';

  @override
  String diagRecordingStopped(int count) {
    return 'Recorded $count files';
  }

  @override
  String diagRecordingDropped(int count) {
    return '$count blocks lost — storage could not keep up';
  }

  @override
  String get diagRecordingShare => 'Share recordings';

  @override
  String get diagRecordingDiscard => 'Delete recordings';

  @override
  String get diagRecordingNone => 'Nothing recorded yet';

  @override
  String diagRecordingSize(String megabytes) {
    return '$megabytes MB on this device';
  }

  @override
  String diagRecordingFailed(String reason) {
    return 'Could not start recording: $reason';
  }

  @override
  String diagRecordingShareFailed(String reason) {
    return 'Could not share the recordings: $reason';
  }

  @override
  String get levelsHelp =>
      'Aim for the meter to peak around three quarters while speaking normally. Too much gain lifts the engine noise with your voice.';

  @override
  String get floatingAndroidBody =>
      'Talk, mute, deafen and hang up over other apps. Needs the \"display over other apps\" permission.';

  @override
  String get floatingIosBody =>
      'Picture in Picture, appearing when you leave the app. The system allows three buttons: play/pause talks, skip back mutes, skip forward hangs up (twice to confirm).';

  @override
  String get actionPushToTalkHold => 'Push to talk (hold)';

  @override
  String get actionPushToTalkToggle => 'Push to talk (toggle)';

  @override
  String get actionToggleMute => 'Mute / unmute';

  @override
  String get actionToggleDeafen => 'Deafen / undeafen';

  @override
  String get buttonsIosNote =>
      'A Bluetooth remote reports its media buttons as a tap, never as a hold, so push-to-talk (hold) cannot work from one. Use the toggle action instead. While a media button is bound, the remote controls MumbleWay rather than your music app.';

  @override
  String get remoteListening => 'Listening for a remote';

  @override
  String get remoteIdle => 'Not listening for a remote';

  @override
  String get remoteNothingYet => 'no button received yet';

  @override
  String remoteLastButton(String name) {
    return 'last button: $name';
  }

  @override
  String get pipOnAir => 'ON AIR';

  @override
  String get pipTalking => 'Talking';

  @override
  String get pipDeafened => 'Deafened';

  @override
  String get pipMuted => 'Muted';

  @override
  String get pipListening => 'Listening, but\nnot transmitting';

  @override
  String get pipBadgeMuted => 'MUTED';

  @override
  String get pipBadgeDeafened => 'DEAFENED';

  @override
  String get pipNoise => 'noise';

  @override
  String get pipOpen => 'open';

  @override
  String get pipTalk => 'talk';

  @override
  String get pipClose => 'Hide this window';

  @override
  String get pipHandsFreeVoice => 'hands-free · voice activated';

  @override
  String get pipHandsFreeAlways => 'hands-free · always on';

  @override
  String get pipSpeaking => 'SPEAKING';

  @override
  String get pipNobodySpeaks => 'Nobody speaks';

  @override
  String get pipNotConnected => 'Not connected';

  @override
  String get pipNoConnection => 'No connection';

  @override
  String get pipConnected => 'Connected';

  @override
  String pipConnectedCount(int count) {
    return '$count connected';
  }

  @override
  String get pipReconnecting => 'Reconnecting…';

  @override
  String pipUpAndReconnecting(int up, int count) {
    return '$up up · $count reconnecting';
  }

  @override
  String pipMoreSpeakers(int count) {
    return '+$count more';
  }

  @override
  String pipOthersOnline(int count) {
    String _temp0 = intl.Intl.pluralLogic(
      count,
      locale: localeName,
      other: '$count other people online',
      one: '1 other person online',
    );
    return '$_temp0';
  }

  @override
  String get pipNobodyElse => 'Nobody else is here now';

  @override
  String get feedbackGuard => 'Feedback suppression';

  @override
  String get feedbackGuardBody =>
      'For when the speaker is heard by the microphone. Echo cancellation removes what it can predict; these handle what is left, and they work in quite different ways.';

  @override
  String get feedbackOff => 'No feedback suppression';

  @override
  String get feedbackOffBody =>
      'Echo cancellation alone. Start here, and change it only if you hear yourself coming back or a howl builds up.';

  @override
  String get feedbackDuck => 'Turn the microphone down while others talk';

  @override
  String get feedbackDuckBody =>
      'What intercoms have always done, and the most effective with a speaker close to the microphone in a helmet. The cost is that talking over somebody becomes harder.';

  @override
  String get feedbackHowl => 'Cut only when a howl builds';

  @override
  String get feedbackHowlBody =>
      'Leaves ordinary conversation completely alone and cuts hard the moment a tone starts climbing. Does nothing about mild bleed.';

  @override
  String get feedbackResidual => 'Suppress whatever echo cancellation missed';

  @override
  String get feedbackResidualBody =>
      'Attenuates in proportion to how much of the sound looks like the far end rather than you. The gentlest on a real conversation, and the weakest against a genuine howl.';

  @override
  String get dehiss => 'Hiss removal';

  @override
  String get dehissBody =>
      'For the steady hiss a microphone adds under everything. Separate from noise suppression, which handles the road and the wind: those are loud and change with speed, while hiss is quiet, high and unvarying.';

  @override
  String get dehissOff => 'No hiss removal';

  @override
  String get dehissOffBody =>
      'Leaves the sound alone. Start here — both of the others discard something, and a link that already sounds fine is not worth changing.';

  @override
  String get dehissExpander => 'Turn quiet passages down further';

  @override
  String get dehissExpanderBody =>
      'Attenuates in proportion to how far below the noise floor the sound sits, so speech is untouched and the gaps between words go quiet. Cannot make a voice sound processed; can make the background breathe.';

  @override
  String get dehissSpectral => 'Learn the hiss and subtract it';

  @override
  String get dehissSpectralBody =>
      'Measures the noise while nobody is talking and removes it frequency by frequency, so hiss goes from under speech as well as from the gaps. The strongest option, and the one that can leave a faint flicker behind it.';

  @override
  String get serverBusyChange =>
      'Disconnect from this server before changing or removing it.';

  @override
  String get disconnectFirst => 'Disconnect first';

  @override
  String get diagLog => 'Engine log';

  @override
  String get diagLogProblems => 'Problems only';

  @override
  String get diagLogAll => 'Show all';

  @override
  String get diagLogCopy => 'Copy the whole log';

  @override
  String get diagLogCopied => 'Log copied to the clipboard.';

  @override
  String get diagLogClear => 'Clear the log';

  @override
  String get diagLogEmpty => 'Nothing logged yet.';

  @override
  String get diagLogNoProblems => 'No warnings or errors.';

  @override
  String get diagAutoProfile => 'Auto is using';

  @override
  String get diagChosenProfile => 'Profile';

  @override
  String diagAutoSnr(int db) {
    return '($db dB over the room)';
  }

  @override
  String get diagRestore => 'Voice restored';

  @override
  String get diagRestoreCost => 'Restore cost';

  @override
  String get diagEchoReturn => 'Echo returned';

  @override
  String get diagStageBackground => 'Background';

  @override
  String get diagSpectrum => 'Voice chain';

  @override
  String get diagSpectrumWaiting => 'Waiting for audio';

  @override
  String get diagSpectrumStalled => 'The audio engine has stopped';

  @override
  String get diagTraceRaw => 'Microphone';

  @override
  String get diagTracePreGate => 'After suppression';

  @override
  String get diagTraceSentLive => 'Sending';

  @override
  String get diagTraceSentIdle => 'Not sending';

  @override
  String get diagStageEnhancer => 'Enhancer';

  @override
  String get diagStageEcho => 'Echo';

  @override
  String get diagStageSuppressor => 'Suppressor';

  @override
  String get diagStageVoice => 'Voice detected';

  @override
  String get diagStageGate => 'Gate';

  @override
  String get diagStageLevel => 'Levelling';

  @override
  String get diagStageHiss => 'Hiss';

  @override
  String get diagStageFeedback => 'Feedback';

  @override
  String get diagStageTransmit => 'To the server';

  @override
  String get website => 'Website';

  @override
  String get openWebsite => 'Open the MumbleWay website';

  @override
  String get helpForThisScreen => 'Help for this screen';

  @override
  String get couldNotOpenLink =>
      'Could not open the link. No browser answered.';

  @override
  String serverRefused(String reason) {
    return 'The server said no: $reason';
  }

  @override
  String get denyText => 'The server would not deliver that message.';

  @override
  String get denyPermission =>
      'The server refused: you do not have permission for that.';

  @override
  String get denySuperUser => 'That account cannot be changed from a client.';

  @override
  String get denyChannelName =>
      'The server would not accept that channel name.';

  @override
  String get denyTextTooLong =>
      'That message is longer than the server allows.';

  @override
  String get denyTemporaryChannel =>
      'That cannot be done in a temporary channel.';

  @override
  String get denyMissingCertificate =>
      'The server needs a certificate for that.';

  @override
  String get denyUserName => 'The server would not accept that name.';

  @override
  String get denyChannelFull => 'That channel is full.';

  @override
  String get denyNestingLimit =>
      'Channels cannot be nested any deeper on this server.';

  @override
  String get denyChannelCountLimit =>
      'The server has as many channels as it allows.';

  @override
  String get denyListenerLimit => 'The server has reached its listener limit.';

  @override
  String get reviewTitle => 'Getting on with MumbleWay?';

  @override
  String get reviewBody =>
      'A word in the store helps other riders find it. It takes a minute and there is nothing else we ask for.';

  @override
  String get reviewNotNow => 'Not now';

  @override
  String get reviewRate => 'Leave feedback';

  @override
  String remoteMutedYou(String name) {
    return '$name muted your microphone';
  }

  @override
  String remoteUnmutedYou(String name) {
    return '$name unmuted your microphone';
  }

  @override
  String get allowRemoteUnmute => 'Let MumbleWay users unmute me';

  @override
  String get allowRemoteUnmuteBody =>
      'Other riders using MumbleWay can mute your microphone when it is sending noise, and your own mute button turns it back on. This lets them unmute it too, for when you muted yourself and forgot. Turn it off and only you can unmute.';

  @override
  String get qualityUnmeasured => 'The server has not measured this connection';

  @override
  String qualityPing(int ms) {
    return '$ms ms round trip';
  }

  @override
  String qualityPingTunnelled(int ms) {
    return '$ms ms round trip, over TCP';
  }

  @override
  String qualityLossUp(int percent) {
    return 'Their voice: $percent% lost';
  }

  @override
  String qualityLossDown(int percent) {
    return 'What they hear: $percent% lost';
  }

  @override
  String qualityWindow(int secs) {
    return 'Over the last $secs s';
  }

  @override
  String get qualitySinceConnect => 'Since they connected';

  @override
  String get registerNotAllowed =>
      'This server does not let users register themselves';

  @override
  String get setNote => 'Set your note';

  @override
  String get setNoteBody =>
      'A line beside your name that everyone on this server can see. It is kept with this server and set again each time you connect. Leave it empty to remove it.';

  @override
  String get setNoteHint => 'Back in ten';

  @override
  String get serverSuggestsPushToTalk =>
      'This server asks riders to use push to talk';

  @override
  String get serverSuggestsSwitch => 'Switch';

  @override
  String get serverSuggestsPositional =>
      'This server expects positional audio, which MumbleWay does not have';

  @override
  String get banFromServer => 'Ban from server';

  @override
  String banTitle(String name) {
    return 'Ban $name?';
  }

  @override
  String get banBody =>
      'They are removed now and cannot come back. The server bans the address and the certificate, so a new connection does not get round it. Lift it later under Banned users.';

  @override
  String get ban => 'Ban';

  @override
  String get banSent =>
      'Ban sent. If nothing happens, you lack the Ban permission.';

  @override
  String get bannedUsers => 'Banned users';

  @override
  String get noBans => 'Nobody is banned on this server.';

  @override
  String get unban => 'Lift';

  @override
  String get banPermanent => 'Until lifted';

  @override
  String banLasts(int minutes) {
    return '$minutes min left';
  }

  @override
  String get close => 'Close';

  @override
  String get moveToChannel => 'Move to channel';

  @override
  String moveWhere(String name) {
    return 'Move $name to';
  }

  @override
  String get moveNowhere => 'There is nowhere else to move them.';

  @override
  String get prioritySpeaker =>
      'Priority speaker: others are quietened while they talk';

  @override
  String get diagVoiceBitrate => 'Voice bitrate';

  @override
  String diagKbps(int kbps) {
    return '$kbps kbit/s';
  }

  @override
  String diagKbpsCapped(int kbps, int cap) {
    return '$kbps kbit/s (server allows $cap)';
  }

  @override
  String serverCapsBitrate(int kbps) {
    return 'This server limits bandwidth, so voice is now sent at $kbps kbit/s';
  }

  @override
  String get serverCapTooLow =>
      'This server\'s bandwidth limit is too low for voice. Some of what you say will not get through.';

  @override
  String get suppressedTitle => 'This channel will not carry your voice.';

  @override
  String get suppressedBody =>
      'The server is discarding what you say, because you may not speak here. Move to another channel, or ask whoever runs the server.';

  @override
  String get suppressedLifted => 'You can be heard here again';

  @override
  String get avatarChange => 'Change your picture';

  @override
  String get avatarRemove => 'Remove picture';

  @override
  String get avatarUnreadable => 'That file is not an image this app can read';

  @override
  String get channelActions => 'Channel actions';

  @override
  String get channelAdd => 'New channel here';

  @override
  String get channelRename => 'Rename';

  @override
  String get channelDescribe => 'Description';

  @override
  String get channelRemove => 'Remove channel';

  @override
  String channelRemoveTitle(String name) {
    return 'Remove $name?';
  }

  @override
  String get channelRemoveBody =>
      'Everything inside it goes too, and anyone in it is moved out. This cannot be undone.';

  @override
  String get channelName => 'Name';

  @override
  String get channelDescription => 'Description';

  @override
  String get channelCreate => 'Create';

  @override
  String get channelTemporary => 'Temporary';

  @override
  String get channelTemporaryBody =>
      'Disappears when the last person leaves it. Right for one ride; wrong for a room your club keeps.';

  @override
  String get priorityGrant => 'Make priority speaker';

  @override
  String get priorityRevoke => 'Stop being priority speaker';

  @override
  String get unregisterThem => 'Unregister from the server';

  @override
  String get unregisterThemSent =>
      'Asked the server to remove their registration';

  @override
  String get registerAlready => 'You already have an account here';

  @override
  String get registerThem => 'Register on this server';

  @override
  String get registerThemSent =>
      'Request sent. If nothing happens, you lack the Register permission.';

  @override
  String get resetContent => 'Clear their note and picture';

  @override
  String get userDetails => 'Information';

  @override
  String get userDetailsWaiting => 'Asking the server…';

  @override
  String get userDetailsClient => 'Client';

  @override
  String get userDetailsSystem => 'System';

  @override
  String get userDetailsAddress => 'Address';

  @override
  String get userDetailsCertificate => 'Certificate';

  @override
  String get userDetailsCertificateStrong => 'Vouched for by an authority';

  @override
  String get userDetailsCertificateSelfSigned => 'Made by the client itself';

  @override
  String get userDetailsOnline => 'Connected';

  @override
  String get userDetailsIdle => 'Idle';

  @override
  String get userDetailsWithheld => 'The rest is only shown to a server admin.';

  @override
  String minutes(int count) {
    return '$count min';
  }

  @override
  String get registeredUsers => 'Registered users';

  @override
  String get registeredNobody => 'This server has no registered users.';

  @override
  String get registeredUnregister => 'Remove';

  @override
  String registeredLastSeen(String when) {
    return 'Last seen $when';
  }

  @override
  String get permWrite => 'Edit channel';

  @override
  String get permTraverse => 'See through';

  @override
  String get permEnter => 'Join';

  @override
  String get permSpeak => 'Speak';

  @override
  String get permMuteDeafen => 'Mute and deafen';

  @override
  String get permMove => 'Move others';

  @override
  String get permMakeChannel => 'Make channels';

  @override
  String get permLinkChannel => 'Link channels';

  @override
  String get permWhisper => 'Whisper';

  @override
  String get permTextMessage => 'Write messages';

  @override
  String get permMakeTempChannel => 'Make temporary channels';

  @override
  String get permListen => 'Listen without joining';

  @override
  String aclGrants(String what) {
    return 'grants $what';
  }

  @override
  String aclDenies(String what) {
    return 'denies $what';
  }

  @override
  String get aclSaysNothing => 'says nothing';

  @override
  String aclTitle(String channel) {
    return 'Permissions in $channel';
  }

  @override
  String get aclInherit => 'Also use the parent channel\'s rules';

  @override
  String get aclInherited => 'from the parent channel';

  @override
  String get aclRules => 'Rules';

  @override
  String get aclGroupsHint =>
      'A group is a name an access list can grant rights to. Only riders with an account on this server can be in one.';

  @override
  String get aclGroupNew => 'New group';

  @override
  String get aclGroupCreate => 'Create';

  @override
  String get aclGroupName => 'Group name';

  @override
  String get aclGroupExists => 'There is already a group with that name';

  @override
  String get aclGroupRemove => 'Remove this group';

  @override
  String get aclGroupAddMember => 'Add somebody';

  @override
  String get aclGroupNobody => 'Nobody is in it yet';

  @override
  String get aclGroupNobodyToAdd =>
      'Everybody registered here is already accounted for.';

  @override
  String get aclGroupInherit => 'Take members from the channel above';

  @override
  String get aclGroupInheritable => 'Channels below may use this group';

  @override
  String get aclGroups => 'Groups';

  @override
  String get aclAddRule => 'Add a rule';

  @override
  String get aclRemoveRule => 'Remove this rule';

  @override
  String get aclApplyHere => 'Here';

  @override
  String get aclApplySubs => 'And below';

  @override
  String get aclFor => 'For';

  @override
  String aclGroupNamed(String name) {
    return 'Group: $name';
  }

  @override
  String aclUserNamed(String name) {
    return 'User: $name';
  }

  @override
  String get aclSave => 'Save permissions';

  @override
  String get aclSaved => 'Sent. The server decides what it keeps.';

  @override
  String get aclRuleFor => 'Who is this rule about?';

  @override
  String get aclGroupIn => 'everybody in this channel';

  @override
  String get aclGroupOut => 'everybody outside this channel';

  @override
  String get aclGroupSub => 'everybody in the channels below';

  @override
  String get aclEverybody => 'everybody';

  @override
  String get aclRegistered => 'registered users';

  @override
  String aclGroupMembers(int count) {
    return '$count members';
  }

  @override
  String get aclPermissions => 'Permissions';

  @override
  String get aclTapHint =>
      'Tap a permission to cycle it: not mentioned, granted, denied.';

  @override
  String get listenHere => 'Listen to this channel';

  @override
  String get stopListening => 'Stop listening';

  @override
  String get accessTokens => 'Access tokens';

  @override
  String get accessTokensBody =>
      'A Mumble channel has no password of its own: it lets in a named group, and a token is the word that puts you in one. Whoever runs the server gives you the word. Kept here and presented every time you connect.';

  @override
  String get accessTokenHint => 'The word you were given';

  @override
  String get accessTokenAdd => 'Add';

  @override
  String get accessTokenRemove => 'Remove this token';

  @override
  String get accessTokensNone => 'No tokens for this server.';

  @override
  String accessTokensHeld(int count) {
    return '$count held';
  }

  @override
  String get pocketMode => 'Pocket mode';

  @override
  String get pocketModeBody =>
      'A Bluetooth headset carries a microphone or music, never both. Holding the microphone open for a whole ride therefore costs you the sound of everything else. Pocket mode takes it only while you are talking.';

  @override
  String get experimental => 'Experimental';

  @override
  String get pocketExperimentalBody =>
      'The tap detector was tuned against one short recording, and how often a bump in the road is heard as a tap has never been measured on a ride. It can open the microphone when nobody asked, or miss three deliberate taps.';

  @override
  String get pocketModeHint =>
      'A slider appears at the bottom of the main screen. Slide it and the screen locks; tap the phone three times to talk.';

  @override
  String get pocketHowTo => 'How to use it';

  @override
  String get pocketHowToBody =>
      'Three taps, the locked screen, and the sounds to ride by.';

  @override
  String get pocketSlideOn => 'Slide right to enable pocket mode';

  @override
  String get pocketSlideOff => 'Slide right to disable pocket mode';

  @override
  String get pocketLockedNote =>
      'The rest of the screen is locked on purpose, so nothing is pressed while the phone is in your pocket. Slide above to unlock it.';

  @override
  String get pocketNoHeadset => 'Pocket mode needs a headset';

  @override
  String get pocketNoHeadsetBody =>
      'It is armed and waiting, but with no headset connected there is no hands-free profile to give back — which is the whole reason for closing the microphone. So the microphone stays open and nothing is listening for taps. Turn a headset on and it starts working by itself, including one that has dropped and come back.';

  @override
  String pocketCountdown(int seconds) {
    return '$seconds s until the microphone closes';
  }

  @override
  String get pocketMicOpen => 'Microphone open';

  @override
  String get pocketTapToSpeak => 'Tap the phone three times to speak';

  @override
  String get pocketMicPhone => 'Phone microphone';

  @override
  String get pocketMicHelmet => 'Helmet microphone';

  @override
  String get pocketMicWired => 'Wired headset';

  @override
  String get pocketMicUsb => 'USB microphone';

  @override
  String get pocketTutorialTitle => 'Riding with the phone away';

  @override
  String get pocketTutorialWhyTitle => 'Music stays sharp until you talk';

  @override
  String get pocketTutorialWhyBody =>
      'While nobody is talking the app hands the headset back, so music and the group play at full quality. Tapping the phone takes the microphone for as long as you are speaking, and it is given back after a stretch of quiet.';

  @override
  String get pocketTutorialTapsTitle => 'Three taps, within three seconds';

  @override
  String get pocketTutorialTapsBody =>
      'Tap the phone firmly three times — through a jacket, a tank bag or a pocket — and the microphone opens. Three dots above the slider fill as each tap is counted, and you will hear a note for each one: three rising notes that make a chord when all three land.';

  @override
  String get pocketTutorialLockTitle => 'The screen locks itself';

  @override
  String get pocketTutorialLockBody =>
      'Every control except the slider stops responding, so a phone moving against your leg cannot hang up the call or change a setting. Slide the red slider to unlock.';

  @override
  String get pocketTutorialSoundTitle => 'Listen, do not look';

  @override
  String get pocketTutorialSoundBody =>
      'Two rising tones mean the microphone is open and the others can hear you. Two falling tones mean it has closed. Those are the sounds to ride by. Taps are heard by the phone\'s own microphone, so while a headset is carrying your voice, tapping does nothing — stop talking instead and the microphone hands itself back.';

  @override
  String get pocketTutorialNext => 'Next';

  @override
  String get pocketTutorialStart => 'Start pocket mode';

  @override
  String get captureIdle => 'Hand the microphone back after a silence';

  @override
  String captureIdleBody(int seconds) {
    return 'In pocket mode the microphone closes itself after $seconds seconds in which you have not spoken, and tapping the phone opens it again. This is the way back, because a tap on a helmet cannot be told from the road.';
  }

  @override
  String get micPushToTalkBlockedByPocket =>
      'Unavailable while pocket mode is on: a button cannot be instant if the microphone is closed until you tap.';

  @override
  String get micModeLockedWhileConnected =>
      'The microphone mode cannot change during a call, because other riders are told which one you are using when you connect. Disconnect to change it.';

  @override
  String diagRecordingDroppedMotion(int count) {
    return '$count motion readings lost — storage could not keep up';
  }

  @override
  String get pocketBlockedByPushToTalk =>
      'Unavailable while the microphone mode is push to talk: a button cannot be instant if the microphone is closed until you tap. Choose voice activated or open mic first.';

  @override
  String get globalHotkey => 'Global';

  @override
  String get globalHotkeyTooltip =>
      'Work even when MumbleWay is in the background';

  @override
  String get globalHotkeyUnavailable =>
      'Not working in the background: the system or another app already uses this shortcut';

  @override
  String get globalHotkeyRequiresModifier =>
      'Global hotkeys require a modifier or an F-key';
}
