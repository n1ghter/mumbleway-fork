package com.mumbleway.mumbleway

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.res.Configuration
import android.content.pm.ServiceInfo
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.RectF
import android.graphics.drawable.GradientDrawable
import android.media.session.MediaSession
import android.media.session.PlaybackState
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.SystemClock
import android.view.KeyEvent
import android.view.Gravity
import android.view.MotionEvent
import android.view.View
import android.view.WindowManager
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.TextView
import android.graphics.Typeface
import kotlin.math.PI
import kotlin.math.abs
import android.graphics.Matrix
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.BitmapShader
import android.graphics.Shader
import kotlin.math.cos

/**
 * Somebody currently being heard, with their level on the shared 0..1 scale.
 *
 * [note] is what they wrote about themselves, which on this screen is usually
 * where they are and when they are leaving. [avatar] is a key into the pictures
 * the Dart side has handed over, not a picture: an update runs ten times a
 * second and a picture is kilobytes.
 */
data class OverlaySpeaker(
    val name: String,
    val level: Float,
    val note: String = "",
    val avatar: String = "",
)

/**
 * Everything the window draws, in one piece.
 *
 * A single immutable snapshot rather than a dozen setters, because the frame is
 * redrawn whole: half-applied state would show a rider "talking" beside "not
 * connected", and the pair is worse than either.
 */
data class OverlayState(
    val speakers: List<OverlaySpeaker> = emptyList(),
    /** 0 push to talk, 1 voice activated, 2 always on. */
    val micMode: Int = 0,
    /** Whether audio is actually going out, by whatever route. */
    val live: Boolean = false,
    /** Built in Dart, where the counts and the grammar live together. */
    val connectionText: String = "",
    /** 0 idle, 1 well, 2 struggling, 3 lost. Colour only; no words. */
    val connectionLevel: Int = 0,
    val moreSpeakers: String = "",
    /// How many others are within earshot across every server, or that nobody
    /// is. Shown only while the channel is silent.
    val othersOnline: String = "",
    val transmitting: Boolean = false,
    val connected: Boolean = false,
    val muted: Boolean = false,
    val deafened: Boolean = false,
    val level: Float = 0f,
    val threshold: Float = 0f,
    val noiseFloor: Float = 0f,
    val speaking: Boolean = false,
)

/**
 * The floating push-to-talk island.
 *
 * On a motorcycle the phone is normally running a navigation app, so MumbleWay
 * spends most of its life in the background. An overlay window is the only way
 * on Android to keep the talk button reachable without switching apps, and a
 * foreground service is what keeps this process (and the audio engine) alive
 * while another app is in front.
 *
 * The window is deliberately small and draggable: it has to coexist with turn
 * instructions rather than cover them.
 */
class OverlayService : Service() {

    private var windowManager: WindowManager? = null
    private var mediaSession: MediaSession? = null
    private var root: LinearLayout? = null
    private var callView: CallView? = null
    private var onAirView: OnAirView? = null
    private var talkButton: TextView? = null
    private var muteButton: TextView? = null
    private var deafenButton: TextView? = null
    private var wakeLock: android.os.PowerManager.WakeLock? = null
    private val pulseHandler = Handler(Looper.getMainLooper())
    private val mainHandler = Handler(Looper.getMainLooper())
    private var pulsing = false
    private var callActive = false
    private lateinit var layoutParams: WindowManager.LayoutParams

    companion object {
        private const val CHANNEL_ID = "mumbleway_overlay"
        private const val NOTIFICATION_ID = 4711

        /**
         * The card's geometry, in dp, shared by the things that draw on it.
         *
         * Here rather than inline because the on-air light is its own view now
         * and has to be *placed* where [CallView] would have drawn it. Two
         * copies of `w * 0.52f / 2` would agree until one of them was edited,
         * and the symptom would be a light sitting slightly off the middle of
         * the left half — the sort of thing that reads as a rendering bug.
         */
        private const val CARD_W = 300
        private const val CARD_H = 150

        /** Where the card splits into its two halves, as a share of the width. */
        private const val DIVIDER = 0.52f

        /**
         * The two ends of the live pulse.
         *
         * **The light end is exactly the red this replaces, and the pulse
         * darkens from it rather than brightening past it.** "ON AIR" is white
         * lettering on this disc, and white on the old red is already only
         * 3.8:1 — brightening the peak to a genuinely light red measured 2.7:1,
         * which is worse than today at the moment a rider is most likely to
         * glance at it. Going the other way costs nothing: the dark end is
         * 11:1, so the words are *more* legible for half of every cycle and
         * never less than they are now.
         *
         * It still reads as two reds. The disc travels a long way in
         * brightness; it is which end is the new one that changed.
         */
        private val LIVE_DARK = Color.rgb(120, 20, 20)
        private val LIVE_LIGHT = Color.rgb(240, 62, 62)

        /**
         * How fast the pulse is redrawn, and how long one breath takes.
         *
         * 20 fps is enough for a glow: the eye reads brightness far more
         * coarsely than position, and this is one 60x60dp disc rather than a
         * moving edge. The same step the diagnostics graphs already scroll at.
         *
         * It is more frames than the 350 ms blink it replaces — about seven
         * times as many — and still less work, because the light stopped being
         * drawn by the card. 3600 dp² twenty times a second against 45000 dp²
         * just under three: 72 000 against 129 000, a little over half the
         * damaged area per second, for something that now moves smoothly.
         */
        private const val PULSE_STEP_MS = 50L
        private const val PULSE_PERIOD_MS = 900L

        private const val ON_AIR_CY = 56
        private const val ON_AIR_RADIUS = 20
        private const val ON_AIR_HALO = 9

        /**
         * The light's own view, square, with a dp of slack so the halo's
         * antialiased edge is not clipped by its own bounds.
         */
        private const val ON_AIR_BOX = 2 * (ON_AIR_RADIUS + ON_AIR_HALO) + 2

        const val ACTION_START = "com.mumbleway.overlay.START"
        const val ACTION_STOP = "com.mumbleway.overlay.STOP"
        const val ACTION_SHOW_WINDOW = "com.mumbleway.overlay.SHOW_WINDOW"
        const val ACTION_HIDE_WINDOW = "com.mumbleway.overlay.HIDE_WINDOW"

        /** Whether a call is up, or being chased. Carries [EXTRA_CALL_ACTIVE]. */
        const val ACTION_SET_CALL_ACTIVE = "com.mumbleway.overlay.SET_CALL_ACTIVE"
        const val EXTRA_CALL_ACTIVE = "active"

        /** Asked to bring the app back to the front. */
        @Volatile
        var onOpenApp: (() -> Unit)? = null

        /** Set by [MainActivity] so the button can reach the Flutter engine. */
        @Volatile
        var onTransmit: ((Boolean) -> Unit)? = null

        /**
         * The remaining island controls. These toggle rather than set: the
         * island is a second view onto the app's state, never a second copy of
         * it, so it asks for a change and waits to be told the new value.
         */
        @Volatile
        var onToggleMute: (() -> Unit)? = null

        @Volatile
        var onToggleDeafen: (() -> Unit)? = null


        /**
         * Set by [MainActivity] to receive Bluetooth media-button presses as
         * `(androidKeyCode, pressed)`.
         */
        @Volatile
        var onMediaButton: ((Int, Boolean) -> Unit)? = null
        var onMediaCaptureChanged: ((Boolean) -> Unit)? = null

        @Volatile
        private var instance: OverlayService? = null

        val isRunning: Boolean get() = instance != null
        val isCapturingMediaButtons: Boolean get() = instance?.mediaSession != null

        @Volatile
        private var mediaListening = false

        /**
         * Updates whether a media button is being learned, the only reason to
         * hold the media session outside a call. A saved binding alone does
         * not count: it is used during calls, which hold the session anyway.
         */
        fun setMediaListening(listening: Boolean) {
            mediaListening = listening
            val service = instance ?: return
            if (Looper.myLooper() == Looper.getMainLooper()) {
                service.syncMediaSession()
            } else {
                service.mainHandler.post { service.syncMediaSession() }
            }
        }

        /**
         * The window's wording, in the app's language.
         *
         * Held on the companion rather than the instance so the language
         * survives the service being stopped and started, which happens every
         * time the setting is toggled. Without that the window came back in
         * English until the next time Dart happened to send them.
         */
        @Volatile
        private var phrases: Map<String, String> = emptyMap()

        fun setPhrases(map: Map<String, String>) {
            phrases = map
            instance?.callView?.postInvalidate()
            instance?.onAirView?.postInvalidate()
        }

        /**
         * The riders' pictures, by the key their speaker entry names.
         *
         * Decoded once here rather than per frame: this window redraws ten
         * times a second, and decoding a PNG that often would cost more than
         * everything else it draws put together. The whole set arrives at once
         * and replaces what was held, so what is kept is exactly what is in
         * earshot — no pruning rule on this side to get wrong.
         */
        @Volatile
        private var avatars: Map<String, Bitmap> = emptyMap()

        fun setAvatars(pictures: Map<String, ByteArray>) {
            avatars = pictures.mapNotNull { (key, bytes) ->
                val bitmap = try {
                    BitmapFactory.decodeByteArray(bytes, 0, bytes.size)
                } catch (_: Throwable) {
                    null
                }
                if (bitmap == null) null else key to bitmap
            }.toMap()
            instance?.callView?.postInvalidate()
        }

        fun avatar(key: String): Bitmap? = if (key.isEmpty()) null else avatars[key]

        /** Mixes two opaque colours. Channel-wise and in sRGB, which is what
         *  the eye reads off a small glowing disc. */
        private fun lerp(from: Int, to: Int, t: Float): Int {
            val f = t.coerceIn(0f, 1f)
            fun mix(a: Int, b: Int) = (a + (b - a) * f).toInt()
            return Color.rgb(
                mix(Color.red(from), Color.red(to)),
                mix(Color.green(from), Color.green(to)),
                mix(Color.blue(from), Color.blue(to)),
            )
        }

        fun phrase(key: String, fallback: String): String =
            phrases[key]?.takeIf { it.isNotEmpty() } ?: fallback

        /** Pushes the current call state onto the overlay. */
        fun updateState(state: OverlayState) {
            instance?.applyState(state)
        }
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        instance = this
        startAsForeground()
        syncMediaSession()
        // Deliberately no window yet, and deliberately no wake lock yet. The
        // service and the window are separate things: the service is what keeps
        // this process — and with it the audio engine and every connection —
        // alive while another app is in front, and it has to run whether or not
        // the rider wants a window. The lock is narrower still; see
        // [setCallActive].
    }

    /**
     * Whether there is a conversation to protect.
     *
     * Driven from Dart, which is the only side that knows: it covers a session
     * that is up, one being dialled and one being chased through a reconnect,
     * because all three need the CPU and only one of them looks like a call
     * from outside.
     *
     * Deliberately not inferred from whether the floating window is up. A rider
     * who has turned the window off in settings still makes calls, and reading
     * the window's state would have left exactly those riders without a lock —
     * the failure being a conversation that dies when the screen goes off.
     */
    private fun setCallActive(active: Boolean) {
        callActive = active
        if (active) acquireWakeLock() else releaseWakeLock()
        syncMediaSession()
    }

    /**
     * Keeps the CPU running with the screen off, for as long as a call lasts.
     *
     * A foreground service stops Android killing the process, but it does not
     * stop the device suspending: with the screen off in a pocket the audio
     * threads are frozen, which drops the connection and loses whatever was
     * being said. A partial lock leaves the screen off and the CPU awake, which
     * is exactly the state a phone in a tank bag should be in.
     *
     * And exactly the state it should not be in the rest of the time. This used
     * to be taken in `onCreate` and released only when the service died, so
     * merely having opened the app once held the processor awake — through
     * every ride with nothing connected, and every night on a bedside table.
     * Doze could never begin, which is the single most expensive thing an
     * Android app can do to a battery.
     */
    private fun acquireWakeLock() {
        if (wakeLock != null) return
        val pm = getSystemService(Context.POWER_SERVICE) as android.os.PowerManager
        wakeLock = pm.newWakeLock(
            android.os.PowerManager.PARTIAL_WAKE_LOCK,
            "mumbleway:call",
        ).apply {
            setReferenceCounted(false)
            // No timeout: the call lasts as long as the rider says it does, and
            // a lock that expires mid-ride is the bug this prevents.
            acquire()
        }
    }

    private fun releaseWakeLock() {
        wakeLock?.let { if (it.isHeld) it.release() }
        wakeLock = null
    }

    /**
     * Activates or releases the media session according to whether a call is
     * active or a remote button is being learned.
     *
     * Holding an active `STATE_PLAYING` session while idle with nothing bound
     * puts MumbleWay ahead of music apps in the media-button queue and steals
     * headphone play/pause presses.
     */
    private fun syncMediaSession() {
        if (instance !== this) return
        if (mediaListening || callActive) {
            activateMediaSession()
        } else {
            deactivateMediaSession()
        }
    }

    /**
     * Registers and activates a media session so Bluetooth remotes reach us.
     *
     * A handlebar remote is the practical way to key a microphone with gloves
     * on, and most present as a Bluetooth HID device sending media keys. Those
     * only reach an app that owns an *active* media session with a playback
     * state — a session that reports "stopped" is skipped in favour of whatever
     * music app is actually playing.
     */
    private fun activateMediaSession() {
        if (mediaSession != null) return
        val session = MediaSession(this, "MumbleWay")

        session.setCallback(object : MediaSession.Callback() {
            override fun onMediaButtonEvent(intent: Intent): Boolean {
                if (mediaSession !== session) return false
                val event: KeyEvent? =
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                        intent.getParcelableExtra(Intent.EXTRA_KEY_EVENT, KeyEvent::class.java)
                    } else {
                        @Suppress("DEPRECATION")
                        intent.getParcelableExtra(Intent.EXTRA_KEY_EVENT)
                    }
                if (event == null) return false

                // Ignore auto-repeat: holding a remote button should not fire
                // a toggle over and over.
                if (event.repeatCount > 0) return true

                if (event.action != KeyEvent.ACTION_DOWN && event.action != KeyEvent.ACTION_UP) {
                    return false
                }
                val pressed = event.action == KeyEvent.ACTION_DOWN
                onMediaButton?.invoke(event.keyCode, pressed)
                return true
            }
        }, mainHandler)

        session.setPlaybackState(
            PlaybackState.Builder()
                .setActions(
                    PlaybackState.ACTION_PLAY_PAUSE or
                        PlaybackState.ACTION_PLAY or
                        PlaybackState.ACTION_PAUSE or
                        PlaybackState.ACTION_SKIP_TO_NEXT or
                        PlaybackState.ACTION_SKIP_TO_PREVIOUS or
                        PlaybackState.ACTION_STOP,
                )
                // Claiming "playing" is what puts us at the front of the media
                // button queue. The session carries no audio of its own; voice
                // goes through the engine's own stream.
                .setState(PlaybackState.STATE_PLAYING, 0L, 1.0f)
                .build(),
        )
        mediaSession = session
        session.isActive = true
        onMediaCaptureChanged?.invoke(true)
    }

    private fun deactivateMediaSession() {
        val session = mediaSession ?: return
        mediaSession = null
        session.apply {
            setPlaybackState(
                PlaybackState.Builder()
                    .setActions(0L)
                    .setState(PlaybackState.STATE_STOPPED, 0L, 0f)
                    .build(),
            )
            isActive = false
            release()
        }
        onMediaCaptureChanged?.invoke(false)
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            ACTION_STOP -> {
                stopSelf()
                return START_NOT_STICKY
            }
            // Showing and hiding the window leaves the service running, so
            // going back into the app does not tear down the audio engine.
            ACTION_SHOW_WINDOW -> addOverlay()
            ACTION_HIDE_WINDOW -> {
                // Sent when the app comes to the front, which is also the
                // gesture that un-dismisses the window: a rider who put it away
                // and then came back into the app gets it again next time they
                // leave. See [dismissed].
                dismissed = false
                removeOverlay()
            }
            ACTION_SET_CALL_ACTIVE ->
                setCallActive(intent.getBooleanExtra(EXTRA_CALL_ACTIVE, false))
        }
        // Restart if the system kills us: losing the talk button mid-ride is
        // exactly the failure this feature exists to prevent.
        return START_STICKY
    }

    /**
     * The user swiped the app out of the recents list.
     *
     * That is the one unambiguous "I am done" gesture Android offers, and it
     * has to take the window with it. Without this the service outlived the app
     * that owned it — the activity's onStop had already put the window on
     * screen on the way out — leaving a floating control panel for a call that
     * no longer exists and no app behind it to close it from.
     *
     * Stopping here also defeats START_STICKY, which is what would otherwise
     * bring the service back a moment later. That flag is for surviving the
     * system reclaiming memory mid-ride, not for overruling the rider.
     */
    override fun onTaskRemoved(rootIntent: Intent?) {
        removeOverlay()
        stopSelf()
        super.onTaskRemoved(rootIntent)
        endProcess()
    }

    /**
     * Ends the process, so the server finds out the rider has gone.
     *
     * Mumble has no goodbye message. A client leaves by closing its TCP
     * connection, and everyone else learns of it because the server notices the
     * socket close. So "disconnect cleanly" means, in the end, "let the socket
     * close" — and nothing here was doing that.
     *
     * Stopping the service is not enough. The connections are held by the Rust
     * core, on its own threads, in the process — not in the Dart isolate and
     * not in this service. Swiping the app away destroys the activity and the
     * engine with it, but Android keeps the emptied process cached for as long
     * as it feels like, and those threads keep their sockets open the whole
     * time. No close, no notification, so the rider sat on every other rider's
     * list as present and silent until the server's own ping timeout gave up on
     * them, minutes later.
     *
     * Killing the process closes every socket it owns, at once, and the server
     * sees exactly what it would see from a rider who pressed Disconnect. It is
     * a blunt instrument and it is the right one here: the task has been swiped
     * away, there is no interface left to return to, and everything worth
     * keeping was written to disk when it changed rather than on the way out.
     *
     * Only from onTaskRemoved. Backgrounding must never come through here — the
     * whole point of the foreground service is that a call survives the rider
     * looking at their map.
     */
    private fun endProcess() {
        android.os.Process.killProcess(android.os.Process.myPid())
    }

    override fun onDestroy() {
        instance = null
        mainHandler.removeCallbacksAndMessages(null)
        removeOverlay()
        callActive = false
        deactivateMediaSession()
        releaseWakeLock()
        super.onDestroy()
    }

    private fun startAsForeground() {
        val manager = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            val channel = NotificationChannel(
                CHANNEL_ID,
                "Push-to-talk overlay",
                NotificationManager.IMPORTANCE_LOW,
            ).apply {
                description = "Keeps the talk button available over other apps"
                setShowBadge(false)
            }
            manager.createNotificationChannel(channel)
        }

        val open = PendingIntent.getActivity(
            this,
            0,
            Intent(this, MainActivity::class.java),
            PendingIntent.FLAG_IMMUTABLE,
        )

        val notification: Notification = Notification.Builder(this, CHANNEL_ID)
            .setContentTitle("MumbleWay")
            .setContentText("Push-to-talk is available over other apps")
            .setSmallIcon(android.R.drawable.ic_btn_speak_now)
            .setContentIntent(open)
            .setOngoing(true)
            .build()

        // Never fatal.
        //
        // From Android 14 a service typed "microphone" may only start while the
        // app holds RECORD_AUDIO, and the refusal is a SecurityException rather
        // than a return value — so the caller is expected to have checked. It
        // is checked, in MainActivity; this is the belt to that pair of braces,
        // because the states in which the system says no keep growing with each
        // release and none of them is worth taking the app down for. Losing the
        // background service costs a call; crashing costs the ride.
        try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
                // Android 14 insists a foreground service declares why it exists.
                startForeground(
                    NOTIFICATION_ID,
                    notification,
                    ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE,
                )
            } else {
                startForeground(NOTIFICATION_ID, notification)
            }
        } catch (e: Exception) {
            android.util.Log.e("MumbleWay", "could not go foreground: $e")
            stopSelf()
        }
    }

    /**
     * Screen density, read once instead of on every conversion.
     *
     * [dp] is called 33 times in one pass of [CallView.onDraw], and that pass
     * runs up to thirteen times a second while the rider is transmitting — ten
     * from the state updates Dart pushes, three more from the on-air blink.
     * [worthDrawing] holds it below that whenever no meter has moved a whole
     * pixel, which is most of a quiet minute and none of a spoken one.
     * `TypedValue.applyDimension` is not expensive, but it reaches through
     * `resources` for `displayMetrics` every time, which is several hundred
     * lookups a second to answer a question whose answer does not change.
     *
     * Refreshed on a configuration change rather than held for the life of the
     * service: display size is a setting, and a window drawn at the old density
     * would be subtly the wrong size until the next time the rider toggled it
     * off and on.
     */
    private var density = 0f

    private fun dp(value: Int): Int {
        if (density == 0f) density = resources.displayMetrics.density
        return (value * density).toInt()
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        density = resources.displayMetrics.density
        callView?.invalidate()
        onAirView?.invalidate()
    }

    /**
     * The rider put the window away with its close button.
     *
     * **Not the same as switching the feature off**, which is a setting and
     * lives in the app. This is "not right now": it lasts until they go back
     * into the app, and the next time they leave it the window returns. That
     * is how the iOS Picture in Picture frame behaves, and a rider who uses
     * both phones should not have to learn two answers to the same gesture.
     *
     * Deliberately not persisted. A window dismissed on one ride reappearing
     * on the next is the forgiving direction: the alternative is a rider who
     * tapped it once wondering for a week where the talk button went.
     */
    private var dismissed = false

    private fun dismissWindow() {
        dismissed = true
        removeOverlay()
    }

    private fun addOverlay() {
        if (root != null || dismissed) return
        val wm = getSystemService(Context.WINDOW_SERVICE) as WindowManager
        windowManager = wm

        // Laid out like the iOS Picture in Picture frame, because it answers
        // the same two questions and a rider who uses both phones should not
        // have to learn the window twice: what this phone is doing with the
        // microphone on the left, who else is talking on the right.
        //
        // The controls sit under the card rather than beside it. iOS gets three
        // system buttons and no choice about them; Android can offer the real
        // set, and putting them on their own row keeps the card's proportions
        // the same as the iOS one rather than squeezing it sideways.
        val container = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(6), dp(6), dp(6), dp(6))
            background = GradientDrawable().apply {
                cornerRadius = dp(20).toFloat()
                setColor(Color.argb(235, 16, 24, 34))
                setStroke(dp(1), Color.argb(90, 255, 255, 255))
            }
        }

        val card = CallView(this)

        val talk = TextView(this).apply {
            text = phrase("pipTalk", "TALK")
            setTextColor(Color.WHITE)
            textSize = 13f
            gravity = Gravity.CENTER
            setPadding(dp(14), dp(11), dp(14), dp(11))
            background = idleTalkBackground()
        }

        // Glyphs rather than words: the row has to stay narrow enough to leave
        // the navigation app usable, and these are read at a glance at speed.
        // Kotlin string escapes are UTF-16 and take exactly four hex digits, so
        // anything outside the basic plane is written as a surrogate pair
        // rather than with Swift's \u{...} form.
        // No hang-up here, deliberately. A control that ends every call sitting
        // a thumb's width from the one that starts talking is the wrong risk to
        // carry at speed: hitting it by mistake in gloves takes the rider off
        // the air with no obvious way back while moving. Disconnecting is a
        // decision to make stopped, in the app.
        val mute = pill("\uD83C\uDFA4")
        val deafen = pill("\uD83D\uDD0A")
        // Puts the window away without touching the call.
        //
        // **Over the card's top-left corner, where iOS puts it**, rather than on
        // the controls row where it started. Two reasons, and the second was
        // only visible once it shipped. A rider who carries both phones should
        // not have to learn the window twice, which is the same argument that
        // put the card's two halves where they are. And on the controls row it
        // took its width from the only elastic thing there \u2014 the TALK pill,
        // which carries the route and the mode \u2014 so "hands-free \u00B7 voice
        // activated" became "hands-free \u00B7 voice" and the mode, the part that
        // says whether a rider has to press anything to be heard, was the half
        // that got cut.
        //
        // Smaller than the control pills and quieter, because it is not one of
        // them: those three are used while riding, and this is the one whose
        // effect cannot be undone from this window \u2014 dismissing it removes the
        // thing you would undo it with.
        //
        // A multiplication sign rather than a letter x, which is narrow and
        // sits low; this is the glyph every close button on the platform uses.
        val close = cornerClose().apply {
            contentDescription = phrase("pipClose", "Hide this window")
        }

        val controls = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(dp(4), dp(6), dp(4), dp(2))
            addView(
                talk,
                LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f),
            )
            addView(
                mute,
                LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.WRAP_CONTENT,
                    LinearLayout.LayoutParams.WRAP_CONTENT,
                ).apply { leftMargin = dp(6) },
            )
            addView(
                deafen,
                LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.WRAP_CONTENT,
                    LinearLayout.LayoutParams.WRAP_CONTENT,
                ).apply { leftMargin = dp(6) },
            )
        }

        // The card with the close button laid over it rather than beside it.
        // The connection line the corner sits next to is centred in the card's
        // left half rather than anchored to its edge, so a small button in the
        // corner has that corner to itself.
        // Placed where [CallView] would have drawn it, from the same
        // constants: the light's centre is the middle of the card's left half,
        // [ON_AIR_CY] down from the top.
        val light = OnAirView(this)
        val lightCentreX = CARD_W * DIVIDER / 2f
        val lightHalf = ON_AIR_BOX / 2f

        val framedCard = FrameLayout(this).apply {
            addView(card, FrameLayout.LayoutParams(dp(CARD_W), dp(CARD_H)))
            addView(
                light,
                FrameLayout.LayoutParams(
                    dp(ON_AIR_BOX),
                    dp(ON_AIR_BOX),
                    Gravity.TOP or Gravity.START,
                ).apply {
                    leftMargin = dp((lightCentreX - lightHalf).toInt())
                    topMargin = dp(ON_AIR_CY - lightHalf.toInt())
                },
            )
            addView(
                close,
                FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.WRAP_CONTENT,
                    FrameLayout.LayoutParams.WRAP_CONTENT,
                    Gravity.TOP or Gravity.START,
                ).apply {
                    leftMargin = dp(4)
                    topMargin = dp(4)
                },
            )
        }

        container.addView(
            framedCard,
            LinearLayout.LayoutParams(dp(CARD_W), dp(CARD_H)),
        )
        container.addView(controls)

        val type = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            WindowManager.LayoutParams.TYPE_APPLICATION_OVERLAY
        } else {
            @Suppress("DEPRECATION")
            WindowManager.LayoutParams.TYPE_PHONE
        }

        layoutParams = WindowManager.LayoutParams(
            WindowManager.LayoutParams.WRAP_CONTENT,
            WindowManager.LayoutParams.WRAP_CONTENT,
            type,
            // Not focusable, so the navigation app underneath keeps receiving
            // input everywhere except on this small window.
            WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE or
                WindowManager.LayoutParams.FLAG_LAYOUT_NO_LIMITS,
            android.graphics.PixelFormat.TRANSLUCENT,
        ).apply {
            gravity = Gravity.TOP or Gravity.START
            x = dp(12)
            y = dp(140)
        }

        talk.setOnTouchListener { view, event ->
            when (event.action) {
                MotionEvent.ACTION_DOWN -> {
                    talkHeld = true
                    view.background = activeTalkBackground()
                    onTransmit?.invoke(true)
                    true
                }
                MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
                    talkHeld = false
                    view.background = idleTalkBackground()
                    // Anything that changed during the press was skipped rather
                    // than queued, so the next push has to be treated as the
                    // first one: without this a mode changed from the app while
                    // the button was held would never reach it.
                    drawn = null
                    onTransmit?.invoke(false)
                    true
                }
                else -> false
            }
        }

        mute.setOnClickListener { onToggleMute?.invoke() }
        deafen.setOnClickListener { onToggleDeafen?.invoke() }
        close.setOnClickListener { dismissWindow() }
        // Tapping the card anywhere that is not a control brings the app back.
        // Without this the window is a dead end: it is the only thing on screen
        // and there is no way through it to the rest of the app. `DragHandler`
        // only calls this when the touch did not move, so dragging still moves
        // the window rather than opening the app.
        card.setOnClickListener { onOpenApp?.invoke() }

        // Dragging by the card lets the rider move the island clear of whatever
        // the navigation app is showing. The card carries no controls of its
        // own, so nothing is lost by making the whole of it the handle.
        card.setOnTouchListener(DragHandler())
        // Over the card, so without these the window refuses to be dragged —
        // and refuses to open the app — by exactly the patch of itself a rider
        // is most likely to put a thumb on.
        light.setOnTouchListener(DragHandler())
        light.setOnClickListener { onOpenApp?.invoke() }

        wm.addView(container, layoutParams)
        root = container
        callView = card
        onAirView = light
        talkButton = talk
        muteButton = mute
        deafenButton = deafen
    }

    /**
     * Input level with the noise floor and the activation threshold marked on
     * the same scale.
     *
     * The two markers are separate because the gap between them is the margin
     * being tuned. On a bike the floor climbs with road speed, and a meter
     * showing only the threshold makes that look like a control that has
     * drifted rather than wind.
     */
    /**
     * The card, drawn as one piece.
     *
     * A canvas rather than a tree of widgets, for the same reason the iOS frame
     * is one: every element is positioned relative to the others, and expressing
     * that as nested layouts with margins makes a change to one of them move
     * three. The two sides are also meant to stay proportional to each other as
     * the card is resized, which weights and gravities do badly.
     */
    /** What [CallView] and [OnAirView] both need: two paints and a way to
     *  put one line of text somewhere. */
    private abstract inner class Layer(context: Context) : View(context) {
        var state = OverlayState()

        protected val paint = Paint(Paint.ANTI_ALIAS_FLAG)

        /** Kept rather than made per frame: this redraws ten times a second. */
        protected val facePaint = Paint(Paint.ANTI_ALIAS_FLAG or Paint.FILTER_BITMAP_FLAG)
        protected val faceMatrix = Matrix()
        protected val text = Paint(Paint.ANTI_ALIAS_FLAG or Paint.SUBPIXEL_TEXT_FLAG)

        protected fun typeface(bold: Boolean) =
            if (bold) Typeface.DEFAULT_BOLD else Typeface.DEFAULT

        /** Draws one line, returning nothing: every caller places by geometry. */
        protected fun label(
            canvas: Canvas,
            value: String,
            x: Float,
            y: Float,
            sizeDp: Int,
            colour: Int,
            bold: Boolean = false,
            align: Paint.Align = Paint.Align.LEFT,
        ) {
            text.textSize = dp(sizeDp).toFloat()
            text.color = colour
            text.typeface = typeface(bold)
            text.textAlign = align
            canvas.drawText(value, x, y, text)
        }
    }

    /**
     * The on-air light, alone in its own view.
     *
     * **Because it blinks.** It is the only thing on the card that redraws on a
     * timer rather than because something changed: a 350 ms flash while the
     * microphone is open, which is deliberate — a light that is always on is
     * easy to stop noticing, and a channel left keyed open is the failure worth
     * catching. But it lived in [CallView], so every flash re-recorded the
     * display list for the whole 300x150dp card — the connection line, the
     * title, the input meter, four speaker rows and their meters — and damaged
     * that whole area for the compositor, three times a second, over whatever
     * navigation app the rider is actually looking at.
     *
     * Split out, a flash re-records two circles and a word inside 60x60dp. The
     * card is left to redraw when something it shows has changed, which is what
     * [worthDrawing] was always for.
     *
     * It carries [DragHandler] and the card's click listener because it sits on
     * top of the card: without them the window would refuse to be dragged, and
     * refuse to open the app, by exactly the patch of itself a rider is most
     * likely to put a thumb on.
     */
    private inner class OnAirView(context: Context) : Layer(context) {
        /** Where the pulse is in its cycle, 0 dark to 1 light. Driven by
         *  [setPulsing]; ignored unless the microphone is actually open. */
        var phase = 1f

        override fun onDraw(canvas: Canvas) {
            val cx = width / 2f
            val cy = height / 2f
            val radius = dp(ON_AIR_RADIUS).toFloat()

            val colour = when {
                !state.connected -> Color.argb(255, 115, 115, 115)
                // **Sending: a pulse between two reds, not a blink.** It has to
                // be impossible to stop noticing — a channel left keyed open is
                // the failure worth catching — but the blink it replaces went
                // to a tenth of its own opacity on the off beat, so half the
                // time the one control that says "you are on air" was barely
                // there. Both ends of this are unmistakably red; only the
                // brightness moves, so the light is never absent and never
                // still.
                state.live -> lerp(LIVE_DARK, LIVE_LIGHT, phase)
                state.speaking -> Color.argb(255, 64, 199, 115)
                else -> Color.argb(255, 140, 140, 140)
            }

            // Everything below the live case is unchanged and deliberately so:
            // not connected, hearing speech and idle are steady states and read
            // as steady lights.
            if (state.live) {
                paint.color = colour
                paint.alpha = 77
                canvas.drawCircle(cx, cy, radius + dp(ON_AIR_HALO), paint)
            }
            // Sets alpha back to full along with the colour, which is why the
            // halo above does not have to be undone.
            paint.color = colour
            canvas.drawCircle(cx, cy, radius, paint)

            if (state.live) {
                label(
                    canvas, phrase("pipOnAir", "ON AIR"), cx,
                    cy - (text.ascent() + text.descent()) / 2f,
                    10, Color.WHITE, bold = true, align = Paint.Align.CENTER,
                )
            } else {
                label(
                    canvas, "\uD83C\uDFA4", cx,
                    cy - (text.ascent() + text.descent()) / 2f,
                    15, Color.WHITE, align = Paint.Align.CENTER,
                )
            }
        }
    }

    private inner class CallView(context: Context) : Layer(context) {
        private var titleSource: String? = null
        private var titleLines: List<String> = emptyList()

        private val rect = RectF()

        override fun onDraw(canvas: Canvas) {
            val w = width.toFloat()
            val h = height.toFloat()

            // Two halves, because the window answers two questions that have
            // nothing to do with each other. Stacked they read as one list and
            // the eye has to work out which line belongs to which; side by side
            // each half is glanced at rather than read, which is all a rider
            // has time for.
            val divider = (w * DIVIDER)

            paint.color = Color.argb(26, 255, 255, 255)
            canvas.drawRect(divider, dp(14).toFloat(), divider + dp(1), h - dp(14), paint)

            drawConnection(canvas, divider)
            drawTitle(canvas, divider)
            drawMeter(canvas, divider, h)
            drawSpeakers(canvas, divider, w)
        }

        /**
         * One line across the top saying whether the radio is up.
         *
         * Measured and then centred as one piece rather than each part placed
         * against an edge: the phrase changes length as servers come and go, and
         * anchoring the dot would leave the line shuffling sideways every time.
         */
        private fun drawConnection(canvas: Canvas, divider: Float) {
            val value = state.connectionText.ifEmpty {
                phrase("pipNotConnected", "Not connected")
            }
            paint.color = when (state.connectionLevel) {
                1 -> Color.argb(255, 92, 217, 115)
                2 -> Color.argb(255, 250, 191, 64)
                3 -> Color.argb(255, 240, 82, 71)
                else -> Color.argb(255, 128, 128, 128)
            }

            text.textSize = dp(11).toFloat()
            text.typeface = typeface(true)
            val textWidth = text.measureText(value)
            val diameter = dp(8).toFloat()
            val gap = dp(6).toFloat()
            val startX = divider / 2f - (diameter + gap + textWidth) / 2f
            val middle = dp(18).toFloat()

            canvas.drawCircle(startX + diameter / 2f, middle, diameter / 2f, paint)
            // Centred on the dot rather than sharing its top edge, so the two
            // read as one line.
            label(
                canvas, value, startX + diameter + gap,
                middle - (text.ascent() + text.descent()) / 2f,
                11, Color.WHITE, bold = true,
            )
        }

        private fun drawTitle(canvas: Canvas, divider: Float) {
            val value = when {
                !state.connected -> phrase("pipNotConnected", "Not connected")
                state.live -> phrase("pipTalking", "Talking")
                state.deafened -> phrase("pipDeafened", "Deafened")
                state.muted -> phrase("pipMuted", "Muted")
                // Not just "Listening": that reads as though the microphone is
                // open, and the point of this line is to say that it is not.
                else -> phrase("pipListening", "Listening, but\nnot transmitting")
            }

            // Split once per wording rather than once per frame. Only one of
            // the five phrases has a line break in it, and none of them changes
            // between draws unless the call state does.
            if (value != titleSource) {
                titleSource = value
                titleLines = value.split("\n")
            }

            var y = dp(93).toFloat()
            for (line in titleLines) {
                label(
                    canvas, line, divider / 2f, y, 12, Color.WHITE,
                    bold = true, align = Paint.Align.CENTER,
                )
                y += dp(14)
            }

            // Spelled out rather than collected into a list and joined: the
            // list was allocated on every draw to be empty almost every time,
            // and there are only three ways this can come out.
            val badges = when {
                state.muted && state.deafened ->
                    phrase("pipBadgeMuted", "MUTED") + "  ·  " +
                        phrase("pipBadgeDeafened", "DEAFENED")
                state.muted -> phrase("pipBadgeMuted", "MUTED")
                state.deafened -> phrase("pipBadgeDeafened", "DEAFENED")
                else -> null
            }
            if (badges != null) {
                label(
                    canvas, badges, divider / 2f, y + dp(2),
                    10, Color.argb(255, 250, 184, 89),
                    bold = true, align = Paint.Align.CENTER,
                )
            }
        }

        /**
         * Input level with the noise floor and the activation threshold marked
         * on the same scale.
         *
         * The two markers are separate because the gap between them is the
         * margin being tuned. On a bike the floor climbs with road speed, and a
         * meter showing only the threshold makes that look like a control that
         * has drifted rather than wind.
         */
        private fun drawMeter(canvas: Canvas, divider: Float, h: Float) {
            val left = dp(16).toFloat()
            val right = divider - dp(16)
            val barHeight = dp(5).toFloat()
            val top = h - dp(18)
            val r = barHeight / 2f

            rect.set(left, top, right, top + barHeight)
            paint.color = Color.argb(60, 255, 255, 255)
            canvas.drawRoundRect(rect, r, r, paint)

            val span = right - left
            val filled = state.level.coerceIn(0f, 1f)
            if (filled > 0.001f) {
                // Colour only while audio is actually going out, matching the
                // meter on the main screen. The bar still moves off air, so the
                // microphone is visibly alive; the colour is what says somebody
                // is hearing it. The speaker meters on the right keep their
                // colours, because they show other people, who are being heard
                // by definition or would not be listed.
                paint.color = when {
                    !state.live -> Color.argb(255, 140, 140, 140)
                    state.level >= state.threshold -> Color.argb(255, 92, 217, 115)
                    else -> Color.argb(255, 184, 184, 184)
                }
                rect.set(left, top, left + (span * filled).coerceAtLeast(barHeight), top + barHeight)
                canvas.drawRoundRect(rect, r, r, paint)
            }

            tick(canvas, left, span, state.noiseFloor, Color.argb(255, 140, 170, 210), dp(2).toFloat(), top, barHeight)
            tick(canvas, left, span, state.threshold, Color.argb(255, 255, 199, 64), dp(4).toFloat(), top, barHeight)
        }

        private fun tick(
            canvas: Canvas,
            left: Float,
            span: Float,
            value: Float,
            colour: Int,
            overhang: Float,
            top: Float,
            h: Float,
        ) {
            paint.color = colour
            val x = left + span * value.coerceIn(0f, 1f)
            val w = dp(1).toFloat()
            canvas.drawRect(x - w, top - overhang, x + w, top + h + overhang, paint)
        }

        /**
         * Who is being heard, name against the left edge and level against the
         * right, on one line and centred on each other.
         *
         * A meter under its name reads as a second row and costs the height of
         * one; on the same line the pairing is obvious and the list can breathe.
         *
         * **And stood on end, the width of a stroke.** Lying across a quarter
         * of the column it took the room the names need — and a name is what
         * identifies who is talking, where the meter only says how loudly. A
         * column as tall as the line says the same fraction in six pixels.
         */
        private fun drawSpeakers(canvas: Canvas, divider: Float, w: Float) {
            val left = divider + dp(12)
            val right = w - dp(12)

            if (state.speakers.isEmpty()) {
                label(
                    canvas,
                    if (state.connected) phrase("pipNobodySpeaks", "Nobody speaks") else "—",
                    (left + right) / 2f, dp(72).toFloat(), 12,
                    Color.argb(115, 255, 255, 255), align = Paint.Align.CENTER,
                )
                // Underneath, because silence on its own is ambiguous: it says
                // nobody is talking, not whether anybody is there to talk.
                if (state.othersOnline.isNotEmpty()) {
                    // Wrapped rather than cut. The right half is about 120 dp
                    // wide and this sentence does not fit on one line in either
                    // language — trimming it to "Nobody else is here …" loses
                    // the only word that mattered.
                    text.textSize = dp(10).toFloat()
                    text.typeface = typeface(false)
                    var y2 = dp(88).toFloat()
                    for (line in wrap(state.othersOnline, right - left)) {
                        label(
                            canvas, line, (left + right) / 2f, y2, 10,
                            Color.argb(82, 255, 255, 255),
                            align = Paint.Align.CENTER,
                        )
                        y2 += dp(12)
                    }
                }
                return
            }

            label(
                canvas, phrase("pipSpeaking", "SPEAKING"), left, dp(20).toFloat(),
                9, Color.argb(102, 255, 255, 255), bold = true,
            )

            // The first four, without copying them into a list to find out
            // which four. `take` allocated one on every draw.
            val shown = minOf(state.speakers.size, 4)
            val meterWidth = dp(5).toFloat()
            val gap = dp(8).toFloat()
            // A column for the face, kept whether or not there is one to draw,
            // so names line up down the list rather than stepping in and out
            // as riders with and without a picture take turns to speak.
            val faceSize = dp(18).toFloat()
            val faceGap = dp(7).toFloat()
            val textLeft = left + faceSize + faceGap
            val nameWidth = right - textLeft - meterWidth - gap

            var y = dp(42).toFloat()
            for (i in 0 until shown) {
                val speaker = state.speakers[i]
                text.textSize = dp(12).toFloat()
                text.typeface = typeface(true)
                drawFace(canvas, speaker, left, y, faceSize)
                label(
                    canvas, ellipsise(speaker.name, nameWidth), textLeft, y, 12,
                    Color.argb(255, 140, 212, 255), bold = true,
                )
                // What they wrote about themselves, under their name and in the
                // quieter ink: a rider glancing at this window wants who is
                // talking first and where they are second.
                if (speaker.note.isNotEmpty()) {
                    text.textSize = dp(9).toFloat()
                    text.typeface = typeface(false)
                    label(
                        canvas, ellipsise(speaker.note, right - textLeft),
                        textLeft, y + dp(11), 9, Color.argb(140, 255, 255, 255),
                    )
                }

                val barHeight = dp(16).toFloat()
                // `y` is the baseline, not the top: Canvas.drawText measures
                // from there. The visual middle of the line sits at the
                // baseline plus half of (ascent + descent), and ascent is
                // negative, so that lands above it. Getting the sign wrong put
                // the bar below its name, which a fixed nudge then hid at one
                // text size and one density and nowhere else.
                val centre = y + (text.ascent() + text.descent()) / 2f
                val trackTop = centre - barHeight / 2f
                val r = meterWidth / 2f
                rect.set(right - meterWidth, trackTop, right, trackTop + barHeight)
                paint.color = Color.argb(31, 255, 255, 255)
                canvas.drawRoundRect(rect, r, r, paint)

                val level = speaker.level.coerceIn(0f, 1f)
                if (level > 0.001f) {
                    // The same three-colour scale as every meter in the app.
                    paint.color = when {
                        level > 0.85f -> Color.argb(255, 240, 82, 71)
                        level > 0.65f -> Color.argb(255, 250, 191, 64)
                        else -> Color.argb(255, 92, 217, 115)
                    }
                    // Upward from the bottom, like every meter stood on end:
                    // the quiet end is where the fill starts.
                    val filled = (barHeight * level).coerceAtLeast(meterWidth)
                    rect.set(
                        right - meterWidth, trackTop + barHeight - filled,
                        right, trackTop + barHeight,
                    )
                    canvas.drawRoundRect(rect, r, r, paint)
                }
                // Taller when there is a note under the name, so the next
                // rider's row does not sit on it.
                y += if (speaker.note.isEmpty()) dp(24) else dp(34)
            }

            if (state.speakers.size > shown && state.moreSpeakers.isNotEmpty()) {
                label(
                    canvas, state.moreSpeakers, left, y, 10,
                    Color.argb(115, 255, 255, 255),
                )
            }
        }

        /**
         * The rider's picture, round, where a person icon would be.
         *
         * Without one, their initial on a dim disc: an empty gap would let the
         * eye lose which name belongs to which row, and a drawing of a person
         * says no more than the name beside it already does.
         */
        private fun drawFace(
            canvas: Canvas,
            speaker: OverlaySpeaker,
            left: Float,
            baseline: Float,
            size: Float,
        ) {
            // Centred on the name's own middle rather than on its baseline,
            // which Canvas measures text from and which sits below the glyphs.
            text.textSize = dp(12).toFloat()
            val centreY = baseline + (text.ascent() + text.descent()) / 2f
            val radius = size / 2f
            val cx = left + radius
            val bitmap = avatar(speaker.avatar)
            if (bitmap != null) {
                val shader = BitmapShader(bitmap, Shader.TileMode.CLAMP, Shader.TileMode.CLAMP)
                // Scaled to the circle and centred, so a picture that is not
                // square is cropped rather than squashed.
                val scale = size / minOf(bitmap.width, bitmap.height).toFloat()
                faceMatrix.reset()
                faceMatrix.setScale(scale, scale)
                faceMatrix.postTranslate(
                    cx - bitmap.width * scale / 2f,
                    centreY - bitmap.height * scale / 2f,
                )
                shader.setLocalMatrix(faceMatrix)
                facePaint.shader = shader
                canvas.drawCircle(cx, centreY, radius, facePaint)
                facePaint.shader = null
                return
            }
            paint.color = Color.argb(38, 255, 255, 255)
            canvas.drawCircle(cx, centreY, radius, paint)
            val initial = speaker.name.trim().take(1).uppercase()
            if (initial.isNotEmpty()) {
                label(
                    canvas, initial, cx,
                    centreY - (text.ascent() + text.descent()) / 2f,
                    10, Color.argb(150, 255, 255, 255), bold = true,
                    align = Paint.Align.CENTER,
                )
            }
        }

        /**
         * Breaks a sentence onto as many lines as it needs.
         *
         * On whole words, and measured with the caller's current text size, so
         * it stays right if either the wording or the type changes. A word too
         * long for the width on its own is left to overrun rather than being
         * broken mid-word, which is rarer and less misleading than a hyphen
         * nobody asked for.
         */
        private var wrapSource: String? = null
        private var wrapWidth = 0f
        private var wrapSize = 0f
        private var wrapped: List<String> = emptyList()

        private fun wrap(value: String, maxWidth: Float): List<String> {
            // Memoised on its three inputs, because the answer changes when the
            // roster does and the question is asked thirteen times a second.
            // One entry is enough: there is exactly one wrapped sentence on
            // this window, and it is only drawn while nobody is speaking.
            if (value == wrapSource && maxWidth == wrapWidth && text.textSize == wrapSize) {
                return wrapped
            }
            val lines = mutableListOf<String>()
            val current = StringBuilder()
            for (word in value.split(' ')) {
                val length = current.length
                if (length > 0) current.append(' ')
                current.append(word)
                if (length > 0 && text.measureText(current, 0, current.length) > maxWidth) {
                    current.setLength(length)
                    lines.add(current.toString())
                    current.setLength(0)
                    current.append(word)
                }
            }
            if (current.isNotEmpty()) lines.add(current.toString())
            wrapSource = value
            wrapWidth = maxWidth
            wrapSize = text.textSize
            wrapped = lines
            return lines
        }

        /**
         * Trims a name to the room it has, rather than letting it run under
         * the meter.
         *
         * **One measurement, not one per character.** This used to walk the
         * name backwards a letter at a time, measuring `take(cut) + "…"` at
         * each step — so a name that needed trimming cost a Skia text
         * measurement and a fresh string per character it had to lose, for
         * every speaker, on every draw. Four riders with long names came to
         * something like eighty measurements and eighty strings per frame, at
         * thirteen frames a second, to draw four labels that had not changed.
         *
         * `breakText` is the same question asked once: how much of this fits.
         * The answer can differ by a character from the old loop's, because
         * that measured the ellipsis joined to the text and this reserves its
         * width separately — kerning across the join is the difference. A
         * letter either way on a name that is already being cut short is not
         * worth eighty measurements.
         */
        private fun ellipsise(value: String, maxWidth: Float): String {
            if (text.measureText(value) <= maxWidth) return value
            val room = maxWidth - text.measureText("…")
            if (room <= 0f) return "…"
            val fits = text.breakText(value, true, room, null).coerceAtLeast(1)
            return value.take(fits) + "…"
        }
    }

    private fun pill(glyph: String) = TextView(this).apply {
        text = glyph
        setTextColor(Color.WHITE)
        textSize = 13f
        gravity = Gravity.CENTER
        setPadding(dp(9), dp(9), dp(9), dp(9))
        background = pillBackground(active = false)
    }

    /**
     * The close button in the card's top-left corner.
     *
     * Deliberately not a [pill]. It sits *over* the card rather than in a row of
     * its own, so it has to be small enough not to crowd the connection line
     * beside it and quiet enough not to be mistaken for one of the three
     * controls below — which are the ones a rider reaches for while moving.
     * Round rather than rounded-rectangular, and translucent, which is what the
     * platform's own overlay close buttons look like.
     */
    private fun cornerClose() = TextView(this).apply {
        text = "×"
        setTextColor(Color.argb(220, 255, 255, 255))
        textSize = 12f
        gravity = Gravity.CENTER
        setPadding(dp(6), dp(3), dp(6), dp(5))
        background = GradientDrawable().apply {
            shape = GradientDrawable.OVAL
            setColor(Color.argb(140, 0, 0, 0))
            setStroke(dp(1), Color.argb(70, 255, 255, 255))
        }
    }

    private fun pillBackground(active: Boolean) = GradientDrawable().apply {
        cornerRadius = dp(18).toFloat()
        setColor(
            if (active) Color.argb(255, 205, 110, 40) else Color.argb(255, 55, 60, 68),
        )
    }

    private fun idleTalkBackground() = GradientDrawable().apply {
        cornerRadius = dp(22).toFloat()
        setColor(Color.argb(255, 55, 60, 68))
    }

    private fun activeTalkBackground() = GradientDrawable().apply {
        cornerRadius = dp(22).toFloat()
        setColor(Color.argb(255, 52, 152, 219))
    }

    private inner class DragHandler : View.OnTouchListener {
        private var startX = 0
        private var startY = 0
        private var touchX = 0f
        private var touchY = 0f
        private var moved = false

        override fun onTouch(view: View, event: MotionEvent): Boolean {
            when (event.action) {
                MotionEvent.ACTION_DOWN -> {
                    startX = layoutParams.x
                    startY = layoutParams.y
                    touchX = event.rawX
                    touchY = event.rawY
                    moved = false
                    return true
                }
                MotionEvent.ACTION_MOVE -> {
                    val dx = (event.rawX - touchX).toInt()
                    val dy = (event.rawY - touchY).toInt()
                    if (abs(dx) > dp(4) || abs(dy) > dp(4)) moved = true
                    layoutParams.x = startX + dx
                    layoutParams.y = startY + dy
                    root?.let { windowManager?.updateViewLayout(it, layoutParams) }
                    return true
                }
                MotionEvent.ACTION_UP -> {
                    if (!moved) view.performClick()
                    return true
                }
            }
            return false
        }
    }

    private fun applyState(state: OverlayState) {
        val card = callView ?: return
        val talk = talkButton ?: return
        card.post {
            // The state is always taken, whether or not it is drawn: the next
            // real redraw has to show the newest values, not the ones that
            // happened to arrive with it.
            card.state = state

            // The light has a gate of its own, and a narrower one than the
            // card's: it shows three flags and nothing else, so a moving meter
            // or a changing name is not a reason to redraw it. Ahead of the
            // card's gate because that one returns early.
            onAirView?.let { light ->
                val before = light.state
                light.state = state
                if (onAirDiffers(before, state)) light.invalidate()
            }

            val previous = drawn
            if (!worthDrawing(previous, state, card)) return@post
            drawn = state
            card.invalidate()

            // Everything below builds a fresh drawable and assigns it, which
            // invalidates the view whether or not the result differs, so it is
            // behind a gate of its own — and a narrower one than the card's.
            //
            // Narrower on purpose. The card is redrawn for anything a rider can
            // see on it, which includes whether the microphone is currently
            // hearing speech: a flag that flips every time a sentence ends. The
            // buttons show none of that, so redrawing them on it was work for
            // nothing at best, and at worst the bug below.
            if (previous != null && !buttonsDiffer(previous, state)) return@post

            // Not while a finger is down. The touch listener owns the talk
            // button's look for the length of a press, and assigning a fresh
            // drawable underneath it is what took the button back to its idle
            // colour mid-sentence — the rider still holding it, still on air,
            // and the control saying otherwise.
            if (!talkHeld) {
                // The talk button follows whether audio is actually going out,
                // not whether a finger is down: in the hands-free modes nobody
                // holds anything and the microphone still opens, and a button
                // that stayed grey through all of it would be telling the rider
                // they were off air while they were being heard.
                talk.background =
                    if (state.live) activeTalkBackground() else idleTalkBackground()

                // Nothing to hold in the hands-free modes, so the button says so
                // rather than sitting there looking pressable and doing nothing.
                val handsFree = state.micMode != 0
                talk.isEnabled = !handsFree
                talk.alpha = if (handsFree) 0.45f else 1f
                talk.text = when {
                    !handsFree -> phrase("pipTalk", "TALK")
                    state.micMode == 1 -> phrase("pipHandsFreeVoice", "VOICE")
                    else -> phrase("pipHandsFreeAlways", "OPEN")
                }
            }

            muteButton?.background = pillBackground(active = state.muted)
            deafenButton?.background = pillBackground(active = state.deafened)

            setPulsing(state.live)
        }
    }

    /** The last state actually drawn, as against the last one received. */
    private var drawn: OverlayState? = null

    /**
     * Whether a finger is on the talk button right now.
     *
     * The press is the one piece of overlay state that does not come from Dart,
     * and it is authoritative while it lasts: the rider's thumb is on the glass.
     */
    private var talkHeld = false

    private val powerManager: android.os.PowerManager by lazy {
        getSystemService(Context.POWER_SERVICE) as android.os.PowerManager
    }

    /**
     * Whether this update would put anything different on screen.
     *
     * State arrives ten times a second for the whole of a call, and nearly all
     * of it is a level that has moved by a fraction of a pixel. Each push cost
     * a full redraw of the card regardless — the levels, the names, the status
     * line and the badges — and the window is composited over whatever app the
     * rider is actually looking at, so the cost lands on the navigation frame
     * rate as well as on the battery.
     *
     * Two things are being asked here. Is the display even on? And if it is,
     * would the new numbers land on a different pixel from the old ones?
     */
    private fun worthDrawing(previous: OverlayState?, next: OverlayState, card: View): Boolean {
        // Nothing has been drawn yet, or the card has not been laid out and
        // there is no width to reason about. Draw and find out.
        if (previous == null || card.width <= 0) return true

        if (controlsDiffer(previous, next)) return true

        // With the display off the window is not on screen at all. Structural
        // changes above are still applied so that the frame is correct the
        // instant the screen comes back; a meter moving is not.
        if (!powerManager.isInteractive) return false

        // A level is a 0..1 fraction of a bar. The input meter is the widest
        // one on the card at about half its width, so a change that cannot
        // move *that* bar by a whole pixel cannot move any of them.
        val span = card.width / 2f
        fun moved(a: Float, b: Float) = abs(a - b) * span >= 1f

        if (moved(previous.level, next.level) ||
            moved(previous.threshold, next.threshold) ||
            moved(previous.noiseFloor, next.noiseFloor)
        ) {
            return true
        }

        // Names are compared as part of the controls above; this is the pairing
        // of the levels beside them, which by here are known to line up.
        return previous.speakers.indices.any { i ->
            moved(previous.speakers[i].level, next.speakers[i].level)
        }
    }

    /**
     * Whether anything other than a level has changed.
     *
     * Kept apart from the levels because these are what has to be applied even
     * with the screen off: the rider looks at the window in the same movement
     * as waking the phone, and a card that starts on the previous connection
     * state and corrects itself a tenth of a second later reads as a fault.
     */
    /** Everything [OnAirView] reads, and nothing else. */
    private fun onAirDiffers(a: OverlayState, b: OverlayState): Boolean =
        a.connected != b.connected ||
            a.live != b.live ||
            a.speaking != b.speaking

    private fun controlsDiffer(a: OverlayState, b: OverlayState): Boolean =
        a.connectionText != b.connectionText ||
            a.connectionLevel != b.connectionLevel ||
            a.moreSpeakers != b.moreSpeakers ||
            a.othersOnline != b.othersOnline ||
            a.micMode != b.micMode ||
            a.live != b.live ||
            a.connected != b.connected ||
            a.transmitting != b.transmitting ||
            a.muted != b.muted ||
            a.deafened != b.deafened ||
            a.speaking != b.speaking ||
            a.speakers.size != b.speakers.size ||
            a.speakers.indices.any { a.speakers[it].name != b.speakers[it].name }

    /**
     * Whether anything the three buttons actually show has changed.
     *
     * Exactly the fields read when they are rebuilt, and nothing else. The card
     * is a picture of the whole call and is redrawn for any of it; the buttons
     * are three pieces of state, and reassigning their drawables for a speech
     * flag or a moving name is a redraw nobody asked for — over another app's
     * frames, and on the one control the rider may have a thumb on.
     */
    private fun buttonsDiffer(a: OverlayState, b: OverlayState): Boolean =
        a.live != b.live ||
            a.micMode != b.micMode ||
            a.muted != b.muted ||
            a.deafened != b.deafened

    /**
     * Drives the on-air pulse from its own runnable rather than from state
     * pushes, so the rhythm stays even no matter how often there is something
     * new to report.
     *
     * **The phase is read off the clock, not counted.** A timer that fires late
     * — and on a phone under the load a rider's phone is under, it will — would
     * otherwise leave the pulse behind where the elapsed time says it should
     * be, and the error would accumulate for as long as the microphone stayed
     * open. Reading `uptimeMillis` makes a dropped frame a skipped frame rather
     * than a slowed pulse.
     */
    private fun setPulsing(on: Boolean) {
        if (on == pulsing) return
        pulsing = on
        pulseHandler.removeCallbacksAndMessages(null)
        if (!on) {
            onAirView?.let {
                // Parked at the light end, so nothing can leave a stale dark
                // disc behind if the state and the timer ever disagree.
                it.phase = 1f
                it.invalidate()
            }
            return
        }
        val started = SystemClock.uptimeMillis()
        val pulse = object : Runnable {
            override fun run() {
                val light = onAirView ?: return
                val t = (SystemClock.uptimeMillis() - started) % PULSE_PERIOD_MS
                // A cosine rather than a triangle: it lingers at both ends and
                // moves quickest through the middle, which is what reads as
                // breathing instead of as a slider being dragged.
                //
                // **Starting at 1, the light end.** Keying up is the moment the
                // rider is looking for confirmation, and at phase 0 the light
                // would be at its dimmest exactly then. This way going on air
                // looks precisely as it does today — the old red, at once — and
                // the breathing starts from there.
                light.phase =
                    (1f + cos(2.0 * PI * t / PULSE_PERIOD_MS).toFloat()) / 2f
                // 60x60dp, rather than the whole card. This is the only redraw
                // in the window that happens on a timer instead of because
                // something changed, so it is the one worth keeping small.
                light.invalidate()
                pulseHandler.postDelayed(this, PULSE_STEP_MS)
            }
        }
        pulseHandler.post(pulse)
    }

    private fun removeOverlay() {
        val view = root ?: return
        try {
            windowManager?.removeView(view)
        } catch (_: IllegalArgumentException) {
            // Already gone; nothing to undo.
        }
        root = null
        callView = null
        onAirView = null
        // The next window starts blank, so nothing may be skipped as already
        // drawn on it.
        drawn = null
        // The window can go while a thumb is still on the button, and the view
        // that would have reported the release has just been destroyed. Said
        // here instead, because the alternative is a transmit flag stuck on:
        // the app's own talk button would then read the next press as no
        // change at all, and the release after it as the moment to stop —
        // every press inverted, and the first one silent.
        if (talkHeld) {
            talkHeld = false
            onTransmit?.invoke(false)
        }
        talkButton = null
        muteButton = null
        deafenButton = null
        pulseHandler.removeCallbacksAndMessages(null)
        pulsing = false
    }
}
