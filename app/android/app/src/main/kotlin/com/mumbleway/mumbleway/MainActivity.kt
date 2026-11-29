package com.mumbleway.mumbleway

import android.content.Intent
import android.net.Uri
import android.os.Build
import android.provider.Settings
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import io.flutter.embedding.android.FlutterActivity
import io.flutter.embedding.engine.FlutterEngine
import io.flutter.plugin.common.MethodChannel
import org.json.JSONObject
import java.io.File
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * Hosts the Flutter engine and bridges the floating overlay.
 *
 * The overlay lives in a foreground service rather than here so that it
 * survives the activity being backgrounded, which is the normal case: the rider
 * is looking at a navigation app, not at us.
 */
class MainActivity : FlutterActivity() {

    private var channel: MethodChannel? = null
    private var buttonChannel: MethodChannel? = null
    private var logChannel: MethodChannel? = null
    private var secretsChannel: MethodChannel? = null
    private val secretsLock = Any()

    /// Puts the phone into a call and points it at the headset's microphone.
    ///
    /// Lazily built: it reaches for the audio service, and there is no need to
    /// do that on an activity that never makes a call.
    private val audioRouting by lazy { AudioRouting(applicationContext) }

    /// A `mumble://` link the app was launched with, held until Dart asks.
    ///
    /// A cold start delivers the intent long before the interface exists, so
    /// pushing it down the channel then would send it into a void. Kept here
    /// and handed over on request instead; see [DeepLinks].
    private var pendingLink: String? = null

    private var linkChannel: MethodChannel? = null

    override fun onCreate(savedInstanceState: android.os.Bundle?) {
        // Before anything else, so a crash while the engine is still coming up
        // is reported rather than being the one kind that gets away.
        CrashReporter.install(this)
        super.onCreate(savedInstanceState)

        // A report from last time that was never shown — which happens when
        // the crash was violent enough that the reporting activity could not
        // be started at all. Better late than lost.
        CrashReporter.pending(this)?.let { report ->
            startActivity(
                Intent(this, CrashActivity::class.java)
                    .putExtra(CrashActivity.EXTRA_REPORT, report)
                    .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
            )
        }
    }

    override fun configureFlutterEngine(flutterEngine: FlutterEngine) {
        super.configureFlutterEngine(flutterEngine)

        // Invitation links. Also how a code scanned by the phone's own camera
        // app arrives: it recognises the scheme and offers to open us.
        MethodChannel(
            flutterEngine.dartExecutor.binaryMessenger,
            "mumbleway/links",
        ).also { channel ->
            linkChannel = channel
            channel.setMethodCallHandler { call, result ->
                when (call.method) {
                    "initialLink" -> {
                        result.success(pendingLink)
                        // Handed over once. A rider who backs out of the form
                        // and later rotates the screen should not have it
                        // reappear as though the link had just arrived.
                        pendingLink = null
                    }
                    else -> result.notImplemented()
                }
            }
        }

        // The launching intent, if this is a cold start from a link. Put aside
        // rather than sent: the channel exists by now, but Dart has not run a
        // line yet and so has nothing listening on the other end of it. It is
        // collected by the first `initialLink`.
        pendingLink = linkIn(intent) ?: pendingLink

        // Before anything can start the audio engine.
        //
        // cpal reaches Android's audio APIs through ndk_context, which is a
        // JVM pointer and an application Context that something is expected to
        // have registered. In an ndk-glue app the generated main does it; a
        // Flutter app has no such main, so nothing did, and playing a stream
        // panicked with "android context was not initialized" — which reached
        // the user as "audio device did not start" ten seconds later, from a
        // different thread, with the real message written to a stderr that
        // Android discards.
        nativeSetAndroidContext(applicationContext)

        // Attempted here for the case where the permission is already granted
        // from a previous run; otherwise it starts as soon as it is granted.
        startKeepAliveService()

        // Brings the app forward when the floating window is tapped.
        OverlayService.onOpenApp = {
            runOnUiThread {
                // No NEW_TASK. The manifest gives this activity an empty
                // taskAffinity, so NEW_TASK belongs to no existing task and
                // Android obliges by making another one — which is how tapping
                // the window produced a second running copy of the app. Started
                // from the activity's own context, none is needed: REORDER and
                // SINGLE_TOP bring the instance that already exists forward.
                startActivity(
                    Intent(this, MainActivity::class.java).apply {
                        addFlags(
                            Intent.FLAG_ACTIVITY_REORDER_TO_FRONT or
                                Intent.FLAG_ACTIVITY_SINGLE_TOP,
                        )
                    },
                )
            }
        }

        // The microphone, which nothing had ever asked for.
        //
        // Android grants no dangerous permission from the manifest alone, so
        // recording returned silence on every device: streams opened, the
        // meter sat at zero, and nothing anywhere said why. Answered on the
        // same channel iOS uses, so the Dart side keeps one code path.
        val sessionChannel =
            MethodChannel(
                flutterEngine.dartExecutor.binaryMessenger,
                "mumbleway/audioSession",
            )
        // Pushed rather than polled: the rider needs to know while it is
        // happening, and a poll would either miss a short theft or cost a
        // wake-up a second for the whole of every ride.
        audioRouting.onSilenced = { silenced ->
            runOnUiThread { sessionChannel.invokeMethod("micSilenced", silenced) }
        }
        // Same shape, and the same reason: the route moving under a ride is not
        // something a poll would catch in time, and the Dart side has no way to
        // ask — `activate` is the only call that reports a route, so without
        // this the engine's idea of it is frozen at the last connect.
        // Into the engine's log, where the panel draws it and a shared
        // recording carries it. See `AudioRouting.onEvent`.
        audioRouting.onEvent = { line ->
            runOnUiThread { sessionChannel.invokeMethod("sessionEvent", line) }
        }
        audioRouting.onRouteChanged = { route ->
            runOnUiThread {
                sessionChannel.invokeMethod(
                    "routeChanged",
                    mapOf(
                        "route" to route,
                        "headset" to audioRouting.headsetPresent(),
                        // Set once, on the report that follows moving the call
                        // back onto a returning headset: the engine has to
                        // rebuild its streams to follow the microphone.
                        "sessionRebuilt" to audioRouting.takeSessionRebuilt(),
                        // Android has never answered a channel count here — it
                        // reports -1, "not known", for the reason the iOS half
                        // documents — so it keeps saying so rather than
                        // inventing a number Dart would believe.
                        "inputChannels" to -1,
                        "sampleRate" to 0.0,
                    ),
                )
            }
        }
        sessionChannel.setMethodCallHandler { call, result ->
            when (call.method) {
                "prepare" -> requestMicrophone(result)
                // There IS a session to take live here, and the belief that
                // there was not is a bug this comment used to assert.
                //
                // Android will not use a headset's microphone merely because a
                // headset is connected. A2DP, the profile a paired headset
                // arrives on, is output-only; the microphone lives on the
                // hands-free profile, and that link is not established until an
                // app declares it is in a call. An app that never declares it
                // gets the phone's own microphone — which inside a helmet at
                // speed records the inside of a helmet at speed, while the
                // headset plays audio perfectly and nothing anywhere reports a
                // fault.
                "activate" -> {
                    if (!hasMicrophone()) {
                        result.success(
                            mapOf("ok" to false, "inputChannels" to 0, "sampleRate" to 0.0)
                        )
                    } else {
                        audioRouting.activate { ok ->
                            result.success(sessionReply(ok))
                        }
                    }
                }
                "startCapture" -> {
                    if (!hasMicrophone()) {
                        result.success(
                            mapOf("ok" to false, "inputChannels" to 0, "sampleRate" to 0.0)
                        )
                    } else {
                        audioRouting.startCapture { ok -> result.success(sessionReply(ok)) }
                    }
                }
                "stopCapture" -> {
                    audioRouting.stopCapture()
                    result.success(sessionReply(true))
                }
                // No `setOthersTalking`: ducking is withdrawn on both
                // platforms and nothing sends it. `AudioRouting` carries why.
                "deactivate" -> {
                    audioRouting.deactivate()
                    result.success(true)
                }
                else -> result.notImplemented()
            }
        }

        // A name to connect under, taken from the device rather than from
        // whoever's QR code was scanned. See DeviceIdentity on the Dart side
        // for why an invitation no longer carries one.
        MethodChannel(
            flutterEngine.dartExecutor.binaryMessenger,
            "mumbleway/identity",
        ).setMethodCallHandler { call, result ->
            when (call.method) {
                "suggestedName" -> result.success(deviceOwnerName())
                else -> result.notImplemented()
            }
        }

        // Whether there is a conversation to keep the processor awake for.
        //
        // Its own channel rather than the overlay's, even though the wake lock
        // happens to live in the same service that draws the window: a rider
        // who has turned the floating island off in settings still makes
        // calls, and the two ideas only share a service by accident of where
        // Android puts a foreground service.
        MethodChannel(
            flutterEngine.dartExecutor.binaryMessenger,
            "mumbleway/power",
        ).setMethodCallHandler { call, result ->
            when (call.method) {
                "callActive" -> {
                    setCallActive(call.arguments == true)
                    result.success(true)
                }
                else -> result.notImplemented()
            }
        }

        // Device-local secret store backed by AndroidKeyStore AES-GCM and stored
        // in noBackupFilesDir so credentials never land in plaintext prefs or
        // cloud backups.
        secretsChannel = MethodChannel(
            flutterEngine.dartExecutor.binaryMessenger,
            "mumbleway/secrets",
        ).also { secrets ->
            secrets.setMethodCallHandler { call, result ->
                when (call.method) {
                    "readAll" -> {
                        try {
                            result.success(readSecretsMap())
                        } catch (e: SecretsUnreadableException) {
                            result.error(
                                "keystore-unreadable",
                                e.message ?: "Secret store could not be decrypted.",
                                null,
                            )
                        } catch (e: Exception) {
                            result.error(
                                "keystore-unreadable",
                                e.message ?: "Failed to read secret store.",
                                null,
                            )
                        }
                    }

                    "writeAll" -> {
                        val raw = call.arguments as? Map<*, *>
                        if (raw == null) {
                            result.error("args", "writeAll expects a map.", null)
                        } else {
                            val updates = mutableMapOf<String, String>()
                            for ((k, v) in raw) {
                                if (k is String && v is String) updates[k] = v
                            }
                            try {
                                writeSecretsUpdates(updates)
                                result.success(null)
                            } catch (e: SecretsUnreadableException) {
                                result.error(
                                    "keystore-unreadable",
                                    e.message ?: "Secret store could not be decrypted.",
                                    null,
                                )
                            } catch (e: Exception) {
                                result.error(
                                    "keystore",
                                    e.message ?: "Failed to store secrets.",
                                    null,
                                )
                            }
                        }
                    }

                    "deleteKeys" -> {
                        val raw = call.arguments as? List<*>
                        if (raw == null) {
                            result.error("args", "deleteKeys expects a list of keys.", null)
                        } else {
                            val keys = raw.filterIsInstance<String>()
                            try {
                                deleteSecretKeys(keys)
                                result.success(null)
                            } catch (e: SecretsUnreadableException) {
                                result.error(
                                    "keystore-unreadable",
                                    e.message ?: "Secret store could not be decrypted.",
                                    null,
                                )
                            } catch (e: Exception) {
                                result.error(
                                    "keystore",
                                    e.message ?: "Failed to update secrets.",
                                    null,
                                )
                            }
                        }
                    }

                    else -> result.notImplemented()
                }
            }
        }

        // The engine's own log, repeated into logcat so a device on a cable can
        // be watched live rather than only questioned through the app's panel
        // afterwards. Same lines either way; this copy is the one reachable
        // while the app is misbehaving.
        val logs = MethodChannel(
            flutterEngine.dartExecutor.binaryMessenger,
            "mumbleway/log",
        )
        logChannel = logs
        logs.setMethodCallHandler { call, result ->
            when (call.method) {
                "write" -> {
                    val lines = call.argument<List<Map<String, Any?>>>("lines")
                    if (lines == null) {
                        result.error("args", "write wants a list of lines.", null)
                    } else {
                        for (line in lines) {
                            val message = line["message"] as? String ?: ""
                            when (line["level"] as? Int ?: 2) {
                                0, 1 -> android.util.Log.d(LOG_TAG, message)
                                3 -> android.util.Log.w(LOG_TAG, message)
                                4 -> android.util.Log.e(LOG_TAG, message)
                                else -> android.util.Log.i(LOG_TAG, message)
                            }
                        }
                        result.success(null)
                    }
                }

                else -> result.notImplemented()
            }
        }

        val ch = MethodChannel(
            flutterEngine.dartExecutor.binaryMessenger,
            "mumbleway/overlay",
        )
        channel = ch

        // Button presses on the overlay come back into Dart, which owns the
        // transmit state; one source of truth keeps the overlay and the in-app
        // button from disagreeing.
        OverlayService.onTransmit = { pressed ->
            runOnUiThread { ch.invokeMethod("setTransmitting", pressed) }
        }
        OverlayService.onToggleMute = {
            runOnUiThread { ch.invokeMethod("toggleMute", null) }
        }
        OverlayService.onToggleDeafen = {
            runOnUiThread { ch.invokeMethod("toggleDeafen", null) }
        }

        // Bluetooth media buttons captured by the service's media session.
        // Dart owns the key-to-action binding, so this only reports what was
        // pressed rather than deciding what it means.
        val buttons = MethodChannel(
            flutterEngine.dartExecutor.binaryMessenger,
            "mumbleway/buttons",
        )
        buttonChannel = buttons
        buttons.setMethodCallHandler { call, result ->
            when (call.method) {
                // "A media button is bound or being learned". Answered for the
                // settings screen, but it does not move the media session:
                // a saved binding is only used during a call, which holds the
                // session itself, and holding it while idle would put us
                // ahead of the rider's music player.
                "captureMediaButtons" -> {
                    val want = call.arguments as? Boolean ?: false
                    result.success(if (want) "listening" else "idle")
                }
                // Learning a button is the one reason to hold the session
                // outside a call: the press has to reach us to be learned.
                "learnMediaButtons" -> {
                    val learning = call.arguments as? Boolean ?: false
                    OverlayService.setMediaListening(learning)
                    result.success(null)
                }
                else -> result.notImplemented()
            }
        }
        OverlayService.onMediaButton = { keyCode, pressed ->
            runOnUiThread {
                buttons.invokeMethod(
                    "mediaButton",
                    mapOf("keyCode" to keyCode, "pressed" to pressed),
                )
            }
        }

        ch.setMethodCallHandler { call, result ->
            when (call.method) {
                "isSupported" -> result.success(true)

                "hasPermission" -> result.success(canDrawOverlays())

                "requestPermission" -> {
                    if (!canDrawOverlays()) {
                        // Android only allows this to be granted in Settings;
                        // there is no in-app prompt for it.
                        startActivity(
                            Intent(
                                Settings.ACTION_MANAGE_OVERLAY_PERMISSION,
                                Uri.parse("package:$packageName"),
                            )
                        )
                    }
                    result.success(canDrawOverlays())
                }

                "show" -> {
                    if (!canDrawOverlays()) {
                        result.error(
                            "permission",
                            "Display over other apps is not granted",
                            null,
                        )
                    } else {
                        overlayWanted = true
                        // Only actually put it on screen once the app is behind
                        // something else; see onResume and onPause.
                        if (!inForeground) showOverlayWindow()
                        result.success(true)
                    }
                }

                "hide" -> {
                    overlayWanted = false
                    // The window goes, the service stays: it is what keeps the
                    // call alive in the background, which the rider still wants.
                    hideOverlayWindow()
                    result.success(true)
                }

                "isShowing" -> result.success(OverlayService.isRunning)

                // The window's wording, so it is not stuck in English. Sent
                // separately from the state because it changes when the
                // language does, which is roughly never, while the state
                // changes ten times a second.
                "phrases" -> {
                    @Suppress("UNCHECKED_CAST")
                    val map = call.arguments as? Map<String, String> ?: emptyMap()
                    OverlayService.setPhrases(map)
                    result.success(null)
                }

                // The riders' pictures, by key. Sent whole whenever the set
                // changes — somebody joins, leaves or picks a new picture —
                // rather than with every update, which runs ten times a second
                // and would put kilobytes through the channel each time.
                "avatars" -> {
                    @Suppress("UNCHECKED_CAST")
                    val map = call.arguments as? Map<String, ByteArray> ?: emptyMap()
                    OverlayService.setAvatars(map)
                    result.success(null)
                }

                "update" -> {
                    // Speakers arrive with their levels already on the app's
                    // shared 0..1 scale, so the window cannot draw a different
                    // loudness from the one on the main screen.
                    val speakers = (call.argument<List<Map<String, Any?>>>("speakers")
                        ?: emptyList()).map {
                        OverlaySpeaker(
                            name = it["name"] as? String ?: "",
                            level = ((it["level"] as? Double) ?: 0.0).toFloat(),
                            note = it["note"] as? String ?: "",
                            avatar = it["avatar"] as? String ?: "",
                        )
                    }
                    OverlayService.updateState(
                        OverlayState(
                            speakers = speakers,
                            micMode = call.argument<Int>("micMode") ?: 0,
                            live = call.argument<Boolean>("live") ?: false,
                            connectionText = call.argument<String>("connectionText") ?: "",
                            connectionLevel = call.argument<Int>("connectionLevel") ?: 0,
                            moreSpeakers = call.argument<String>("moreSpeakers") ?: "",
                            othersOnline = call.argument<String>("othersOnline") ?: "",
                            transmitting = call.argument<Boolean>("transmitting") ?: false,
                            connected = call.argument<Boolean>("connected") ?: false,
                            muted = call.argument<Boolean>("muted") ?: false,
                            deafened = call.argument<Boolean>("deafened") ?: false,
                            level = (call.argument<Double>("level") ?: 0.0).toFloat(),
                            threshold = (call.argument<Double>("threshold") ?: 0.0).toFloat(),
                            noiseFloor = (call.argument<Double>("noiseFloor") ?: 0.0).toFloat(),
                            speaking = call.argument<Boolean>("speaking") ?: false,
                        ),
                    )
                    result.success(null)
                }

                else -> result.notImplemented()
            }
        }
    }

    /**
     * The closest thing Android will tell an ordinary app about who owns the
     * device.
     *
     * Not the Google account. `AccountManager` has returned only accounts the
     * calling app itself owns since Android 8 unless it holds `GET_ACCOUNTS`,
     * which is a contacts-class runtime permission — a prompt reading "allow
     * MumbleWay to access your contacts" in order to pre-fill a nickname would
     * be a worse trade than any name is worth, and most riders would refuse it
     * and be right to.
     *
     * What is left needs no permission:
     *
     *  - `Settings.Global.DEVICE_NAME`, which is what the owner typed when the
     *    phone asked what to call it, and is usually a person's name.
     *  - `UserManager.getUserName()`, the profile name, which is "Owner" on a
     *    single-user phone and something better on a multi-user one.
     *
     * Either can be absent or useless; the Dart side rejects the generic
     * answers and falls through to a word pair, so returning junk is safe.
     */
    private fun deviceOwnerName(): String? {
        runCatching {
            Settings.Global.getString(contentResolver, Settings.Global.DEVICE_NAME)
        }.getOrNull()?.takeIf { it.isNotBlank() }?.let { return it }

        runCatching {
            (getSystemService(android.content.Context.USER_SERVICE) as? android.os.UserManager)
                ?.userName
        }.getOrNull()?.takeIf { it.isNotBlank() }?.let { return it }

        return null
    }

    private fun canDrawOverlays(): Boolean =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M) {
            Settings.canDrawOverlays(this)
        } else {
            true
        }

    override fun onDestroy() {
        // The other way out: back-pressed to the end, or finish() called. The
        // recents swipe arrives at the service as onTaskRemoved instead, so
        // both routes need saying.
        if (isFinishing) {
            stopService(Intent(this, OverlayService::class.java))
        }
        // Whatever way the app is leaving, give the route back. A phone left in
        // MODE_IN_COMMUNICATION sends every other app's audio to the earpiece
        // and holds the SCO link open, flattening a headset's battery — and the
        // rider has no way to know that happened or which app to blame.
        audioRouting.deactivate()
        OverlayService.onTransmit = null
        OverlayService.onMediaButton = null
        OverlayService.onToggleMute = null
        OverlayService.onToggleDeafen = null
        OverlayService.onOpenApp = null
        channel?.setMethodCallHandler(null)
        buttonChannel?.setMethodCallHandler(null)
        logChannel?.setMethodCallHandler(null)
        secretsChannel?.setMethodCallHandler(null)
        super.onDestroy()
        if (isFinishing) {
            // The same ending as the recents swipe, and for the same reasons —
            // see `OverlayService.endProcess`.
            //
            // **Stopping the service is not leaving.** Only the swipe route
            // ended the process; this one stopped the foreground service and
            // returned, and everything the service was declared to keep alive
            // kept running: the Rust capture worker, the diagnostic recorder,
            // the encoder and the open sockets, in a cached process with no
            // interface.
            //
            // On a device that cost 8 minutes and read as a chain fault. With
            // the microphone-typed foreground service gone, Android stops
            // handing the process microphone data — and hands it *silence*
            // rather than an error, so nothing failed. The orphaned engine went
            // on capturing digital zero, wrote three recordings of it, and was
            // killed by the system 8.5 minutes later for excessive CPU. The
            // ride it recorded looked exactly like a noise gate that would not
            // open.
            android.os.Process.killProcess(android.os.Process.myPid())
        }
    }

    /** Hands the app Context to the Rust audio backend. See the call site. */
    private external fun nativeSetAndroidContext(context: android.content.Context)

    /** Held while the system dialog is up, so the reply reaches the caller. */
    private var micPermissionResult: MethodChannel.Result? = null

    /**
     * Asks for the microphone, answering in the shape the iOS side uses.
     *
     * `inputChannels` is -1 for "not asked", which is what tells the Dart side
     * that a granted permission is enough and it should not go looking for a
     * channel count this platform does not report here.
     */
    private fun requestMicrophone(result: MethodChannel.Result) {
        if (hasMicrophone()) {
            startKeepAliveService()
            result.success(mapOf("granted" to true, "inputChannels" to -1, "sampleRate" to 0.0))
            return
        }
        micPermissionResult = result
        requestPermissions(arrayOf(android.Manifest.permission.RECORD_AUDIO), MIC_REQUEST)
    }

    override fun onRequestPermissionsResult(
        requestCode: Int,
        permissions: Array<out String>,
        grantResults: IntArray,
    ) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        if (requestCode != MIC_REQUEST) return
        val ok = grantResults.isNotEmpty() &&
            grantResults[0] == android.content.pm.PackageManager.PERMISSION_GRANTED
        // Now that it is allowed, the service that keeps the call alive in the
        // background may legally start.
        if (ok) startKeepAliveService()
        micPermissionResult?.success(
            mapOf("granted" to ok, "inputChannels" to if (ok) -1 else 0, "sampleRate" to 0.0),
        )
        micPermissionResult = null
    }

    /** Whether the user has the floating window switched on. */
    private var overlayWanted = false

    /**
     * Starts true, because the activity is on its way to the front by the time
     * anything can ask.
     *
     * It started false, and Dart switches the window on during startup — before
     * onResume has run — so the first thing on screen was the floating window,
     * with the app behind it and no way through.
     */
    private var inForeground = true

    private fun serviceIntent(action: String) =
        Intent(this, OverlayService::class.java).setAction(action)

    /**
     * Keeps the process alive whether or not a window is wanted.
     *
     * The service and the window are separate concerns. Android suspends a
     * process with nothing in the foreground, which stops the audio threads and
     * drops the call; the service is what prevents that, and it has to run even
     * for a rider who never turns the window on.
     *
     * Diagnostic recording depends on this too, and less obviously. From
     * Android 11 a backgrounded app gets silence from the microphone rather
     * than an error, so a rider who starts a recording and pockets the phone —
     * which is the entire use for it — would come back to a file that is the
     * right length and empty. Nothing on either side reports a fault. This
     * service is what makes it not happen, so it must keep running for the
     * whole session and not only while a call is up.
     */
    private fun startKeepAliveService() {
        // Not before the microphone is granted. The service declares itself as
        // type "microphone", and from Android 14 starting one of those without
        // RECORD_AUDIO is a SecurityException, not a refusal — so on a fresh
        // install, where the permission has never been asked for, this took the
        // whole app down with "MumbleWay keeps stopping".
        if (!hasMicrophone()) return
        startForegroundService(serviceIntent(OverlayService.ACTION_START))
    }

    private fun hasMicrophone() =
        checkSelfPermission(android.Manifest.permission.RECORD_AUDIO) ==
            android.content.pm.PackageManager.PERMISSION_GRANTED

    /**
     * What `activate`, `startCapture` and `stopCapture` all answer with.
     *
     * One shape for the three, so the Dart side reads every reply the same way
     * and a route reported by one cannot mean something different from a route
     * reported by another.
     */
    private fun sessionReply(ok: Boolean): Map<String, Any> =
        mapOf(
            "ok" to ok,
            // Which microphone this turned out to be. See
            // `AudioRouting.routeCode` and `Recorded::route`.
            "route" to audioRouting.routeCode,
            // Whether a headset is attached at all, which the route cannot
            // say while the phone's own microphone is the live one. See
            // `AudioRouting.headsetPresent`.
            "headset" to audioRouting.headsetPresent(),
            // Set once, if a reclaim or route switch happened before this
            // reply was constructed.
            "sessionRebuilt" to audioRouting.takeSessionRebuilt(),
            // Android does not offer a channel count before the device is open,
            // and the engine opens it itself. Negative means "not known", which
            // the Dart side distinguishes from zero — and zero, which means
            // "nothing to record from", is a fault only when capture was asked
            // for.
            "inputChannels" to -1,
            "sampleRate" to 0.0,
        )

    private fun showOverlayWindow() {
        if (!canDrawOverlays() || !hasMicrophone()) return
        startForegroundService(serviceIntent(OverlayService.ACTION_SHOW_WINDOW))
    }

    private fun hideOverlayWindow() {
        if (!OverlayService.isRunning) return
        startForegroundService(serviceIntent(OverlayService.ACTION_HIDE_WINDOW))
    }

    /**
     * Tells the service whether a call is up, so it can hold the CPU awake for
     * one and let the phone sleep the rest of the time.
     *
     * Silently ignored when the service is not running, which is the case
     * before the microphone has been granted. There is no call to protect then
     * either, so there is nothing to report.
     */
    private fun setCallActive(active: Boolean) {
        if (!OverlayService.isRunning) return
        startForegroundService(
            serviceIntent(OverlayService.ACTION_SET_CALL_ACTIVE)
                .putExtra(OverlayService.EXTRA_CALL_ACTIVE, active)
        )
    }

    /**
     * The window exists to keep the call reachable while another app is in
     * front, so it has no business being on screen while this one is.
     *
     * Drawing over our own UI is worse than useless: it hides the controls it
     * duplicates, and it cannot be dismissed from the app it is covering. iOS
     * gets this from Picture in Picture, which the system closes on return;
     * Android has to be told, and the activity lifecycle is what knows.
     */
    /**
     * Tied to onStart/onStop rather than onResume/onPause, because "the app is
     * not on screen" is what this is about and only onStop means that.
     *
     * onPause fires whenever the activity merely stops being the top one: a
     * permission dialog, the voice assistant, a notification shade pulled down,
     * the volume panel. All of those leave the app plainly visible underneath,
     * and a floating copy of its own controls would appear over it every time —
     * which is the same "covering our own UI" problem in a form that flickers.
     * onStop is the callback that means the activity is genuinely hidden.
     */
    /// A link arriving while the app is already running.
    ///
    /// `launchMode` is singleTop, so a second link does not build a second
    /// activity — it comes through here instead, and an app that only read the
    /// launching intent would ignore every link after the first.
    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        takeLink(intent)
    }

    /// The invitation [intent] carries, if it carries one.
    ///
    /// **Three shapes, because there are three filters in the manifest.** The
    /// `mumble://` scheme is what the official client registers and what a
    /// camera app offers for a scanned code. `mumble-proxy://` carries a proxy
    /// on its own and means something entirely different — one adds a server,
    /// the other changes how every connection leaves this device — which is
    /// why it has a scheme rather than a parameter. The https form is the one
    /// that survives a messaging app, and Android delivers it here rather than
    /// to a browser once the domain is verified.
    ///
    /// Letting only the scheme through was a real bug, and a quiet one: with
    /// verification working, Android hands the https link straight to this
    /// activity, this function returned null, and the invitation vanished with
    /// no error and no browser fallback to rescue it. Verification *succeeding*
    /// was what broke it.
    ///
    /// **And it happened again with `mumble-proxy`.** The manifest filter was
    /// added and this list was not, so Android matched the intent, started the
    /// activity, handed the link over, and it was dropped here — no error, no
    /// dialog, nothing in the log. A scheme belongs in both places or in
    /// neither.
    ///
    /// The host and path are matched here only to decide whether a link is
    /// worth passing on. What it actually contains is the core's business:
    /// `session::profile::parse_url` unwraps the fragment and rejects anything
    /// that is not an invitation.
    private fun linkIn(intent: Intent?): String? {
        if (intent?.action != Intent.ACTION_VIEW) return null
        val uri = intent.data ?: return null
        val scheme = uri.scheme?.lowercase()
        if (scheme == "mumble" || scheme == "mumble-proxy") return uri.toString()
        if (scheme == "https" || scheme == "http") {
            val host = uri.host?.lowercase()
            val path = uri.path.orEmpty()
            if (host == WEB_INVITE_HOST && path.startsWith(WEB_INVITE_PATH)) {
                return uri.toString()
            }
        }
        return null
    }

    /// Delivers a link that arrived while the app was already running.
    private fun takeLink(intent: Intent?) {
        val url = linkIn(intent) ?: return
        val channel = linkChannel
        if (channel == null) {
            // Nothing to deliver to yet; held for the first `initialLink`.
            pendingLink = url
            return
        }
        // On the main thread: the channel refuses to be used from anywhere
        // else, and onNewIntent is not guaranteed to be on one.
        runOnUiThread { channel.invokeMethod("link", url) }
    }

    override fun onStart() {
        super.onStart()
        inForeground = true
        hideOverlayWindow()
    }

    override fun onStop() {
        super.onStop()
        inForeground = false
        // Not on the way out. onStop runs for a close as well as for a
        // backgrounding, and putting the window up as the app is being
        // dismissed is what left it on screen with nothing behind it.
        if (isFinishing) return
        if (overlayWanted) showOverlayWindow()
    }

    private fun getOrCreateSecretKey(): SecretKey {
        val keyStore = KeyStore.getInstance(ANDROID_KEYSTORE).apply { load(null) }
        val existing = keyStore.getKey(SECRETS_KEY_ALIAS, null) as? SecretKey
        if (existing != null) return existing

        val generator = KeyGenerator.getInstance(
            KeyProperties.KEY_ALGORITHM_AES,
            ANDROID_KEYSTORE,
        )
        generator.init(
            KeyGenParameterSpec.Builder(
                SECRETS_KEY_ALIAS,
                KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT,
            )
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .build(),
        )
        return generator.generateKey()
    }

    private class SecretsUnreadableException(
        message: String,
        cause: Throwable? = null,
    ) : Exception(message, cause)

    private fun readSecretsMap(): MutableMap<String, String> {
        synchronized(secretsLock) {
            val file = File(noBackupFilesDir, SECRETS_FILE)
            if (!file.exists()) return mutableMapOf()
            return try {
                val bytes = file.readBytes()
                if (bytes.size <= GCM_IV_BYTES) {
                    throw SecretsUnreadableException(
                        "Encrypted secret store is empty or truncated.",
                    )
                }

                val iv = bytes.copyOfRange(0, GCM_IV_BYTES)
                val ciphertext = bytes.copyOfRange(GCM_IV_BYTES, bytes.size)
                val keyStore = KeyStore.getInstance(ANDROID_KEYSTORE).apply { load(null) }
                val key = keyStore.getKey(SECRETS_KEY_ALIAS, null) as? SecretKey
                    ?: throw SecretsUnreadableException(
                        "AndroidKeyStore key is missing for existing secret store.",
                    )

                val cipher = Cipher.getInstance(AES_GCM_TRANSFORMATION)
                cipher.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(GCM_TAG_BITS, iv))
                val plain = cipher.doFinal(ciphertext)
                val json = JSONObject(String(plain, Charsets.UTF_8))
                val out = mutableMapOf<String, String>()
                for (k in json.keys()) {
                    val v = json.opt(k)
                    if (v is String) out[k] = v
                }
                out
            } catch (e: SecretsUnreadableException) {
                throw e
            } catch (e: Exception) {
                throw SecretsUnreadableException(
                    e.message ?: "Failed to decrypt secret store.",
                    e,
                )
            }
        }
    }

    private fun writeSecretsUpdates(updates: Map<String, String>) {
        synchronized(secretsLock) {
            val current = readSecretsMap()
            if (updates.isEmpty()) return
            current.putAll(updates)
            writeSecretsFile(current)
        }
    }

    private fun deleteSecretKeys(keys: List<String>) {
        synchronized(secretsLock) {
            val current = readSecretsMap()
            if (keys.isEmpty()) return
            var changed = false
            for (k in keys) {
                if (current.remove(k) != null) changed = true
            }
            if (!changed) return
            if (current.isEmpty()) {
                File(noBackupFilesDir, SECRETS_FILE).delete()
                return
            }
            writeSecretsFile(current)
        }
    }

    private fun writeSecretsFile(map: Map<String, String>) {
        val obj = JSONObject()
        for ((k, v) in map) {
            obj.put(k, v)
        }
        val plain = obj.toString().toByteArray(Charsets.UTF_8)
        val cipher = Cipher.getInstance(AES_GCM_TRANSFORMATION)
        cipher.init(Cipher.ENCRYPT_MODE, getOrCreateSecretKey())
        val iv = cipher.iv
        if (iv.size != GCM_IV_BYTES) {
            throw IllegalStateException("Unexpected GCM IV length: ${iv.size}")
        }
        val ciphertext = cipher.doFinal(plain)
        val payload = ByteArray(iv.size + ciphertext.size)
        System.arraycopy(iv, 0, payload, 0, iv.size)
        System.arraycopy(ciphertext, 0, payload, iv.size, ciphertext.size)

        val dir = noBackupFilesDir
        if (!dir.exists()) dir.mkdirs()
        val target = File(dir, SECRETS_FILE)
        val tmp = File(dir, "$SECRETS_FILE.tmp")
        tmp.writeBytes(payload)
        if (!tmp.renameTo(target)) {
            target.writeBytes(payload)
            tmp.delete()
        }
    }

    private companion object {
        /// Short, because logcat truncates a tag past 23 characters on older
        /// releases and a truncated tag cannot be filtered on.
        const val LOG_TAG = "MumbleWay"
        const val MIC_REQUEST = 4712
        const val SECRETS_KEY_ALIAS = "mumbleway_secrets_v1"
        const val SECRETS_FILE = "secrets.enc"
        const val ANDROID_KEYSTORE = "AndroidKeyStore"
        const val AES_GCM_TRANSFORMATION = "AES/GCM/NoPadding"
        const val GCM_IV_BYTES = 12
        const val GCM_TAG_BITS = 128

        /// Host and path of an https invitation. **Must agree with the
        /// `autoVerify` intent-filter in AndroidManifest.xml and with
        /// `WEB_INVITE_BASE` in core/src/session/profile.rs** — three copies of
        /// the same fact, in three languages, and a disagreement between any
        /// two of them loses invitations silently.
        const val WEB_INVITE_HOST = "zavitax.github.io"
        const val WEB_INVITE_PATH = "/mumbleway/join"

        init {
            // Loading it here rather than leaving it to the first Dart call
            // guarantees JNI_OnLoad has run — and so that the JVM pointer
            // exists — before the Context is handed over.
            System.loadLibrary("rust_lib_mumbleway")
        }
    }
}
