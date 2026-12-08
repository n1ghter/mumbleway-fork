//! A single server session: connect, authenticate, stay alive, reconnect.

pub mod bans;
pub mod context_actions;
pub mod manager;
pub mod notes;
pub mod peers;
pub mod permissions;
pub mod pings;
pub mod profile;
pub mod quality;
pub mod reconnect;
pub mod types;

pub use reconnect::{BackoffPolicy, ReconnectState};
pub use types::*;

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tokio::sync::mpsc;

use crate::crypto::CryptState;
use crate::error::{CoreError, DisconnectReason, Result};
use crate::net::audio_packet::VoicePacket;
use crate::net::control::{self, ControlReader, ControlWriter};
use crate::net::tls::{self, Identity, TrustPolicy};
use crate::net::voice::{UdpEvent, UdpRetry, VoiceSocket};
use crate::proto::{mumble, version_v1, version_v2, MessageType};

/// How often we ping the server. Mumble drops clients after 30 s of silence.
const PING_INTERVAL: Duration = Duration::from_secs(5);

/// Declare the link dead if the server says nothing at all for this long.
///
/// 15 s is the specified budget: with a 5 s ping interval that is three missed
/// pings — long enough to ride out a brief stall, short enough that a rider
/// hears the drop cue promptly rather than talking into a dead link.
const SERVER_SILENCE_TIMEOUT: Duration = Duration::from_secs(15);

/// Shortest gap between a network-change probe and the previous ping.
///
/// A phone switching between Wi-Fi and cellular can report several changes in
/// a second; one probe answers all of them.
const MIN_PROBE_GAP: Duration = Duration::from_secs(1);

/// Cap on how long the Version/Authenticate/ServerSync exchange may take.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);

/// Shortest interval between answering empty `CryptSetup` nonce requests.
const NONCE_REPLY_COOLDOWN: Duration = Duration::from_secs(1);

/// Clear a user's talking indicator if no voice packet arrives for this long.
const TALKING_TIMEOUT: Duration = Duration::from_millis(600);

/// Most commands held while a handshake is in flight. State setters are
/// coalesced, so this only bounds one-off actions such as text messages.
const MAX_PENDING_COMMANDS: usize = 64;

/// Channels connecting a session to the audio engine.
pub struct AudioBridge {
    /// Encoded Opus frames ready to transmit.
    pub outgoing: mpsc::Receiver<(u64, Vec<u8>, bool)>,
    /// Voice packets received from the server, tagged with the sender's session.
    pub incoming: mpsc::Sender<VoicePacket>,
}

/// Everything needed to run a session.
pub struct SessionConfig {
    pub profile: ServerProfile,
    pub identity: Identity,
    pub client_name: String,
    /// The app's own version, as other MumbleWay clients are told it.
    pub app_version: String,
    /// How this rider transmits, advertised to other MumbleWay clients.
    ///
    /// **In the config rather than settable mid-session, because the mode is
    /// locked for the duration of a connection.** The hello is a connect-time
    /// message, so it is only authoritative if the mode cannot change under it
    /// — see `docs/CAPTURE_ON_DEMAND.md`. One of `peers::mic_mode`'s constants,
    /// or empty to say nothing.
    pub mic_mode_hint: String,
    pub backoff: BackoffPolicy,
}

/// Live, mutable state for one connected session.
struct LiveState {
    self_session: Option<u32>,
    channels: HashMap<u32, ChannelInfo>,
    users: HashMap<u32, UserInfo>,
    crypt: Option<CryptState>,
    transport: Transport,
    stats: NetworkStats,
    /// Last time we heard anything at all from the server.
    last_heard: Instant,
    /// When the current connection became fully established.
    connected_at: Option<Instant>,
    /// Other sessions that have identified themselves as MumbleWay.
    peers: peers::Peers,
    /// Whether this server relays `PluginDataTransmission`, and so whether the
    /// handshake can run at all. Set from the server's `Version`, and set again
    /// by receiving one — receipt is proof, whatever the version said.
    plugin_data: bool,
    /// Our own version, for our own roster entry.
    own_version: String,
    own_mic_mode: String,
    /// When to announce ourselves, and when to stop.
    announcer: peers::Announcer,
    /// The server's measurements of each rider's connection, by session.
    quality: HashMap<u32, quality::Quality>,
    /// Set by a stats reply, cleared when the roster carrying it goes out. One
    /// emit per round of replies rather than one per reply: the roster is the
    /// whole list, and sending it eight times in a second to move eight
    /// indicators would rebuild the interface eight times.
    quality_fresh: bool,
    /// Whose turn it is to be asked about, and when.
    quality_poller: quality::QualityPoller,
    /// What the server says this rider may do, per channel — the root's mask
    /// and the current channel's are the two that matter. See [`permissions`].
    perms: HashMap<u32, u32>,
    /// The last rights reported upward, so an unchanged answer is not sent
    /// again: the server re-sends its cached mask freely.
    rights_sent: Option<permissions::Rights>,
    /// A decrypt nonce from the server, waiting to be applied to whichever half
    /// of this session is holding the cipher. See the `CryptSetup` arm.
    pending_decrypt_iv: Option<Vec<u8>>,
    /// A full cipher rekey from `CryptSetup`, waiting to replace the cipher
    /// held by the live UDP socket once `handle_control` returns.
    pending_crypt: Option<CryptState>,
    /// The server asked for our encrypt nonce, because *its* decryption of
    /// our packets lost step. Answered by whichever half holds the cipher,
    /// like `pending_decrypt_iv`.
    nonce_requested: bool,
    /// When we last answered an empty `CryptSetup` nonce request.
    last_nonce_reply: Option<Instant>,
    /// When to open a new UDP socket after the last one failed.
    udp_retry: UdpRetry,
    /// Which comments and pictures we hold, and which still have to be asked
    /// for. See [`notes`].
    blobs: notes::Blobs,
    /// Channels this client is listening to without having joined them.
    listening: Vec<u32>,
    /// Menu entries this server has registered. Per connection: they are the
    /// server's, and a different server has its own.
    context_actions: context_actions::ContextActions,
    /// The bandwidth allowance this server gave, in bits per second.
    max_bandwidth: Option<u32>,
    /// Round trips this client has measured, which the server stores and hands
    /// to anybody asking about this rider. See [`pings`].
    tcp_ping: pings::PingStats,
    udp_ping: pings::PingStats,
    /// Voice packets received, by the route they arrived on. Reported for the
    /// same reason and in the same message.
    udp_packets: u32,
    tcp_packets: u32,
    /// Last time a non-terminator voice packet arrived from each session.
    last_voice_at: HashMap<u32, Instant>,
    /// The last suppression state reported upward, so the announcement is
    /// made on a change rather than on every roster update.
    suppress_announced: Option<bool>,
    /// Riders somebody has asked to see the details of.
    ///
    /// **Stats replies are not labelled.** The quality poll and an explicit
    /// request come back as the same `UserStats` message, and a server tells
    /// only an admin the client version, the address and the certificate — so
    /// a reply to an ordinary rider's question carries none of the fields that
    /// used to be the signal to report it. The question therefore has to be
    /// remembered: without this, the dialog asked, the answer arrived, and it
    /// sat on "Asking the server…" for ever.
    details_wanted: HashSet<u32>,
    /// A channel whose access list should be read again, and whether the ban
    /// list should be.
    ///
    /// **Not read back in the same breath as the write.** A server rate-limits
    /// these — Murmur's `msgACL` opens its write path with `RATELIMIT` — and a
    /// write followed immediately by a read puts two messages into a bucket
    /// that may only have room for one. The read is the one that gets dropped,
    /// and the screen then shows the state before the change, which reads as
    /// the change having failed. A tick later there is room.
    reread_acl: Option<u32>,
    reread_bans: bool,
    /// Longest text message and longest image this server will take, in
    /// bytes; `0` from the server means "no limit". Exceeding either is
    /// refused with `TextTooLong` — for a picture too, which is the server's
    /// own confusion and not this client's.
    limits: ServerLimits,
    /// Whether this server says Mumble's recording feature is allowed.
    ///
    /// Recorded rather than enforced: this app's diagnostic recording is its
    /// own feature and not the protocol's, and what to do about a server that
    /// says no is a decision, not a default. Carried so that decision can be
    /// made from a fact instead of a guess.
    recording_allowed: Option<bool>,
}

impl LiveState {
    fn new() -> Self {
        Self {
            self_session: None,
            channels: HashMap::new(),
            users: HashMap::new(),
            crypt: None,
            transport: Transport::TcpTunnel,
            stats: NetworkStats::default(),
            last_heard: Instant::now(),
            connected_at: None,
            peers: peers::Peers::default(),
            plugin_data: false,
            own_version: String::new(),
            own_mic_mode: String::new(),
            announcer: peers::Announcer::armed(Instant::now()),
            quality: HashMap::new(),
            quality_fresh: false,
            quality_poller: quality::QualityPoller::default(),
            perms: HashMap::new(),
            rights_sent: None,
            pending_decrypt_iv: None,
            pending_crypt: None,
            nonce_requested: false,
            last_nonce_reply: None,
            udp_retry: UdpRetry::default(),
            blobs: notes::Blobs::default(),
            listening: Vec::new(),
            context_actions: context_actions::ContextActions::default(),
            max_bandwidth: None,
            tcp_ping: pings::PingStats::default(),
            udp_ping: pings::PingStats::default(),
            udp_packets: 0,
            tcp_packets: 0,
            last_voice_at: HashMap::new(),
            recording_allowed: None,
            reread_acl: None,
            reread_bans: false,
            limits: ServerLimits::default(),
            suppress_announced: None,
            details_wanted: HashSet::new(),
        }
    }

    /// What the rider may do, from the two masks that decide it.
    fn rights(&self) -> permissions::Rights {
        permissions::Rights::from_masks(
            self.perms.get(&permissions::ROOT_CHANNEL).copied(),
            self.self_channel(self.self_session)
                .and_then(|c| self.perms.get(&c).copied()),
        )
    }

    /// What the rider may do in every channel the server has answered about.
    ///
    /// Each one combines that channel's own mask with the root's, because the
    /// root is where kicking, banning and registration are decided and they
    /// belong in the same answer — see [`ChannelRights`].
    fn channel_rights(&self) -> Vec<ChannelRights> {
        let root = self.perms.get(&permissions::ROOT_CHANNEL).copied();
        let mut v: Vec<ChannelRights> = self
            .perms
            .iter()
            .map(|(id, mask)| ChannelRights {
                channel_id: *id,
                rights: permissions::Rights::from_masks(root, Some(*mask)),
            })
            .collect();
        v.sort_by_key(|c| c.channel_id);
        v
    }

    fn channel_list(&self) -> Vec<ChannelInfo> {
        let mut v: Vec<ChannelInfo> = self.channels.values().cloned().collect();
        // Occupancy is derived rather than tracked: the server never sends it,
        // and deriving it keeps it correct as users move between channels.
        for c in v.iter_mut() {
            c.user_count = self.users.values().filter(|u| u.channel_id == c.id).count() as u32;
        }
        v.sort_by(|a, b| a.position.cmp(&b.position).then(a.name.cmp(&b.name)));
        v
    }

    /// Finds a channel by name, case-insensitively.
    fn channel_by_name(&self, name: &str) -> Option<u32> {
        self.channels
            .values()
            .find(|c| c.name.eq_ignore_ascii_case(name))
            .map(|c| c.id)
    }

    /// Whether this server will carry our voice at all.
    ///
    /// An admin's mute, or a channel that suppresses us. Either way the server
    /// throws away every packet we send, so there is no reason to send one.
    fn server_silences_us(&self) -> bool {
        self.self_session
            .and_then(|s| self.users.get(&s))
            .map(|u| u.silenced_by_server())
            .unwrap_or(false)
    }

    fn is_locally_muted(&self, session: u32) -> bool {
        self.users.get(&session).is_some_and(|u| u.local_mute)
    }

    /// Which channel a session is currently in, if we know about it.
    fn self_channel(&self, session: Option<u32>) -> Option<u32> {
        session
            .and_then(|s| self.users.get(&s))
            .map(|u| u.channel_id)
    }

    /// Everybody in our own channel whose connection is worth asking about —
    /// **including ourselves**.
    ///
    /// The roster draws these, and they are also the only riders the server
    /// reports packet loss for — see [`quality`].
    ///
    /// **Ourselves used to be excluded, and ours is the one that matters
    /// most.** The meter beside our own name on the server panel had nothing
    /// to draw for the whole session and said "the server has not measured
    /// this connection" for ever, which is a sentence about the server and was
    /// really a question this client never asked. Our own `Ping` round trip is
    /// no substitute: that is the control channel, and it knows nothing about
    /// voice packets lost in either direction.
    fn channel_peers(&self) -> Vec<u32> {
        let Some(mine) = self.self_channel(self.self_session) else {
            return Vec::new();
        };
        self.users
            .values()
            .filter(|u| u.channel_id == mine)
            .map(|u| u.session)
            .collect()
    }

    fn user_list(&self) -> Vec<UserInfo> {
        let mut v: Vec<_> = self
            .users
            .values()
            .cloned()
            .map(|mut u| {
                u.mumbleway = if Some(u.session) == self.self_session {
                    // **Ourselves only where the handshake can run.** Badging
                    // our own row on a server too old to relay it would make
                    // everybody else's missing badge read as "nobody else runs
                    // MumbleWay", when the truth is that nobody can tell.
                    self.plugin_data.then(|| self.own_version.clone())
                } else {
                    self.peers.get(u.session).map(|p| p.version.clone())
                };
                u.quality = self.quality.get(&u.session).copied();
                u.muted_you = self.peers.has_muted_us(u.session);
                u
            })
            .collect();
        v.sort_by_key(|u| u.name.to_lowercase());
        v
    }

    /// Clears `talking` on any user whose last voice packet arrived at least
    /// [`TALKING_TIMEOUT`] ago, returning `true` if any user changed.
    fn expire_stale_talkers(&mut self, now: Instant) -> bool {
        let mut changed = false;
        for u in self.users.values_mut() {
            if u.talking
                && self
                    .last_voice_at
                    .get(&u.session)
                    .is_none_or(|t| now.saturating_duration_since(*t) >= TALKING_TIMEOUT)
            {
                u.talking = false;
                self.last_voice_at.remove(&u.session);
                changed = true;
            }
        }
        changed
    }
}

struct ConnectedAttempt {
    reader: ControlReader,
    writer: ControlWriter,
    udp: Option<VoiceSocket>,
    /// Keep the resolved peer even if the first socket could not be opened.
    voice_peer: Option<std::net::SocketAddr>,
    state: LiveState,
}

enum AttemptOutcome {
    Ended(DisconnectReason),
    Connected(Box<ConnectedAttempt>),
}

/// Session state that runs independently of the command receiver so
/// `Session::run` can race connection attempts against `Disconnect`/`Shutdown`.
struct SessionInner {
    config: SessionConfig,
    events: mpsc::Sender<SessionEvent>,
    audio: AudioBridge,
    reconnect: ReconnectState,
    /// Set when the user accepts a changed certificate.
    accept_cert_once: bool,
}

/// Drives one server connection, reconnecting as needed, until told to shut down.
pub struct Session {
    inner: SessionInner,
    commands: mpsc::Receiver<SessionCommand>,
    pending_commands: VecDeque<SessionCommand>,
}

impl Session {
    pub fn new(
        config: SessionConfig,
        events: mpsc::Sender<SessionEvent>,
        commands: mpsc::Receiver<SessionCommand>,
        audio: AudioBridge,
    ) -> Self {
        let backoff = config.backoff.clone();
        Self {
            inner: SessionInner {
                config,
                events,
                audio,
                reconnect: ReconnectState::new(backoff),
                accept_cert_once: false,
            },
            commands,
            pending_commands: VecDeque::new(),
        }
    }

    /// Main loop: connect, run, decide whether to retry, repeat.
    pub async fn run(mut self) {
        // A session starts idle and only connects once asked.
        self.inner.reconnect.stop();

        loop {
            if self.inner.reconnect.stopped_by_user() {
                match self.wait_for_connect_command().await {
                    Some(true) => self.inner.reconnect.arm(),
                    Some(false) => continue,
                    None => return, // shutdown
                }
            }

            self.inner.set_state(ConnectionState::Connecting).await;
            // The whole connection story passes through this loop, so logging
            // it here covers every attempt and every outcome without scattering
            // lines through the transport. Never the password: this log is
            // shown in the app and meant to be quoted back to us.
            tracing::info!(
                "connecting to {}:{}",
                self.inner.config.profile.host,
                self.inner.config.profile.port
            );

            let outcome = match self.connect_or_abort().await {
                Some(Ok(AttemptOutcome::Connected(conn))) => {
                    self.inner
                        .run_connected(*conn, &mut self.commands, &mut self.pending_commands)
                        .await
                }
                Some(Ok(AttemptOutcome::Ended(reason))) => {
                    self.pending_commands.clear();
                    Ok(reason)
                }
                Some(Err(e)) => {
                    self.pending_commands.clear();
                    Err(e)
                }
                None => return, // shutdown
            };

            let reason = match outcome {
                Ok(r) => r,
                Err(e) => SessionInner::classify(e),
            };

            match self.inner.reconnect.on_disconnect(&reason) {
                None => {
                    if matches!(reason, DisconnectReason::UserRequested) {
                        tracing::info!("disconnected by request");
                    } else {
                        tracing::error!("giving up: {reason}");
                    }
                    if matches!(reason, DisconnectReason::UserRequested) {
                        self.inner
                            .set_state(ConnectionState::Disconnected {
                                reason: reason.to_string(),
                            })
                            .await;
                    } else {
                        self.inner
                            .set_state(ConnectionState::Failed {
                                reason: reason.to_string(),
                            })
                            .await;
                    }
                }
                Some(delay) => {
                    tracing::warn!(
                        "lost connection: {reason} — retry {} in {} ms",
                        self.inner.reconnect.attempt(),
                        delay.as_millis()
                    );
                    self.inner
                        .set_state(ConnectionState::Reconnecting {
                            attempt: self.inner.reconnect.attempt(),
                            retry_in_ms: delay.as_millis() as u64,
                            reason: reason.to_string(),
                        })
                        .await;

                    // Sleep, but stay responsive to Disconnect/Shutdown.
                    if !self.sleep_interruptibly(delay).await {
                        return;
                    }
                }
            }
        }
    }

    /// Runs `connect_and_handshake` while remaining responsive to `Disconnect`
    /// and `Shutdown`. Non-disconnect commands are buffered so nothing is dropped.
    async fn connect_or_abort(&mut self) -> Option<Result<AttemptOutcome>> {
        let user_disconnect = {
            let attempt = self.inner.connect_and_handshake();
            tokio::pin!(attempt);
            loop {
                // The attempt is polled first so a busy command channel cannot
                // starve the handshake; Disconnect and Shutdown still end it
                // on the next poll.
                tokio::select! {
                    biased;
                    res = &mut attempt => return Some(res),
                    cmd = self.commands.recv() => match cmd {
                        Some(SessionCommand::Disconnect) => break true,
                        Some(SessionCommand::Shutdown) | None => break false,
                        // This hint is about a live link, not an instruction
                        // to save and replay during/after a handshake.
                        Some(SessionCommand::NetworkAvailable) => {}
                        Some(other) => queue_pending_command(&mut self.pending_commands, other),
                    },
                }
            }
        };
        // `attempt` is dropped at the end of the block, releasing `&mut self.inner`.
        self.inner.reconnect.stop();
        self.pending_commands.clear();
        if user_disconnect {
            Some(Ok(AttemptOutcome::Ended(DisconnectReason::UserRequested)))
        } else {
            None
        }
    }

    /// Waits for a command while disconnected.
    /// `Some(true)` -> connect, `Some(false)` -> keep waiting, `None` -> shut down.
    async fn wait_for_connect_command(&mut self) -> Option<bool> {
        match self.commands.recv().await {
            Some(SessionCommand::Connect) => Some(true),
            Some(SessionCommand::AcceptCertificate) => {
                self.inner.accept_cert_once = true;
                Some(true)
            }
            Some(SessionCommand::Shutdown) | None => None,
            Some(_) => Some(false),
        }
    }

    /// Sleeps, returning false if we should shut down entirely.
    async fn sleep_interruptibly(&mut self, delay: Duration) -> bool {
        let deadline = tokio::time::sleep(delay);
        tokio::pin!(deadline);
        loop {
            tokio::select! {
                _ = &mut deadline => return true,
                cmd = self.commands.recv() => match cmd {
                    Some(SessionCommand::Disconnect) => {
                        self.inner.reconnect.stop();
                        self.inner
                            .set_state(ConnectionState::Disconnected {
                                reason: "disconnected by user".into(),
                            })
                            .await;
                        return true;
                    }
                    Some(SessionCommand::AcceptCertificate) => {
                        self.inner.accept_cert_once = true;
                        return true; // retry immediately with the new trust decision
                    }
                    Some(SessionCommand::Shutdown) | None => return false,
                    Some(_) => continue,
                }
            }
        }
    }
}

impl SessionInner {
    async fn emit(&self, e: SessionEvent) {
        // A full or closed event channel must never stall the network loop.
        let _ = self.events.try_send(e);
    }

    /// Announces our own voice being silenced by the channel, or allowed again.
    ///
    /// **Read from the roster rather than from the message that changed it.**
    /// A server sends our own `UserState` *before* the `ServerSync` that says
    /// which session we are, so a rider who joins straight into a channel they
    /// may not speak in is suppressed before this client knows who it is —
    /// which is exactly the case a live server produced, with the roster
    /// correct and nothing announced.
    async fn note_suppress(&self, state: &mut LiveState) {
        let Some(now) = state
            .self_session
            .and_then(|s| state.users.get(&s))
            .map(|u| u.suppress)
        else {
            return;
        };
        if state.suppress_announced != Some(now) {
            state.suppress_announced = Some(now);
            self.emit(SessionEvent::SelfSuppressed(now)).await;
        }
    }

    /// Records a bandwidth allowance and reports it upward when it changes.
    ///
    /// Reported rather than acted on here: this session knows its own server's
    /// figure, and the encoder is shared by all of them, so the *smallest*
    /// allowance is the one that decides — which only the layer holding every
    /// session can work out. See `audio::bandwidth::tightest`.
    async fn note_bandwidth(&self, state: &mut LiveState, bps: u32) {
        if state.max_bandwidth == Some(bps) {
            return;
        }
        state.max_bandwidth = Some(bps);
        self.emit(SessionEvent::BandwidthCap(bps)).await;
    }

    /// Reports what the rider may do, when it has changed.
    ///
    /// The server re-sends a channel's mask freely — on every entry, and from
    /// its cache — and an unchanged answer is not news the interface needs.
    async fn push_rights(&self, state: &mut LiveState) {
        let now = state.rights();
        if state.rights_sent != Some(now) {
            state.rights_sent = Some(now);
            self.emit(SessionEvent::Rights(now)).await;
        }
        // Unconditionally, unlike the single answer above: this set changes
        // whenever *any* channel is answered about, and a cheap equality check
        // on a growing map is not worth the chance of swallowing one.
        self.emit(SessionEvent::ChannelRights(state.channel_rights()))
            .await;
    }

    async fn set_state(&self, s: ConnectionState) {
        self.emit(SessionEvent::State(s)).await;
    }

    /// Maps a transport error onto a disconnect reason.
    fn classify(e: CoreError) -> DisconnectReason {
        match e {
            CoreError::Disconnected(r) => r,
            // No reject type reached us here, and both of these mean the
            // server declined this client rather than that it was busy.
            CoreError::Rejected(m) | CoreError::Auth(m) => DisconnectReason::ServerRejected {
                reason: m,
                retry: false,
            },
            CoreError::Timeout(what) => {
                if what == "handshake" {
                    DisconnectReason::HandshakeTimeout
                } else {
                    DisconnectReason::TransportLost(what.to_string())
                }
            }
            // Never a `ServerRejected`: nothing of this reached the server.
            CoreError::Proxy { reason, retry } => DisconnectReason::ProxyRejected { reason, retry },
            CoreError::ProxyAuth(reason) => DisconnectReason::ProxyRejected {
                reason,
                retry: false,
            },
            CoreError::Io(e) => DisconnectReason::TransportLost(e.to_string()),
            other => DisconnectReason::Error(other.to_string()),
        }
    }

    /// Connects and completes the handshake up to `Connected`.
    async fn connect_and_handshake(&mut self) -> Result<AttemptOutcome> {
        let policy = if self.accept_cert_once {
            TrustPolicy::AcceptAny
        } else {
            match &self.config.profile.cert_fingerprint {
                Some(fp) => TrustPolicy::Pinned(fp.clone()),
                None => TrustPolicy::TrustOnFirstUse,
            }
        };

        let (tls_config, observed) = tls::client_config(Some(&self.config.identity), policy)?;
        let conn = control::connect(
            &self.config.profile.host,
            self.config.profile.port,
            &self.config.profile.proxy_chain,
            tls_config,
            observed,
        )
        .await?;

        let control::Connected {
            mut reader,
            mut writer,
            voice_peer,
            observed,
        } = conn;

        if let Some(fp) = observed.fingerprint() {
            let changed = self
                .config
                .profile
                .cert_fingerprint
                .as_ref()
                .is_some_and(|p| !p.eq_ignore_ascii_case(&fp));
            self.emit(SessionEvent::ServerCertificate {
                fingerprint: fp.clone(),
                changed,
            })
            .await;
            // Pin on first successful contact.
            if self.config.profile.cert_fingerprint.is_none() || self.accept_cert_once {
                self.config.profile.cert_fingerprint = Some(fp);
            }
        }
        self.accept_cert_once = false;

        self.set_state(ConnectionState::Handshaking).await;
        let mut state = LiveState::new();
        state.own_version = self.config.app_version.clone();
        state.own_mic_mode = self.config.mic_mode_hint.clone();

        // --- handshake -----------------------------------------------------
        let version = mumble::Version {
            version_v1: Some(version_v1(1, 4, 0)),
            version_v2: Some(version_v2(1, 4, 0)),
            release: Some(self.config.client_name.clone()),
            os: Some(std::env::consts::OS.to_string()),
            os_version: Some(std::env::consts::ARCH.to_string()),
        };
        writer.send(MessageType::Version, &version).await?;

        let auth = mumble::Authenticate {
            username: Some(self.config.profile.username.clone()),
            password: self.config.profile.password.clone(),
            // Presented at the handshake, which is the only moment they can
            // open a channel this client is set to join automatically.
            tokens: self.config.profile.access_tokens.clone(),
            // Empty CELT list plus opus=true advertises an Opus-only client.
            celt_versions: Vec::new(),
            opus: Some(true),
            client_type: Some(0),
        };
        writer.send(MessageType::Authenticate, &auth).await?;

        // Pump messages until ServerSync arrives (or we are rejected).
        let sync_deadline = Instant::now() + HANDSHAKE_TIMEOUT;
        loop {
            if Instant::now() >= sync_deadline {
                return Err(CoreError::Timeout("handshake"));
            }
            let remaining = sync_deadline.saturating_duration_since(Instant::now());
            let (msg_type, payload) = match tokio::time::timeout(remaining, reader.recv()).await {
                Err(_) => return Err(CoreError::Timeout("handshake")),
                Ok(r) => r?,
            };
            state.last_heard = Instant::now();

            if let Some(reason) = self
                .handle_control(msg_type, &payload, &mut state, &mut writer)
                .await?
            {
                return Ok(AttemptOutcome::Ended(reason));
            }
            if state.self_session.is_some() {
                break;
            }
        }

        // Apply any resync nonce or nonce request received during the handshake
        // before `state.crypt` moves into `VoiceSocket`.
        let mut no_udp = None;
        flush_pending_crypt(&mut state, &mut no_udp, voice_peer.is_some(), &mut writer).await?;

        // The announcement is not sent here. It goes out on the first health
        // tick, from the same code that repeats it — see `run_connected`. That
        // tick fires immediately, so it costs nothing, and it leaves one path
        // rather than a first hello here and its repeats elsewhere.

        // Join the remembered default channel. The server places us in the
        // root channel on connect, so this has to be an explicit move; matching
        // by name rather than id keeps it working if the server renumbers.
        if let Some(name) = self.config.profile.auto_join_channel.clone() {
            match state.channel_by_name(&name) {
                Some(id) if Some(id) != state.self_channel(state.self_session) => {
                    let m = mumble::UserState {
                        session: state.self_session,
                        channel_id: Some(id),
                        ..Default::default()
                    };
                    writer.send(MessageType::UserState, &m).await?;
                }
                Some(_) => {}
                None => {
                    self.emit(SessionEvent::Text {
                        from: "MumbleWay".into(),
                        message: format!("Default channel \"{name}\" no longer exists."),
                    })
                    .await;
                }
            }
        }

        // --- UDP setup -----------------------------------------------------
        //
        // No address means voice goes through the tunnel: either the rider
        // asked for that, or the server's own address could not be resolved —
        // and the cipher is kept either way, because the tunnel needs it too.
        let udp = match (voice_peer, state.crypt.take()) {
            (Some(peer), Some(crypt)) => match VoiceSocket::try_bind(peer, crypt).await {
                Ok(mut s) => {
                    let _ = s.send_ping(now_millis()).await;
                    state.udp_retry.reopened();
                    Some(s)
                }
                // UDP unavailable for now; the tunnel still works, and the
                // cipher is kept so UDP can be tried again later.
                Err(err) => {
                    let (e, crypt) = *err;
                    tracing::warn!("could not open the UDP socket ({e}), tunnelling voice");
                    state.crypt = Some(crypt);
                    state.udp_retry.failed(Instant::now());
                    None
                }
            },
            (None, crypt) => {
                state.crypt = crypt;
                tracing::info!("no UDP address for voice; tunnelling it over the control channel");
                None
            }
            (Some(_), None) => None,
        };

        state.connected_at = Some(Instant::now());
        state.transport = Transport::TcpTunnel; // until a pong proves UDP works
                                                // Back up: the next outage starts from the quick attempts again,
                                                // whatever this one cost. Reset here rather than after a spell of
                                                // health — see `reconnect`.
        self.reconnect.note_healthy();
        self.set_state(ConnectionState::Connected).await;
        self.emit(SessionEvent::Channels(state.channel_list()))
            .await;
        self.emit(SessionEvent::Users(state.user_list())).await;

        // Ask what this rider may do here, before they reach for anything that
        // needs it. A server that volunteers the answer costs one extra
        // message; one that does not would otherwise leave every moderation
        // action to be discovered by refusal.
        ask_rights_for(&mut writer, state.self_channel(state.self_session)).await?;

        Ok(AttemptOutcome::Connected(Box::new(ConnectedAttempt {
            reader,
            writer,
            udp,
            voice_peer,
            state,
        })))
    }

    /// The steady-state loop once connected.
    async fn run_connected(
        &mut self,
        conn: ConnectedAttempt,
        commands: &mut mpsc::Receiver<SessionCommand>,
        pending_commands: &mut VecDeque<SessionCommand>,
    ) -> Result<DisconnectReason> {
        let ConnectedAttempt {
            reader,
            mut writer,
            mut udp,
            voice_peer,
            mut state,
        } = conn;
        // From here the reader lives in its own task; see [`spawn_reader`].
        //
        // The guard aborts that task however this connection ends. Without
        // it, a link that died silently left the task parked in `recv()` on a
        // socket that would never answer — and, holding the read half, it kept
        // that socket open too: one task and one connection leaked per ping
        // timeout, for as long as the app ran.
        let (mut messages, _reader_task) = spawn_reader(reader);
        let writer = &mut writer;
        let udp = &mut udp;
        let state = &mut state;

        // **Speech recorded while this session was not connected is thrown
        // away, not sent.** The engine fans every frame out to every session
        // whether or not it is up, and this channel is read only from here, so
        // a session that was reconnecting, handshaking or idle has a queue full
        // of frames from seconds or minutes ago — possibly words meant for
        // another server. Sending them would play stale speech in a burst
        // into whatever channel this server has us in.
        let stale = discard_queued(&mut self.audio.outgoing);
        if stale > 0 {
            tracing::info!("dropped {stale} voice frames queued while not connected");
        }

        while let Some(cmd) = pending_commands.pop_front() {
            match cmd {
                SessionCommand::Disconnect | SessionCommand::Shutdown => {
                    self.reconnect.stop();
                    writer.shutdown().await;
                    return Ok(DisconnectReason::UserRequested);
                }
                c => self.handle_command(c, state, writer).await?,
            }
        }
        let mut was_silenced = state.server_silences_us();

        let mut ping_timer = tokio::time::interval(PING_INTERVAL);
        ping_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // When a ping last went out, so a burst of network events cannot turn
        // into a burst of pings. The first tick fires at once and sets it.
        let mut last_ping = Instant::now();
        let mut health_timer = tokio::time::interval(Duration::from_secs(1));
        health_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        loop {
            // Splitting the borrow keeps `udp` usable inside the select arms.
            let udp_recv = async {
                match udp.as_mut() {
                    Some(s) => s.recv().await.map(Some),
                    None => {
                        // Nothing to poll; park forever so the branch never fires.
                        std::future::pending::<()>().await;
                        Ok(None)
                    }
                }
            };

            tokio::select! {
                // --- control channel ---------------------------------------
                // Cancel-safe: whole messages arrive over a channel, so losing
                // this race can never leave a half-read message on the socket.
                msg = messages.recv() => {
                    let (msg_type, payload) = match msg {
                        Some(Ok(m)) => m,
                        Some(Err(e)) => return Err(e),
                        None => {
                            return Ok(DisconnectReason::TransportLost(
                                "control connection closed".into()));
                        }
                    };
                    state.last_heard = Instant::now();
                    if let Some(reason) = self
                        .handle_control(msg_type, &payload, state, writer)
                        .await?
                    {
                        return Ok(reason);
                    }
                    // Applied here because this is where the cipher is: the UDP
                    // socket owns it while one exists, and `state.crypt` only
                    // before the socket is built.
                    flush_pending_crypt(state, udp, voice_peer.is_some(), writer).await?;
                }

                // --- UDP voice ---------------------------------------------
                ev = udp_recv => {
                    match ev {
                        Ok(Some(UdpEvent::Voice(p))) => {
                            state.udp_packets = state.udp_packets.saturating_add(1);
                            self.on_voice(p, state).await;
                        }
                        Ok(Some(UdpEvent::Pong { rtt })) => {
                            state.stats.udp_ping_ms = rtt.as_secs_f32() * 1000.0;
                            state.stats.udp_pings = state.stats.udp_pings.wrapping_add(1);
                            state.udp_ping.record(state.stats.udp_ping_ms);
                            state.udp_retry.proven();
                            if state.transport != Transport::Udp {
                                state.transport = Transport::Udp;
                                tracing::info!("voice now direct over UDP");
                                self.emit(SessionEvent::TransportChanged(Transport::Udp)).await;
                            }
                        }
                        Ok(Some(UdpEvent::ResyncNeeded)) => {
                            // An empty CryptSetup means "tell me your nonce".
                            // Until this existed, a cipher that lost step
                            // stayed lost: every packet failed, the link looked
                            // healthy, and voice simply stopped arriving.
                            tracing::warn!("voice decryption out of step, asking the server to resync");
                            let m = mumble::CryptSetup::default();
                            writer.send(MessageType::CryptSetup, &m).await?;
                        }
                        Ok(Some(UdpEvent::Rejected(_))) | Ok(None) => {}
                        Err(e) => {
                            // The UDP socket died; drop to the tunnel rather than
                            // tearing down a working control connection — and
                            // keep the cipher, so a new socket can be opened
                            // once the network settles. See `UdpRetry`.
                            tracing::warn!("UDP socket error: {e}");
                            if let Some(s) = udp.take() {
                                state.crypt = Some(s.into_crypt());
                            }
                            state.udp_retry.failed(Instant::now());
                            if state.transport != Transport::TcpTunnel {
                                state.transport = Transport::TcpTunnel;
                                tracing::warn!("UDP socket failed, tunnelling voice over TCP");
                                self.emit(SessionEvent::TransportChanged(Transport::TcpTunnel)).await;
                            }
                        }
                    }
                }

                // --- outgoing audio ----------------------------------------
                frame = self.audio.outgoing.recv() => {
                    // A `None` here means the audio engine went away; the session
                    // stays up regardless, so there is nothing to handle.
                    if let Some((sequence, opus, terminator)) = frame {
                        // **Not while this server is refusing to carry us.**
                        // An admin's mute or a suppressing channel means the
                        // server discards every packet, so sending them spends
                        // a rider's mobile data and battery to be thrown away —
                        // and puts their voice on the wire after the app has
                        // told them they cannot be heard. Per session, because
                        // being muted on one server says nothing about the
                        // other one, which may be carrying every word.
                        //
                        // The frame is still taken off the channel: it is the
                        // engine's only consumer, and leaving it to fill would
                        // stall the capture chain rather than mute it.
                        if !state.server_silences_us() {
                            let packet = VoicePacket::speech(sequence, opus, terminator);
                            let sent_over_udp = match (state.transport, udp.as_mut()) {
                                (Transport::Udp, Some(s)) => {
                                    s.send_voice(&packet).await.is_ok()
                                }
                                _ => false,
                            };
                            if !sent_over_udp {
                                // A stalled TCP write lets the 64-frame queue
                                // fill behind it; drop the backlog instead of
                                // bursting 1.28 s of stale audio when it clears.
                                let t0 = Instant::now();
                                writer.send_tunnel(&packet.encode_outgoing()).await?;
                                if t0.elapsed() >= Duration::from_millis(500) {
                                    let dropped = discard_queued(&mut self.audio.outgoing);
                                    if dropped > 0 {
                                        tracing::warn!(
                                            "TCP stalled; dropped {dropped} stale frames"
                                        );
                                    }
                                }
                            }
                        }
                    }
                }

                // --- commands ----------------------------------------------
                cmd = commands.recv() => {
                    match cmd {
                        Some(SessionCommand::Disconnect) => {
                            self.reconnect.stop();
                            writer.shutdown().await;
                            return Ok(DisconnectReason::UserRequested);
                        }
                        Some(SessionCommand::Shutdown) | None => {
                            self.reconnect.stop();
                            writer.shutdown().await;
                            return Ok(DisconnectReason::UserRequested);
                        }
                        // The device has just changed or regained its network.
                        // A link that died with the old network says nothing
                        // until the next keepalive and then the 15 s silence
                        // rule, so probe both paths now: a dead socket fails
                        // the write at once, and a live one answers and keeps
                        // `last_heard` fresh. No new connection is made here
                        // and the reconnect backoff is untouched — a server
                        // bans a client that reconnects too often, so a
                        // network event must never buy an extra attempt.
                        Some(SessionCommand::NetworkAvailable) => {
                            if last_ping.elapsed() >= MIN_PROBE_GAP {
                                send_ping(writer, udp, state).await?;
                                last_ping = Instant::now();
                            }
                        }
                        Some(c) => self.handle_command(c, state, writer).await?,
                    }
                }

                // --- keepalive ---------------------------------------------
                _ = ping_timer.tick() => {
                    send_ping(writer, udp, state).await?;
                    last_ping = Instant::now();
                }

                // --- liveness ----------------------------------------------
                _ = health_timer.tick() => {
                    let now = Instant::now();
                    if now.duration_since(state.last_heard) > SERVER_SILENCE_TIMEOUT {
                        // Whether the *other* path is still alive, asked at the
                        // moment it matters. A control channel that dies while
                        // voice keeps arriving is not a server that has gone
                        // away — it is something in between cutting one of the
                        // two, which is worth saying rather than leaving a
                        // rider to compare a dead link with a healthy ping.
                        let voice_still_arriving =
                            udp.as_ref().map(|s| s.is_healthy(now)).unwrap_or(false);
                        tracing::warn!(
                            "no reply from the server for {} s, treating the link as dead{}",
                            now.duration_since(state.last_heard).as_secs(),
                            if voice_still_arriving {
                                " — voice was still arriving over UDP, so the control                                  channel is what went quiet"
                            } else {
                                ""
                            }
                        );
                        return Ok(DisconnectReason::PingTimeout {
                            voice_still_arriving,
                        });
                    }
                    // Try UDP again if its socket died earlier.
                    if udp.is_none() && state.udp_retry.is_due(now) {
                        if let Some((peer, crypt)) = take_cipher_for_retry(voice_peer, state) {
                            match VoiceSocket::try_bind(peer, crypt).await {
                                Ok(mut s) => {
                                    // Back on the tunnel until a pong proves it.
                                    let _ = s.send_ping(now_millis()).await;
                                    state.udp_retry.reopened();
                                    tracing::info!("opened a new UDP socket, probing it");
                                    *udp = Some(s);
                                }
                                Err(err) => {
                                    let (e, crypt) = *err;
                                    state.crypt = Some(crypt);
                                    state.udp_retry.failed(now);
                                    tracing::warn!("still cannot open a UDP socket: {e}");
                                }
                            }
                        }
                    }
                    // Fall back to the tunnel if UDP goes quiet mid-session, or
                    // drop an unverified socket that never got a pong so
                    // `UdpRetry` can rebind a fresh one.
                    let udp_dead = udp.as_ref().is_some_and(|s| {
                        (state.transport == Transport::Udp && !s.is_healthy(now))
                            || (state.transport == Transport::TcpTunnel
                                && s.is_stale_unverified(now))
                    });
                    if udp_dead {
                        if state.transport != Transport::TcpTunnel {
                            state.transport = Transport::TcpTunnel;
                            // Worth a line of its own: voice keeps working, so
                            // nothing else announces it, yet it changes latency
                            // and is the usual reason a link "sounds worse" for
                            // no visible cause.
                            tracing::warn!("UDP went quiet, tunnelling voice over TCP");
                            self.emit(SessionEvent::TransportChanged(Transport::TcpTunnel))
                                .await;
                        } else {
                            tracing::warn!(
                                "UDP probe timed out without a pong, dropping dead socket"
                            );
                        }
                        if let Some(dead) = udp.take() {
                            state.crypt = Some(dead.into_crypt());
                        }
                        state.udp_retry.failed(now);
                    }
                    state.stats.transport = Some(state.transport.into());
                    self.emit(SessionEvent::Stats(state.stats)).await;

                    // Ask the server how everybody in this channel is doing,
                    // and put the answers from the last round in front of the
                    // rider. Both here rather than on each reply, so a busy
                    // channel costs one roster emit every few seconds.
                    if state.quality_poller.due(now) {
                        for session in state.quality_poller.next_batch(&state.channel_peers()) {
                            let m = mumble::UserStats {
                                session: Some(session),
                                // No certificate chain: it is the one part of
                                // the reply this never uses, it is by far the
                                // largest, and asking for less is the polite
                                // way to poll something every few seconds.
                                stats_only: Some(true),
                                ..Default::default()
                            };
                            writer.send(MessageType::UserStats, &m).await?;
                        }
                    }
                    let stale_cleared = state.expire_stale_talkers(now);
                    if std::mem::take(&mut state.quality_fresh) || stale_cleared {
                        self.emit(SessionEvent::Users(state.user_list())).await;
                    }

                    // Anything written a moment ago, read back now that the
                    // server's rate limiter has had a tick to refill.
                    if let Some(channel) = state.reread_acl.take() {
                        let m = mumble::Acl {
                            channel_id: channel,
                            query: Some(true),
                            ..Default::default()
                        };
                        writer.send(MessageType::Acl, &m).await?;
                    }
                    if std::mem::take(&mut state.reread_bans) {
                        let m = mumble::BanList {
                            bans: Vec::new(),
                            query: Some(true),
                        };
                        writer.send(MessageType::BanList, &m).await?;
                    }

                    // Ask for the comments and pictures we have only hashes
                    // for. Here rather than on arrival of each hash, because a
                    // channel filling after a server restart would otherwise be
                    // one request per rider in the same instant.
                    let (comments, textures, channels) = state.blobs.next_request();
                    if !comments.is_empty() || !textures.is_empty() || !channels.is_empty() {
                        let m = mumble::RequestBlob {
                            session_comment: comments,
                            session_texture: textures,
                            channel_description: channels,
                        };
                        writer.send(MessageType::RequestBlob, &m).await?;
                    }

                    // Answer every announcement heard since the last tick, all
                    // in one message. Once a second at most, however many
                    // arrived — which is what keeps a crowd reconnecting after
                    // a server restart under the server's burst limit.
                    if state.plugin_data {
                        let owed: Vec<u32> = state
                            .peers
                            .take_owed()
                            .into_iter()
                            .filter(|s| state.users.contains_key(s))
                            .collect();
                        send_hello(writer, &state.own_version, owed, true, &state.own_mic_mode)
                            .await?;

                        // Say who we are, and say it again to anybody who has
                        // not answered — the server drops a plugin message
                        // over its rate limit without telling the sender, and
                        // that is the one way a hello is lost quietly.
                        if state.announcer.is_due(now) {
                            let present: Vec<u32> = state.users.keys().copied().collect();
                            let unheard = state.peers.unheard(&present, state.self_session);
                            if unheard.is_empty() {
                                // Everybody here has answered, or there is
                                // nobody else here at all.
                                state.announcer.stop();
                            } else {
                                send_hello(
                                    writer,
                                    &state.own_version,
                                    unheard,
                                    false,
                                    &state.own_mic_mode,
                                )
                                .await?;
                                state.announcer.sent(now);
                            }
                        }
                    }
                }
            }

            // Frames captured while the server silenced us (or right as that
            // lifts) may sit in the outgoing queue; drop them before the next
            // select iteration can send them in a burst.
            let silenced = state.server_silences_us();
            if was_silenced && !silenced {
                let dropped = discard_queued(&mut self.audio.outgoing);
                if dropped > 0 {
                    tracing::info!("dropped {dropped} voice frames queued while silenced");
                }
            }
            was_silenced = silenced;
        }
    }

    async fn on_voice(&self, packet: VoicePacket, state: &mut LiveState) {
        // Locally muted users are dropped here, before the mixer ever sees
        // them. Doing it at this point rather than in the audio engine means
        // one check covers both the UDP and tunnelled paths.
        if let Some(session) = packet.session {
            if state.is_locally_muted(session) {
                return;
            }
            // Our own voice, arriving back from the server, is dropped here.
            //
            // A Mumble server does not normally do this and this client never
            // asks it to — `TARGET_LOOPBACK` is never set on anything we send.
            // But the protocol has it, a relay or a mirrored channel has the
            // same effect, and so does the same certificate logged in twice.
            //
            // The reason to check rather than trust: this arrives as ordinary
            // speech from another session and is played out the speaker, where
            // it is *indistinguishable from acoustic echo* to everyone
            // downstream — except that the echo canceller cannot remove it at
            // any filter length, because it never entered the reference as
            // something we chose to play. It would be diagnosed as a broken
            // canceller for as long as it took somebody to think of this.
            if Some(session) == state.self_session {
                return;
            }
        }
        if let Some(session) = packet.session {
            if packet.terminator {
                state.last_voice_at.remove(&session);
                if let Some(u) = state.users.get_mut(&session) {
                    u.talking = false;
                }
                self.emit(SessionEvent::Talking {
                    session,
                    talking: false,
                })
                .await;
            } else {
                state.last_voice_at.insert(session, Instant::now());
                if let Some(u) = state.users.get_mut(&session) {
                    if !u.talking {
                        u.talking = true;
                        self.emit(SessionEvent::Talking {
                            session,
                            talking: true,
                        })
                        .await;
                    }
                }
            }
        }
        crate::net::stats::note_voice_in();
        let _ = self.audio.incoming.try_send(packet);
    }

    /// Handles one control message. Returns `Some(reason)` to end the session.
    async fn handle_control(
        &mut self,
        msg_type: u16,
        payload: &[u8],
        state: &mut LiveState,
        writer: &mut ControlWriter,
    ) -> Result<Option<DisconnectReason>> {
        use prost::Message;

        let Some(kind) = MessageType::from_u16(msg_type) else {
            return Ok(None); // forward compatible: ignore unknown types
        };

        match kind {
            MessageType::Reject => {
                let m = mumble::Reject::decode(payload)?;
                let reason = m.reason.unwrap_or_else(|| "rejected".into());

                // Only three of these change on their own. A full server
                // empties, an authenticator that fell over comes back, and a
                // server closed to new connections opens again — those are
                // worth waiting out. Everything else is a statement about this
                // client that will be just as true in ten seconds: the wrong
                // password, a name already taken, a version too old, no
                // certificate. Reconnecting through those achieves nothing
                // except to bury the explanation.
                //
                // An unrecognised or absent type counts as permanent. A
                // rejection nobody can classify is not evidence that trying
                // again will help, and stopping puts the server's own words in
                // front of the user.
                use mumble::reject::RejectType;
                let retry = matches!(
                    m.r#type.and_then(|t| RejectType::try_from(t).ok()),
                    Some(
                        RejectType::ServerFull
                            | RejectType::AuthenticatorFail
                            | RejectType::NoNewConnections
                    )
                );
                return Ok(Some(DisconnectReason::ServerRejected { reason, retry }));
            }
            MessageType::CryptSetup => {
                let m = mumble::CryptSetup::decode(payload)?;
                apply_crypt_setup(state, m, Instant::now())?;
            }
            MessageType::ServerConfig => {
                let m = mumble::ServerConfig::decode(payload)?;
                // The allowance can change mid-session: an admin edits it and
                // the server says so again, with no other warning.
                if let Some(bps) = m.max_bandwidth {
                    self.note_bandwidth(state, bps).await;
                }
                let limits = ServerLimits {
                    message_length: m.message_length.unwrap_or(0),
                    image_message_length: m.image_message_length.unwrap_or(0),
                };
                if limits != state.limits {
                    state.limits = limits;
                    self.emit(SessionEvent::Limits(limits)).await;
                }
                if let Some(allowed) = m.recording_allowed {
                    if state.recording_allowed != Some(allowed) {
                        state.recording_allowed = Some(allowed);
                        // Logged and nothing more, for now. This app's
                        // diagnostic recorder is its own feature rather than
                        // Mumble's, so what to do about a server that says no
                        // is a decision to take deliberately — but it should be
                        // taken from a fact, and this is where the fact lands.
                        tracing::info!(
                            "server says recording is {}allowed",
                            if allowed { "" } else { "not " }
                        );
                    }
                }
            }
            MessageType::ServerSync => {
                let m = mumble::ServerSync::decode(payload)?;
                // The first place the allowance arrives, at the end of the
                // handshake — before a single packet has been sent.
                if let Some(bps) = m.max_bandwidth {
                    self.note_bandwidth(state, bps).await;
                }
                if let Some(s) = m.session {
                    state.self_session = Some(s);
                    self.emit(SessionEvent::SelfSession(s)).await;
                    // Now that we know which rider is us, the flags that
                    // arrived before this can be read.
                    self.note_suppress(state).await;
                }
                // **The root permissions are in this message too.** Kicking,
                // banning and registration are all read from the root mask, and
                // this arrives before any query could be answered — so the
                // interface knows what it may offer from the first moment
                // rather than a round trip later. The query still goes out: a
                // server that omits this field leaves us with nothing, and one
                // that changes an ACL later sends the update unprompted.
                //
                // **Reported here, not merely stored.** It was being put in the
                // map and left there: nothing emitted until the query came
                // back, so the round trip this field exists to save was still
                // being waited on. After the session id, because what a rider
                // may do *here* is read from the channel they are standing in,
                // and that is only known once we know which rider is us.
                if let Some(perms) = m.permissions {
                    state.perms.insert(permissions::ROOT_CHANNEL, perms as u32);
                    self.push_rights(state).await;
                }
                if let Some(w) = m.welcome_text {
                    if !w.trim().is_empty() {
                        self.emit(SessionEvent::Welcome(w)).await;
                    }
                }
            }
            MessageType::ChannelState => {
                let m = mumble::ChannelState::decode(payload)?;
                if let Some(id) = m.channel_id {
                    let e = state.channels.entry(id).or_insert_with(|| ChannelInfo {
                        id,
                        parent: None,
                        name: String::new(),
                        description: String::new(),
                        position: 0,
                        max_users: 0,
                        user_count: 0,
                    });
                    if let Some(p) = m.parent {
                        e.parent = Some(p);
                    }
                    if let Some(n) = m.name {
                        e.name = n;
                    }
                    if let Some(d) = m.description {
                        // **Raw, markup and all.** A description routinely
                        // carries links — it is where an operator writes down
                        // how to set something up — and stripping the tags
                        // here threw the addresses away before anything could
                        // draw them. The interface does the stripping now, by
                        // the same rules, and keeps the anchors; see
                        // `services/server_html.dart`.
                        //
                        // It also means editing a description no longer
                        // destroys it: the form is filled from what the server
                        // actually holds rather than from a flattened copy.
                        e.description = d;
                        state.blobs.got_channel(id);
                    }
                    // Long ones arrive as a hash, exactly like a rider's
                    // comment, and are fetched the same way.
                    if let Some(h) = m.description_hash.as_ref() {
                        if h.is_empty() {
                            e.description.clear();
                        }
                        state.blobs.note_channel_hash(id, h);
                    }
                    if let Some(p) = m.position {
                        e.position = p;
                    }
                    if let Some(mu) = m.max_users {
                        e.max_users = mu;
                    }
                    if state.self_session.is_some() {
                        self.emit(SessionEvent::Channels(state.channel_list()))
                            .await;
                    }
                }
            }
            MessageType::ChannelRemove => {
                let m = mumble::ChannelRemove::decode(payload)?;
                state.channels.remove(&m.channel_id);
                state.blobs.forget_channel(m.channel_id);
                if state.listening.contains(&m.channel_id) {
                    state.listening.retain(|c| *c != m.channel_id);
                    self.emit(SessionEvent::Listening(state.listening.clone()))
                        .await;
                }
                if state.self_session.is_some() {
                    self.emit(SessionEvent::Channels(state.channel_list()))
                        .await;
                }
            }
            MessageType::UserState => {
                let m = mumble::UserState::decode(payload)?;

                // Note what changed about *us*, and who did it, before the
                // roster is updated. An actor other than ourselves means this
                // was done to the user, which warrants an audible cue.
                let moderation = m
                    .session
                    .filter(|s| Some(*s) == state.self_session)
                    .and_then(|s| {
                        let actor = m.actor.filter(|a| Some(*a) != state.self_session)?;
                        let prev = state.users.get(&s);
                        let muted = m.mute.filter(|v| prev.map(|p| p.mute) != Some(*v));
                        let deafened = m.deaf.filter(|v| prev.map(|p| p.deaf) != Some(*v));
                        if muted.is_none() && deafened.is_none() {
                            return None;
                        }
                        Some((actor, muted, deafened))
                    });

                // Occupancy is derived from the roster rather than sent by the
                // server, so the channel list has to go out again whenever
                // somebody arrives or moves. Without this the counts beside the
                // channels keep whatever they said when a *channel* last
                // changed, which on a quiet server is for ever.
                let occupancy_changed = m.session.is_some_and(|s| match state.users.get(&s) {
                    None => true,
                    Some(prev) => m.channel_id.is_some_and(|c| prev.channel_id != c),
                });

                if let Some(s) = m.session {
                    let e = state.users.entry(s).or_insert_with(|| UserInfo {
                        session: s,
                        name: String::new(),
                        channel_id: 0,
                        mute: false,
                        deaf: false,
                        self_mute: false,
                        self_deaf: false,
                        talking: false,
                        local_mute: false,
                        suppress: false,
                        mumbleway: None,
                        user_id: None,
                        // These three live outside the roster map and are
                        // filled in by `user_list`; the copy kept here is
                        // always the empty one.
                        quality: None,
                        muted_you: false,
                        comment: String::new(),
                        priority_speaker: false,
                    });
                    if let Some(n) = m.name {
                        e.name = n;
                    }
                    if let Some(c) = m.channel_id {
                        let moved_ourselves = Some(s) == state.self_session && e.channel_id != c;
                        e.channel_id = c;
                        // Permissions are per channel, so moving invalidates
                        // the half of the answer that was about *here*. Asked
                        // on every move rather than only for a channel never
                        // seen: an ACL may have changed since we last stood in
                        // it, and one message is nothing.
                        if moved_ourselves {
                            ask_permissions(writer, c).await?;
                        }
                    }
                    if let Some(v) = m.mute {
                        e.mute = v;
                    }
                    if let Some(v) = m.deaf {
                        e.deaf = v;
                    }
                    if let Some(v) = m.self_mute {
                        e.self_mute = v;
                    }
                    if let Some(v) = m.self_deaf {
                        e.self_deaf = v;
                    }
                    if let Some(v) = m.priority_speaker {
                        e.priority_speaker = v;
                    }
                    if let Some(v) = m.suppress {
                        e.suppress = v;
                    }
                    // **Never cleared from a later message.** The server sends
                    // the id once, when it registers somebody or when the
                    // roster first arrives, and says nothing about it again;
                    // an absent field here is "no news", not "the account is
                    // gone". Losing a registration is an `unregister`, and the
                    // server announces that by a `UserState` carrying a
                    // user_id of its own — see the Mumble protocol notes.
                    if let Some(v) = m.user_id {
                        e.user_id = Some(v);
                    }
                    // Listening is reported as two lists of changes rather
                    // than as a state, so the set is kept here and the server's
                    // word is what it holds — a refused listen simply never
                    // arrives, and the set stays as it was.
                    if Some(s) == state.self_session
                        && !(m.listening_channel_add.is_empty()
                            && m.listening_channel_remove.is_empty())
                    {
                        for c in &m.listening_channel_add {
                            if !state.listening.contains(c) {
                                state.listening.push(*c);
                            }
                        }
                        state
                            .listening
                            .retain(|c| !m.listening_channel_remove.contains(c));
                        self.emit(SessionEvent::Listening(state.listening.clone()))
                            .await;
                    }
                    // A comment arrives whole when it is short and as a hash
                    // when it is not; the body is then asked for once per hash.
                    if let Some(c) = m.comment {
                        e.comment = notes::strip_html(&c);
                        state.blobs.got_comment(s);
                    }
                    if let Some(h) = m.comment_hash.as_ref() {
                        if h.is_empty() {
                            e.comment.clear();
                        }
                        state.blobs.note_comment_hash(s, h);
                    }
                    if let Some(t) = m.texture.as_ref() {
                        state.blobs.got_texture(s);
                        // Pictures go out on their own rather than riding the
                        // roster: a roster emit is frequent and small, and a
                        // channel of riders with pictures is megabytes.
                        self.emit(SessionEvent::Avatar {
                            session: s,
                            image: t.to_vec(),
                        })
                        .await;
                    }
                    if let Some(h) = m.texture_hash.as_ref() {
                        if h.is_empty() {
                            self.emit(SessionEvent::Avatar {
                                session: s,
                                image: Vec::new(),
                            })
                            .await;
                        }
                        state.blobs.note_texture_hash(s, h);
                    }
                    if state.self_session.is_some() {
                        self.emit(SessionEvent::Users(state.user_list())).await;
                        if occupancy_changed {
                            self.emit(SessionEvent::Channels(state.channel_list()))
                                .await;
                        }
                    }
                    // After the roster, so a change to our own entry — moving
                    // into a channel we may not speak in, or out of one — is
                    // announced from the state rather than from this message.
                    self.note_suppress(state).await;
                }

                if let Some((actor, muted, deafened)) = moderation {
                    let by = state
                        .users
                        .get(&actor)
                        .map(|u| u.name.clone())
                        .unwrap_or_else(|| "an admin".into());
                    self.emit(SessionEvent::SelfModerated {
                        muted,
                        deafened,
                        by,
                    })
                    .await;
                }
            }
            MessageType::ContextActionModify => {
                let m = mumble::ContextActionModify::decode(payload)?;
                // The operation field postdates Mumble 1.2.4; absent means add,
                // which is what a server old enough to omit it meant.
                let removing =
                    m.operation == Some(mumble::context_action_modify::Operation::Remove as i32);
                let changed = if removing {
                    state.context_actions.remove(&m.action)
                } else {
                    state.context_actions.add(
                        &m.action,
                        m.text.as_deref().unwrap_or_default(),
                        m.context.unwrap_or(0),
                    )
                };
                if changed {
                    self.emit(SessionEvent::ContextActions(state.context_actions.all()))
                        .await;
                }
            }
            MessageType::Acl => {
                let m = mumble::Acl::decode(payload)?;
                self.emit(SessionEvent::Acl(ChannelAcl {
                    channel_id: m.channel_id,
                    inherit_acls: m.inherit_acls.unwrap_or(true),
                    groups: m
                        .groups
                        .into_iter()
                        .map(|g| AclGroup {
                            name: g.name,
                            inherited: g.inherited.unwrap_or(true),
                            inherit: g.inherit.unwrap_or(true),
                            inheritable: g.inheritable.unwrap_or(true),
                            add: g.add,
                            remove: g.remove,
                            inherited_members: g.inherited_members,
                        })
                        .collect(),
                    rules: m
                        .acls
                        .into_iter()
                        .map(|r| AclRule {
                            apply_here: r.apply_here.unwrap_or(true),
                            apply_subs: r.apply_subs.unwrap_or(true),
                            inherited: r.inherited.unwrap_or(true),
                            user_id: r.user_id,
                            group: r.group,
                            grant: r.grant.unwrap_or(0),
                            deny: r.deny.unwrap_or(0),
                        })
                        .collect(),
                }))
                .await;
            }
            MessageType::QueryUsers => {
                let m = mumble::QueryUsers::decode(payload)?;
                // Ids and names arrive as two lists in the same order; a
                // mismatched pair is a server being odd, and zipping them
                // keeps the shorter one rather than inventing a name.
                self.emit(SessionEvent::UserNames(
                    m.ids.into_iter().zip(m.names).collect(),
                ))
                .await;
            }
            MessageType::UserList => {
                let m = mumble::UserList::decode(payload)?;
                self.emit(SessionEvent::Registered(
                    m.users
                        .into_iter()
                        .map(|u| RegisteredUser {
                            user_id: u.user_id,
                            name: u.name.unwrap_or_default(),
                            last_seen: u.last_seen.unwrap_or_default(),
                            last_channel: u.last_channel.unwrap_or(0),
                        })
                        .collect(),
                ))
                .await;
            }
            MessageType::BanList => {
                let m = mumble::BanList::decode(payload)?;
                self.emit(SessionEvent::Bans(
                    m.bans
                        .into_iter()
                        .map(|b| bans::BanEntry {
                            address: b.address.to_vec(),
                            mask: b.mask,
                            name: b.name.unwrap_or_default(),
                            hash: b.hash.unwrap_or_default(),
                            reason: b.reason.unwrap_or_default(),
                            start: b.start.unwrap_or_default(),
                            duration: b.duration.unwrap_or(0),
                        })
                        .collect(),
                ))
                .await;
            }
            MessageType::SuggestConfig => {
                let m = mumble::SuggestConfig::decode(payload)?;
                // Only what this app can act on. A suggested *client version*
                // is dropped: it names a Mumble build, this is not one, and
                // telling a rider to upgrade to something they cannot install
                // would be noise dressed as advice.
                if m.positional.is_some() || m.push_to_talk.is_some() {
                    self.emit(SessionEvent::ServerSuggests {
                        push_to_talk: m.push_to_talk,
                        positional: m.positional,
                    })
                    .await;
                }
            }
            MessageType::CodecVersion => {
                let m = mumble::CodecVersion::decode(payload)?;
                // This client speaks Opus and nothing else — the handshake
                // advertises an empty CELT list. A server that says it cannot
                // carry Opus is one nobody here can be heard on, and that is
                // worth a line in the log rather than silence and a mystery.
                if m.opus == Some(false) {
                    tracing::warn!(
                        "server does not advertise Opus; this client speaks nothing else"
                    );
                }
            }
            MessageType::PermissionQuery => {
                let m = mumble::PermissionQuery::decode(payload)?;
                // The server says "forget everything I told you" when an ACL
                // changes, because what it told us may now be wrong for any
                // channel, not only the one that changed.
                let flushed = m.flush.unwrap_or(false);
                if flushed {
                    state.perms.clear();
                }
                if let (Some(channel), Some(bits)) = (m.channel_id, m.permissions) {
                    state.perms.insert(channel, bits);
                }
                if flushed {
                    // Being told to forget leaves the rider with no answer at
                    // all, so ask again rather than wait for a move that may
                    // never come.
                    ask_rights_for(writer, state.self_channel(state.self_session)).await?;
                }
                self.push_rights(state).await;
            }
            MessageType::UserStats => {
                let m = mumble::UserStats::decode(payload)?;
                if let Some(session) = m.session {
                    // Rolling first: the server's window (300 s on the servers
                    // seen so far) is what "how is this connection now" means
                    // on a roster row, and the count since they connected
                    // keeps reporting a bad bridge an hour after it.
                    // The cumulative count is kept as well, raw, for whatever
                    // needs the last few seconds — see `Quality::up_total`.
                    let rolling = m.rolling_stats.as_ref();
                    let window = rolling.and_then(|r| r.time_window).unwrap_or(0);
                    let counts = |s: &mumble::user_stats::Stats| quality::Counts {
                        good: s.good.unwrap_or(0),
                        late: s.late.unwrap_or(0),
                        lost: s.lost.unwrap_or(0),
                    };
                    let up = rolling
                        .and_then(|r| r.from_client.as_ref())
                        .or(m.from_client.as_ref())
                        .map(counts);
                    let down = rolling
                        .and_then(|r| r.from_server.as_ref())
                        .or(m.from_server.as_ref())
                        .map(counts);
                    // A reply carrying the privileged half is an answer to
                    // `RequestUserDetails` rather than to the quality poll.
                    // Reported separately: the poll runs every few seconds and
                    // this is a thing somebody asked to see.
                    if state.details_wanted.remove(&session)
                        || m.version.is_some()
                        || m.address.is_some()
                    {
                        let v = m.version.clone().unwrap_or_default();
                        self.emit(SessionEvent::UserDetails(UserDetails {
                            session,
                            release: v.release.unwrap_or_default(),
                            os: v.os.unwrap_or_default(),
                            os_version: v.os_version.unwrap_or_default(),
                            address: m
                                .address
                                .as_ref()
                                .map(|a| bans::address_text(a, 128))
                                .unwrap_or_default(),
                            strong_certificate: m.strong_certificate.unwrap_or(false),
                            online_secs: m.onlinesecs.unwrap_or(0),
                            idle_secs: m.idlesecs.unwrap_or(0),
                        }))
                        .await;
                    }
                    let mut q = quality::Quality::from_stats(
                        session,
                        m.udp_ping_avg,
                        m.tcp_ping_avg,
                        up,
                        down,
                        window,
                        m.idlesecs.unwrap_or(0),
                    );
                    q.up_total = m.from_client.as_ref().map(counts).unwrap_or_default();
                    state.quality.insert(session, q);
                    state.quality_fresh = true;
                }
            }
            MessageType::UserRemove => {
                let m = mumble::UserRemove::decode(payload)?;
                state.users.remove(&m.session);
                state.last_voice_at.remove(&m.session);
                state.quality.remove(&m.session);
                state.blobs.forget(m.session);
                // The number goes back to the server and may be handed to
                // somebody who runs something else entirely.
                state.peers.forget(m.session);
                if state.self_session.is_some() {
                    self.emit(SessionEvent::Users(state.user_list())).await;
                    // They were standing in a channel, and the count beside it is
                    // ours to keep true.
                    self.emit(SessionEvent::Channels(state.channel_list()))
                        .await;
                }
            }
            MessageType::TextMessage => {
                let m = mumble::TextMessage::decode(payload)?;
                let from = m
                    .actor
                    .and_then(|a| state.users.get(&a).map(|u| u.name.clone()))
                    .unwrap_or_else(|| "server".into());
                self.emit(SessionEvent::Text {
                    from,
                    message: m.message,
                })
                .await;
            }
            MessageType::Ping => {
                let m = mumble::Ping::decode(payload)?;
                if let Some(ts) = m.timestamp {
                    let rtt = now_millis().saturating_sub(ts);
                    state.stats.tcp_ping_ms = rtt as f32;
                    state.tcp_ping.record(rtt as f32);
                }
            }
            MessageType::UdpTunnel => {
                // Voice arriving over TLS because UDP is unavailable.
                if let Ok(p) = VoicePacket::decode_incoming(payload) {
                    state.tcp_packets = state.tcp_packets.saturating_add(1);
                    self.on_voice(p, state).await;
                }
            }
            MessageType::PermissionDenied => {
                let m = mumble::PermissionDenied::decode(payload)?;

                // A refusal of the Mute permission, about somebody we have just
                // sent a mute request to, is the expected half of a pair: the
                // request went through, and saying "the server refused" about
                // a mute that is happening would be the screen lying. Only that
                // exact refusal, only for that person, only for a few seconds.
                const DENY_PERMISSION: i32 = 1;
                const ACL_MUTE_DEAFEN: u32 = 0x10;
                let covered = m.r#type == Some(DENY_PERMISSION)
                    && m.permission == Some(ACL_MUTE_DEAFEN)
                    && m.session
                        .is_some_and(|s| state.peers.backup_covers(s, Instant::now()));
                if covered {
                    return Ok(None);
                }

                // Passed through as the server wrote it, empty included. A
                // placeholder invented here would be English text the UI could
                // not tell from the server's own and could not translate, and
                // it would hide the type — which is the only thing most servers
                // actually send.
                self.emit(SessionEvent::Refused {
                    reason: m.reason.unwrap_or_default(),
                    kind: m.r#type.unwrap_or(0) as u32,
                })
                .await;
            }
            MessageType::Version => {
                // Ours is already sent. Theirs decides whether the server relays
                // the MumbleWay handshake, which arrived in 1.4.0.
                if let Ok(m) = mumble::Version::decode(payload) {
                    state.plugin_data |=
                        peers::server_supports_plugin_data(m.version_v1, m.version_v2);
                }
                // No arm here sends anything, but the writer stays in the
                // signature for the ones that will; this is what keeps it.
                let _ = writer;
            }
            MessageType::PluginDataTransmission => {
                // **Written by another client, not by the server.** Every other
                // arm here may treat a message it cannot decode as a broken
                // connection; nothing another rider sends should be able to cost
                // us ours, so this one drops what it cannot read and carries on.
                let Ok(m) = mumble::PluginDataTransmission::decode(payload) else {
                    return Ok(None);
                };
                // Whatever the version said, a relayed message proves relaying.
                state.plugin_data = true;
                // The server stamps the sender; the client cannot choose it.
                let (Some(sender), Some(id)) = (m.sender_session, m.data_id.as_deref()) else {
                    return Ok(None);
                };
                if Some(sender) == state.self_session {
                    return Ok(None);
                }
                if id == peers::DATA_ID_HELLO {
                    if let Some(hello) = m.data.as_deref().and_then(peers::decode_hello) {
                        state.peers.on_hello(sender, hello);
                        if state.self_session.is_some() {
                            self.emit(SessionEvent::Users(state.user_list())).await;
                        }
                    }
                } else if id == peers::DATA_ID_MUTE {
                    // Only from somebody who has said they run MumbleWay, so
                    // there is a name to tell the rider. Whether to act is not
                    // decided here: the rider's setting, their current state
                    // and the cooldown all live in the app, and one guard has
                    // to hold across every server they are on.
                    if !state.peers.is_mumbleway(sender) {
                        return Ok(None);
                    }
                    if let Some(mute) = m.data.as_deref().and_then(peers::decode_mute_request) {
                        let by = state
                            .users
                            .get(&sender)
                            .map(|u| u.name.clone())
                            .unwrap_or_default();
                        self.emit(SessionEvent::RemoteMuteRequested { mute, by })
                            .await;
                    }
                } else if id == peers::DATA_ID_MUTED_YOU {
                    // Only from a peer that has identified itself, like every
                    // other exchange here: an unannounced session saying this
                    // is a client we know nothing about marking somebody's
                    // roster, and there is no name to put against it.
                    if !state.peers.is_mumbleway(sender) {
                        return Ok(None);
                    }
                    if let Some(muted) = m.data.as_deref().and_then(peers::decode_muted_you) {
                        state.peers.note_muted_us(sender, muted);
                        if state.self_session.is_some() {
                            self.emit(SessionEvent::Users(state.user_list())).await;
                        }
                    }
                }
                // Other `mumbleway/` IDs are reserved for the exchanges this
                // handshake exists to enable, and nothing under any other
                // prefix is ours to read.
            }
            _ => {}
        }
        Ok(None)
    }

    async fn handle_command(
        &mut self,
        cmd: SessionCommand,
        state: &mut LiveState,
        writer: &mut ControlWriter,
    ) -> Result<()> {
        match cmd {
            SessionCommand::AskPermissions(channel) => {
                // Asked for rather than polled: a server with fifty channels
                // would otherwise be fifty queries at connect, for answers
                // about rows nobody has looked at. The reply arrives as an
                // ordinary PermissionQuery and lands in the same map.
                ask_permissions(writer, channel).await?;
            }
            SessionCommand::JoinChannel(id) => {
                if let Some(me) = state.self_session {
                    let m = mumble::UserState {
                        session: Some(me),
                        channel_id: Some(id),
                        ..Default::default()
                    };
                    writer.send(MessageType::UserState, &m).await?;
                }
            }
            SessionCommand::SendText {
                channel_id,
                message,
            } => {
                // **A message with no target reaches nobody.** The server
                // gathers recipients from the session, channel and tree lists
                // and sends to whoever is in them; all three empty is a
                // message delivered to zero people, with no error — so "no
                // channel given" has to mean *the one this rider is in*,
                // which is what a client with no target picker means by it.
                let target = channel_id.or_else(|| state.self_channel(state.self_session));
                let Some(target) = target else {
                    tracing::warn!("not sending a text message: no channel to send it to");
                    return Ok(());
                };
                let m = mumble::TextMessage {
                    actor: state.self_session,
                    session: Vec::new(),
                    channel_id: vec![target],
                    tree_id: Vec::new(),
                    message: state.limits.fit_text(&message),
                };
                writer.send(MessageType::TextMessage, &m).await?;
            }
            SessionCommand::SetSelfMute(v) => {
                if let Some(me) = state.self_session {
                    let m = mumble::UserState {
                        session: Some(me),
                        self_mute: Some(v),
                        ..Default::default()
                    };
                    writer.send(MessageType::UserState, &m).await?;
                }
            }
            SessionCommand::SetAccessTokens(tokens) => {
                // Remembered for the next handshake as well as sent now: a
                // reconnect must present the same set, or a rider comes back
                // to a channel they can no longer enter.
                self.config.profile.access_tokens = tokens.clone();
                let m = mumble::Authenticate {
                    tokens,
                    // Username and password are left out deliberately. The
                    // server reads the tokens out of this message and nothing
                    // else once a session is authenticated, and resending
                    // credentials it is not asking for is how a client ends up
                    // re-authenticating by accident.
                    ..Default::default()
                };
                writer.send(MessageType::Authenticate, &m).await?;
            }
            SessionCommand::SetListening { add, remove } => {
                if let Some(me) = state.self_session {
                    let m = mumble::UserState {
                        session: Some(me),
                        listening_channel_add: add,
                        listening_channel_remove: remove,
                        ..Default::default()
                    };
                    writer.send(MessageType::UserState, &m).await?;
                }
            }
            SessionCommand::SetAvatar(image) => {
                if let Some(me) = state.self_session {
                    // Refused whole by the server when it is too big — with
                    // `TextTooLong`, for a picture — so a rider would see
                    // nothing happen and no reason why. Better to say the
                    // server will not take it than to send it and hope.
                    if !state.limits.image_fits(image.len()) {
                        self.emit(SessionEvent::Text {
                            from: "MumbleWay".into(),
                            message: format!(
                                "This server takes pictures up to {} bytes; yours is {}.",
                                state.limits.image_message_length,
                                image.len()
                            ),
                        })
                        .await;
                        return Ok(());
                    }
                    let m = mumble::UserState {
                        session: Some(me),
                        texture: Some(image.into()),
                        ..Default::default()
                    };
                    writer.send(MessageType::UserState, &m).await?;
                }
            }
            SessionCommand::SetComment(text) => {
                if let Some(me) = state.self_session {
                    // Cut to what this server takes. Over the limit it answers
                    // `TextTooLong` and keeps the old note, which reads as the
                    // app having quietly ignored the rider.
                    let text = state.limits.fit_text(&text);
                    let m = mumble::UserState {
                        session: Some(me),
                        comment: Some(text),
                        ..Default::default()
                    };
                    writer.send(MessageType::UserState, &m).await?;
                }
            }
            SessionCommand::SetSelfDeaf(v) => {
                if let Some(me) = state.self_session {
                    let m = mumble::UserState {
                        session: Some(me),
                        self_deaf: Some(v),
                        ..Default::default()
                    };
                    writer.send(MessageType::UserState, &m).await?;
                }
            }
            SessionCommand::SetUserLocalMute { session, muted } => {
                // Purely client-side, so it needs no permission and no round
                // trip; report it straight back so the UI updates immediately.
                if let Some(u) = state.users.get_mut(&session) {
                    u.local_mute = muted;
                }
                self.emit(SessionEvent::Users(state.user_list())).await;

                // And told to the rider it is about, if their client can say
                // so. Nothing else can: the server is not party to a local
                // mute, so from their end being dropped looks exactly like
                // being heard, and they carry on talking to somebody who
                // stopped listening. See `peers::DATA_ID_MUTED_YOU`.
                if state.plugin_data && state.peers.accepts_mute_notice(session) {
                    let m = mumble::PluginDataTransmission {
                        sender_session: None,
                        receiver_sessions: vec![session],
                        data: Some(peers::encode_muted_you(muted).into()),
                        data_id: Some(peers::DATA_ID_MUTED_YOU.to_string()),
                    };
                    writer.send(MessageType::PluginDataTransmission, &m).await?;
                }
            }
            SessionCommand::RegisterSelf => {
                if let Some(me) = state.self_session {
                    // **`user_id: 0` is the request, not an id.** Mumble has no
                    // "register me" message: a `UserState` naming yourself with
                    // a user id of zero is how the client asks, and the server
                    // answers by sending back a `UserState` carrying the real
                    // id it assigned. Any other value would be an attempt to
                    // set somebody's id, which is not what this is.
                    let m = mumble::UserState {
                        session: Some(me),
                        user_id: Some(0),
                        ..Default::default()
                    };
                    writer.send(MessageType::UserState, &m).await?;
                }
            }
            SessionCommand::SetUserServerMute { session, muted } => {
                let m = mumble::UserState {
                    session: Some(session),
                    mute: Some(muted),
                    ..Default::default()
                };
                writer.send(MessageType::UserState, &m).await?;

                // And, to a MumbleWay rider who will act on it, the same thing
                // as a request. The server mute is the binding one and needs a
                // permission most riders lack; this needs none, and it is also
                // the only thing that can reach a *self*-mute, which no server
                // command may touch. See `peers::DATA_ID_MUTE`.
                if state.plugin_data && state.peers.accepts_remote_mute(session) {
                    let m = mumble::PluginDataTransmission {
                        sender_session: None,
                        receiver_sessions: vec![session],
                        data: Some(peers::encode_mute_request(muted).into()),
                        data_id: Some(peers::DATA_ID_MUTE.to_string()),
                    };
                    writer.send(MessageType::PluginDataTransmission, &m).await?;
                    state.peers.note_backup(session, Instant::now());
                }
            }
            SessionCommand::SetUserServerDeaf { session, deaf } => {
                let m = mumble::UserState {
                    session: Some(session),
                    deaf: Some(deaf),
                    ..Default::default()
                };
                writer.send(MessageType::UserState, &m).await?;
            }
            SessionCommand::KickUser { session, reason } => {
                // UserRemove without `ban` is a kick: the server drops them and
                // tells every client, and they may reconnect straight away.
                let m = mumble::UserRemove {
                    session,
                    actor: state.self_session,
                    reason: Some(reason),
                    ban: Some(false),
                    ban_certificate: None,
                    ban_ip: None,
                };
                writer.send(MessageType::UserRemove, &m).await?;
            }
            SessionCommand::BanUser { session, reason } => {
                // `ban_certificate` and `ban_ip` are left unset on purpose: a
                // server defaults them to both, which is what makes a ban
                // survive the rider reconnecting from a new address.
                let m = mumble::UserRemove {
                    session,
                    actor: state.self_session,
                    reason: Some(reason),
                    ban: Some(true),
                    ban_certificate: None,
                    ban_ip: None,
                };
                writer.send(MessageType::UserRemove, &m).await?;
            }
            SessionCommand::MoveUser {
                session,
                channel_id,
            } => {
                let m = mumble::UserState {
                    session: Some(session),
                    channel_id: Some(channel_id),
                    ..Default::default()
                };
                writer.send(MessageType::UserState, &m).await?;
            }
            SessionCommand::TriggerContextAction {
                action,
                session,
                channel_id,
            } => {
                let m = mumble::ContextAction {
                    session,
                    channel_id,
                    action,
                };
                writer.send(MessageType::ContextAction, &m).await?;
            }
            SessionCommand::CreateChannel {
                parent,
                name,
                description,
                temporary,
            } => {
                // No channel_id: that is how the protocol says "make one".
                let m = mumble::ChannelState {
                    parent: Some(parent),
                    name: Some(name),
                    description: Some(state.limits.fit_text(&description))
                        .filter(|d| !d.is_empty()),
                    temporary: Some(temporary),
                    ..Default::default()
                };
                writer.send(MessageType::ChannelState, &m).await?;
            }
            SessionCommand::EditChannel {
                channel_id,
                name,
                description,
            } => {
                let m = mumble::ChannelState {
                    channel_id: Some(channel_id),
                    name,
                    description: description.map(|d| state.limits.fit_text(&d)),
                    ..Default::default()
                };
                writer.send(MessageType::ChannelState, &m).await?;
            }
            SessionCommand::RemoveChannel(channel_id) => {
                let m = mumble::ChannelRemove { channel_id };
                writer.send(MessageType::ChannelRemove, &m).await?;
            }
            SessionCommand::RequestAcl(channel_id) => {
                let m = mumble::Acl {
                    channel_id,
                    query: Some(true),
                    ..Default::default()
                };
                writer.send(MessageType::Acl, &m).await?;
            }
            SessionCommand::SetAcl(acl) => {
                let m = mumble::Acl {
                    channel_id: acl.channel_id,
                    inherit_acls: Some(acl.inherit_acls),
                    query: Some(false),
                    groups: acl
                        .groups
                        .into_iter()
                        // Inherited groups belong to the channel above, the
                        // same as inherited rules. Sending one back does not
                        // leave things as they were: the server reads the list
                        // as the groups *this* channel defines, so an
                        // inherited one written back becomes a local copy that
                        // stops following its parent.
                        .filter(|g| !g.inherited)
                        .map(|g| mumble::acl::ChanGroup {
                            name: g.name,
                            inherited: Some(g.inherited),
                            inherit: Some(g.inherit),
                            inheritable: Some(g.inheritable),
                            add: g.add,
                            remove: g.remove,
                            inherited_members: g.inherited_members,
                        })
                        .collect(),
                    acls: acl
                        .rules
                        .into_iter()
                        // Inherited rules belong to the channel that defines
                        // them. The server drops them from anything written
                        // back, so sending them would be noise.
                        .filter(|r| !r.inherited)
                        .map(|r| mumble::acl::ChanAcl {
                            apply_here: Some(r.apply_here),
                            apply_subs: Some(r.apply_subs),
                            inherited: Some(false),
                            user_id: r.user_id,
                            group: r.group,
                            grant: Some(r.grant),
                            deny: Some(r.deny),
                        })
                        .collect(),
                };
                let channel_id = m.channel_id;
                writer.send(MessageType::Acl, &m).await?;
                // Read back rather than trusting the write, as with the bans:
                // the server decides what it kept. On the next tick — see
                // `reread_acl`.
                state.reread_acl = Some(channel_id);
            }
            SessionCommand::QueryUserNames(ids) => {
                let m = mumble::QueryUsers {
                    ids,
                    names: Vec::new(),
                };
                writer.send(MessageType::QueryUsers, &m).await?;
            }
            SessionCommand::RequestRegistered => {
                // An empty list is the request; the server answers with the
                // real one.
                let m = mumble::UserList { users: Vec::new() };
                writer.send(MessageType::UserList, &m).await?;
            }
            SessionCommand::UnregisterUsers(ids) => {
                // A registered user with no name is how the protocol spells
                // "remove this registration". Names are left out deliberately.
                let m = mumble::UserList {
                    users: ids
                        .into_iter()
                        .map(|user_id| mumble::user_list::User {
                            user_id,
                            name: None,
                            last_seen: None,
                            last_channel: None,
                        })
                        .collect(),
                };
                writer.send(MessageType::UserList, &m).await?;
            }
            SessionCommand::RegisterUser(session) => {
                // `user_id = 0` against somebody else's session asks the server
                // to give them an account — the same shape as registering
                // ourselves, pointed at another rider.
                let m = mumble::UserState {
                    session: Some(session),
                    user_id: Some(0),
                    ..Default::default()
                };
                writer.send(MessageType::UserState, &m).await?;
            }
            SessionCommand::SetPrioritySpeaker { session, priority } => {
                let m = mumble::UserState {
                    session: Some(session),
                    priority_speaker: Some(priority),
                    ..Default::default()
                };
                writer.send(MessageType::UserState, &m).await?;
            }
            SessionCommand::ResetUserContent {
                session,
                comment,
                texture,
            } => {
                // Clearing is sending an empty one. Both at once is one
                // message, which is also how the official client does it.
                let m = mumble::UserState {
                    session: Some(session),
                    comment: comment.then(String::new),
                    texture: texture.then(prost::bytes::Bytes::new),
                    ..Default::default()
                };
                writer.send(MessageType::UserState, &m).await?;
            }
            SessionCommand::RequestUserDetails(session) => {
                // Without `stats_only`, so the server includes the client
                // version, the address and the certificate — if it is willing
                // to tell this rider, which it is only for an admin.
                //
                // Noted as asked, so the reply is reported even when it says
                // none of those things: "the server did not say" is an answer
                // and a spinner is not.
                state.details_wanted.insert(session);
                let m = mumble::UserStats {
                    session: Some(session),
                    stats_only: Some(false),
                    ..Default::default()
                };
                writer.send(MessageType::UserStats, &m).await?;
            }
            SessionCommand::RequestBans => {
                let m = mumble::BanList {
                    bans: Vec::new(),
                    query: Some(true),
                };
                writer.send(MessageType::BanList, &m).await?;
            }
            SessionCommand::SetBans(list) => {
                let m = mumble::BanList {
                    bans: list
                        .into_iter()
                        .map(|b| mumble::ban_list::BanEntry {
                            address: b.address.into(),
                            mask: b.mask,
                            name: Some(b.name),
                            hash: Some(b.hash),
                            reason: Some(b.reason),
                            start: Some(b.start),
                            duration: Some(b.duration),
                        })
                        .collect(),
                    query: Some(false),
                };
                writer.send(MessageType::BanList, &m).await?;
                // Read back rather than trusting the write: between the list
                // being shown and being sent, another admin may have banned
                // somebody whose entry was never in this copy. On the next
                // tick, not now — see `reread_bans`.
                state.reread_bans = true;
            }
            SessionCommand::SetDefaultChannel(name) => {
                // Remembered for the next connect; the UI persists it too.
                self.config.profile.auto_join_channel = name;
            }

            // Transmission gating happens in the audio engine, not here.
            SessionCommand::SetTransmitting(_)
            | SessionCommand::Connect
            | SessionCommand::NetworkAvailable
            | SessionCommand::AcceptCertificate
            | SessionCommand::Disconnect
            | SessionCommand::Shutdown => {}
        }
        Ok(())
    }
}

/// Moves a [`ControlReader`] into its own task, forwarding whole messages.
///
/// `ControlReader::recv` is not cancel-safe, so it must not be a `select!`
/// branch. Channel receives are cancel-safe, so the session loop races this
/// receiver instead and a message is either fully read or not read at all.
/// Sends one hello to every session in `receivers`, as a single message.
///
/// One message whatever the count, because the server's rate limit is charged
/// per message rather than per recipient. The sender is left unset: the server
/// fills it in and would overwrite anything put here.
/// Asks what this rider may do in one channel.
async fn ask_permissions(writer: &mut ControlWriter, channel: u32) -> Result<()> {
    let m = mumble::PermissionQuery {
        channel_id: Some(channel),
        ..Default::default()
    };
    writer.send(MessageType::PermissionQuery, &m).await
}

/// Asks about both channels that decide what the rider may do: the root, which
/// carries kicking, banning and registration, and the one they are standing in.
async fn ask_rights_for(writer: &mut ControlWriter, here: Option<u32>) -> Result<()> {
    ask_permissions(writer, permissions::ROOT_CHANNEL).await?;
    match here {
        Some(c) if c != permissions::ROOT_CHANNEL => ask_permissions(writer, c).await,
        _ => Ok(()),
    }
}

async fn send_hello(
    writer: &mut ControlWriter,
    version: &str,
    receivers: Vec<u32>,
    reply: bool,
    mic_mode: &str,
) -> Result<()> {
    if receivers.is_empty() {
        return Ok(());
    }
    let m = mumble::PluginDataTransmission {
        sender_session: None,
        receiver_sessions: receivers,
        data: Some(peers::encode_hello(version, peers::CAPABILITIES, reply, mic_mode).into()),
        data_id: Some(peers::DATA_ID_HELLO.to_string()),
    };
    writer.send(MessageType::PluginDataTransmission, &m).await
}

/// Aborts the task it holds when dropped.
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Whole control messages, as the reader task delivers them.
type Messages = mpsc::Receiver<Result<(u16, Vec<u8>)>>;

fn spawn_reader(mut reader: ControlReader) -> (Messages, AbortOnDrop) {
    let (tx, rx) = mpsc::channel(64);
    let task = tokio::spawn(async move {
        loop {
            let result = reader.recv().await;
            let failed = result.is_err();
            if tx.send(result).await.is_err() || failed {
                break;
            }
        }
    });
    (rx, AbortOnDrop(task))
}

/// Empties a channel without waiting, returning how many items it held.
fn discard_queued<T>(rx: &mut mpsc::Receiver<T>) -> usize {
    let mut n = 0;
    while rx.try_recv().is_ok() {
        n += 1;
    }
    n
}

/// Applies a decoded `CryptSetup` control message to `state`.
fn apply_crypt_setup(state: &mut LiveState, m: mumble::CryptSetup, now: Instant) -> Result<()> {
    match (m.key, m.client_nonce, m.server_nonce) {
        (Some(k), Some(cn), Some(sn)) => {
            // client_nonce is our encrypt IV, server_nonce our decrypt IV.
            let crypt = CryptState::new(&k, &cn, &sn)?;
            state.crypt = Some(crypt.clone());
            state.pending_crypt = Some(crypt);
            state.pending_decrypt_iv = None;
        }
        // An empty CryptSetup from the server is the same question we ask it:
        // "tell me your nonce". Throttle replies so rapid empty bursts cannot
        // flood the control channel.
        (None, None, None) => {
            let cooled = |t| now.saturating_duration_since(t) >= NONCE_REPLY_COOLDOWN;
            if state.last_nonce_reply.is_none_or(cooled) {
                state.nonce_requested = true;
            }
        }
        (None, None, Some(sn)) => {
            // A resync of the decrypt IV alone: either the answer to our own
            // request, or the server volunteering one.
            //
            // **Kept for the caller to apply**, because once the session is
            // connected the cipher lives inside the UDP socket rather than here
            // — applying it to `state.crypt` would land on a `None` and the
            // resync would silently do nothing, which is exactly how this path
            // used to fail.
            state.pending_decrypt_iv = Some(sn.to_vec());
        }
        _ => {}
    }
    Ok(())
}

/// Applies queued cipher updates to the active cipher holder (`udp` if open,
/// otherwise `state.crypt`) and sends a `nonce_reply` if requested.
async fn flush_pending_crypt(
    state: &mut LiveState,
    udp: &mut Option<VoiceSocket>,
    has_peer: bool,
    writer: &mut ControlWriter,
) -> Result<()> {
    apply_pending_cipher(state, udp, has_peer, Instant::now());
    if let Some(iv) = state.pending_decrypt_iv.take() {
        let applied = match udp.as_mut() {
            Some(s) => s.set_decrypt_iv(&iv),
            None => match state.crypt.as_mut() {
                Some(c) => c.set_decrypt_iv(&iv),
                None => Ok(()),
            },
        };
        if let Err(e) = applied {
            tracing::warn!("server sent a resync nonce we could not use: {e}");
        }
    }
    if std::mem::take(&mut state.nonce_requested) {
        let iv = match udp.as_ref() {
            Some(s) => Some(s.encrypt_iv().to_vec()),
            None => state.crypt.as_ref().map(|c| c.encrypt_iv().to_vec()),
        };
        if let Some(iv) = iv {
            tracing::info!("server asked for our voice nonce, sending it");
            writer
                .send(MessageType::CryptSetup, &nonce_reply(iv))
                .await?;
            state.last_nonce_reply = Some(Instant::now());
        }
    }
    Ok(())
}

/// Sends a control-channel `Ping` and, when a voice socket exists, a UDP ping.
async fn send_ping(
    writer: &mut ControlWriter,
    udp: &mut Option<VoiceSocket>,
    state: &LiveState,
) -> Result<()> {
    let stats = udp.as_ref().map(|s| s.crypt_stats()).unwrap_or_default();
    // Everything the protocol asks for, not only the crypt counters. **The
    // server does not measure a client's ping; it copies these fields** and
    // hands them to whoever asks about this rider, so leaving them out made
    // every MumbleWay rider read as 0 ms to everybody — in this app's own
    // roster and in the official client alike.
    let ping = mumble::Ping {
        timestamp: Some(now_millis()),
        good: Some(stats.good),
        late: Some(stats.late),
        lost: Some(stats.lost),
        resync: Some(stats.resync),
        udp_packets: Some(state.udp_packets),
        tcp_packets: Some(state.tcp_packets),
        udp_ping_avg: Some(state.udp_ping.mean()),
        udp_ping_var: Some(state.udp_ping.variance()),
        tcp_ping_avg: Some(state.tcp_ping.mean()),
        tcp_ping_var: Some(state.tcp_ping.variance()),
    };
    writer.send(MessageType::Ping, &ping).await?;
    if let Some(s) = udp.as_mut() {
        let _ = s.send_ping(now_millis()).await;
    }
    Ok(())
}

/// Hands a queued full rekey to the open UDP socket. With no socket open the
/// cipher stays in `state.crypt` for the next bind, and — when there is a UDP
/// peer at all — a bind is scheduled: a `CryptSetup` that arrives after
/// `ServerSync` found no cipher at the initial bind, and nothing else would
/// ever try UDP for this session. Without a peer (voice tunnelled on purpose)
/// nothing is scheduled; the cipher stays for the tunnel's nonce replies.
fn apply_pending_cipher(
    state: &mut LiveState,
    udp: &mut Option<VoiceSocket>,
    has_peer: bool,
    now: Instant,
) {
    if let Some(crypt) = state.pending_crypt.take() {
        match udp.as_mut() {
            Some(s) => {
                s.set_crypt(crypt);
                state.crypt = None;
            }
            None if has_peer => state.udp_retry.arm(now),
            None => {}
        }
    }
}

/// The peer and cipher for a UDP retry, or nothing. The cipher is taken only
/// once a peer is known, so a session without one keeps it for answering the
/// server's nonce requests over the tunnel.
fn take_cipher_for_retry(
    voice_peer: Option<std::net::SocketAddr>,
    state: &mut LiveState,
) -> Option<(std::net::SocketAddr, CryptState)> {
    let peer = voice_peer?;
    let crypt = state.crypt.take()?;
    Some((peer, crypt))
}

/// Our answer to a server's empty `CryptSetup`: our encrypt nonce, which is
/// what the server decrypts our packets with, and nothing else.
fn nonce_reply(encrypt_iv: Vec<u8>) -> mumble::CryptSetup {
    mumble::CryptSetup {
        key: None,
        client_nonce: Some(encrypt_iv.into()),
        server_nonce: None,
    }
}

/// Milliseconds since the Unix epoch, used for ping timestamps.
fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Convenience alias so callers can name the handle type.
pub type EventSender = mpsc::Sender<SessionEvent>;
pub type CommandSender = mpsc::Sender<SessionCommand>;
pub type SharedIdentity = Arc<Identity>;

/// Holds a command that arrived during a handshake, to run once connected.
///
/// Commands that only set state keep their latest value, so a rider dragging
/// a control during a stalled connect costs one entry, not hundreds. Anything
/// else is kept in order up to [`MAX_PENDING_COMMANDS`]; past that it is
/// dropped with a warning rather than buffered without limit.
fn queue_pending_command(pending: &mut VecDeque<SessionCommand>, cmd: SessionCommand) {
    if matches!(
        cmd,
        SessionCommand::SetSelfMute(_)
            | SessionCommand::SetSelfDeaf(_)
            | SessionCommand::JoinChannel(_)
    ) {
        let kind = std::mem::discriminant(&cmd);
        pending.retain(|c| std::mem::discriminant(c) != kind);
    }
    if pending.len() >= MAX_PENDING_COMMANDS {
        // The diagnostics log can be shared. Commands can contain message
        // text or access tokens, neither of which belongs in it.
        tracing::warn!("dropping a command because the handshake queue is full");
        return;
    }
    pending.push_back(cmd);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::frame;
    use prost::Message;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::sync::oneshot;

    struct BridgeHandles {
        _out_tx: mpsc::Sender<(u64, Vec<u8>, bool)>,
        _in_rx: mpsc::Receiver<VoicePacket>,
    }

    fn test_bridge() -> (AudioBridge, BridgeHandles) {
        let (out_tx, out_rx) = mpsc::channel(8);
        let (in_tx, in_rx) = mpsc::channel(8);
        (
            AudioBridge {
                outgoing: out_rx,
                incoming: in_tx,
            },
            BridgeHandles {
                _out_tx: out_tx,
                _in_rx: in_rx,
            },
        )
    }

    fn test_session(
        port: u16,
    ) -> (
        Session,
        mpsc::Receiver<SessionEvent>,
        mpsc::Sender<SessionCommand>,
        BridgeHandles,
    ) {
        let profile = ServerProfile::new("Test", "127.0.0.1", port, "rider");
        let identity = Identity::generate("rider").unwrap();
        let config = SessionConfig {
            profile,
            identity,
            client_name: "MumbleWay Test".into(),
            app_version: "0.0-test".into(),
            mic_mode_hint: String::new(),
            backoff: BackoffPolicy::default(),
        };
        let (ev_tx, ev_rx) = mpsc::channel(128);
        let (cmd_tx, cmd_rx) = mpsc::channel(32);
        let (audio, handles) = test_bridge();
        (
            Session::new(config, ev_tx, cmd_rx, audio),
            ev_rx,
            cmd_tx,
            handles,
        )
    }

    fn test_tls_acceptor() -> tokio_rustls::TlsAcceptor {
        let id = Identity::generate("127.0.0.1").unwrap();
        let certs: Vec<_> = rustls_pemfile::certs(&mut id.cert_pem.as_bytes())
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap();
        let key = rustls_pemfile::private_key(&mut id.key_pem.as_bytes())
            .unwrap()
            .unwrap();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let cfg = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(certs, key)
            .unwrap();
        tokio_rustls::TlsAcceptor::from(Arc::new(cfg))
    }

    async fn read_ctrl<S: AsyncReadExt + Unpin>(stream: &mut S) -> Option<(u16, Vec<u8>)> {
        let mut hdr = [0u8; frame::HEADER_LEN];
        stream.read_exact(&mut hdr).await.ok()?;
        let parsed = frame::Header::parse(&hdr).ok()?;
        let mut body = vec![0u8; parsed.length];
        if parsed.length > 0 {
            stream.read_exact(&mut body).await.ok()?;
        }
        Some((parsed.msg_type, body))
    }

    fn make_user(session: u32, name: &str) -> UserInfo {
        UserInfo {
            session,
            name: name.into(),
            channel_id: 0,
            mute: false,
            deaf: false,
            self_mute: false,
            self_deaf: false,
            talking: false,
            local_mute: false,
            suppress: false,
            mumbleway: None,
            user_id: None,
            quality: None,
            muted_you: false,
            comment: String::new(),
            priority_speaker: false,
        }
    }

    #[tokio::test]
    async fn disconnect_aborts_connecting_immediately_without_reconnecting() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let _server = tokio::spawn(async move {
            if let Ok((_sock, _)) = listener.accept().await {
                tokio::time::sleep(Duration::from_secs(30)).await;
            }
        });

        let (session, mut ev_rx, cmd_tx, _bridge) = test_session(port);
        let handle = tokio::spawn(session.run());
        cmd_tx.send(SessionCommand::Connect).await.unwrap();

        loop {
            let ev = tokio::time::timeout(Duration::from_secs(2), ev_rx.recv())
                .await
                .expect("expected Connecting state")
                .unwrap();
            if matches!(ev, SessionEvent::State(ConnectionState::Connecting)) {
                break;
            }
        }

        cmd_tx.send(SessionCommand::Disconnect).await.unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            let ev = tokio::time::timeout(left, ev_rx.recv())
                .await
                .expect("Disconnect must abort Connecting promptly")
                .unwrap();
            match ev {
                SessionEvent::State(ConnectionState::Reconnecting { .. }) => {
                    panic!("spurious Reconnecting emitted on user Disconnect");
                }
                SessionEvent::State(ConnectionState::Disconnected { .. }) => break,
                _ => {}
            }
        }

        drop(cmd_tx);
        let res = tokio::time::timeout(Duration::from_secs(2), handle).await;
        assert!(res.is_ok(), "session must exit once command sender drops");
        res.unwrap().unwrap();
    }

    #[tokio::test]
    async fn shutdown_aborts_connecting_immediately() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            if let Ok((_sock, _)) = listener.accept().await {
                tokio::time::sleep(Duration::from_secs(30)).await;
            }
        });

        let (session, mut ev_rx, cmd_tx, _bridge) = test_session(port);
        let handle = tokio::spawn(session.run());
        cmd_tx.send(SessionCommand::Connect).await.unwrap();

        loop {
            let ev = tokio::time::timeout(Duration::from_secs(2), ev_rx.recv())
                .await
                .unwrap()
                .unwrap();
            if matches!(ev, SessionEvent::State(ConnectionState::Connecting)) {
                break;
            }
        }

        cmd_tx.send(SessionCommand::Shutdown).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), handle)
            .await
            .expect("Shutdown must abort Connecting promptly")
            .unwrap();
        while let Ok(ev) = ev_rx.try_recv() {
            assert!(!matches!(
                ev,
                SessionEvent::State(ConnectionState::Reconnecting { .. })
            ));
        }
        server.abort();
    }

    #[tokio::test]
    async fn disconnect_aborts_handshaking_immediately_without_reconnecting() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let acceptor = test_tls_acceptor();
        let server = tokio::spawn(async move {
            if let Ok((tcp, _)) = listener.accept().await {
                if let Ok(mut tls) = acceptor.accept(tcp).await {
                    let _ = read_ctrl(&mut tls).await;
                    let _ = read_ctrl(&mut tls).await;
                    tokio::time::sleep(Duration::from_secs(30)).await;
                }
            }
        });

        let (session, mut ev_rx, cmd_tx, _bridge) = test_session(port);
        let handle = tokio::spawn(session.run());
        cmd_tx.send(SessionCommand::Connect).await.unwrap();

        loop {
            let ev = tokio::time::timeout(Duration::from_secs(2), ev_rx.recv())
                .await
                .expect("expected Handshaking state")
                .unwrap();
            if matches!(ev, SessionEvent::State(ConnectionState::Handshaking)) {
                break;
            }
        }

        cmd_tx.send(SessionCommand::Disconnect).await.unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            let ev = tokio::time::timeout(left, ev_rx.recv())
                .await
                .expect("Disconnect must abort Handshaking promptly")
                .unwrap();
            match ev {
                SessionEvent::State(ConnectionState::Reconnecting { .. }) => {
                    panic!("spurious Reconnecting emitted on user Disconnect");
                }
                SessionEvent::State(ConnectionState::Disconnected { .. }) => break,
                _ => {}
            }
        }

        drop(cmd_tx);
        let res = tokio::time::timeout(Duration::from_secs(2), handle).await;
        assert!(res.is_ok(), "session must exit");
        res.unwrap().unwrap();
        server.abort();
    }

    #[tokio::test]
    async fn network_hints_during_the_handshake_do_not_crowd_out_queued_commands() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let acceptor = test_tls_acceptor();
        let (accepted_tx, accepted_rx) = oneshot::channel();
        let (proceed_tx, proceed_rx) = oneshot::channel();
        let (muted_tx, muted_rx) = oneshot::channel();

        let _server = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let _ = accepted_tx.send(());
            let _ = proceed_rx.await;
            let mut tls = acceptor.accept(tcp).await.unwrap();
            let _ = read_ctrl(&mut tls).await;
            let _ = read_ctrl(&mut tls).await;

            let self_user = mumble::UserState {
                session: Some(2),
                name: Some("rider".into()),
                channel_id: Some(0),
                ..Default::default()
            };
            let user_pkt = frame::encode_proto(MessageType::UserState, &self_user);
            tls.write_all(&user_pkt).await.unwrap();
            let sync = mumble::ServerSync {
                session: Some(2),
                permissions: Some(0),
                ..Default::default()
            };
            let sync_pkt = frame::encode_proto(MessageType::ServerSync, &sync);
            tls.write_all(&sync_pkt).await.unwrap();
            tls.flush().await.unwrap();

            while let Some((msg_type, body)) = read_ctrl(&mut tls).await {
                if MessageType::from_u16(msg_type) == Some(MessageType::UserState) {
                    let msg = mumble::UserState::decode(&body[..]).unwrap();
                    if msg.self_mute == Some(true) {
                        let _ = muted_tx.send(true);
                        break;
                    }
                }
            }
        });

        let (session, mut ev_rx, cmd_tx, _bridge) = test_session(port);
        let handle = tokio::spawn(session.run());
        cmd_tx.send(SessionCommand::Connect).await.unwrap();

        loop {
            let ev = tokio::time::timeout(Duration::from_secs(2), ev_rx.recv())
                .await
                .unwrap()
                .unwrap();
            if matches!(ev, SessionEvent::State(ConnectionState::Connecting)) {
                break;
            }
        }
        accepted_rx.await.unwrap();

        // A live-link hint must not occupy the bounded queue during a stalled
        // handshake. The ordinary command arriving after the burst still runs.
        for _ in 0..=MAX_PENDING_COMMANDS {
            cmd_tx.send(SessionCommand::NetworkAvailable).await.unwrap();
        }
        cmd_tx
            .send(SessionCommand::SetSelfMute(true))
            .await
            .unwrap();
        let _ = proceed_tx.send(());

        let saw_mute = tokio::time::timeout(Duration::from_secs(3), muted_rx)
            .await
            .expect("buffered SetSelfMute must reach server once connected")
            .unwrap();
        assert!(saw_mute);

        drop(cmd_tx);
        let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;
    }

    #[tokio::test]
    async fn handshake_defers_channel_and_user_emits_until_server_sync() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let acceptor = test_tls_acceptor();

        let _server = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut tls = acceptor.accept(tcp).await.unwrap();
            let _ = read_ctrl(&mut tls).await;
            let _ = read_ctrl(&mut tls).await;

            for (id, parent, name) in [(0, None, "Root"), (1, Some(0), "Lobby")] {
                let ch = mumble::ChannelState {
                    channel_id: Some(id),
                    parent,
                    name: Some(name.into()),
                    ..Default::default()
                };
                let pkt = frame::encode_proto(MessageType::ChannelState, &ch);
                tls.write_all(&pkt).await.unwrap();
            }
            for (sess, name) in [(1, "alice"), (2, "rider")] {
                let u = mumble::UserState {
                    session: Some(sess),
                    name: Some(name.into()),
                    channel_id: Some(0),
                    ..Default::default()
                };
                let pkt = frame::encode_proto(MessageType::UserState, &u);
                tls.write_all(&pkt).await.unwrap();
            }
            let sync = mumble::ServerSync {
                session: Some(2),
                permissions: Some(0),
                ..Default::default()
            };
            let sync_pkt = frame::encode_proto(MessageType::ServerSync, &sync);
            tls.write_all(&sync_pkt).await.unwrap();
            tls.flush().await.unwrap();

            while let Some((msg_type, _)) = read_ctrl(&mut tls).await {
                if MessageType::from_u16(msg_type) == Some(MessageType::PermissionQuery) {
                    let bob = mumble::UserState {
                        session: Some(3),
                        name: Some("bob".into()),
                        channel_id: Some(1),
                        ..Default::default()
                    };
                    let pkt = frame::encode_proto(MessageType::UserState, &bob);
                    tls.write_all(&pkt).await.unwrap();
                    tls.flush().await.unwrap();
                    break;
                }
            }
            while read_ctrl(&mut tls).await.is_some() {}
        });

        let (session, mut ev_rx, cmd_tx, _bridge) = test_session(port);
        let handle = tokio::spawn(session.run());
        cmd_tx.send(SessionCommand::Connect).await.unwrap();

        let mut events = Vec::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            let ev = tokio::time::timeout(left, ev_rx.recv())
                .await
                .expect("expected post-sync Users event with bob")
                .unwrap();
            let done = matches!(&ev, SessionEvent::Users(u) if u.len() == 3);
            events.push(ev);
            if done {
                break;
            }
        }

        let connected_idx = events
            .iter()
            .position(|e| matches!(e, SessionEvent::State(ConnectionState::Connected)))
            .expect("Connected event must be emitted");

        assert!(
            !events[..connected_idx]
                .iter()
                .any(|e| matches!(e, SessionEvent::Channels(_) | SessionEvent::Users(_))),
            "incremental Channels/Users must not be emitted before ServerSync"
        );

        let first_ch = events[connected_idx..]
            .iter()
            .find_map(|e| match e {
                SessionEvent::Channels(c) => Some(c),
                _ => None,
            })
            .expect("snapshot Channels emitted after Connected");
        assert_eq!(first_ch.len(), 2);

        let first_users = events[connected_idx..]
            .iter()
            .find_map(|e| match e {
                SessionEvent::Users(u) => Some(u),
                _ => None,
            })
            .expect("snapshot Users emitted after Connected");
        assert_eq!(first_users.len(), 2);

        drop(cmd_tx);
        let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;
    }

    #[tokio::test]
    async fn stale_talking_users_expire_and_terminator_clears_last_voice_at() {
        let (audio, _bridge) = test_bridge();
        let (ev_tx, _ev_rx) = mpsc::channel(16);
        let inner = SessionInner {
            config: SessionConfig {
                profile: ServerProfile::new("Test", "127.0.0.1", 64738, "rider"),
                identity: Identity::generate("rider").unwrap(),
                client_name: "Test".into(),
                app_version: "0.0".into(),
                mic_mode_hint: String::new(),
                backoff: BackoffPolicy::default(),
            },
            events: ev_tx,
            audio,
            reconnect: ReconnectState::new(BackoffPolicy::default()),
            accept_cert_once: false,
        };
        let mut state = LiveState::new();
        state.self_session = Some(99);
        state.users.insert(1, make_user(1, "alice"));
        state.users.insert(2, make_user(2, "bob"));

        let pkt = |session, terminator| VoicePacket {
            session: Some(session),
            target: 0,
            sequence: 1,
            opus: vec![1],
            terminator,
            position: None,
        };
        inner.on_voice(pkt(1, false), &mut state).await;
        inner.on_voice(pkt(2, false), &mut state).await;
        assert!(state.users[&1].talking);
        assert!(state.users[&2].talking);
        assert!(state.last_voice_at.contains_key(&1));
        assert!(state.last_voice_at.contains_key(&2));

        // Terminator clears talking and last_voice_at immediately.
        inner.on_voice(pkt(2, true), &mut state).await;
        assert!(!state.users[&2].talking);
        assert!(!state.last_voice_at.contains_key(&2));

        // Before 600 ms, session 1 remains talking.
        let t_voice1 = state.last_voice_at[&1];
        assert!(!state.expire_stale_talkers(t_voice1 + Duration::from_millis(599)));
        assert!(state.users[&1].talking);

        // At >= 600 ms without another voice packet, session 1 stops talking.
        assert!(state.expire_stale_talkers(t_voice1 + TALKING_TIMEOUT));
        assert!(!state.users[&1].talking);
        assert!(!state.last_voice_at.contains_key(&1));
        assert!(!state.expire_stale_talkers(t_voice1 + Duration::from_millis(800)));
    }

    #[test]
    fn commands_queued_during_a_handshake_are_coalesced_and_bounded() {
        let mut pending = VecDeque::new();
        for i in 0..1000 {
            queue_pending_command(&mut pending, SessionCommand::SetSelfMute(i % 2 == 0));
            queue_pending_command(&mut pending, SessionCommand::JoinChannel(i));
        }
        assert_eq!(
            pending.len(),
            2,
            "state setters keep only their latest value"
        );
        assert!(pending
            .iter()
            .any(|c| matches!(c, SessionCommand::SetSelfMute(false))));
        assert!(pending
            .iter()
            .any(|c| matches!(c, SessionCommand::JoinChannel(999))));

        for i in 0..500 {
            queue_pending_command(
                &mut pending,
                SessionCommand::SendText {
                    channel_id: None,
                    message: format!("m{i}"),
                },
            );
        }
        assert_eq!(pending.len(), MAX_PENDING_COMMANDS);
        // Order is kept for what was accepted.
        let first_text = pending
            .iter()
            .find_map(|c| match c {
                SessionCommand::SendText { message, .. } => Some(message.clone()),
                _ => None,
            })
            .unwrap();
        assert_eq!(first_text, "m0");
    }

    #[test]
    fn the_nonce_reply_carries_only_our_encrypt_iv() {
        let iv = vec![7u8; 16];
        let m = nonce_reply(iv.clone());
        assert_eq!(m.client_nonce.as_deref(), Some(iv.as_slice()));
        assert_eq!(m.key, None);
        assert_eq!(m.server_nonce, None);
    }

    #[test]
    fn an_empty_crypt_setup_is_what_a_nonce_request_looks_like() {
        // The server's request is the same empty message we send it; check it
        // survives encoding as "no fields at all", which is what the
        // `(None, None, None)` arm matches.
        use prost::Message;
        let bytes = mumble::CryptSetup::default().encode_to_vec();
        assert!(bytes.is_empty());
        let m = mumble::CryptSetup::decode(bytes.as_slice()).unwrap();
        assert_eq!((m.key, m.client_nonce, m.server_nonce), (None, None, None));
    }

    #[test]
    fn full_crypt_setup_updates_both_crypt_and_pending_crypt() {
        let mut state = LiveState::new();
        let key = [0x11u8; 16];
        let cn = [0x22u8; 16];
        let sn = [0x33u8; 16];
        let msg = mumble::CryptSetup {
            key: Some(key.to_vec().into()),
            client_nonce: Some(cn.to_vec().into()),
            server_nonce: Some(sn.to_vec().into()),
        };

        apply_crypt_setup(&mut state, msg, Instant::now()).unwrap();
        let crypt = state.crypt.as_ref().expect("state.crypt populated");
        let pending = state.pending_crypt.as_ref().expect("pending_crypt queued");
        assert_eq!(crypt.encrypt_iv(), &cn);
        assert_eq!(crypt.decrypt_iv(), &sn);
        assert_eq!(pending.encrypt_iv(), &cn);
        assert_eq!(pending.decrypt_iv(), &sn);
    }

    #[test]
    fn empty_crypt_setup_requests_are_throttled_to_one_per_second() {
        let mut state = LiveState::new();
        let t0 = Instant::now();

        apply_crypt_setup(&mut state, mumble::CryptSetup::default(), t0).unwrap();
        assert!(state.nonce_requested);

        state.nonce_requested = false;
        state.last_nonce_reply = Some(t0);

        let too_soon = t0 + Duration::from_millis(500);
        apply_crypt_setup(&mut state, mumble::CryptSetup::default(), too_soon).unwrap();
        assert!(!state.nonce_requested);

        let just_before = t0 + NONCE_REPLY_COOLDOWN - Duration::from_millis(1);
        apply_crypt_setup(&mut state, mumble::CryptSetup::default(), just_before).unwrap();
        assert!(!state.nonce_requested);

        let after_cooldown = t0 + NONCE_REPLY_COOLDOWN;
        apply_crypt_setup(&mut state, mumble::CryptSetup::default(), after_cooldown).unwrap();
        assert!(state.nonce_requested);
    }

    #[test]
    fn a_crypt_setup_after_server_sync_schedules_a_udp_bind() {
        // ServerSync came first: the initial bind had no cipher and left UDP
        // off with no retry scheduled.
        let mut state = LiveState::new();
        let t0 = Instant::now();
        assert!(!state.udp_retry.is_due(t0));

        let msg = mumble::CryptSetup {
            key: Some(vec![0x11u8; 16].into()),
            client_nonce: Some(vec![0x22u8; 16].into()),
            server_nonce: Some(vec![0x33u8; 16].into()),
        };
        apply_crypt_setup(&mut state, msg, t0).unwrap();
        let mut udp: Option<VoiceSocket> = None;
        apply_pending_cipher(&mut state, &mut udp, true, t0);

        assert!(state.pending_crypt.is_none());
        assert!(state.crypt.is_some(), "the cipher waits for the bind");
        assert!(
            state.udp_retry.is_due(t0),
            "the next health tick must open the voice socket"
        );
    }

    #[test]
    fn a_tunnel_only_session_keeps_its_cipher_through_health_ticks() {
        // No UDP peer: voice is tunnelled on purpose, through a proxy say.
        let mut state = LiveState::new();
        let t0 = Instant::now();
        let msg = mumble::CryptSetup {
            key: Some(vec![0x11u8; 16].into()),
            client_nonce: Some(vec![0x22u8; 16].into()),
            server_nonce: Some(vec![0x33u8; 16].into()),
        };
        apply_crypt_setup(&mut state, msg, t0).unwrap();
        let mut udp: Option<VoiceSocket> = None;
        apply_pending_cipher(&mut state, &mut udp, false, t0);
        assert!(!state.udp_retry.is_due(t0), "no peer, nothing to bind");

        // What every health tick does when no socket is open.
        for s in 1..=5 {
            assert!(!state.udp_retry.is_due(t0 + Duration::from_secs(s)));
            assert!(take_cipher_for_retry(None, &mut state).is_none());
        }
        let crypt = state.crypt.as_ref().expect("the cipher was dropped");
        // A later nonce request can still be answered from it.
        assert_eq!(crypt.encrypt_iv(), &[0x22u8; 16]);
    }

    #[test]
    fn server_nonce_only_crypt_setup_queues_pending_decrypt_iv() {
        let mut state = LiveState::new();
        let sn = vec![0x44u8; 16];
        let msg = mumble::CryptSetup {
            key: None,
            client_nonce: None,
            server_nonce: Some(sn.clone().into()),
        };

        apply_crypt_setup(&mut state, msg, Instant::now()).unwrap();
        assert_eq!(state.pending_decrypt_iv, Some(sn));
        assert!(!state.nonce_requested);
    }

    #[tokio::test]
    async fn dropping_the_guard_ends_a_task_stuck_forever() {
        // The shape of the leak: a reader parked on a socket that will never
        // answer. Only an abort can end it.
        let (tx, mut rx) = mpsc::channel::<()>(1);
        let task = tokio::spawn(async move {
            let _keep = tx; // dropped only if the task ends
            std::future::pending::<()>().await;
        });
        let guard = AbortOnDrop(task);
        drop(guard);
        let ended = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await;
        assert_eq!(ended, Ok(None), "the task should have been aborted");
    }

    #[tokio::test]
    async fn speech_queued_while_disconnected_is_discarded() {
        // The engine's fan-out fills a disconnected session's queue to the
        // brim; none of it may survive to the next connection.
        let (tx, mut rx) = mpsc::channel::<(u64, Vec<u8>, bool)>(64);
        for seq in 0..64 {
            tx.try_send((seq, vec![0u8; 40], false)).unwrap();
        }
        assert_eq!(discard_queued(&mut rx), 64);
        assert!(rx.try_recv().is_err());

        // And the channel still works for what is said after connecting.
        tx.try_send((64, vec![1u8; 40], false)).unwrap();
        assert_eq!(rx.recv().await.map(|f| f.0), Some(64));
    }

    #[test]
    fn discarding_an_empty_or_closed_queue_is_harmless() {
        let (tx, mut rx) = mpsc::channel::<u8>(4);
        assert_eq!(discard_queued(&mut rx), 0);
        tx.try_send(1).unwrap();
        drop(tx);
        assert_eq!(discard_queued(&mut rx), 1);
        assert_eq!(discard_queued(&mut rx), 0);
    }

    #[tokio::test]
    async fn discard_queued_clears_pending_frames_and_leaves_channel_usable() {
        let (tx, mut rx) = mpsc::channel::<(u64, Vec<u8>, bool)>(8);
        for seq in 0..5 {
            tx.try_send((seq, vec![0u8; 20], seq == 4)).unwrap();
        }
        assert_eq!(discard_queued(&mut rx), 5);
        assert!(rx.try_recv().is_err());

        // Subsequent frames flow through normally without stale backlog.
        tx.send((5, vec![2u8; 20], false)).await.unwrap();
        tx.send((6, vec![3u8; 20], true)).await.unwrap();
        let first = rx.recv().await.unwrap();
        assert_eq!(first.0, 5);
        assert_eq!(first.1, vec![2u8; 20]);
        assert!(!first.2);
        let second = rx.recv().await.unwrap();
        assert_eq!(second.0, 6);
        assert_eq!(second.1, vec![3u8; 20]);
        assert!(second.2);
        assert!(rx.try_recv().is_err());
    }

    // --- NetworkAvailable --------------------------------------------------

    /// Keeps the engine's ends of an [`AudioBridge`] open for a test.
    struct AudioKeepAlive {
        _out_tx: mpsc::Sender<(u64, Vec<u8>, bool)>,
        _in_rx: mpsc::Receiver<VoicePacket>,
    }

    fn test_audio() -> (AudioKeepAlive, AudioBridge) {
        let (out_tx, out_rx) = mpsc::channel(8);
        let (in_tx, in_rx) = mpsc::channel(8);
        (
            AudioKeepAlive {
                _out_tx: out_tx,
                _in_rx: in_rx,
            },
            AudioBridge {
                outgoing: out_rx,
                incoming: in_tx,
            },
        )
    }

    /// A backoff long enough that only something cutting it short could start
    /// a second attempt inside a test.
    fn test_config(port: u16) -> SessionConfig {
        SessionConfig {
            profile: ServerProfile::new("test", "127.0.0.1", port, "rider"),
            identity: Identity::generate("test").unwrap(),
            client_name: "MumbleWay Test".into(),
            app_version: "0.0.0-test".into(),
            mic_mode_hint: String::new(),
            backoff: BackoffPolicy {
                initial: Duration::from_secs(10),
                later: Duration::from_secs(15),
                quick_attempts: 5,
                jitter: Duration::ZERO,
            },
        }
    }

    /// The next connection state reported, if one arrives within `within`.
    async fn next_state(
        rx: &mut mpsc::Receiver<SessionEvent>,
        within: Duration,
    ) -> std::result::Result<Option<ConnectionState>, tokio::time::error::Elapsed> {
        tokio::time::timeout(within, async {
            loop {
                match rx.recv().await {
                    Some(SessionEvent::State(s)) => return Some(s),
                    Some(_) => continue,
                    None => return None,
                }
            }
        })
        .await
    }

    async fn read_frame<R: tokio::io::AsyncRead + Unpin>(
        reader: &mut R,
    ) -> std::io::Result<(u16, Vec<u8>)> {
        let mut hdr = [0u8; frame::HEADER_LEN];
        reader.read_exact(&mut hdr).await?;
        let parsed = frame::Header::parse(&hdr).map_err(std::io::Error::other)?;
        let mut body = vec![0u8; parsed.length];
        if parsed.length > 0 {
            reader.read_exact(&mut body).await?;
        }
        Ok((parsed.msg_type, body))
    }

    /// A minimal server that completes the handshake and reports every TCP
    /// and UDP ping it receives, one `()` each.
    struct FakeServer {
        port: u16,
        tcp_pings: mpsc::Receiver<()>,
        udp_pings: mpsc::Receiver<()>,
    }

    async fn fake_server() -> FakeServer {
        let mut bound = None;
        // Windows sometimes assigns TCP ephemeral ports reserved for UDP.
        // Pick a loopback port only after both sockets are bound.
        for port in 15130..15230 {
            if let Ok(tcp) = tokio::net::TcpListener::bind(("127.0.0.1", port)).await {
                let addr = tcp.local_addr().unwrap();
                if let Ok(udp) = tokio::net::UdpSocket::bind(addr).await {
                    bound = Some((tcp, udp, addr));
                    break;
                }
            }
        }
        let (listener, server_udp, addr) = bound.expect("bind matching TCP and UDP port");

        let server_id = Identity::generate("127.0.0.1").unwrap();
        let certs: Vec<_> = rustls_pemfile::certs(&mut server_id.cert_pem.as_bytes())
            .map(|r| r.unwrap())
            .collect();
        let key = rustls_pemfile::private_key(&mut server_id.key_pem.as_bytes())
            .unwrap()
            .unwrap();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let server_cfg = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(certs, key)
            .unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(server_cfg));

        let (tcp_tx, tcp_pings) = mpsc::channel(16);
        let (udp_tx, udp_pings) = mpsc::channel(16);

        tokio::spawn(async move {
            let mut buf = [0u8; 2048];
            while let Ok((n, _)) = server_udp.recv_from(&mut buf).await {
                if n > 0 && udp_tx.send(()).await.is_err() {
                    break;
                }
            }
        });

        tokio::spawn(async move {
            let Ok((tcp, _)) = listener.accept().await else {
                return;
            };
            let Ok(mut tls) = acceptor.accept(tcp).await else {
                return;
            };
            let crypt = mumble::CryptSetup {
                key: Some(prost::bytes::Bytes::from(vec![1u8; 16])),
                client_nonce: Some(prost::bytes::Bytes::from(vec![2u8; 16])),
                server_nonce: Some(prost::bytes::Bytes::from(vec![3u8; 16])),
            };
            let sync = mumble::ServerSync {
                session: Some(1),
                ..Default::default()
            };
            let crypt_bytes = frame::encode_proto(MessageType::CryptSetup, &crypt);
            let sync_bytes = frame::encode_proto(MessageType::ServerSync, &sync);
            if tls.write_all(&crypt_bytes).await.is_err()
                || tls.write_all(&sync_bytes).await.is_err()
                || tls.flush().await.is_err()
            {
                return;
            }
            while let Ok((msg_type, _)) = read_frame(&mut tls).await {
                if MessageType::from_u16(msg_type) == Some(MessageType::Ping)
                    && tcp_tx.send(()).await.is_err()
                {
                    break;
                }
            }
        });

        FakeServer {
            port: addr.port(),
            tcp_pings,
            udp_pings,
        }
    }

    /// Connects a session to `server` and consumes the pings it sends on
    /// connecting, so that every ping counted afterwards is a new one.
    async fn connected_session(
        server: &mut FakeServer,
    ) -> (
        mpsc::Sender<SessionCommand>,
        mpsc::Receiver<SessionEvent>,
        AudioKeepAlive,
    ) {
        let (ev_tx, mut ev_rx) = mpsc::channel(64);
        let (cmd_tx, cmd_rx) = mpsc::channel(32);
        let (keep, audio) = test_audio();
        tokio::spawn(Session::new(test_config(server.port), ev_tx, cmd_rx, audio).run());

        cmd_tx.send(SessionCommand::Connect).await.unwrap();
        loop {
            match next_state(&mut ev_rx, Duration::from_secs(3)).await {
                Ok(Some(ConnectionState::Connected)) => break,
                Ok(Some(_)) => continue,
                other => panic!("did not reach Connected: {other:?}"),
            }
        }
        // The first keepalive tick fires at once: one TCP ping, and a UDP ping
        // beside the one sent when the voice socket was bound.
        let wait = Duration::from_secs(2);
        assert_eq!(
            tokio::time::timeout(wait, server.tcp_pings.recv()).await,
            Ok(Some(())),
            "expected the first keepalive over TCP"
        );
        for _ in 0..2 {
            assert_eq!(
                tokio::time::timeout(wait, server.udp_pings.recv()).await,
                Ok(Some(())),
                "expected the first UDP pings"
            );
        }
        (cmd_tx, ev_rx, keep)
    }

    #[tokio::test]
    async fn network_change_while_connected_probes_tcp_and_udp_at_once() {
        let mut server = fake_server().await;
        let (cmd_tx, _ev, _keep) = connected_session(&mut server).await;

        // Past the probe gap, well short of the 5 s keepalive.
        tokio::time::sleep(MIN_PROBE_GAP + Duration::from_millis(200)).await;
        cmd_tx.send(SessionCommand::NetworkAvailable).await.unwrap();

        let within = Duration::from_secs(1);
        assert_eq!(
            tokio::time::timeout(within, server.tcp_pings.recv()).await,
            Ok(Some(())),
            "a network change must ping over TCP at once"
        );
        assert_eq!(
            tokio::time::timeout(within, server.udp_pings.recv()).await,
            Ok(Some(())),
            "a network change must ping over UDP at once"
        );
        cmd_tx.send(SessionCommand::Shutdown).await.unwrap();
    }

    #[tokio::test]
    async fn a_burst_of_network_changes_sends_one_probe() {
        let mut server = fake_server().await;
        let (cmd_tx, _ev, _keep) = connected_session(&mut server).await;

        tokio::time::sleep(MIN_PROBE_GAP + Duration::from_millis(200)).await;
        for _ in 0..5 {
            cmd_tx.send(SessionCommand::NetworkAvailable).await.unwrap();
        }
        let within = Duration::from_millis(800);
        assert_eq!(
            tokio::time::timeout(within, server.tcp_pings.recv()).await,
            Ok(Some(()))
        );
        assert!(
            tokio::time::timeout(within, server.tcp_pings.recv())
                .await
                .is_err(),
            "one probe answers a burst; the rest must wait for the keepalive"
        );
        cmd_tx.send(SessionCommand::Shutdown).await.unwrap();
    }

    #[tokio::test]
    async fn a_network_change_right_after_a_keepalive_adds_no_ping() {
        // The keepalive that fired on connecting is the probe.
        let mut server = fake_server().await;
        let (cmd_tx, _ev, _keep) = connected_session(&mut server).await;
        cmd_tx.send(SessionCommand::NetworkAvailable).await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(500), server.tcp_pings.recv())
                .await
                .is_err(),
            "a ping that has only just gone out needs no second"
        );
        cmd_tx.send(SessionCommand::Shutdown).await.unwrap();
    }

    #[tokio::test]
    async fn a_network_change_never_cuts_a_reconnect_backoff_short() {
        // The server bans a client that reconnects too often (Murmur: 10
        // connections in 120 s), so a flapping network must not buy attempts.
        let (ev_tx, mut ev_rx) = mpsc::channel(64);
        let (cmd_tx, cmd_rx) = mpsc::channel(32);
        let (_keep, audio) = test_audio();
        // Nothing listens on port 1: the attempt fails and the backoff begins.
        tokio::spawn(Session::new(test_config(1), ev_tx, cmd_rx, audio).run());
        cmd_tx.send(SessionCommand::Connect).await.unwrap();
        loop {
            match next_state(&mut ev_rx, Duration::from_secs(5)).await {
                Ok(Some(ConnectionState::Reconnecting { .. })) => break,
                Ok(Some(_)) => continue,
                other => panic!("never reached the backoff: {other:?}"),
            }
        }

        for _ in 0..3 {
            cmd_tx.send(SessionCommand::NetworkAvailable).await.unwrap();
        }
        assert!(
            next_state(&mut ev_rx, Duration::from_millis(500))
                .await
                .is_err(),
            "a network change must not start an attempt during the backoff"
        );
        // And the session still obeys the rider.
        cmd_tx.send(SessionCommand::Disconnect).await.unwrap();
        assert!(matches!(
            next_state(&mut ev_rx, Duration::from_secs(1)).await,
            Ok(Some(ConnectionState::Disconnected { .. }))
        ));
        cmd_tx.send(SessionCommand::Shutdown).await.unwrap();
    }

    #[tokio::test]
    async fn a_network_change_never_connects_an_idle_session() {
        let (ev_tx, mut ev_rx) = mpsc::channel(64);
        let (cmd_tx, cmd_rx) = mpsc::channel(32);
        let (_keep, audio) = test_audio();
        tokio::spawn(Session::new(test_config(1), ev_tx, cmd_rx, audio).run());
        cmd_tx.send(SessionCommand::NetworkAvailable).await.unwrap();
        assert!(
            next_state(&mut ev_rx, Duration::from_millis(300))
                .await
                .is_err(),
            "an idle session must stay idle"
        );
        cmd_tx.send(SessionCommand::Shutdown).await.unwrap();
    }
}
